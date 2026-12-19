use crate::{
    gear::{
        armor_score, same_stack, score_for_slot, weapon_score, ActiveTrade, EquipmentGoal,
        GearContext, GearSlot, SharedGear,
    },
    state::{BotAction, CombatMode, SwarmMode},
};
use azalea::{
    block::BlockStates,
    ecs::entity::Entity,
    entity::{
        inventory::Inventory,
        metadata::{ArmorStand, ItemFrameItem, ItemItem},
    },
    interact::EntityInteractEvent,
    pathfinder::{
        goals::{Goal, RadiusGoal},
        PathfinderClientExt, PathfinderOpts,
    },
    physics::clip::{clip, BlockShapeType, ClipContext, FluidPickType},
    player::GameProfileComponent,
    registry::{builtin::BlockKind, item::ItemStack},
    world::ChunkStorage,
    BlockPos, Client, EntityRef, Vec3,
};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const REACH: f64 = 3.0;
const PICKUP_DISTANCE: f64 = 1.0;
const TRADE_THREAT_RADIUS: f64 = 3.0;
const TRADE_DROP_SEARCH_RADIUS: f64 = 6.0;
const TRADE_ATTACK_INTERVAL: Duration = Duration::from_millis(350);
const TRADE_SCAN_INTERVAL: Duration = Duration::from_millis(200);
const REPLAN_INTERVAL: Duration = Duration::from_millis(650);
const PATH_REQUEST_STAGGER: Duration = Duration::from_millis(250);
const ATTACK_SIGHT_INTERVAL: Duration = Duration::from_millis(100);
const STUCK_TIMEOUT: Duration = Duration::from_millis(1500);
const EQUIP_INTERVAL: Duration = Duration::from_millis(350);
const LOOT_SCAN_INTERVAL: Duration = Duration::from_millis(750);
const LOOT_CLAIM_REFRESH: Duration = Duration::from_secs(1);
const APPROACH_SECTOR_COSINE: f64 = 0.5;
const MINIMUM_LOOT_GAIN: f64 = 0.05;
const LOOT_SEARCH_RADIUS: f64 = 40.0;
const CONTAINER_CLICK_INTERVAL: Duration = Duration::from_millis(220);
const INTERACT_RETRY: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Brain {
    mode: SwarmMode,
    target: Option<Entity>,
    route: Option<Route>,
    loot_route: Option<Route>,
    next_attack: Option<Instant>,
    next_anti_steal_attack: Option<Instant>,
    next_equip: Option<Instant>,
    next_loot_scan: Option<Instant>,
    next_loot_claim: Option<Instant>,
    path_not_before: Option<Instant>,
    target_sight: Option<TargetSight>,
    trade_scan_key: Option<(String, String, usize)>,
    next_trade_scan: Option<Instant>,
    cached_trade_drop: Option<Vec3>,
    cached_trade_threat: Option<(Entity, Vec3)>,
    next_trade_item_scan: Option<Instant>,
    cached_trade_item: Option<Vec3>,
    loot_target: Option<LootTarget>,
    ignored_loot: HashMap<String, Instant>,
    exploration: Option<(Vec3, Instant)>,
    exploration_step: u64,
}

struct Route {
    destination: Vec3,
    requested: Instant,
    checkpoint: Vec3,
    last_progress: Instant,
}

struct TargetSight {
    target: Entity,
    checked_at: Instant,
    eye: Vec3,
    target_position: Vec3,
    aim: Option<Vec3>,
}

impl Route {
    fn should_refresh(&mut self, now: Instant, position: Vec3, target: Vec3, busy: bool) -> bool {
        if position.distance_to(self.checkpoint) >= 0.45 {
            self.checkpoint = position;
            self.last_progress = now;
        }
        now.duration_since(self.requested) >= REPLAN_INTERVAL
            && (!busy
                || target.distance_to(self.destination) >= 1.5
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

fn within_reach(from: Vec3, to: Vec3) -> bool {
    let dx = from.x - to.x;
    let dy = from.y - to.y;
    let dz = from.z - to.z;
    dx * dx + dy * dy + dz * dz <= REACH * REACH
}

fn clear_shot(chunks: &ChunkStorage, from: Vec3, to: Vec3) -> bool {
    within_reach(from, to)
        && clip(
            chunks,
            ClipContext {
                from,
                to,
                block_shape_type: BlockShapeType::Collider,
                fluid_pick_type: FluidPickType::None,
            },
        )
        .miss
}

fn stable_bot_id(name: &str) -> u64 {
    if let Some(id) = name
        .strip_prefix("rsw")
        .and_then(|suffix| suffix.parse::<u64>().ok())
    {
        return id.saturating_sub(1);
    }
    name.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn bot_phase(name: &str, period: Duration) -> Duration {
    let period_ms = period.as_millis().min(u128::from(u64::MAX)) as u64;
    if period_ms == 0 {
        return Duration::ZERO;
    }
    Duration::from_millis(
        stable_bot_id(name)
            .wrapping_mul(618_033_989)
            % period_ms,
    )
}

fn approach_angle(name: &str) -> f64 {
    (stable_bot_id(name) as f64 * 2.399_963_229_728_653) % std::f64::consts::TAU
}

fn in_approach_sector(node: BlockPos, target: Vec3, angle: f64) -> bool {
    let dx = node.x as f64 + 0.5 - target.x;
    let dz = node.z as f64 + 0.5 - target.z;
    let length = (dx * dx + dz * dz).sqrt();
    if length <= f64::EPSILON {
        return true;
    }
    (dx * angle.cos() + dz * angle.sin()) / length >= APPROACH_SECTOR_COSINE
}

fn loot_gain(stack: &ItemStack, mode: CombatMode, squad_scores: [f64; 5]) -> f64 {
    GearSlot::ALL
        .into_iter()
        .map(|slot| (score_for_slot(stack, slot, mode) - squad_scores[slot.index()]).max(0.0))
        .fold(0.0, f64::max)
}

#[derive(Clone)]
enum LootTarget {
    Entity(EntityLoot),
    Container(ContainerLoot),
}

impl LootTarget {
    fn key(&self) -> &str {
        match self {
            Self::Entity(target) => &target.key,
            Self::Container(target) => &target.key,
        }
    }
}

#[derive(Clone)]
struct EntityLoot {
    key: String,
    entity: Entity,
    position: Vec3,
    stack: ItemStack,
    kind: EntityLootKind,
    interaction_point: Vec3,
    requested_at: Option<Instant>,
    attacked: bool,
}

#[derive(Clone, Copy)]
enum EntityLootKind {
    Ground,
    Frame,
    ArmorStand(GearSlot),
}

#[derive(Clone)]
struct ContainerLoot {
    key: String,
    pos: BlockPos,
    requested_at: Option<Instant>,
    next_click: Option<Instant>,
    last_slot: Option<usize>,
    last_count: i32,
    stuck_since: Option<Instant>,
}

impl Brain {
    pub fn stop(&mut self, bot: &Client) {
        if self.route.take().is_some() || self.loot_route.take().is_some() {
            bot.force_stop_pathfinding();
        }
        self.target = None;
        self.target_sight = None;
        self.path_not_before = None;
        self.loot_target = None;
        self.next_loot_claim = None;
        self.exploration = None;
        self.trade_scan_key = None;
        self.next_trade_scan = None;
        self.cached_trade_drop = None;
        self.cached_trade_threat = None;
        self.next_trade_item_scan = None;
        self.cached_trade_item = None;
    }

    fn prepare_mode(&mut self, bot: &Client, mode: SwarmMode) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.target = None;
        self.target_sight = None;
        self.path_not_before = None;
        self.route = None;
        self.loot_route = None;
        self.loot_target = None;
        self.next_loot_claim = None;
        self.exploration = None;
        self.trade_scan_key = None;
        self.next_trade_scan = None;
        self.cached_trade_drop = None;
        self.cached_trade_threat = None;
        self.next_trade_item_scan = None;
        self.cached_trade_item = None;
        if bot.is_executing_path() || bot.is_calculating_path() {
            bot.force_stop_pathfinding();
        }
    }

    pub fn tick(
        &mut self,
        bot: &Client,
        target: Option<&EntityRef>,
        swarm_mode: SwarmMode,
        combat_mode: CombatMode,
        cps: u8,
        gear: GearContext,
        shared: &Arc<Mutex<SharedGear>>,
    ) -> BotAction {
        self.prepare_mode(bot, swarm_mode);
        match swarm_mode {
            SwarmMode::Wait => {
                self.stop(bot);
                BotAction::Waiting
            }
            SwarmMode::Attack => self.tick_attack(bot, target, combat_mode, cps),
            SwarmMode::SearchGear => self.tick_gear(bot, combat_mode, gear, shared),
        }
    }

    fn tick_attack(
        &mut self,
        bot: &Client,
        target: Option<&EntityRef>,
        mode: CombatMode,
        cps: u8,
    ) -> BotAction {
        let now = Instant::now();
        if self.next_equip.is_none() {
            let name = bot.username();
            self.next_equip = Some(now + bot_phase(&name, EQUIP_INTERVAL));
        }
        let gear_changed = if self.next_equip.is_some_and(|deadline| now >= deadline) {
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
            bot.position(),
            bot.eye_position(),
            target.position(),
            target.eye_position(),
            bot.world(),
        ) else {
            self.stop(bot);
            return BotAction::Waiting;
        };
        let target_id = target.id();
        if self.target != Some(target_id) {
            // Do not queue a stop alongside a new goal: the stop could
            // cancel the newly requested search. A small deterministic delay
            // spreads the swarm's first expensive path searches across ticks.
            let name = bot.username();
            let path_not_before = now + bot_phase(&name, PATH_REQUEST_STAGGER);
            if bot.is_executing_path() || bot.is_calculating_path() {
                bot.force_stop_pathfinding();
                self.route = None;
                self.target = Some(target_id);
                self.target_sight = None;
                self.path_not_before = Some(path_not_before);
                return BotAction::Moving;
            }
            self.target = Some(target_id);
            self.target_sight = None;
            self.route = None;
            self.path_not_before = Some(path_not_before);
        }

        let aim_points = [destination.up((head.y - destination.y) * 0.7), head];
        let sight_is_fresh = self.target_sight.as_ref().is_some_and(|sight| {
            sight.target == target_id
                && now.saturating_duration_since(sight.checked_at) < ATTACK_SIGHT_INTERVAL
                && eye.distance_to(sight.eye) < 0.2
                && destination.distance_to(sight.target_position) < 0.3
        });
        let aim = if sight_is_fresh {
            self.target_sight.as_ref().and_then(|sight| sight.aim)
        } else {
            let aim = {
                let world = world.read();
                aim_points
                    .into_iter()
                    .find(|&point| clear_shot(&world.chunks, eye, point))
            };
            self.target_sight = Some(TargetSight {
                target: target_id,
                checked_at: now,
                eye,
                target_position: destination,
                aim,
            });
            aim
        };

        if let Some(aim) = aim {
            if self.route.take().is_some() {
                bot.force_stop_pathfinding();
            }
            self.path_not_before = None;
            bot.look_at(aim);
            let ready = match mode {
                CombatMode::Cooldown => !bot.has_attack_cooldown(),
                CombatMode::ClickSpam => self.next_attack.is_none_or(|deadline| now >= deadline),
            };
            if ready && !gear_changed {
                target.attack();
                let interval = Duration::from_secs_f64(1.0 / f64::from(cps.clamp(6, 16)));
                // Carry sub-tick time forward, without bursting after a pause.
                let base = self
                    .next_attack
                    .filter(|d| now.saturating_duration_since(*d) < interval)
                    .unwrap_or(now);
                self.next_attack = Some(base + interval);
            }
            return BotAction::Interacting;
        }

        let executing = bot.is_executing_path();
        let should_replan = self.route.is_none()
            || (!bot.is_calculating_path()
                && self.route.as_mut().is_some_and(|route| {
                    route.should_refresh(now, position, destination, executing)
                }));
        if should_replan {
            if self.route.is_none()
                && self.path_not_before.is_some_and(|deadline| now < deadline)
            {
                return BotAction::Moving;
            }
            let opts = PathfinderOpts::new()
                .allow_mining(false)
                .retry_on_no_path(false);
            let radius = RadiusGoal::new(destination, 1.0);
            let center = BlockPos::from(destination);
            let name = bot.username();
            let angle = approach_angle(&name);
            let (mut positions, mut preferred_positions) =
                (HashSet::with_capacity(64), HashSet::with_capacity(16));
            {
                let world = world.read();
                for dx in -3..=3 {
                    for dy in -3..=3 {
                        for dz in -3..=3 {
                            let node = BlockPos::new(center.x + dx, center.y + dy, center.z + dz);
                            let from = Vec3::new(
                                node.x as f64 + 0.5,
                                node.y as f64 + eye.y - position.y,
                                node.z as f64 + 0.5,
                            );
                            if !aim_points.into_iter().any(|point| within_reach(from, point)) {
                                continue;
                            }
                            if aim_points
                                .into_iter()
                                .any(|point| clear_shot(&world.chunks, from, point))
                            {
                                let preferred = in_approach_sector(node, destination, angle);
                                if preferred {
                                    preferred_positions.insert(node.clone());
                                }
                                positions.insert(node);
                            }
                        }
                    }
                }
            }
            // The actual eye position failed the check. A shot from the block's
            // center isn't enough reason to keep standing at its edge.
            let current = azalea::pathfinder::player_pos_to_block_pos(position);
            positions.remove(&current);
            preferred_positions.remove(&current);
            // Give each bot a stable preferred side of the target so the whole
            // swarm does not pathfind into one block. Fall back when terrain
            // leaves no clear approach in that sector.
            let positions = if preferred_positions.is_empty() {
                positions
            } else {
                preferred_positions
            };
            if positions.is_empty() {
                bot.start_goto_with_opts(radius, opts);
            } else {
                bot.start_goto_with_opts(ApproachGoal { radius, positions }, opts);
            }
            self.route = Some(Route {
                destination,
                requested: now,
                checkpoint: position,
                last_progress: now,
            });
            self.path_not_before = None;
        }
        BotAction::Moving
    }

    fn tick_gear(
        &mut self,
        bot: &Client,
        combat_mode: CombatMode,
        gear: GearContext,
        shared: &Arc<Mutex<SharedGear>>,
    ) -> BotAction {
        let name = bot.username().to_string();
        if let Some(active) = gear.active_trade.clone() {
            self.stop_loot(bot);
            let is_donor = active.transfer.donor == name;
            if is_donor {
                // Start the drop first so defenders can react to a thief
                // standing at the drop location immediately.
                self.drop_trade_item(bot, &active, shared);
            }
            if self.defend_trade(bot, &active, &gear) {
                return BotAction::Interacting;
            }
            if is_donor {
                return BotAction::Trading;
            }
            if active.transfer.receiver == name {
                return self.collect_trade_item(bot, &active, shared);
            }
            return BotAction::Waiting;
        }

        if gear.trade_pending {
            self.stop_loot(bot);
            return BotAction::Trading;
        }

        if !gear.goals.is_empty() {
            let now = Instant::now();
            if self.next_equip.is_none() {
                self.next_equip = Some(now + bot_phase(&name, EQUIP_INTERVAL));
            }
            if self.next_equip.is_some_and(|deadline| now >= deadline) {
                self.next_equip = Some(now + EQUIP_INTERVAL);
                if self.equip_goals(bot, &gear.goals) {
                    self.stop_loot(bot);
                    return BotAction::Interacting;
                }
            }
        }

        self.tick_loot(bot, combat_mode, &gear, shared)
    }

    fn stop_loot(&mut self, bot: &Client) {
        if self.loot_route.take().is_some() {
            bot.force_stop_pathfinding();
        }
        self.loot_target = None;
        self.next_loot_claim = None;
        self.exploration = None;
    }

    fn drop_trade_item(
        &mut self,
        bot: &Client,
        active: &ActiveTrade,
        shared: &Arc<Mutex<SharedGear>>,
    ) {
        if active.drop_sent {
            return;
        }
        let Some((slots, _, container_id)) = player_slots(bot) else {
            return;
        };
        if container_id != 0 {
            if let Ok(container) = bot.get_container() {
                container.send_close();
            }
            return;
        }
        let Some(source) = slots.get(active.transfer.source_slot) else {
            return;
        };
        if !same_stack(source, &active.transfer.stack) {
            return;
        }
        let Ok(container) = bot.get_container() else {
            return;
        };
        if container.id() != 0
            || !bot
                .component::<Inventory>()
                .is_ok_and(|i| i.carried.is_empty())
        {
            return;
        }
        container
            .slot_ref_for(active.transfer.source_slot)
            .throw_all();
        shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .mark_drop_sent(
                &active.transfer.donor,
                &active.transfer.receiver,
                active.transfer.source_slot,
            );
    }

    /// Attack a human who is close enough to the dropped trade item to steal
    /// it. The server does not expose another player's intent, so proximity to
    /// the drop is the threat signal. Swarm bots are excluded by profile name.
    fn defend_trade(&mut self, bot: &Client, active: &ActiveTrade, gear: &GearContext) -> bool {
        let now = Instant::now();
        let trade_changed = self.trade_scan_key.as_ref().is_none_or(
            |(donor, receiver, source_slot)| {
                donor != &active.transfer.donor
                    || receiver != &active.transfer.receiver
                    || *source_slot != active.transfer.source_slot
            },
        );
        if trade_changed {
            self.trade_scan_key = Some((
                active.transfer.donor.clone(),
                active.transfer.receiver.clone(),
                active.transfer.source_slot,
            ));
            self.next_trade_scan = None;
            self.cached_trade_drop = None;
            self.cached_trade_threat = None;
            self.next_trade_item_scan = None;
            self.cached_trade_item = None;
        }

        if self.next_trade_scan.is_none_or(|deadline| now >= deadline) {
            self.next_trade_scan = Some(now + TRADE_SCAN_INTERVAL);
            self.cached_trade_drop = trade_drop_position(bot, active);
            self.cached_trade_threat = None;
            if let (Some(drop_position), Ok(bot_position)) =
                (self.cached_trade_drop, bot.position())
            {
                if let Ok(players) = bot.nearby_players() {
                    let mut threat: Option<(Entity, Vec3, f64)> = None;
                    for player in players.iter() {
                        if player.id() == bot.entity
                            || player.health().is_ok_and(|health| health <= 0.0)
                        {
                            continue;
                        }
                        let Some(player_name) = player
                            .get_component::<GameProfileComponent>()
                            .map(|profile| profile.name.clone())
                        else {
                            continue;
                        };
                        let Ok(player_position) = player.position() else {
                            continue;
                        };
                        if !is_trade_threat(
                            &player_name,
                            player_position,
                            bot_position,
                            drop_position,
                            &gear.known_bots,
                        ) {
                            continue;
                        }
                        let distance = player_position.distance_to(bot_position);
                        if threat
                            .as_ref()
                            .map_or(true, |(_, _, best_distance)| distance < *best_distance)
                        {
                            threat = Some((player.id(), player_position, distance));
                        }
                    }
                    self.cached_trade_threat =
                        threat.map(|(entity, position, _)| (entity, position));
                }
            }
        }

        let Some((target, position)) = self.cached_trade_threat else {
            return false;
        };
        bot.look_at(position);
        if self
            .next_anti_steal_attack
            .is_none_or(|deadline| now >= deadline)
        {
            bot.attack(target);
            self.next_anti_steal_attack = Some(now + TRADE_ATTACK_INTERVAL);
        }
        true
    }

    fn collect_trade_item(
        &mut self,
        bot: &Client,
        active: &ActiveTrade,
        shared: &Arc<Mutex<SharedGear>>,
    ) -> BotAction {
        if !active.dropped {
            return BotAction::Trading;
        }
        let name = bot.username().to_string();
        let received = {
            let shared = shared
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            shared.inventories.get(&name).is_some_and(|inventory| {
                inventory.count_matching(&active.transfer.stack)
                    >= active.receiver_baseline + active.transfer.stack.count()
            })
        };
        if received {
            return BotAction::Trading;
        }

        let Ok(position) = bot.position() else {
            return BotAction::Trading;
        };
        let now = Instant::now();
        if self
            .next_trade_item_scan
            .is_none_or(|deadline| now >= deadline)
        {
            self.next_trade_item_scan = Some(now + TRADE_SCAN_INTERVAL);
            self.cached_trade_item = None;
            if let Ok(entities) = bot.nearest_entities::<()>() {
                let mut closest: Option<(f64, Vec3)> = None;
                for entity in entities {
                    let Some(stack) = entity
                        .get_component::<ItemItem>()
                        .map(|item| item.0.clone())
                    else {
                        continue;
                    };
                    if !same_stack(&stack, &active.transfer.stack) {
                        continue;
                    }
                    let Ok(item_position) = entity.position() else {
                        continue;
                    };
                    if item_position.distance_to(active.donor_position) > 5.0 {
                        continue;
                    }
                    let distance = item_position.distance_to(position);
                    if closest
                        .as_ref()
                        .is_none_or(|(best_distance, _)| distance < *best_distance)
                    {
                        closest = Some((distance, item_position));
                    }
                }
                self.cached_trade_item = closest.map(|(_, position)| position);
            }
        }

        if let Some(item_position) = self.cached_trade_item {
            let distance = item_position.distance_to(position);
            if distance <= PICKUP_DISTANCE {
                self.stop_loot(bot);
                bot.look_at(item_position);
                return BotAction::Trading;
            }
            return self.loot_move(bot, item_position, 0.7);
        }

        // The drop packet and the item entity can arrive in different ticks.
        // Walk to the drop location while waiting for that entity to appear.
        if position.distance_to(active.donor_position) > 3.0 {
            return self.loot_move(bot, active.donor_position, 1.0);
        }
        self.stop_loot(bot);
        BotAction::Trading
    }

    fn equip_goals(&mut self, bot: &Client, goals: &[EquipmentGoal]) -> bool {
        let Some((slots, selected, container_id)) = player_slots(bot) else {
            return false;
        };
        if container_id != 0 {
            if let Ok(container) = bot.get_container() {
                container.send_close();
            }
            return false;
        }
        let Ok(container) = bot.get_container() else {
            return false;
        };
        if container.id() != 0 {
            return false;
        }

        for goal in goals {
            let destination = goal.slot.menu_slot(selected);
            if slots
                .get(destination)
                .is_some_and(|current| same_stack(current, &goal.stack))
            {
                continue;
            }
            let source = (5..=45).rev().find(|source| {
                *source != destination
                    && slots
                        .get(*source)
                        .is_some_and(|stack| same_stack(stack, &goal.stack))
            });
            let Some(source) = source else {
                continue;
            };
            if goal.slot == GearSlot::Mainhand && (36..=44).contains(&source) {
                bot.set_selected_hotbar_slot((source - 36) as u8);
                return true;
            }
            move_slot(&container, source, destination);
            return true;
        }
        false
    }

    fn tick_loot(
        &mut self,
        bot: &Client,
        combat_mode: CombatMode,
        gear: &GearContext,
        shared: &Arc<Mutex<SharedGear>>,
    ) -> BotAction {
        let now = Instant::now();
        self.ignored_loot.retain(|_, expiry| *expiry > now);

        if let Some(mut target) = self.loot_target.take() {
            let (action, keep) = self.execute_loot_target(
                bot,
                &mut target,
                combat_mode,
                gear,
                shared,
                now,
            );
            if keep {
                self.loot_target = Some(target);
            } else {
                self.next_loot_claim = None;
                self.next_loot_scan = Some(now + LOOT_SCAN_INTERVAL);
            }
            return action;
        }

        if self.next_loot_scan.is_none() {
            let name = bot.username().to_string();
            self.next_loot_scan = Some(now + bot_phase(&name, LOOT_SCAN_INTERVAL));
        }
        if self.next_loot_scan.is_none_or(|deadline| now >= deadline) {
            self.next_loot_scan = Some(now + LOOT_SCAN_INTERVAL);
            self.loot_target = self.find_loot_target(bot, combat_mode, gear, shared, now);
            if self.loot_target.is_some() {
                return BotAction::Searching;
            }
            return self.explore(bot, now);
        }

        if self.loot_route.is_some() && self.exploration.is_some() {
            self.explore(bot, now)
        } else {
            // Do not make every bot launch its first exploration path on the
            // same tick while their initial loot scans are being staggered.
            BotAction::Searching
        }
    }

    fn find_loot_target(
        &mut self,
        bot: &Client,
        combat_mode: CombatMode,
        gear: &GearContext,
        shared: &Arc<Mutex<SharedGear>>,
        now: Instant,
    ) -> Option<LootTarget> {
        let name = bot.username().to_string();
        let Ok(position) = bot.position() else {
            return None;
        };
        let mut candidates = Vec::new();

        if let Ok(entities) = bot.nearest_entities::<()>() {
            for entity in entities {
                let Ok(uuid) = entity.uuid() else {
                    continue;
                };
                let key = uuid.to_string();
                if self
                    .ignored_loot
                    .get(&key)
                    .is_some_and(|expiry| *expiry > now)
                {
                    continue;
                }
                let Ok(entity_position) = entity.position() else {
                    continue;
                };
                let distance = entity_position.distance_to(position);
                if distance > LOOT_SEARCH_RADIUS {
                    continue;
                }

                let ground = entity
                    .get_component::<ItemItem>()
                    .map(|item| item.0.clone());
                if let Some(stack) = ground {
                    let utility = loot_gain(&stack, combat_mode, gear.squad_scores);
                    if utility > MINIMUM_LOOT_GAIN {
                        candidates.push(LootCandidate {
                            distance,
                            utility,
                            target: LootTarget::Entity(EntityLoot {
                                key,
                                entity: entity.id(),
                                position: entity_position,
                                stack,
                                kind: EntityLootKind::Ground,
                                interaction_point: entity_position,
                                requested_at: None,
                                attacked: false,
                            }),
                        });
                    }
                    continue;
                }

                let framed = entity
                    .get_component::<ItemFrameItem>()
                    .map(|item| item.0.clone());
                if let Some(stack) = framed {
                    let utility = loot_gain(&stack, combat_mode, gear.squad_scores);
                    if utility > MINIMUM_LOOT_GAIN {
                        candidates.push(LootCandidate {
                            distance,
                            utility,
                            target: LootTarget::Entity(EntityLoot {
                                key,
                                entity: entity.id(),
                                position: entity_position,
                                interaction_point: entity_position.up(0.25),
                                stack,
                                kind: EntityLootKind::Frame,
                                requested_at: None,
                                attacked: false,
                            }),
                        });
                    }
                    continue;
                }

                if entity.get_component::<ArmorStand>().is_none() {
                    continue;
                }
                let Some(equipment) = gear.armor_stands.get(&key) else {
                    continue;
                };
                let Some((slot, stack, utility)) = equipment
                    .iter()
                    .filter_map(|(slot, stack)| {
                        let utility = loot_gain(stack, combat_mode, gear.squad_scores);
                        (utility > MINIMUM_LOOT_GAIN).then_some((*slot, stack, utility))
                    })
                    .max_by(|(_, _, left), (_, _, right)| left.total_cmp(right))
                else {
                    continue;
                };
                let stack = stack.clone();
                candidates.push(LootCandidate {
                    distance,
                    utility,
                    target: LootTarget::Entity(EntityLoot {
                        key,
                        entity: entity.id(),
                        position: entity_position,
                        interaction_point: armor_stand_point(entity_position, slot),
                        stack,
                        kind: EntityLootKind::ArmorStand(slot),
                        requested_at: None,
                        attacked: false,
                    }),
                });
            }
        }

        if let Ok(world) = bot.world() {
            let containers = {
                let world = world.read();
                world
                    .find_blocks(BlockPos::from(position), container_block_states())
                    .filter(|pos| pos.center().distance_to(position) <= LOOT_SEARCH_RADIUS)
                    .take(64)
                    .map(|pos| {
                        let key = format!("container:{}:{}:{}", pos.x, pos.y, pos.z);
                        (
                            pos.center().distance_to(position),
                            LootTarget::Container(ContainerLoot {
                                key,
                                pos,
                                requested_at: None,
                                next_click: None,
                                last_slot: None,
                                last_count: 0,
                                stuck_since: None,
                            }),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            candidates.extend(
                containers
                    .into_iter()
                    .map(|(distance, target)| LootCandidate {
                        distance,
                        utility: 1.0,
                        target,
                    }),
            );
        }

        candidates.sort_by(|a, b| {
            let a_priority = a.utility / (4.0 + a.distance);
            let b_priority = b.utility / (4.0 + b.distance);
            b_priority
                .total_cmp(&a_priority)
                .then_with(|| a.distance.total_cmp(&b.distance))
                .then_with(|| a.target.key().cmp(b.target.key()))
        });
        for candidate in candidates {
            let key = candidate.target.key().to_owned();
            if self
                .ignored_loot
                .get(&key)
                .is_some_and(|expiry| *expiry > now)
            {
                continue;
            }
            if shared
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .claim(&key, &name, now)
            {
                self.next_loot_claim = Some(now + LOOT_CLAIM_REFRESH);
                return Some(candidate.target);
            }
        }
        None
    }

    fn execute_loot_target(
        &mut self,
        bot: &Client,
        target: &mut LootTarget,
        combat_mode: CombatMode,
        gear: &GearContext,
        shared: &Arc<Mutex<SharedGear>>,
        now: Instant,
    ) -> (BotAction, bool) {
        let claimed = if self
            .next_loot_claim
            .is_none_or(|deadline| now >= deadline)
        {
            let key = target.key();
            let name = bot.username().to_string();
            let claimed = shared
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .claim(key, &name, now);
            if claimed {
                self.next_loot_claim = Some(now + LOOT_CLAIM_REFRESH);
            }
            claimed
        } else {
            true
        };
        if !claimed {
            if matches!(target, LootTarget::Container(_)) {
                if let Ok(container) = bot.get_container() {
                    if container.id() != 0 {
                        container.send_close();
                    }
                }
            }
            return (BotAction::Searching, false);
        }

        match target {
            LootTarget::Entity(entity) => self.execute_entity_loot(bot, entity, gear, now),
            LootTarget::Container(container) => {
                self.execute_container_loot(bot, container, combat_mode, gear, now)
            }
        }
    }

    fn execute_entity_loot(
        &mut self,
        bot: &Client,
        target: &mut EntityLoot,
        gear: &GearContext,
        now: Instant,
    ) -> (BotAction, bool) {
        let entity = bot.entity_ref_for(target.entity);
        let Ok(position) = entity.position() else {
            return (BotAction::Searching, false);
        };
        target.position = position;

        match target.kind {
            EntityLootKind::Ground => {
                let current = entity
                    .get_component::<ItemItem>()
                    .map(|item| item.0.clone());
                if current
                    .as_ref()
                    .is_none_or(|stack| !same_stack(stack, &target.stack))
                {
                    return (BotAction::Searching, false);
                }
                if !has_inventory_space(bot) {
                    self.ignored_loot
                        .insert(target.key.clone(), now + Duration::from_secs(10));
                    return (BotAction::Searching, false);
                }
                let distance = bot
                    .position()
                    .map_or(f64::INFINITY, |p| p.distance_to(position));
                if distance <= PICKUP_DISTANCE {
                    self.stop_loot_route(bot);
                    bot.look_at(position);
                    (BotAction::Looting, true)
                } else {
                    (self.loot_move(bot, position, 0.7), true)
                }
            }
            EntityLootKind::Frame | EntityLootKind::ArmorStand(_) => {
                if matches!(target.kind, EntityLootKind::Frame) {
                    let current = entity
                        .get_component::<ItemFrameItem>()
                        .map(|item| item.0.clone());
                    if current
                        .as_ref()
                        .is_none_or(|stack| !same_stack(stack, &target.stack))
                    {
                        return (BotAction::Searching, false);
                    }
                } else if let EntityLootKind::ArmorStand(slot) = target.kind {
                    let key = target.key.clone();
                    let still_there = gear
                        .armor_stands
                        .get(&key)
                        .and_then(|equipment| equipment.get(&slot))
                        .is_some_and(|stack| same_stack(stack, &target.stack));
                    if !still_there {
                        return (BotAction::Searching, false);
                    }
                }

                let distance = bot
                    .position()
                    .map_or(f64::INFINITY, |p| p.distance_to(position));
                if distance > 2.8 {
                    return (self.loot_move(bot, position, 1.4), true);
                }
                let can_see = bot.eye_position().is_ok_and(|eye| {
                    bot.world().is_ok_and(|world| {
                        let world = world.read();
                        clear_shot(&world.chunks, eye, target.interaction_point)
                    })
                });
                if !can_see {
                    return (self.loot_move(bot, position, 1.0), true);
                }
                self.stop_loot_route(bot);
                bot.look_at(target.interaction_point);
                if !ensure_empty_hand(bot) {
                    self.ignored_loot
                        .insert(target.key.clone(), now + Duration::from_secs(5));
                    return (BotAction::Searching, false);
                }

                if target.requested_at.is_none() {
                    bot.ecs.write().trigger(EntityInteractEvent {
                        client: bot.entity,
                        target: target.entity,
                        location: Some(target.interaction_point),
                    });
                    target.requested_at = Some(now);
                    return (BotAction::Interacting, true);
                }
                let elapsed = now.saturating_duration_since(target.requested_at.unwrap());
                if elapsed < INTERACT_RETRY {
                    return (BotAction::Interacting, true);
                }
                if !target.attacked {
                    // Some servers do not implement the armor-stand equipment
                    // interaction. Breaking the frame/stand is a safe fallback:
                    // its equipment is dropped as ordinary ground loot.
                    entity.attack();
                    target.attacked = true;
                    target.requested_at = Some(now);
                    return (BotAction::Interacting, true);
                }
                self.ignored_loot
                    .insert(target.key.clone(), now + Duration::from_secs(5));
                (BotAction::Searching, false)
            }
        }
    }

    fn execute_container_loot(
        &mut self,
        bot: &Client,
        target: &mut ContainerLoot,
        combat_mode: CombatMode,
        gear: &GearContext,
        now: Instant,
    ) -> (BotAction, bool) {
        let container_id = {
            let Ok(inventory) = bot.component::<Inventory>() else {
                return (BotAction::Searching, false);
            };
            inventory.id
        };
        if container_id == 0 {
            let Ok(position) = bot.position() else {
                return (BotAction::Searching, false);
            };
            if target.requested_at.is_some_and(|requested| {
                now.saturating_duration_since(requested) > Duration::from_secs(2)
            }) {
                self.ignored_loot
                    .insert(target.key.clone(), now + Duration::from_secs(10));
                return (BotAction::Searching, false);
            }
            if position.distance_to(target.pos.center()) > 3.0 {
                return (self.loot_move(bot, target.pos.center(), 2.4), true);
            }
            self.stop_loot_route(bot);
            if !ensure_empty_hand(bot) {
                self.ignored_loot
                    .insert(target.key.clone(), now + Duration::from_secs(5));
                return (BotAction::Searching, false);
            }
            bot.look_at(target.pos.center());
            if target.requested_at.is_none()
                || target.requested_at.is_some_and(|requested| {
                    now.saturating_duration_since(requested) >= Duration::from_secs(1)
                })
            {
                bot.block_interact(target.pos);
                target.requested_at = Some(now);
            }
            return (BotAction::Interacting, true);
        }

        let Ok(container) = bot.get_container() else {
            return (BotAction::Searching, false);
        };
        if container.id() != container_id {
            return (BotAction::Searching, false);
        }
        if target.next_click.is_some_and(|deadline| now < deadline) {
            return (BotAction::Looting, true);
        }
        let candidate = container.contents().ok().and_then(|contents| {
            contents.into_iter().find_map(|slot| {
                let item = slot.item().ok()?;
                if loot_gain(&item, combat_mode, gear.squad_scores) > MINIMUM_LOOT_GAIN {
                    Some((slot.index() as usize, item))
                } else {
                    None
                }
            })
        });
        let Some((slot, item)) = candidate else {
            container.send_close();
            self.ignored_loot
                .insert(target.key.clone(), now + Duration::from_secs(30));
            return (BotAction::Searching, false);
        };

        if target.last_slot == Some(slot) && target.last_count == item.count() {
            let stuck_since = *target.stuck_since.get_or_insert(now);
            if now.saturating_duration_since(stuck_since) > Duration::from_millis(1500) {
                container.send_close();
                self.ignored_loot
                    .insert(target.key.clone(), now + Duration::from_secs(10));
                return (BotAction::Searching, false);
            }
        } else {
            target.stuck_since = None;
        }
        container.shift_click(slot);
        target.next_click = Some(now + CONTAINER_CLICK_INTERVAL);
        target.last_slot = Some(slot);
        target.last_count = item.count();
        (BotAction::Looting, true)
    }

    fn loot_move(&mut self, bot: &Client, destination: Vec3, radius: f64) -> BotAction {
        let now = Instant::now();
        let Ok(position) = bot.position() else {
            return BotAction::Searching;
        };
        let changed = self
            .loot_route
            .as_ref()
            .is_none_or(|route| route.destination.distance_to(destination) > 0.75);
        let refresh = !changed
            && !bot.is_calculating_path()
            && self.loot_route.as_mut().is_some_and(|route| {
                route.should_refresh(now, position, destination, bot.is_executing_path())
            });
        if changed || refresh {
            let opts = PathfinderOpts::new()
                .allow_mining(false)
                .retry_on_no_path(false);
            bot.start_goto_with_opts(RadiusGoal::new(destination, radius as f32), opts);
            self.loot_route = Some(Route {
                destination,
                requested: now,
                checkpoint: position,
                last_progress: now,
            });
        }
        BotAction::Moving
    }

    fn stop_loot_route(&mut self, bot: &Client) {
        if self.loot_route.take().is_some() {
            bot.force_stop_pathfinding();
        }
    }

    fn explore(&mut self, bot: &Client, now: Instant) -> BotAction {
        let Ok(position) = bot.position() else {
            return BotAction::Searching;
        };
        if let Some((destination, requested)) = self.exploration {
            if now.saturating_duration_since(requested) < Duration::from_secs(6)
                && self.loot_route.is_some()
            {
                return self.loot_move(bot, destination, 1.0);
            }
        }

        self.exploration_step += 1;
        let step = self.exploration_step;
        let angle = step as f64 * 2.399_963;
        let distance = 5.0 + (step % 5) as f64;
        let destination = Vec3::new(
            position.x + angle.cos() * distance,
            position.y,
            position.z + angle.sin() * distance,
        );
        let loaded = bot.world().is_ok_and(|world| {
            let world = world.read();
            let block = BlockPos::from(destination);
            world.get_block_state(block).is_some() && world.get_block_state(block.up(1)).is_some()
        });
        if !loaded {
            self.stop_loot_route(bot);
            return BotAction::Searching;
        }
        self.exploration = Some((destination, now));
        self.loot_move(bot, destination, 1.0)
    }
}

struct LootCandidate {
    distance: f64,
    utility: f64,
    target: LootTarget,
}

/// Find the dropped stack belonging to the active transfer. If the item entity
/// has not arrived yet, use the donor's drop location once the drop was sent.
fn trade_drop_position(bot: &Client, active: &ActiveTrade) -> Option<Vec3> {
    let mut drops = Vec::new();
    if let Ok(entities) = bot.nearest_entities::<()>() {
        for entity in entities {
            let stack = entity
                .get_component::<ItemItem>()
                .map(|item| item.0.clone());
            let Some(stack) = stack else {
                continue;
            };
            if !same_stack(&stack, &active.transfer.stack) {
                continue;
            }
            let Ok(position) = entity.position() else {
                continue;
            };
            if position.distance_to(active.donor_position) <= TRADE_DROP_SEARCH_RADIUS {
                drops.push(position);
            }
        }
    }
    drops.sort_by(|left, right| {
        left.distance_to(active.donor_position)
            .total_cmp(&right.distance_to(active.donor_position))
    });
    if let Some(position) = drops.first().copied() {
        return Some(position);
    }
    if active.drop_sent || active.dropped {
        Some(active.donor_position)
    } else {
        None
    }
}

fn is_trade_threat(
    player_name: &str,
    player_position: Vec3,
    bot_position: Vec3,
    drop_position: Vec3,
    swarm_bots: &HashSet<String>,
) -> bool {
    !swarm_bots.contains(player_name)
        && player_position.distance_to(drop_position) <= TRADE_THREAT_RADIUS
        && player_position.distance_to(bot_position) <= REACH
}

fn player_slots(bot: &Client) -> Option<(Vec<ItemStack>, u8, i32)> {
    let (slots, selected, container_id) = {
        let inventory = bot.component::<Inventory>().ok()?;
        (
            inventory.inventory_menu.slots().to_vec(),
            inventory.selected_hotbar_slot,
            inventory.id,
        )
    };
    Some((slots, selected, container_id))
}

fn has_inventory_space(bot: &Client) -> bool {
    player_slots(bot).is_some_and(|(slots, _, _)| {
        (9..=44).any(|slot| slots.get(slot).is_some_and(ItemStack::is_empty))
    })
}

fn ensure_empty_hand(bot: &Client) -> bool {
    let Some((slots, selected, container_id)) = player_slots(bot) else {
        return false;
    };
    if container_id != 0 {
        return false;
    }
    let held = 36 + usize::from(selected.min(8));
    if slots.get(held).is_some_and(ItemStack::is_empty) {
        return true;
    }
    if let Some(empty) =
        (36..=44).find(|slot| *slot != held && slots.get(*slot).is_some_and(ItemStack::is_empty))
    {
        bot.set_selected_hotbar_slot((empty - 36) as u8);
        return true;
    }
    if let Some(empty) = (9..=35).find(|slot| slots.get(*slot).is_some_and(ItemStack::is_empty)) {
        if let Ok(container) = bot.get_container() {
            container.hotbar_swap(empty, selected.min(8));
            return true;
        }
    }
    false
}

fn move_slot(
    container: &azalea::container::handle::ContainerHandleRef,
    source: usize,
    destination: usize,
) {
    container.left_click(source);
    container.left_click(destination);
    if container
        .client
        .component::<Inventory>()
        .is_ok_and(|i| !i.carried.is_empty())
    {
        container.left_click(source);
    }
}

fn armor_stand_point(position: Vec3, slot: GearSlot) -> Vec3 {
    match slot {
        GearSlot::Mainhand => Vec3::new(position.x + 0.45, position.y + 1.25, position.z),
        GearSlot::Head => position.up(1.8),
        GearSlot::Chest => position.up(1.2),
        GearSlot::Legs => position.up(0.65),
        GearSlot::Feet => position.up(0.15),
    }
}

fn container_block_states() -> BlockStates {
    BlockStates::new([
        BlockKind::Chest,
        BlockKind::TrappedChest,
        BlockKind::EnderChest,
        BlockKind::Barrel,
        BlockKind::ShulkerBox,
        BlockKind::WhiteShulkerBox,
        BlockKind::OrangeShulkerBox,
        BlockKind::MagentaShulkerBox,
        BlockKind::LightBlueShulkerBox,
        BlockKind::YellowShulkerBox,
        BlockKind::LimeShulkerBox,
        BlockKind::PinkShulkerBox,
        BlockKind::GrayShulkerBox,
        BlockKind::LightGrayShulkerBox,
        BlockKind::CyanShulkerBox,
        BlockKind::PurpleShulkerBox,
        BlockKind::BlueShulkerBox,
        BlockKind::BrownShulkerBox,
        BlockKind::GreenShulkerBox,
        BlockKind::RedShulkerBox,
        BlockKind::BlackShulkerBox,
        BlockKind::Hopper,
        BlockKind::Dropper,
        BlockKind::Dispenser,
        BlockKind::Furnace,
        BlockKind::BlastFurnace,
        BlockKind::Smoker,
        BlockKind::BrewingStand,
        BlockKind::CraftingTable,
        BlockKind::Anvil,
        BlockKind::ChippedAnvil,
        BlockKind::DamagedAnvil,
        BlockKind::Loom,
        BlockKind::CartographyTable,
        BlockKind::Grindstone,
        BlockKind::SmithingTable,
        BlockKind::Stonecutter,
        BlockKind::Beacon,
        BlockKind::Composter,
        BlockKind::Crafter,
    ])
}

fn equip(bot: &Client, mode: CombatMode) -> bool {
    let (slots, selected) = {
        let Ok(inventory) = bot.component::<Inventory>() else {
            return false;
        };
        if inventory.id != 0 || !inventory.carried.is_empty() {
            return false;
        }
        (inventory.menu().slots(), inventory.selected_hotbar_slot)
    };
    let Ok(container) = bot.get_container() else {
        return false;
    };
    if container.id() != 0 {
        return false;
    }
    // Player menu: armor 5–8, storage 9–35, hotbar 36–44.
    let held = 36 + usize::from(selected);
    if let Some(source) = best_upgrade(&slots, held, |stack| weapon_score(stack, mode)) {
        if source >= 36 {
            bot.set_selected_hotbar_slot((source - 36) as u8);
        } else if slots[held].is_empty() {
            container.left_click(source);
            container.left_click(held);
        } else {
            container.hotbar_swap(source, selected);
        }
        return true;
    }
    for (destination, slot) in [
        (5, GearSlot::Head),
        (6, GearSlot::Chest),
        (7, GearSlot::Legs),
        (8, GearSlot::Feet),
    ] {
        if let Some(source) = best_upgrade(&slots, destination, |stack| armor_score(stack, slot)) {
            move_slot(&container, source, destination);
            return true;
        }
    }
    false
}

fn best_upgrade(
    slots: &[ItemStack],
    current: usize,
    score: impl Fn(&ItemStack) -> f64,
) -> Option<usize> {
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
    fn loot_gain_only_selects_an_upgrade_for_the_weakest_squad_slot() {
        let sword = ItemStack::new(ItemKind::DiamondSword, 1);
        let score = score_for_slot(&sword, GearSlot::Mainhand, CombatMode::Cooldown);
        let mut squad_scores = [0.0; 5];
        assert!(loot_gain(&sword, CombatMode::Cooldown, squad_scores) > 0.0);
        squad_scores[GearSlot::Mainhand.index()] = score;
        assert_eq!(loot_gain(&sword, CombatMode::Cooldown, squad_scores), 0.0);
    }

    #[test]
    fn bot_phases_and_approach_sectors_are_stable_but_distinct() {
        let interval = Duration::from_millis(250);
        let first_phase = bot_phase("rsw01", interval);
        let second_phase = bot_phase("rsw02", interval);
        assert!(first_phase < interval);
        assert!(second_phase < interval);
        assert_ne!(first_phase, second_phase);
        assert_ne!(approach_angle("rsw01"), approach_angle("rsw02"));
        assert!(in_approach_sector(
            BlockPos::new(2, 0, 0),
            Vec3::ZERO,
            approach_angle("rsw01"),
        ));
    }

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
            assert_eq!(
                best_upgrade(&slots, 36, |stack| weapon_score(stack, mode)),
                Some(9)
            );
        }
        slots[36] = slots[9].clone();
        assert_eq!(
            best_upgrade(&slots, 36, |stack| {
                weapon_score(stack, CombatMode::Cooldown)
            }),
            None
        );
    }

    #[test]
    fn container_scan_includes_frames_stands_and_storage_block_families() {
        let states = container_block_states();
        assert!(states.contains(&BlockKind::Chest.into()));
        assert!(states.contains(&BlockKind::Barrel.into()));
        assert!(states.contains(&BlockKind::ShulkerBox.into()));
        assert!(states.contains(&BlockKind::Hopper.into()));
    }

    #[test]
    fn trade_defense_excludes_swarm_bots_and_requires_a_nearby_thief() {
        let swarm_bots = HashSet::from(["rsw01".to_string(), "rsw02".to_string()]);
        let bot_position = Vec3::ZERO;
        let drop_position = Vec3::ZERO;
        let thief_position = Vec3::new(2.0, 0.0, 0.0);

        assert!(is_trade_threat(
            "thief",
            thief_position,
            bot_position,
            drop_position,
            &swarm_bots,
        ));
        assert!(!is_trade_threat(
            "rsw02",
            thief_position,
            bot_position,
            drop_position,
            &swarm_bots,
        ));
        assert!(!is_trade_threat(
            "thief",
            Vec3::new(4.0, 0.0, 0.0),
            bot_position,
            Vec3::new(4.0, 0.0, 0.0),
            &swarm_bots,
        ));
        assert!(!is_trade_threat(
            "thief",
            Vec3::new(4.0, 0.0, 0.0),
            Vec3::new(4.0, 0.0, 0.0),
            drop_position,
            &swarm_bots,
        ));
    }
}
