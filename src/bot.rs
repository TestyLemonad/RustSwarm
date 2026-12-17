use crate::state::{
    validate_host_port, AppState, BotAction, BotRow, BotStatus, ChatMessage, Command, CombatMode,
    LogKind, SwarmAction,
};
use azalea::{
    ecs::query::With,
    entity::metadata::{Health, Player},
    pathfinder::{goals::RadiusGoal, PathfinderClientExt},
    player::GameProfileComponent,
    prelude::{Account, Component, Resource},
    swarm::{prelude::*, SwarmBuilder},
    Client, Event,
};
use azalea_viaversion::ViaVersionPlugin;
use std::{
    fs,
    net::IpAddr,
    path::Path,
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
    last_attack: Arc<Mutex<Instant>>,
}

impl Default for BotState {
    fn default() -> Self {
        Self {
            app: Arc::new(RwLock::new(AppState::default())),
            last_attack: Arc::new(Mutex::new(Instant::now())),
        }
    }
}

#[derive(Clone, Resource, Default)]
struct SwarmState(Arc<RwLock<AppState>>);

const ALLOWED_TARGETS_FILE: &str = "allowed_targets.txt";

/// Create the operator-managed destination allowlist on first launch.
pub fn ensure_allowed_targets_file() -> eyre::Result<()> {
    if !Path::new(ALLOWED_TARGETS_FILE).exists() {
        fs::write(
            ALLOWED_TARGETS_FILE,
            "# Trusted Minecraft test servers: host:port, one per line.\nlocalhost:25565\n",
        )?;
    }
    Ok(())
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
                if !is_allowed_target(&address) {
                    app.write().await.log(
                        "Назначение отклонено. Разрешены localhost, приватная LAN IPv4-адресация или точная запись в allowed_targets.txt.",
                        LogKind::Error,
                    );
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
                    let plugin = ViaVersionPlugin::start(version).await;
                    let mut builder = SwarmBuilder::new()
                        .add_plugins(plugin)
                        .set_handler(bot_handler)
                        .set_swarm_handler(swarm_handler)
                        .set_swarm_state(SwarmState(Arc::clone(&app_ref)));
                    for index in 0..count {
                        let name = format!("rsw{:02}", index + 1);
                        builder = builder.add_account_with_state(
                            Account::offline(&name),
                            BotState {
                                app: Arc::clone(&app_ref),
                                last_attack: Arc::new(Mutex::new(Instant::now())),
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
                let sender = message
                    .bot
                    .as_deref()
                    .unwrap_or("все боты");
                state.pending_chat.push_back(message.clone());
                state.log(
                    format!("Сообщение поставлено в очередь ({sender}): {}", message.text),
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

fn is_allowed_target(address: &str) -> bool {
    let Ok((host, port)) = validate_host_port(address) else {
        return false;
    };
    if host == "localhost" {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if ip.is_loopback() {
            return true;
        }
        if let IpAddr::V4(ip) = ip {
            let [a, b, _, _] = ip.octets();
            if a == 10 || (a == 192 && b == 168) || (a == 172 && (16..=31).contains(&b)) {
                return true;
            }
        }
    }
    let Ok(contents) = fs::read_to_string(ALLOWED_TARGETS_FILE) else {
        return false;
    };
    contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| validate_host_port(line).ok())
        .any(|(allowed_host, allowed_port)| allowed_host == host && allowed_port == port)
}

async fn bot_handler(bot: Client, event: Event, state: BotState) -> eyre::Result<()> {
    let name = bot.username().to_string();
    match event {
        Event::Login => {
            let mut app = state.app.write().await;
            if let Some(row) = app.bots.iter_mut().find(|row| row.name == name) {
                row.status = BotStatus::Online;
            }
            app.log(format!("{name} подключился."), LogKind::System);
        }
        Event::Tick => {
            let (target, mode, cps) = {
                let app = state.app.read().await;
                (app.target.clone(), app.mode, app.cps)
            };
            let position = bot.position().ok().map(|position| [position.x, position.y, position.z]);
            let health = bot
                .component::<Health>()
                .map(|health| health.0)
                .unwrap_or(20.0);
            let visible_players = bot
                .nearby_players()
                .ok()
                .map(|players| {
                    players
                        .iter()
                        .filter_map(|player| {
                            player
                                .get_component::<GameProfileComponent>()
                                .map(|profile| profile.name.clone())
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();

            {
                let mut app = state.app.write().await;
                if let Some(row) = app.bots.iter_mut().find(|row| row.name == name) {
                    row.status = BotStatus::Online;
                    row.hp = health;
                    row.coords = position;
                    row.action = if target.is_some() {
                        BotAction::Moving
                    } else {
                        BotAction::Waiting
                    };
                }
                app.update_visible_players(name.clone(), visible_players);
                app.request_repaint();
            }

            if let Some(target_name) = target {
                let target_entity = bot.any_entity_by::<&GameProfileComponent, With<Player>>(
                    |profile: &GameProfileComponent| profile.name == target_name,
                )?;
                if let Some(entity) = target_entity {
                    let target_position = entity.position()?;
                    let bot_position = bot.position()?;
                    let distance = bot_position.distance_to(target_position);
                    if distance > 3.2 {
                        if !bot.is_calculating_path() && !bot.is_executing_path() {
                            bot.start_goto(RadiusGoal::new(
                                azalea::Vec3::from(target_position),
                                2.5,
                            ));
                        }
                        let mut app = state.app.write().await;
                        if let Some(row) = app.bots.iter_mut().find(|row| row.name == name) {
                            row.action = BotAction::Moving;
                        }
                        app.request_repaint();
                    } else {
                        bot.stop_pathfinding();
                        {
                            let mut app = state.app.write().await;
                            if let Some(row) = app.bots.iter_mut().find(|row| row.name == name) {
                                row.action = BotAction::Interacting;
                            }
                            app.request_repaint();
                        }
                        entity.look_at()?;
                        let attack = match mode {
                            CombatMode::Cooldown => !bot.has_attack_cooldown(),
                            CombatMode::ClickSpam => {
                                let mut last = state
                                    .last_attack
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                let interval = Duration::from_secs_f64(1.0 / f64::from(cps.clamp(6, 16)));
                                if last.elapsed() >= interval {
                                    *last = Instant::now();
                                    true
                                } else {
                                    false
                                }
                            }
                        };
                        if attack {
                            entity.attack();
                        }
                    }
                } else {
                    bot.stop_pathfinding();
                    let mut app = state.app.write().await;
                    if let Some(row) = app.bots.iter_mut().find(|row| row.name == name) {
                        row.action = BotAction::Waiting;
                    }
                    app.request_repaint();
                }
            } else {
                bot.stop_pathfinding();
            }
        }
        Event::Death(_) => {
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
    SwarmState(app): SwarmState,
) -> eyre::Result<()> {
    match event {
        SwarmEvent::Chat(chat) => app
            .write()
            .await
            .log(chat.message().to_string(), LogKind::Chat),
        SwarmEvent::Disconnect(account, _) => {
            let name = account.username().to_string();
            let mut state = app.write().await;
            if let Some(row) = state.bots.iter_mut().find(|row| row.name == name) {
                row.status = BotStatus::Offline;
                row.action = BotAction::Waiting;
            }
            state.remove_bot_visibility(&name);
            state.log(format!("{name} отключился."), LogKind::Error);
        }
        SwarmEvent::Tick => {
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
                    for ChatMessage { text, bot: recipient } in &messages {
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
