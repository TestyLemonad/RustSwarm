use crate::brain::Brain;
use crate::gear::{BotInventory, GearSlot, SharedGear};
use crate::state::{
    validate_host_port, AppState, BotAction, BotRow, BotStatus, ChatMessage, Command, LogKind,
    SwarmAction, SwarmMode,
};
use azalea::{
    ecs::entity::Entity,
    entity::{inventory::Inventory, metadata::Health},
    player::GameProfileComponent,
    prelude::{Account, Component, Resource},
    protocol::packets::game::ClientboundGamePacket,
    swarm::{prelude::*, SwarmBuilder},
    Client, Event, Vec3,
};
use azalea_viaversion::ViaVersionPlugin;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, RwLock},
    task::JoinHandle,
};

const CONFIG_REFRESH_INTERVAL: Duration = Duration::from_millis(100);
const PLAYER_SCAN_INTERVAL: Duration = Duration::from_millis(150);
const INVENTORY_SYNC_INTERVAL: Duration = Duration::from_millis(500);
const STATUS_PUBLISH_INTERVAL: Duration = Duration::from_millis(100);
const ONLINE_SNAPSHOT_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Component)]
struct BotState {
    app: Arc<RwLock<AppState>>,
    brain: Arc<Mutex<Brain>>,
    gear: Arc<Mutex<SharedGear>>,
    runtime: Arc<Mutex<BotTickCache>>,
}

#[derive(Clone)]
struct BotConfig {
    target: Option<String>,
    swarm_mode: SwarmMode,
    combat_mode: crate::state::CombatMode,
    cps: u8,
}

#[derive(Default)]
struct BotTickCache {
    config: Option<BotConfig>,
    last_config_refresh: Option<Instant>,
    last_player_scan: Option<Instant>,
    scanned_target: Option<Option<String>>,
    target_entity: Option<Entity>,
    visible_players: Vec<String>,
    visible_players_dirty: bool,
    observed_swarm_mode: Option<SwarmMode>,
    next_inventory_sync: Option<Instant>,
    last_status_publish: Option<Instant>,
}

impl Default for BotState {
    fn default() -> Self {
        Self {
            app: Arc::new(RwLock::new(AppState::default())),
            brain: Arc::new(Mutex::new(Brain::default())),
            gear: Arc::new(Mutex::new(SharedGear::default())),
            runtime: Arc::new(Mutex::new(BotTickCache::default())),
        }
    }
}

#[derive(Clone, Resource, Default)]
struct SwarmState(
    Arc<RwLock<AppState>>,
    Arc<Mutex<SharedGear>>,
    Arc<Mutex<OnlineSnapshot>>,
);

#[derive(Default)]
struct OnlineSnapshot {
    bots: Vec<String>,
    refresh_at: Option<Instant>,
}

fn bot_phase(name: &str, period: Duration) -> Duration {
    let period_ms = period.as_millis().min(u128::from(u64::MAX)) as u64;
    if period_ms == 0 {
        return Duration::ZERO;
    }
    let id = name
        .strip_prefix("rsw")
        .and_then(|suffix| suffix.parse::<u64>().ok())
        .map(|id| id.saturating_sub(1))
        .unwrap_or_else(|| {
            name.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
            })
        });
    Duration::from_millis(id.wrapping_mul(618_033_989) % period_ms)
}

pub async fn run(app: Arc<RwLock<AppState>>, mut rx: mpsc::Receiver<Command>) {
    let mut swarm_task: Option<JoinHandle<()>> = None;
    while let Some(command) = rx.recv().await {
        match command {
            Command::Connect {
                address,
                version,
                count,
                join_delay_ms,
            } => {
                if let Err(error) = validate_host_port(&address) {
                    app.write()
                        .await
                        .log(format!("Неверный адрес сервера: {error}"), LogKind::Error);
                    continue;
                }
                if let Some(task) = swarm_task.take() {
                    task.abort();
                }
                {
                    let mut state = app.write().await;
                    state.address = address.clone();
                    state.version = version.clone();
                    state.target = None;
                    state.swarm_active = true;
                    state.players.clear();
                    state.visible_players_by_bot.clear();
                    state.pending_chat.clear();
                    state.pending_actions.clear();
                    state.sneaking = false;
                    state.bots = (0..count)
                        .map(|index| BotRow::connecting(format!("rsw{:02}", index + 1)))
                        .collect();
                    state.log(
                        format!(
                            "Запуск {count} тест-клиент(ов) для {address} через Minecraft {version}; задержка входа {join_delay_ms} мс."
                        ),
                        LogKind::System,
                    );
                }

                let app_ref = Arc::clone(&app);
                swarm_task = Some(tokio::task::spawn_local(async move {
                    let gear = Arc::new(Mutex::new(SharedGear::default()));
                    let plugin = ViaVersionPlugin::start(version).await;
                    let mut builder = SwarmBuilder::new()
                        .add_plugins(plugin)
                        .set_handler(bot_handler)
                        .set_swarm_handler(swarm_handler)
                        .set_swarm_state(SwarmState(
                            Arc::clone(&app_ref),
                            Arc::clone(&gear),
                            Arc::new(Mutex::new(OnlineSnapshot::default())),
                        ));
                    for index in 0..count {
                        let name = format!("rsw{:02}", index + 1);
                        gear.lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .register_bot(&name);
                        builder = builder.add_account_with_state(
                            Account::offline(&name),
                            BotState {
                                app: Arc::clone(&app_ref),
                                brain: Arc::new(Mutex::new(Brain::default())),
                                gear: Arc::clone(&gear),
                                runtime: Arc::new(Mutex::new(BotTickCache::default())),
                            },
                        );
                    }
                    builder
                        .join_delay(Duration::from_millis(join_delay_ms))
                        .start(address)
                        .await;

                    let mut state = app_ref.write().await;
                    state.swarm_active = false;
                    state.target = None;
                    state.players.clear();
                    state.visible_players_by_bot.clear();
                    state.pending_chat.clear();
                    state.pending_actions.clear();
                    for bot in &mut state.bots {
                        if bot.status != BotStatus::Dead {
                            bot.status = BotStatus::Offline;
                        }
                        bot.action = BotAction::Waiting;
                    }
                    state.log("Подключение роя завершено.", LogKind::System);
                }));
            }
            Command::Disconnect => {
                if let Some(task) = swarm_task.take() {
                    task.abort();
                }
                let mut state = app.write().await;
                state.swarm_active = false;
                state.target = None;
                state.players.clear();
                state.visible_players_by_bot.clear();
                state.pending_chat.clear();
                state.pending_actions.clear();
                state.sneaking = false;
                for bot in &mut state.bots {
                    bot.status = BotStatus::Offline;
                    bot.action = BotAction::Waiting;
                }
                state.log("Рой отключен оператором.", LogKind::System);
            }
            Command::Attack { nickname } => {
                let mut state = app.write().await;
                if state
                    .bots
                    .iter()
                    .any(|bot| bot.name.eq_ignore_ascii_case(&nickname))
                {
                    state.log("Нельзя выбрать бота роя в качестве цели.", LogKind::Error);
                    continue;
                }
                state.target = Some(nickname.clone());
                state.log(format!("Цель установлена: {nickname}."), LogKind::System);
            }
            Command::Stop => {
                let mut state = app.write().await;
                state.target = None;
                for bot in &mut state.bots {
                    bot.action = BotAction::Waiting;
                }
                state.log(
                    "Цель сброшена; боты остановят поиск пути на следующем игровом тике.",
                    LogKind::System,
                );
            }
            Command::Mode(mode) => {
                let mut state = app.write().await;
                state.mode = mode;
                state.log(format!("Режим боя: {}.", mode.label()), LogKind::System);
            }
            Command::SwarmMode(mode) => {
                let mut state = app.write().await;
                if state.swarm_mode != mode {
                    state.swarm_mode = mode;
                    state.log(
                        format!("Режим роя: {}. {}", mode.label(), mode.description()),
                        LogKind::System,
                    );
                }
            }
            Command::Cps(cps) => {
                let mut state = app.write().await;
                state.cps = cps.clamp(6, 16);
                let selected_cps = state.cps;
                state.log(
                    format!("Скорость кликов 1.8: {selected_cps} CPS."),
                    LogKind::System,
                );
            }
            Command::Chat(message) => {
                let mut state = app.write().await;
                if state.pending_chat.len() >= 256 {
                    state.pending_chat.pop_front();
                }
                let sender = message.bot.as_deref().unwrap_or("все боты");
                state.pending_chat.push_back(message.clone());
                state.log(
                    format!(
                        "Сообщение поставлено в очередь ({sender}): {}",
                        message.text
                    ),
                    LogKind::System,
                );
            }
            Command::JumpAll => {
                let mut state = app.write().await;
                state.pending_actions.push_back(SwarmAction::Jump);
                state.log("Команда прыжка отправлена всем ботам.", LogKind::System);
            }
            Command::ToggleSneak => {
                let mut state = app.write().await;
                state.sneaking = !state.sneaking;
                let crouching = state.sneaking;
                state
                    .pending_actions
                    .push_back(SwarmAction::Crouch(crouching));
                state.log(
                    if crouching {
                        "Приседание включено для всех ботов."
                    } else {
                        "Приседание выключено для всех ботов."
                    },
                    LogKind::System,
                );
            }
            Command::Quit => {
                if let Some(task) = swarm_task.take() {
                    task.abort();
                }
                let mut state = app.write().await;
                state.swarm_active = false;
                state.quit = true;
                state.request_repaint();
                break;
            }
        }
    }
    if let Some(task) = swarm_task {
        task.abort();
    }
}

async fn bot_handler(bot: Client, event: Event, state: BotState) -> eyre::Result<()> {
    let name = bot.username().to_string();
    match event {
        Event::Login => {
            {
                let mut gear = state
                    .gear
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                gear.register_bot(&name);
                gear.remove_bot(&name);
            }
            let mut app = state.app.write().await;
            if let Some(row) = app.bots.iter_mut().find(|row| row.name == name) {
                row.status = BotStatus::Online;
            }
            app.log(format!("{name} подключился."), LogKind::System);
        }
        Event::Tick => {
            let now = Instant::now();
            let refresh_config = {
                let runtime = state
                    .runtime
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                runtime.config.is_none()
                    || runtime.last_config_refresh.is_none_or(|last| {
                        now.saturating_duration_since(last) >= CONFIG_REFRESH_INTERVAL
                    })
            };
            if refresh_config {
                let config = {
                    let app = state.app.read().await;
                    BotConfig {
                        target: app.target.clone(),
                        swarm_mode: app.swarm_mode,
                        combat_mode: app.mode,
                        cps: app.cps,
                    }
                };
                let mut runtime = state
                    .runtime
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                runtime.config = Some(config);
                runtime.last_config_refresh = Some(now);
            }
            let config = state
                .runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .config
                .as_ref()
                .expect("bot config is initialized on its first tick")
                .clone();

            let bot_position = bot.position().ok();
            let position = bot_position.map(|position| [position.x, position.y, position.z]);
            let inventory_position = bot_position.unwrap_or(Vec3::ZERO);
            let health = bot
                .component::<Health>()
                .map(|health| health.0)
                .unwrap_or(20.0);

            let scan_players = {
                let runtime = state
                    .runtime
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                runtime.last_player_scan.is_none_or(|last| {
                    now.saturating_duration_since(last) >= PLAYER_SCAN_INTERVAL
                }) || runtime.scanned_target.as_ref() != Some(&config.target)
            };
            if scan_players {
                let players = bot.nearby_players().unwrap_or_default();
                let mut target_entity = None;
                let mut visible_players = players
                    .iter()
                    .filter_map(|player| {
                        let profile = player.get_component::<GameProfileComponent>()?;
                        if config.target.as_deref() == Some(profile.name.as_str())
                            && profile.name != name
                        {
                            target_entity = Some(player.id());
                        }
                        Some(profile.name.clone())
                    })
                    .collect::<Vec<_>>();
                visible_players.sort_unstable_by_key(|player| player.to_ascii_lowercase());
                visible_players.dedup();
                let mut runtime = state
                    .runtime
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                runtime.last_player_scan = Some(now);
                runtime.scanned_target = Some(config.target.clone());
                runtime.target_entity = target_entity;
                if runtime.visible_players != visible_players {
                    runtime.visible_players = visible_players;
                    runtime.visible_players_dirty = true;
                }
            }

            let sync_inventory = {
                let mut runtime = state
                    .runtime
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if runtime.observed_swarm_mode != Some(config.swarm_mode) {
                    runtime.observed_swarm_mode = Some(config.swarm_mode);
                    runtime.next_inventory_sync = if config.swarm_mode == SwarmMode::SearchGear {
                        Some(now + bot_phase(&name, INVENTORY_SYNC_INTERVAL))
                    } else {
                        None
                    };
                }
                if config.swarm_mode == SwarmMode::SearchGear
                    && runtime
                        .next_inventory_sync
                        .is_some_and(|deadline| now >= deadline)
                {
                    runtime.next_inventory_sync = Some(now + INVENTORY_SYNC_INTERVAL);
                    true
                } else {
                    false
                }
            };

            let inventory = if sync_inventory && health > 0.0 {
                bot.component::<Inventory>().ok().map(|inventory| {
                    let slots = inventory.inventory_menu.slots().to_vec();
                    BotInventory::new(
                        name.clone(),
                        slots,
                        inventory.selected_hotbar_slot,
                        inventory_position,
                    )
                })
            } else {
                None
            };
            let gear = if config.swarm_mode == SwarmMode::SearchGear {
                let mut shared = state
                    .gear
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(inventory) = inventory {
                    shared.update_inventory(inventory);
                }
                shared.context(&name, config.combat_mode)
            } else {
                crate::gear::GearContext::default()
            };
            let target_entity = state
                .runtime
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .target_entity
                .map(|entity| bot.entity_ref_for(entity));
            let action = {
                let mut brain = state.brain.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if health > 0.0 {
                    brain.tick(
                        &bot,
                        target_entity.as_ref(),
                        config.swarm_mode,
                        config.combat_mode,
                        config.cps,
                        gear,
                        &state.gear,
                    )
                } else {
                    brain.stop(&bot);
                    BotAction::Waiting
                }
            };

            let (publish_status, visible_players) = {
                let runtime = state
                    .runtime
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                (
                    runtime.last_status_publish.is_none_or(|last| {
                        now.saturating_duration_since(last) >= STATUS_PUBLISH_INTERVAL
                    }),
                    runtime
                        .visible_players_dirty
                        .then(|| runtime.visible_players.clone()),
                )
            };
            if publish_status || visible_players.is_some() {
                if let Ok(mut app) = state.app.try_write() {
                    if publish_status {
                        if let Some(row) = app.bots.iter_mut().find(|row| row.name == name) {
                            row.status = if health > 0.0 {
                                BotStatus::Online
                            } else {
                                BotStatus::Dead
                            };
                            row.hp = health;
                            row.coords = position;
                            row.action = action;
                        }
                    }
                    if let Some(visible_players) = visible_players.as_ref() {
                        app.update_visible_players(name.clone(), visible_players.clone());
                    }
                    let mut runtime = state
                        .runtime
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if publish_status {
                        runtime.last_status_publish = Some(now);
                    }
                    if visible_players.as_ref().is_some_and(|visible_players| {
                        runtime.visible_players.as_slice() == visible_players.as_slice()
                    }) {
                        runtime.visible_players_dirty = false;
                    }
                }
            }
        }
        Event::Packet(packet) => {
            if let ClientboundGamePacket::SetEquipment(packet) = packet.as_ref() {
                if let Ok(Some(entity)) = bot.entity_by_minecraft_id(packet.entity_id) {
                    if let Ok(uuid) = entity.uuid() {
                        let updates = packet
                            .slots
                            .slots
                            .iter()
                            .filter_map(|(slot, stack)| {
                                GearSlot::from_equipment_slot(*slot)
                                    .map(|gear_slot| (gear_slot, stack.clone()))
                            })
                            .collect::<Vec<_>>();
                        state
                            .gear
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .update_armor_stand(uuid.to_string(), updates);
                    }
                }
            }
        }
        Event::Death(_) => {
            state
                .brain
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .stop(&bot);
            state
                .gear
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove_bot(&name);
            let mut app = state.app.write().await;
            if let Some(row) = app.bots.iter_mut().find(|row| row.name == name) {
                row.status = BotStatus::Dead;
                row.hp = 0.0;
            }
            app.log(format!("{name} погиб."), LogKind::Error);
        }
        _ => {}
    }
    Ok(())
}

async fn swarm_handler(
    swarm: Swarm,
    event: SwarmEvent,
    SwarmState(app, gear, online_snapshot): SwarmState,
) -> eyre::Result<()> {
    match event {
        SwarmEvent::Chat(chat) => app
            .write()
            .await
            .log(chat.message().to_string(), LogKind::Chat),
        SwarmEvent::Disconnect(account, _) => {
            let name = account.username().to_string();
            gear.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove_bot(&name);
            let mut state = app.write().await;
            if let Some(row) = state.bots.iter_mut().find(|row| row.name == name) {
                row.status = BotStatus::Offline;
                row.action = BotAction::Waiting;
            }
            state.remove_bot_visibility(&name);
            state.log(format!("{name} отключился."), LogKind::Error);
        }
        SwarmEvent::Tick => {
            let (swarm_mode, combat_mode) = {
                let state = app.read().await;
                (state.swarm_mode, state.mode)
            };
            if swarm_mode == SwarmMode::SearchGear {
                let now = Instant::now();
                let refresh_online = {
                    let snapshot = online_snapshot
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    snapshot
                        .refresh_at
                        .is_none_or(|deadline| now >= deadline)
                };
                if refresh_online {
                    let online = {
                        let state = app.read().await;
                        state
                            .bots
                            .iter()
                            .filter(|bot| bot.status == BotStatus::Online)
                            .map(|bot| bot.name.clone())
                            .collect::<Vec<_>>()
                    };
                    let mut snapshot = online_snapshot
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    snapshot.bots = online;
                    snapshot.refresh_at = Some(Instant::now() + ONLINE_SNAPSHOT_INTERVAL);
                }
                let events = {
                    let snapshot = online_snapshot
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    gear.lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .tick(&snapshot.bots, combat_mode, now)
                };
                if !events.is_empty() {
                    let mut state = app.write().await;
                    for event in events {
                        state.log(event, LogKind::System);
                    }
                }
            } else {
                gear.lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .pause();
            }

            let (actions, messages) = {
                let mut state = app.write().await;
                let actions = state.pending_actions.drain(..).collect::<Vec<_>>();
                let messages = state.pending_chat.drain(..).collect::<Vec<_>>();
                (actions, messages)
            };
            if !actions.is_empty() || !messages.is_empty() {
                for bot in swarm {
                    let bot_name = bot.username();
                    for action in &actions {
                        match action {
                            SwarmAction::Jump => bot.jump(),
                            SwarmAction::Crouch(crouching) => bot.set_crouching(*crouching),
                        }
                    }
                    for ChatMessage {
                        text,
                        bot: recipient,
                    } in &messages
                    {
                        if recipient
                            .as_deref()
                            .map_or(true, |recipient| recipient == bot_name.as_str())
                        {
                            bot.chat(text.clone());
                        }
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}
