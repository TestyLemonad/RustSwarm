use crate::state::CombatMode;
use azalea::{
    core::attribute_modifier_operation::AttributeModifierOperation,
    registry::{
        builtin::Attribute,
        data::Enchantment,
        item::{
            components::{
                AttributeModifiers, Enchantments, EquipmentSlot, EquipmentSlotGroup, Equippable,
            },
            ItemComponentsExt, ItemStack,
        },
    },
    Vec3,
};
use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

pub const PLAYER_INVENTORY_SLOTS: usize = 46;
const PLAN_INTERVAL: Duration = Duration::from_millis(900);
const PLAN_DEBOUNCE: Duration = Duration::from_millis(250);
const TRADE_INTERVAL: Duration = Duration::from_millis(650);
const TRADE_TIMEOUT: Duration = Duration::from_secs(20);
const CLAIM_TTL: Duration = Duration::from_secs(4);
const CLEANUP_INTERVAL: Duration = Duration::from_secs(1);

/// The five equipment positions which can be optimized for a player bot.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(usize)]
pub enum GearSlot {
    Mainhand = 0,
    Head = 1,
    Chest = 2,
    Legs = 3,
    Feet = 4,
}

impl GearSlot {
    pub const ALL: [Self; 5] = [
        Self::Mainhand,
        Self::Head,
        Self::Chest,
        Self::Legs,
        Self::Feet,
    ];

    pub fn index(self) -> usize {
        self as usize
    }

    /// Slot in Azalea's player menu. The hotbar is selected dynamically.
    pub fn menu_slot(self, selected_hotbar_slot: u8) -> usize {
        match self {
            Self::Mainhand => 36 + usize::from(selected_hotbar_slot.min(8)),
            Self::Head => 5,
            Self::Chest => 6,
            Self::Legs => 7,
            Self::Feet => 8,
        }
    }

    pub fn equipment_slot(self) -> EquipmentSlot {
        match self {
            Self::Mainhand => EquipmentSlot::Mainhand,
            Self::Head => EquipmentSlot::Head,
            Self::Chest => EquipmentSlot::Chest,
            Self::Legs => EquipmentSlot::Legs,
            Self::Feet => EquipmentSlot::Feet,
        }
    }

    pub fn from_equipment_slot(slot: EquipmentSlot) -> Option<Self> {
        match slot {
            EquipmentSlot::Mainhand => Some(Self::Mainhand),
            EquipmentSlot::Head => Some(Self::Head),
            EquipmentSlot::Chest => Some(Self::Chest),
            EquipmentSlot::Legs => Some(Self::Legs),
            EquipmentSlot::Feet => Some(Self::Feet),
            EquipmentSlot::Offhand | EquipmentSlot::Body | EquipmentSlot::Saddle => None,
        }
    }

    fn group(self) -> EquipmentSlotGroup {
        match self {
            Self::Mainhand => EquipmentSlotGroup::Mainhand,
            Self::Head => EquipmentSlotGroup::Head,
            Self::Chest => EquipmentSlotGroup::Chest,
            Self::Legs => EquipmentSlotGroup::Legs,
            Self::Feet => EquipmentSlotGroup::Feet,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mainhand => "main hand",
            Self::Head => "head",
            Self::Chest => "chest",
            Self::Legs => "legs",
            Self::Feet => "feet",
        }
    }
}

fn bonus(stack: &ItemStack, attribute: Attribute, slot: EquipmentSlotGroup) -> f64 {
    stack
        .get_component::<AttributeModifiers>()
        .into_iter()
        .flat_map(|component| &component.modifiers)
        .filter(|entry| {
            entry.kind == attribute
                && (entry.slot == slot || entry.slot == EquipmentSlotGroup::Any)
                && entry.modifier.operation == AttributeModifierOperation::AddValue
        })
        .map(|entry| entry.modifier.amount)
        .sum()
}

fn enchantment(stack: &ItemStack, kind: Enchantment) -> i32 {
    stack
        .get_component::<Enchantments>()
        .and_then(|e| e.levels.get(&kind))
        .copied()
        .unwrap_or(0)
}

pub fn weapon_score(stack: &ItemStack, mode: CombatMode) -> f64 {
    let damage = bonus(stack, Attribute::AttackDamage, EquipmentSlotGroup::Mainhand);
    if damage <= 0.0 {
        return 0.0;
    }
    let sharpness = f64::from(enchantment(stack, Enchantment::Sharpness));
    match mode {
        CombatMode::ClickSpam => damage + 1.25 * sharpness,
        CombatMode::Cooldown => {
            (1.0 + damage
                + if sharpness > 0.0 {
                    0.5 + 0.5 * sharpness
                } else {
                    0.0
                })
                * (4.0 + bonus(stack, Attribute::AttackSpeed, EquipmentSlotGroup::Mainhand))
                    .max(0.0)
        }
    }
}

pub fn armor_score(stack: &ItemStack, slot: GearSlot) -> f64 {
    if slot == GearSlot::Mainhand
        || stack.count() != 1
        || stack
            .get_component::<Equippable>()
            .is_none_or(|e| e.slot != slot.equipment_slot())
        || enchantment(stack, Enchantment::BindingCurse) > 0
    {
        return 0.0;
    }
    let group = slot.group();
    bonus(stack, Attribute::Armor, group)
        + 0.25 * bonus(stack, Attribute::ArmorToughness, group)
        + 0.5 * f64::from(enchantment(stack, Enchantment::Protection))
}

pub fn score_for_slot(stack: &ItemStack, slot: GearSlot, mode: CombatMode) -> f64 {
    let score = match slot {
        GearSlot::Mainhand => weapon_score(stack, mode),
        _ => armor_score(stack, slot),
    };
    if score.is_finite() && score > 0.0 {
        score
    } else {
        0.0
    }
}

/// Only useful equipment is collected. This keeps the bots from filling their
/// inventories with unrelated blocks and other junk.
pub fn loot_value(stack: &ItemStack, mode: CombatMode) -> f64 {
    GearSlot::ALL
        .into_iter()
        .map(|slot| score_for_slot(stack, slot, mode))
        .fold(0.0, f64::max)
}

pub fn is_lootable(stack: &ItemStack, mode: CombatMode) -> bool {
    loot_value(stack, mode) > 0.0
}

/// Compare item identity and components, but deliberately ignore stack size.
pub fn same_stack(left: &ItemStack, right: &ItemStack) -> bool {
    match (left.as_present(), right.as_present()) {
        (Some(left), Some(right)) => left.is_same_item_and_components(right),
        _ => false,
    }
}

#[derive(Clone, Debug)]
pub struct BotInventory {
    pub name: String,
    /// Azalea player-menu slots: armor 5–8, storage 9–44, offhand 45.
    pub slots: Vec<ItemStack>,
    pub selected_hotbar_slot: u8,
    pub position: Vec3,
}

impl BotInventory {
    pub fn new(
        name: impl Into<String>,
        slots: Vec<ItemStack>,
        selected_hotbar_slot: u8,
        position: Vec3,
    ) -> Self {
        Self {
            name: name.into(),
            slots,
            selected_hotbar_slot,
            position,
        }
    }

    pub fn stack(&self, slot: usize) -> Option<&ItemStack> {
        self.slots.get(slot)
    }

    pub fn count_matching(&self, stack: &ItemStack) -> i32 {
        self.slots
            .iter()
            .filter(|candidate| same_stack(candidate, stack))
            .map(|candidate| candidate.count())
            .sum()
    }
}

#[derive(Clone, Debug)]
pub struct EquipmentGoal {
    pub slot: GearSlot,
    pub stack: ItemStack,
}

#[derive(Clone, Debug)]
pub struct Transfer {
    pub donor: String,
    pub receiver: String,
    pub source_slot: usize,
    pub destination: GearSlot,
    pub stack: ItemStack,
    /// Positive when this transfer improves the current equipment score.
    pub gain: f64,
}

#[derive(Clone, Debug, Default)]
pub struct SquadPlan {
    pub goals: HashMap<String, Vec<EquipmentGoal>>,
    pub transfers: Vec<Transfer>,
}

#[derive(Clone, Debug)]
pub struct ActiveTrade {
    pub transfer: Transfer,
    pub started: Instant,
    pub drop_sent: bool,
    pub dropped: bool,
    pub receiver_baseline: i32,
    pub donor_position: Vec3,
}

/// A snapshot of the shared gear planner passed to each bot's brain.
#[derive(Clone, Default)]
pub struct GearContext {
    pub active_trade: Option<ActiveTrade>,
    pub trade_pending: bool,
    pub goals: Vec<EquipmentGoal>,
    /// Lowest currently equipped score in the squad for each equipment slot.
    /// Loot that cannot improve one of these scores is ignored.
    pub squad_scores: [f64; 5],
    pub known_bots: Arc<HashSet<String>>,
    /// Armor-stand equipment is not exposed as metadata by Azalea. The bot
    /// handler fills this map from `ClientboundSetEquipment` packets.
    pub armor_stands: Arc<HashMap<String, HashMap<GearSlot, ItemStack>>>,
}

#[derive(Clone, Debug)]
struct Claim {
    owner: String,
    expires: Instant,
}

/// State shared by all bot handlers and the swarm handler. All methods are
/// synchronous; callers must not hold this lock across an await.
#[derive(Default)]
pub struct SharedGear {
    pub inventories: HashMap<String, BotInventory>,
    pub plan: SquadPlan,
    pub active_trade: Option<ActiveTrade>,
    pub trade_pending: bool,
    pub armor_stands: Arc<HashMap<String, HashMap<GearSlot, ItemStack>>>,
    claims: HashMap<String, Claim>,
    known_bots: Arc<HashSet<String>>,
    next_plan: Option<Instant>,
    next_trade: Option<Instant>,
    next_cleanup: Option<Instant>,
    score_mode: Option<CombatMode>,
    squad_scores: [f64; 5],
    paused: bool,
}

impl SharedGear {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Remember configured profiles even before their first inventory tick.
    pub fn register_bot(&mut self, name: &str) {
        Arc::make_mut(&mut self.known_bots).insert(name.to_owned());
    }

    pub fn known_bot_names(&self) -> HashSet<String> {
        self.known_bots
            .iter()
            .cloned()
            .chain(self.inventories.keys().cloned())
            .collect()
    }

    pub fn update_inventory(&mut self, inventory: BotInventory) {
        let changed = self.inventories.get(&inventory.name).map_or(true, |old| {
            old.slots != inventory.slots
                || old.selected_hotbar_slot != inventory.selected_hotbar_slot
        });
        self.inventories.insert(inventory.name.clone(), inventory);
        if changed {
            self.next_plan = Some(Instant::now() + PLAN_DEBOUNCE);
            if let Some(mode) = self.score_mode {
                self.recompute_squad_scores(mode);
            }
        }
    }

    /// Leave gear-search mode without forgetting inventories or armor-stand
    /// packets. They will be reused when the mode is selected again.
    pub fn pause(&mut self) {
        if self.paused {
            return;
        }
        self.plan = SquadPlan::default();
        self.active_trade = None;
        self.trade_pending = false;
        self.claims.clear();
        self.next_plan = None;
        self.next_trade = None;
        self.paused = true;
    }

    pub fn remove_bot(&mut self, name: &str) {
        let removed = self.inventories.remove(name).is_some();
        self.claims.retain(|_, claim| claim.owner != name);
        if self
            .active_trade
            .as_ref()
            .is_some_and(|trade| trade.transfer.donor == name || trade.transfer.receiver == name)
        {
            self.active_trade = None;
            self.trade_pending = true;
            self.next_plan = Some(Instant::now());
        }
        if removed {
            if let Some(mode) = self.score_mode {
                self.recompute_squad_scores(mode);
            }
        }
    }

    pub fn update_armor_stand(
        &mut self,
        key: String,
        updates: impl IntoIterator<Item = (GearSlot, ItemStack)>,
    ) {
        let is_empty = {
            let entry = Arc::make_mut(&mut self.armor_stands)
                .entry(key.clone())
                .or_default();
            for (slot, stack) in updates {
                if stack.is_empty() {
                    entry.remove(&slot);
                } else {
                    entry.insert(slot, stack);
                }
            }
            entry.is_empty()
        };
        if is_empty {
            Arc::make_mut(&mut self.armor_stands).remove(&key);
        }
    }

    /// Claim a world object so two bots do not walk to the same loot. Claims
    /// expire instead of becoming permanently stuck after a disconnect.
    pub fn claim(&mut self, key: &str, owner: &str, now: Instant) -> bool {
        if let Some(claim) = self.claims.get(key) {
            if claim.owner != owner && claim.expires > now {
                return false;
            }
        }
        self.claims.insert(
            key.to_owned(),
            Claim {
                owner: owner.to_owned(),
                expires: now + CLAIM_TTL,
            },
        );
        true
    }

    pub fn context(&mut self, bot_name: &str, combat_mode: CombatMode) -> GearContext {
        if self.score_mode != Some(combat_mode) {
            self.recompute_squad_scores(combat_mode);
        }
        GearContext {
            active_trade: self.active_trade.clone(),
            trade_pending: self.trade_pending || self.active_trade.is_some(),
            goals: self.plan.goals.get(bot_name).cloned().unwrap_or_default(),
            squad_scores: self.squad_scores,
            known_bots: Arc::clone(&self.known_bots),
            armor_stands: Arc::clone(&self.armor_stands),
        }
    }

    fn recompute_squad_scores(&mut self, combat_mode: CombatMode) {
        let mut scores = [f64::INFINITY; 5];
        let mut has_inventory = false;
        for inventory in self.inventories.values() {
            has_inventory = true;
            for slot in GearSlot::ALL {
                let equipped = inventory
                    .stack(slot.menu_slot(inventory.selected_hotbar_slot))
                    .map_or(0.0, |stack| score_for_slot(stack, slot, combat_mode));
                scores[slot.index()] = scores[slot.index()].min(equipped);
            }
        }
        self.squad_scores = if has_inventory {
            scores.map(|score| if score.is_finite() { score } else { 0.0 })
        } else {
            [0.0; 5]
        };
        self.score_mode = Some(combat_mode);
    }

    pub fn mark_drop_sent(&mut self, donor: &str, receiver: &str, source_slot: usize) {
        if let Some(trade) = self.active_trade.as_mut() {
            if trade.transfer.donor == donor
                && trade.transfer.receiver == receiver
                && trade.transfer.source_slot == source_slot
            {
                trade.drop_sent = true;
            }
        }
    }

    /// Advance the shared trade state machine. Returns messages for the UI
    /// event stream. The caller remains responsible for logging them.
    pub fn tick(
        &mut self,
        online: &[String],
        combat_mode: CombatMode,
        now: Instant,
    ) -> Vec<String> {
        let mut events = Vec::new();
        self.paused = false;
        if self.next_cleanup.is_none_or(|deadline| now >= deadline) {
            let online = online.iter().cloned().collect::<HashSet<_>>();
            self.inventories
                .retain(|name, _| online.contains(name));
            self.claims.retain(|_, claim| claim.expires > now);
            self.next_cleanup = Some(now + CLEANUP_INTERVAL);
            if let Some(mode) = self.score_mode {
                self.recompute_squad_scores(mode);
            }
        }

        if let Some(active) = self.active_trade.clone() {
            let donor = self.inventories.get(&active.transfer.donor);
            let receiver = self.inventories.get(&active.transfer.receiver);
            let (Some(donor), Some(receiver)) = (donor, receiver) else {
                self.active_trade = None;
                self.trade_pending = true;
                self.next_plan = Some(now);
                self.next_trade = Some(now + TRADE_INTERVAL);
                events.push("Обмен отменен: один из ботов отключился.".into());
                return events;
            };

            if now.saturating_duration_since(active.started) >= TRADE_TIMEOUT {
                let transfer = active.transfer.clone();
                self.active_trade = None;
                self.trade_pending = true;
                self.next_plan = Some(now + Duration::from_secs(5));
                self.next_trade = Some(now + Duration::from_secs(5));
                events.push(format!(
                    "Обмен {} → {} истек по времени; план будет пересчитан.",
                    transfer.donor, transfer.receiver
                ));
                return events;
            }

            let source = donor
                .stack(active.transfer.source_slot)
                .cloned()
                .unwrap_or(ItemStack::Empty);
            if !active.drop_sent && !same_stack(&source, &active.transfer.stack) {
                self.active_trade = None;
                self.trade_pending = true;
                self.next_plan = Some(now);
                self.next_trade = Some(now + TRADE_INTERVAL);
                events.push(format!(
                    "Обмен отменен: предмет {} изменился в инвентаре {}.",
                    active.transfer.donor, active.transfer.receiver
                ));
                return events;
            }

            let dropped = active.dropped
                || (active.drop_sent && !same_stack(&source, &active.transfer.stack));
            if dropped && !active.dropped {
                if let Some(trade) = self.active_trade.as_mut() {
                    trade.dropped = true;
                }
            }

            let receiver_count = receiver.count_matching(&active.transfer.stack);
            let required = active.receiver_baseline + active.transfer.stack.count();
            if dropped && receiver_count >= required {
                let transfer = active.transfer;
                self.active_trade = None;
                self.trade_pending = true;
                self.next_plan = Some(now);
                self.next_trade = Some(now + TRADE_INTERVAL);
                events.push(format!(
                    "Обмен завершен: {} → {} ({:?}).",
                    transfer.donor,
                    transfer.receiver,
                    transfer.stack.kind()
                ));
                return events;
            }

            // An active trade owns the swarm until it completes or times out.
            return events;
        }

        if self.next_plan.is_none_or(|deadline| now >= deadline) {
            let inventories = self.inventories.values().cloned().collect::<Vec<_>>();
            self.plan = plan_squad(&inventories, combat_mode);
            self.trade_pending = !self.plan.transfers.is_empty();
            self.next_plan = Some(now + PLAN_INTERVAL);
        }

        if self.trade_pending && self.next_trade.is_none_or(|deadline| now >= deadline) {
            if let Some(mut transfer) = self.plan.transfers.first().cloned() {
                let donor = self.inventories.get(&transfer.donor).cloned();
                let receiver = self.inventories.get(&transfer.receiver).cloned();
                if let (Some(donor), Some(receiver)) = (donor, receiver) {
                    let source = donor
                        .stack(transfer.source_slot)
                        .cloned()
                        .unwrap_or(ItemStack::Empty);
                    if same_stack(&source, &transfer.stack) {
                        // Use the current count if a stack was merged while the
                        // plan was being calculated.
                        transfer.stack = source;
                        let baseline = receiver.count_matching(&transfer.stack);
                        self.active_trade = Some(ActiveTrade {
                            transfer: transfer.clone(),
                            started: now,
                            drop_sent: false,
                            dropped: false,
                            receiver_baseline: baseline,
                            donor_position: donor.position,
                        });
                        events.push(format!(
                            "Обмен: {} → {} ({:?}, слот {}).",
                            transfer.donor,
                            transfer.receiver,
                            transfer.stack.kind(),
                            transfer.source_slot
                        ));
                    } else {
                        self.next_plan = Some(now);
                        self.next_trade = Some(now + TRADE_INTERVAL);
                    }
                } else {
                    self.next_plan = Some(now);
                    self.next_trade = Some(now + TRADE_INTERVAL);
                }
            } else {
                self.trade_pending = false;
            }
        }
        events
    }
}

#[derive(Clone)]
struct PlannedItem {
    bot: usize,
    slot: usize,
    stack: ItemStack,
    scores: [f64; 5],
}

#[derive(Clone)]
struct PlannedSlot {
    bot: usize,
    kind: GearSlot,
    current_item: Option<usize>,
}

/// Compute a maximum-value assignment of item stacks to equipment positions.
/// The assignment is a sparse min-cost flow problem: every equipment position
/// and every item can be used at most once. Dummy item nodes represent empty
/// equipment slots, so the flow always has a feasible complete assignment.
pub fn plan_squad(inventories: &[BotInventory], combat_mode: CombatMode) -> SquadPlan {
    let mut inventories = inventories.to_vec();
    inventories.sort_by(|a, b| a.name.cmp(&b.name));
    if inventories.is_empty() {
        return SquadPlan::default();
    }

    let mut items = Vec::new();
    let mut item_indices = HashMap::new();
    for (bot, inventory) in inventories.iter().enumerate() {
        for slot in 5..=45 {
            let Some(stack) = inventory.stack(slot) else {
                continue;
            };
            if stack.is_empty() {
                continue;
            }
            let mut scores = [0.0; 5];
            for kind in GearSlot::ALL {
                scores[kind.index()] = score_for_slot(stack, kind, combat_mode);
            }
            if scores.iter().all(|score| *score <= 0.0) {
                continue;
            }
            let index = items.len();
            item_indices.insert((bot, slot), index);
            items.push(PlannedItem {
                bot,
                slot,
                stack: stack.clone(),
                scores,
            });
        }
    }

    let mut slots = Vec::new();
    for (bot, inventory) in inventories.iter().enumerate() {
        for kind in GearSlot::ALL {
            let menu_slot = kind.menu_slot(inventory.selected_hotbar_slot);
            let current_item = item_indices.get(&(bot, menu_slot)).copied();
            slots.push(PlannedSlot {
                bot,
                kind,
                current_item,
            });
        }
    }

    // At most one item per bot can be assigned to a given equipment slot, so
    // an item below the top `bot_count` for every slot can never be part of an
    // optimal assignment. Keep currently equipped items as well: they preserve
    // local ownership when scores tie. This bounds the flow graph even when
    // every bot fills all 41 inventory slots with gear.
    let mut relevant = slots
        .iter()
        .filter_map(|slot| slot.current_item)
        .collect::<HashSet<_>>();
    // Preserve unusual modded items that score in more than one slot; those
    // can participate in cross-slot trade-offs the per-slot top-N bound does
    // not cover.
    relevant.extend(items.iter().enumerate().filter_map(|(index, item)| {
        (item.scores.iter().filter(|score| **score > 0.0).take(2).count() > 1)
            .then_some(index)
    }));
    for kind in GearSlot::ALL {
        let mut candidates = items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| (item.scores[kind.index()] > 0.0).then_some(index))
            .collect::<Vec<_>>();
        candidates.sort_unstable_by(|left, right| {
            items[*right].scores[kind.index()]
                .total_cmp(&items[*left].scores[kind.index()])
                .then_with(|| items[*left].bot.cmp(&items[*right].bot))
                .then_with(|| items[*left].slot.cmp(&items[*right].slot))
        });
        relevant.extend(candidates.into_iter().take(inventories.len()));
    }

    if relevant.len() < items.len() {
        let old_items = items;
        let mut remap = vec![None; old_items.len()];
        let mut pruned_items = Vec::with_capacity(relevant.len());
        for (old_index, item) in old_items.into_iter().enumerate() {
            if relevant.contains(&old_index) {
                remap[old_index] = Some(pruned_items.len());
                pruned_items.push(item);
            }
        }
        item_indices.retain(|_, old_index| remap[*old_index].is_some());
        for old_index in item_indices.values_mut() {
            *old_index = remap[*old_index].expect("retained item must have a new index");
        }
        for slot in &mut slots {
            slot.current_item = slot.current_item.and_then(|old_index| remap[old_index]);
        }
        items = pruned_items;
    }

    let max_score = items
        .iter()
        .flat_map(|item| item.scores)
        .fold(0.0_f64, f64::max);
    if max_score <= 0.0 {
        return SquadPlan::default();
    }

    let slot_count = slots.len();
    let item_count = items.len();
    let source = 0;
    let slot_start = 1;
    let item_start = slot_start + slot_count;
    let dummy_start = item_start + item_count;
    let sink = dummy_start + slot_count;
    let mut graph = MinCostGraph::new(sink + 1);

    for slot in 0..slot_count {
        graph.add_edge(source, slot_start + slot, 1, 0.0);
        // Each slot owns a dummy item. All edges have a constant offset, so
        // minimizing this non-negative cost maximizes the total item score.
        graph.add_edge(slot_start + slot, dummy_start + slot, 1, COST_SCALE);
        for (item_index, item) in items.iter().enumerate() {
            let score = item.scores[slots[slot].kind.index()];
            if score <= 0.0 {
                continue;
            }
            let cross_bot = item.bot != slots[slot].bot;
            let normalized = (score / max_score).clamp(0.0, 1.0);
            let cost = (1.0 - normalized) * COST_SCALE + if cross_bot { 1.0 } else { 0.0 };
            graph.add_edge(slot_start + slot, item_start + item_index, 1, cost);
        }
    }
    for item in 0..item_count {
        graph.add_edge(item_start + item, sink, 1, 0.0);
    }
    for dummy in 0..slot_count {
        graph.add_edge(dummy_start + dummy, sink, 1, 0.0);
    }

    let assignment = graph.assign(
        slot_count, source, slot_count, slot_start, item_start, item_count,
    );
    let mut plan = SquadPlan::default();
    let mut transfers = Vec::new();
    for (slot_index, item_index) in assignment.into_iter().enumerate() {
        let Some(item_index) = item_index else {
            continue;
        };
        let slot = &slots[slot_index];
        let item = &items[item_index];
        let receiver = inventories[slot.bot].name.clone();
        plan.goals
            .entry(receiver.clone())
            .or_default()
            .push(EquipmentGoal {
                slot: slot.kind,
                stack: item.stack.clone(),
            });
        if item.bot != slot.bot {
            let current_score = slot
                .current_item
                .and_then(|current| items.get(current))
                .map_or(0.0, |current| current.scores[slot.kind.index()]);
            transfers.push(Transfer {
                donor: inventories[item.bot].name.clone(),
                receiver,
                source_slot: item.slot,
                destination: slot.kind,
                stack: item.stack.clone(),
                gain: item.scores[slot.kind.index()] - current_score,
            });
        }
    }
    transfers.sort_by(|a, b| {
        b.gain
            .total_cmp(&a.gain)
            .then_with(|| a.donor.cmp(&b.donor))
            .then_with(|| a.receiver.cmp(&b.receiver))
            .then_with(|| a.source_slot.cmp(&b.source_slot))
    });
    plan.transfers = transfers;
    plan
}

const COST_SCALE: f64 = 1_000_000.0;

struct Edge {
    to: usize,
    rev: usize,
    cap: usize,
    cost: f64,
}

struct MinCostGraph {
    edges: Vec<Vec<Edge>>,
}

impl MinCostGraph {
    fn new(size: usize) -> Self {
        Self {
            edges: (0..size).map(|_| Vec::new()).collect(),
        }
    }

    fn add_edge(&mut self, from: usize, to: usize, cap: usize, cost: f64) {
        let forward_rev = self.edges[to].len();
        let reverse_rev = self.edges[from].len();
        self.edges[from].push(Edge {
            to,
            rev: forward_rev,
            cap,
            cost,
        });
        self.edges[to].push(Edge {
            to: from,
            rev: reverse_rev,
            cap: 0,
            cost: -cost,
        });
    }

    /// Return the real item assigned to each slot, or `None` for its dummy.
    fn assign(
        &mut self,
        flow: usize,
        source: usize,
        slot_count: usize,
        slot_start: usize,
        item_start: usize,
        item_count: usize,
    ) -> Vec<Option<usize>> {
        let sink = self.edges.len() - 1;
        let mut potential = vec![0.0; self.edges.len()];
        for _ in 0..flow {
            let (previous_node, previous_edge) =
                match self.shortest_augmenting_path(source, sink, &mut potential) {
                    Some(path) => path,
                    None => break,
                };
            let mut node = sink;
            while node != source {
                let from = previous_node[node];
                let edge_index = previous_edge[node];
                let (rev, to) = {
                    let edge = &self.edges[from][edge_index];
                    (edge.rev, edge.to)
                };
                self.edges[from][edge_index].cap -= 1;
                self.edges[to][rev].cap += 1;
                node = from;
            }
        }

        let mut assignment = vec![None; slot_count];
        for slot in 0..slot_count {
            for edge in &self.edges[slot_start + slot] {
                if edge.cap == 0 && edge.to >= item_start && edge.to < item_start + item_count {
                    assignment[slot] = Some(edge.to - item_start);
                    break;
                }
            }
        }
        assignment
    }

    fn shortest_augmenting_path(
        &mut self,
        source: usize,
        sink: usize,
        potential: &mut [f64],
    ) -> Option<(Vec<usize>, Vec<usize>)> {
        let mut distance = vec![f64::INFINITY; self.edges.len()];
        let mut previous_node = vec![usize::MAX; self.edges.len()];
        let mut previous_edge = vec![usize::MAX; self.edges.len()];
        let mut heap = BinaryHeap::new();
        distance[source] = 0.0;
        heap.push(QueueEntry {
            distance: 0.0,
            node: source,
        });

        while let Some(QueueEntry {
            distance: current,
            node,
        }) = heap.pop()
        {
            if current > distance[node] {
                continue;
            }
            for (edge_index, edge) in self.edges[node].iter().enumerate() {
                if edge.cap == 0 {
                    continue;
                }
                let mut reduced = edge.cost + potential[node] - potential[edge.to];
                // Round-off can make a tight residual edge very slightly
                // negative. Dijkstra requires a non-negative reduced cost.
                if reduced < 0.0 && reduced > -0.0001 {
                    reduced = 0.0;
                }
                let next = current + reduced;
                if next + 0.000_001 < distance[edge.to] {
                    distance[edge.to] = next;
                    previous_node[edge.to] = node;
                    previous_edge[edge.to] = edge_index;
                    heap.push(QueueEntry {
                        distance: next,
                        node: edge.to,
                    });
                }
            }
        }

        if !distance[sink].is_finite() {
            return None;
        }
        for (node, value) in distance.iter().enumerate() {
            if value.is_finite() {
                potential[node] += value;
            }
        }
        Some((previous_node, previous_edge))
    }
}

#[derive(Clone, Copy, Debug)]
struct QueueEntry {
    distance: f64,
    node: usize,
}

impl PartialEq for QueueEntry {
    fn eq(&self, other: &Self) -> bool {
        self.node == other.node && self.distance.to_bits() == other.distance.to_bits()
    }
}
impl Eq for QueueEntry {}
impl PartialOrd for QueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for QueueEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse the distance comparison: BinaryHeap is a max heap, while
        // Dijkstra needs the smallest distance first.
        other
            .distance
            .total_cmp(&self.distance)
            .then_with(|| other.node.cmp(&self.node))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use azalea::registry::builtin::ItemKind;

    fn inventory(name: &str, entries: &[(usize, ItemKind)]) -> BotInventory {
        let mut slots = vec![ItemStack::Empty; PLAYER_INVENTORY_SLOTS];
        for (slot, kind) in entries {
            slots[*slot] = ItemStack::new(*kind, 1);
        }
        BotInventory::new(name, slots, 0, Vec3::ZERO)
    }

    #[test]
    fn planner_transfers_an_extra_best_weapon_to_another_bot() {
        let bots = vec![
            inventory(
                "rsw01",
                &[(9, ItemKind::DiamondSword), (10, ItemKind::DiamondSword)],
            ),
            inventory("rsw02", &[(36, ItemKind::WoodenSword)]),
        ];
        let plan = plan_squad(&bots, CombatMode::Cooldown);
        assert!(plan.transfers.iter().any(|transfer| {
            transfer.donor == "rsw01"
                && transfer.receiver == "rsw02"
                && transfer.stack.kind() == ItemKind::DiamondSword
        }));
        assert_eq!(
            plan.transfers
                .iter()
                .map(|transfer| (transfer.donor.as_str(), transfer.source_slot))
                .collect::<std::collections::HashSet<_>>()
                .len(),
            plan.transfers.len()
        );
    }

    #[test]
    fn planner_does_not_invent_a_trade_for_an_already_optimal_squad() {
        let bots = vec![
            inventory(
                "rsw01",
                &[(36, ItemKind::DiamondSword), (5, ItemKind::DiamondHelmet)],
            ),
            inventory("rsw02", &[(36, ItemKind::WoodenSword)]),
        ];
        let plan = plan_squad(&bots, CombatMode::Cooldown);
        assert!(!plan.transfers.iter().any(|transfer| {
            transfer.stack.kind() == ItemKind::DiamondSword
                || transfer.stack.kind() == ItemKind::DiamondHelmet
        }));
    }

    #[test]
    fn squad_context_scores_the_weakest_equipped_item_per_slot() {
        let bots = vec![
            inventory("rsw01", &[(36, ItemKind::DiamondSword)]),
            inventory("rsw02", &[(36, ItemKind::WoodenSword)]),
        ];
        let expected = weapon_score(
            &ItemStack::new(ItemKind::WoodenSword, 1),
            CombatMode::Cooldown,
        );
        let mut shared = SharedGear::default();
        for bot in bots {
            shared.update_inventory(bot);
        }
        let context = shared.context("rsw01", CombatMode::Cooldown);
        assert_eq!(context.squad_scores[GearSlot::Mainhand.index()], expected);
        assert!(context.known_bots.is_empty());
    }

    #[test]
    fn planner_scales_to_fifty_bots_with_full_inventories() {
        let bots = (0..50)
            .map(|index| {
                let mut slots = vec![ItemStack::Empty; PLAYER_INVENTORY_SLOTS];
                for stack in slots.iter_mut().take(45).skip(5) {
                    *stack = ItemStack::new(ItemKind::DiamondSword, 1);
                }
                BotInventory::new(format!("rsw{:02}", index + 1), slots, 0, Vec3::ZERO)
            })
            .collect::<Vec<_>>();
        let plan = plan_squad(&bots, CombatMode::Cooldown);
        assert_eq!(plan.goals.len(), bots.len());
        assert!(plan.transfers.is_empty());
    }

    #[test]
    fn registered_bots_are_known_before_their_first_inventory() {
        let mut shared = SharedGear::default();
        shared.register_bot("rsw03");
        assert!(shared.known_bot_names().contains("rsw03"));
    }

    #[test]
    fn claims_expire_and_can_be_taken_by_another_bot() {
        let mut shared = SharedGear::default();
        let now = Instant::now();
        assert!(shared.claim("item", "rsw01", now));
        assert!(!shared.claim("item", "rsw02", now));
        assert!(shared.claim("item", "rsw02", now + CLAIM_TTL + Duration::from_millis(1)));
    }
}
