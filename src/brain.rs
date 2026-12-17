use crate::state::{BotAction, CombatMode};
use azalea::{
    core::attribute_modifier_operation::AttributeModifierOperation,
    ecs::entity::Entity,
    entity::inventory::Inventory,
    pathfinder::{goals::{Goal, RadiusGoal}, PathfinderClientExt, PathfinderOpts},
    physics::clip::{clip, BlockShapeType, ClipContext, FluidPickType},
    registry::{builtin::Attribute, data::Enchantment, item::{ItemComponentsExt, ItemStack, components::{
        AttributeModifiers, Enchantments, EquipmentSlot, EquipmentSlotGroup, Equippable,
    }}},
    world::ChunkStorage,
    BlockPos, Client, EntityRef, Vec3,
};
use std::{collections::HashSet, time::{Duration, Instant}};

const REACH: f64 = 3.0;
const REPLAN_INTERVAL: Duration = Duration::from_millis(450);
const STUCK_TIMEOUT: Duration = Duration::from_millis(1500);
const EQUIP_INTERVAL: Duration = Duration::from_millis(350);

#[derive(Default)]
pub struct Brain {
    target: Option<Entity>,
    route: Option<Route>,
    next_attack: Option<Instant>,
    next_equip: Option<Instant>,
}

struct Route {
    destination: Vec3,
    requested: Instant,
    checkpoint: Vec3,
    last_progress: Instant,
}

impl Route {
    fn should_refresh(&mut self, now: Instant, position: Vec3, target: Vec3, busy: bool) -> bool {
        if position.distance_to(self.checkpoint) >= 0.45 {
            self.checkpoint = position;
            self.last_progress = now;
        }
        now.duration_since(self.requested) >= REPLAN_INTERVAL
            && (!busy || target.distance_to(self.destination) >= 1.5
                || now.duration_since(self.last_progress) >= STUCK_TIMEOUT)
    }
}

// A nearby block is only a valid destination if the bot can actually hit from it.
// Snapshot candidates so the pathfinder worker never needs to lock the world.
#[derive(Debug)]
struct ApproachGoal {
    radius: RadiusGoal,
    positions: HashSet<BlockPos>,
}

impl Goal for ApproachGoal {
    fn heuristic(&self, node: BlockPos) -> f32 {
        self.radius.heuristic(node)
    }

    fn success(&self, node: BlockPos) -> bool {
        self.positions.contains(&node)
    }
}

fn clear_shot(chunks: &ChunkStorage, from: Vec3, to: Vec3) -> bool {
    from.distance_to(to) <= REACH && clip(chunks, ClipContext {
        from, to, block_shape_type: BlockShapeType::Collider, fluid_pick_type: FluidPickType::None,
    }).miss
}

impl Brain {
    pub fn stop(&mut self, bot: &Client) {
        if self.route.take().is_some() {
            bot.force_stop_pathfinding();
        }
        self.target = None;
    }

    pub fn tick(&mut self, bot: &Client, target: Option<&EntityRef>, mode: CombatMode, cps: u8) -> BotAction {
        let now = Instant::now();
        let gear_changed = if self.next_equip.is_none_or(|deadline| now >= deadline) {
            self.next_equip = Some(now + EQUIP_INTERVAL);
            equip(bot, mode)
        } else {
            false
        };
        let Some(target) = target.filter(|entity| entity.health().is_ok_and(|hp| hp > 0.0)) else {
            self.stop(bot);
            return BotAction::Waiting;
        };
        let (Ok(position), Ok(eye), Ok(destination), Ok(head), Ok(world)) = (
            bot.position(), bot.eye_position(), target.position(), target.eye_position(), bot.world(),
        ) else {
            self.stop(bot);
            return BotAction::Waiting;
        };
        if self.target != Some(target.id()) {
            // Do not queue a stop alongside a new goal: the stop could
            // cancel the newly requested search.
            self.target = Some(target.id());
            if bot.is_executing_path() || bot.is_calculating_path() {
                self.stop(bot);
                self.target = Some(target.id());
                return BotAction::Moving;
            }
            self.route = None;
        }
        let aim_points = [destination.up((head.y - destination.y) * 0.7), head];
        let aim = {
            let world = world.read();
            aim_points.into_iter().find(|&point| clear_shot(&world.chunks, eye, point))
        };
        if let Some(aim) = aim {
            if self.route.take().is_some() {
                bot.force_stop_pathfinding();
            }
            bot.look_at(aim);
            let ready = match mode {
                CombatMode::Cooldown => !bot.has_attack_cooldown(),
                CombatMode::ClickSpam => self.next_attack.is_none_or(|deadline| now >= deadline),
            };
            if ready && !gear_changed {
                target.attack();
                let interval = Duration::from_secs_f64(1.0 / f64::from(cps.clamp(6, 16)));
                // Carry sub-tick time forward, without bursting after a pause.
                let base = self.next_attack.filter(|d| now.saturating_duration_since(*d) < interval).unwrap_or(now);
                self.next_attack = Some(base + interval);
            }
            return BotAction::Interacting;
        }

        let executing = bot.is_executing_path();
        if self.route.is_none() || (!bot.is_calculating_path()
            && self.route.as_mut().is_some_and(|route| route.should_refresh(now, position, destination, executing))) {
            let opts = PathfinderOpts::new().allow_mining(false).retry_on_no_path(false);
            let radius = RadiusGoal::new(destination, 1.0);
            let center = BlockPos::from(destination);
            let mut positions = HashSet::new();
            {
                let world = world.read();
                for dx in -3..=3 {
                    for dy in -3..=3 {
                        for dz in -3..=3 {
                            let node = BlockPos::new(center.x + dx, center.y + dy, center.z + dz);
                            let from = Vec3::new(node.x as f64 + 0.5, node.y as f64 + eye.y - position.y, node.z as f64 + 0.5);
                            if aim_points.into_iter().any(|point| clear_shot(&world.chunks, from, point)) {
                                positions.insert(node);
                            }
                        }
                    }
                }
            }
            // The actual eye position failed the check. A shot from the block's
            // center isn't enough reason to keep standing at its edge.
            positions.remove(&azalea::pathfinder::player_pos_to_block_pos(position));
            if positions.is_empty() {
                bot.start_goto_with_opts(radius, opts);
            } else {
                bot.start_goto_with_opts(ApproachGoal { radius, positions }, opts);
            }
            self.route = Some(Route { destination, requested: now, checkpoint: position, last_progress: now });
        }
        BotAction::Moving
    }
}

fn bonus(stack: &ItemStack, attribute: Attribute, slot: EquipmentSlotGroup) -> f64 {
    stack.get_component::<AttributeModifiers>().into_iter()
        .flat_map(|component| &component.modifiers)
        .filter(|entry| entry.kind == attribute && (entry.slot == slot || entry.slot == EquipmentSlotGroup::Any)
            && entry.modifier.operation == AttributeModifierOperation::AddValue)
        .map(|entry| entry.modifier.amount).sum()
}

fn enchantment(stack: &ItemStack, kind: Enchantment) -> i32 {
    stack.get_component::<Enchantments>().and_then(|e| e.levels.get(&kind)).copied().unwrap_or(0)
}

fn weapon_score(stack: &ItemStack, mode: CombatMode) -> f64 {
    let damage = bonus(stack, Attribute::AttackDamage, EquipmentSlotGroup::Mainhand);
    if damage <= 0.0 { return 0.0; }
    let sharpness = f64::from(enchantment(stack, Enchantment::Sharpness));
    match mode {
        CombatMode::ClickSpam => damage + 1.25 * sharpness,
        CombatMode::Cooldown => (1.0 + damage + if sharpness > 0.0 { 0.5 + 0.5 * sharpness } else { 0.0 })
            * (4.0 + bonus(stack, Attribute::AttackSpeed, EquipmentSlotGroup::Mainhand)).max(0.0),
    }
}

fn equip(bot: &Client, mode: CombatMode) -> bool {
    let (slots, selected) = {
        let Ok(inventory) = bot.component::<Inventory>() else { return false; };
        if inventory.id != 0 || !inventory.carried.is_empty() { return false; }
        (inventory.menu().slots(), inventory.selected_hotbar_slot)
    };
    let Ok(container) = bot.get_container() else { return false; };
    if container.id() != 0 { return false; }
    // Player menu: armor 5–8, storage 9–35, hotbar 36–44.
    let held = 36 + usize::from(selected);
    if let Some(source) = best_upgrade(&slots, held, |stack| weapon_score(stack, mode)) {
        if source >= 36 {
            bot.set_selected_hotbar_slot((source - 36) as u8);
        } else {
            // Preserve the old held item by swapping it into the source slot.
            if slots[held].is_empty() {
                container.left_click(source);
                container.left_click(held);
            } else {
                container.hotbar_swap(source, selected);
            }
        }
        return true;
    }
    for (destination, slot, group) in [
        (5, EquipmentSlot::Head, EquipmentSlotGroup::Head),
        (6, EquipmentSlot::Chest, EquipmentSlotGroup::Chest),
        (7, EquipmentSlot::Legs, EquipmentSlotGroup::Legs),
        (8, EquipmentSlot::Feet, EquipmentSlotGroup::Feet),
    ] {
        if enchantment(&slots[destination], Enchantment::BindingCurse) > 0 { continue; }
        if let Some(source) = best_upgrade(&slots, destination, |stack| {
            if stack.count() != 1 || stack.get_component::<Equippable>().is_none_or(|e| e.slot != slot)
                || enchantment(stack, Enchantment::BindingCurse) > 0 { return 0.0; }
            bonus(stack, Attribute::Armor, group) + 0.25 * bonus(stack, Attribute::ArmorToughness, group)
                + 0.5 * f64::from(enchantment(stack, Enchantment::Protection))
        }) {
            container.left_click(source);
            container.left_click(destination);
            if bot.component::<Inventory>().is_ok_and(|i| !i.carried.is_empty()) {
                container.left_click(source);
            }
            break;
        }
    }
    false
}

fn best_upgrade(slots: &[ItemStack], current: usize, score: impl Fn(&ItemStack) -> f64) -> Option<usize> {
    let mut best = score(&slots[current]);
    let mut result = None;
    for index in 9..45 {
        let value = score(&slots[index]);
        if value > best {
            best = value;
            result = Some(index);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use azalea::registry::builtin::ItemKind;

    #[test]
    fn moving_target_and_stalled_bot_trigger_replans() {
        let now = Instant::now();
        let origin = Vec3::new(0.0, 0.0, 0.0);
        let target = Vec3::new(4.0, 0.0, 0.0);
        let mut route = Route {
            destination: target,
            requested: now,
            checkpoint: origin,
            last_progress: now,
        };
        let moved = Vec3::new(6.0, 0.0, 0.0);
        assert!(!route.should_refresh(now, origin, moved, true));
        assert!(route.should_refresh(now + REPLAN_INTERVAL, origin, moved, true));
        assert!(!route.should_refresh(now + REPLAN_INTERVAL, origin, target, true));
        assert!(route.should_refresh(now + STUCK_TIMEOUT, origin, target, true));
        assert!(!route.should_refresh(now + STUCK_TIMEOUT, Vec3::new(1.0, 0.0, 0.0), target, true));
    }

    #[test]
    fn finds_better_weapon_in_storage_but_keeps_equal_held_weapon() {
        let mut slots = vec![ItemStack::Empty; 46];
        slots[36] = ItemStack::new(ItemKind::WoodenSword, 1);
        slots[9] = ItemStack::new(ItemKind::DiamondSword, 1);
        for mode in [CombatMode::Cooldown, CombatMode::ClickSpam] {
            assert_eq!(best_upgrade(&slots, 36, |s| weapon_score(s, mode)), Some(9));
        }
        slots[36] = slots[9].clone();
        assert_eq!(best_upgrade(&slots, 36, |s| weapon_score(s, CombatMode::Cooldown)), None);
    }
}
