use crate::brain::Brain;
use crate::gear::{BotInventory, GearSlot, SharedGear};
use crate::state::{
    validate_host_port, AppState, BotAction, BotRow, BotStatus, ChatMessage, Command, LogKind,
    SwarmAction, SwarmMode,
};
use azalea::{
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

#[derive(Clone, Component)]
struct BotState {
    app: Arc<RwLock<AppState>>,
    brain: Arc<Mutex<Brain>>,
    gear: Arc<Mutex<SharedGear>>,
}

impl Default for BotState {
    fn default() -> Self {
        Self {
            app: Arc::new(RwLock::new(AppState::default())),
            brain: Arc::new(Mutex::new(Brain::default())),
            gear: Arc::new(Mutex::new(SharedGear::default())),
        }
    }
}

#[derive(Clone, Resource, Default)]
struct SwarmState(Arc<RwLock<AppState>>, Arc<Mutex<SharedGear>>);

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
                        .set_swarm_state(SwarmState(Arc::clone(&app_ref), Arc::clone(&gear)));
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
            let (target, swarm_mode, mode, cps) = {
                let app = state.app.read().await;
                (app.target.clone(), app.swarm_mode, app.mode, app.cps)
            };
            let position = bot
                .position()
                .ok()
                .map(|position| [position.x, position.y, position.z]);
            let inventory_position = bot.position().unwrap_or(Vec3::ZERO);
            let health = bot
                .component::<Health>()
                .map(|health| health.0)
                .unwrap_or(20.0);
            let players = bot.nearby_players().unwrap_or_default();
            let mut target_entity = None;
            let visible_players = players
                .iter()
                .filter_map(|player| {
                    let profile = player.get_component::<GameProfileComponent>()?;
                    if target.as_deref() == Some(profile.name.as_str()) && profile.name != name {
                        target_entity = Some(player);
                    }
                    Some(profile.name.clone())
                })
                .collect();
            let inventory = bot.component::<Inventory>().ok().map(|inventory| {
                let (slots, selected) = {
                    (
                        inventory.inventory_menu.slots().to_vec(),
                        inventory.selected_hotbar_slot,
                    )
                };
                BotInventory::new(name.clone(), slots, selected, inventory_position)
            });
            let gear = {
                let mut shared = state
                    .gear
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(inventory) = inventory {
                    shared.update_inventory(inventory);
                }
                shared.context(&name)
            };
            let action = {
                let mut brain = state.brain.lock().unwrap_or_else(|p| p.into_inner());
                if health > 0.0 {
                    brain.tick(
                        &bot,
                        target_entity,
                        swarm_mode,
                        mode,
                        cps,
                        gear,
                        &state.gear,
                    )
                } else {
                    brain.stop(&bot);
                    BotAction::Waiting
                }
            };
            let mut app = state.app.write().await;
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
            app.update_visible_players(name.clone(), visible_players);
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
    SwarmState(app, gear): SwarmState,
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
            let (swarm_mode, combat_mode, online) = {
                let state = app.read().await;
                (
                    state.swarm_mode,
                    state.mode,
                    state
                        .bots
                        .iter()
                        .filter(|bot| bot.status == BotStatus::Online)
                        .map(|bot| bot.name.clone())
                        .collect::<Vec<_>>(),
                )
            };
            if swarm_mode == SwarmMode::SearchGear {
                let events = gear
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .tick(&online, combat_mode, Instant::now());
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
