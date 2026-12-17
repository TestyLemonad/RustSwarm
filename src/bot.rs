use crate::state::{validate_host_port, AppState, BotRow, Command, LogKind};
use azalea::{
    Account, Client, Event, player::GameProfileComponent,
    ecs::query::With,
    entity::metadata::{Health, Player},
    pathfinder::{PathfinderClientExt, goals::RadiusGoal},
    prelude::{Component, Resource},
    swarm::{SwarmBuilder, prelude::*},
};
use azalea_viaversion::ViaVersionPlugin;
use rand::Rng;
use std::{fs, net::IpAddr, path::Path, sync::Arc, time::{Duration, Instant}};
use tokio::{sync::{mpsc, RwLock}, task::JoinHandle};

#[derive(Clone, Component)]
struct BotState { app: Arc<RwLock<AppState>>, last_attack: Arc<std::sync::Mutex<Instant>> }

impl Default for BotState {
    fn default() -> Self {
        Self { app: Arc::new(RwLock::new(AppState::default())), last_attack: Arc::new(std::sync::Mutex::new(Instant::now())) }
    }
}

#[derive(Clone, Resource, Default)]
struct SwarmState(Arc<RwLock<AppState>>);

const ALLOWED_TARGETS_FILE: &str = "allowed_targets.txt";

/// Create the operator-managed destination allowlist on first launch.
pub fn ensure_allowed_targets_file() -> eyre::Result<()> {
    if !Path::new(ALLOWED_TARGETS_FILE).exists() {
        fs::write(ALLOWED_TARGETS_FILE, "# Trusted Minecraft test servers: host:port, one per line.\nlocalhost:25565\n")?;
    }
    Ok(())
}

pub async fn run(app: Arc<RwLock<AppState>>, mut rx: mpsc::Receiver<Command>) {
    let mut swarm_task: Option<JoinHandle<()>> = None;
    while let Some(command) = rx.recv().await {
        match command {
            Command::Connect { address, version, count } => {
                if !is_allowed_target(&address) {
                    app.write().await.log("[RustSwarm] Destination rejected. Use localhost, a private LAN IPv4 address, or add its exact host:port to allowed_targets.txt.", LogKind::Error);
                    continue;
                }
                if let Some(task) = swarm_task.take() { task.abort(); }
                {
                    let mut state = app.write().await;
                    state.address = address.clone(); state.version = version.clone(); state.target = None;
                    state.bots = (0..count).map(|i| BotRow { name: format!("rsw{:02}", i + 1), status: "Connecting".into(), hp: "—".into(), ping: "—".into(), coords: "—".into(), action: "Idle".into() }).collect();
                    state.log(format!("[RustSwarm] Starting {count} test client(s) for {address} via {version}."), LogKind::System);
                }
                let app_ref = Arc::clone(&app);
                swarm_task = Some(tokio::task::spawn_local(async move {
                    let plugin = ViaVersionPlugin::start(version).await;
                    let mut builder = SwarmBuilder::new().add_plugins(plugin).set_handler(bot_handler).set_swarm_handler(swarm_handler).set_swarm_state(SwarmState(Arc::clone(&app_ref)));
                    for i in 0..count {
                        let name = format!("rsw{:02}", i + 1);
                        builder = builder.add_account_with_state(Account::offline(&name), BotState { app: Arc::clone(&app_ref), last_attack: Arc::new(std::sync::Mutex::new(Instant::now())) });
                    }
                    builder.join_delay(Duration::from_millis(1000)).start(address).await;
                    app_ref.write().await.log("[RustSwarm] Swarm connection ended.", LogKind::System);
                }));
            }
            Command::Attack { nickname } => {
                let mut state = app.write().await;
                state.target = Some(nickname.clone());
                state.log(format!("[RustSwarm] Test target set to {nickname}."), LogKind::System);
            }
            Command::Stop => {
                let mut state = app.write().await;
                state.target = None;
                for bot in &mut state.bots { bot.action = "Idle".into(); }
                state.log("[RustSwarm] Target cleared; pathfinding will stop on the next tick.", LogKind::System);
            }
            Command::Mode(mode) => { let mut state = app.write().await; state.mode = mode.clone(); state.log(format!("[RustSwarm] PvP test mode set to {mode}."), LogKind::System); }
            Command::Chat(message) => {
                // Chat is sent only through clients connected to an accepted test destination.
                app.write().await.pending_chat.push(message.clone());
                app.write().await.log(format!("[RustSwarm] Queued test chat: {message}"), LogKind::System);
            }
            Command::Quit => {
                if let Some(task) = swarm_task.take() { task.abort(); }
                app.write().await.quit = true;
                break;
            }
        }
    }
    if let Some(task) = swarm_task { task.abort(); }
}

fn is_allowed_target(address: &str) -> bool {
    let Ok((host, port)) = validate_host_port(address) else { return false; };
    if host == "localhost" { return true; }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if ip.is_loopback() { return true; }
        if let IpAddr::V4(ip) = ip {
            let [a, b, _, _] = ip.octets();
            if a == 10 || (a == 192 && b == 168) || (a == 172 && (16..=31).contains(&b)) { return true; }
        }
    }
    let Ok(contents) = fs::read_to_string(ALLOWED_TARGETS_FILE) else { return false; };
    contents.lines().map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| validate_host_port(line).ok())
        .any(|(allowed_host, allowed_port)| allowed_host == host && allowed_port == port)
}

async fn bot_handler(bot: Client, event: Event, state: BotState) -> eyre::Result<()> {
    let name = bot.username().to_string();
    match event {
        Event::Login => {
            let mut app = state.app.write().await;
            if let Some(row) = app.bots.iter_mut().find(|row| row.name == name) { row.status = "Online".into(); }
            app.log(format!("[RustSwarm] {name} connected."), LogKind::System);
        }
        Event::Tick => {
            let (target, mode) = { let app = state.app.read().await; (app.target.clone(), app.mode.clone()) };
            let pos = bot.position().ok();
            {
                let mut app = state.app.write().await;
                if let Some(row) = app.bots.iter_mut().find(|row| row.name == name) {
                    row.status = "Online".into();
                    if let Ok(health) = bot.component::<Health>() { row.hp = format!("{:.0}", health.0); }
                    if let Some(pos) = pos { row.coords = format!("{:.1} {:.1} {:.1}", pos.x, pos.y, pos.z); row.action = if target.is_some() { "Tracking" } else { "Idle" }.into(); }
                }
            }
            if let Some(target_name) = target {
                let target_entity = bot.any_entity_by::<&GameProfileComponent, With<Player>>(|p: &GameProfileComponent| p.name == target_name)?;
                if let Some(entity) = target_entity {
                    let target_pos = entity.position()?;
                    let bot_pos = bot.position()?;
                    let distance = bot_pos.distance_to(target_pos);
                    if distance > 3.2 {
                        if !bot.is_calculating_path() && !bot.is_executing_path() {
                            bot.start_goto(RadiusGoal::new(azalea::Vec3::from(target_pos), 2.5));
                        }
                        if let Some(row) = state.app.write().await.bots.iter_mut().find(|row| row.name == name) { row.action = "Chasing".into(); }
                    } else {
                        bot.stop_pathfinding();
                        if let Some(row) = state.app.write().await.bots.iter_mut().find(|row| row.name == name) { row.action = "Attacking".into(); }
                        entity.look_at()?;
                        let attack = if mode == "1.9" { !bot.has_attack_cooldown() } else {
                            let mut last = state.last_attack.lock().unwrap_or_else(|p| p.into_inner());
                            let elapsed = last.elapsed();
                            if elapsed >= Duration::from_millis(rand::thread_rng().gen_range(70..=100)) { *last = Instant::now(); true } else { false }
                        };
                        if attack { entity.attack(); }
                    }
                } else { bot.stop_pathfinding(); }
            } else { bot.stop_pathfinding(); }
        }
        Event::Death(_) => {
            let mut app = state.app.write().await;
            if let Some(row) = app.bots.iter_mut().find(|row| row.name == name) { row.status = "Dead".into(); row.hp = "0".into(); }
            app.log(format!("[RustSwarm] {name} died."), LogKind::Error);
        }
        _ => {}
    }
    Ok(())
}

async fn swarm_handler(swarm: Swarm, event: SwarmEvent, SwarmState(app): SwarmState) -> eyre::Result<()> {
    match event {
        SwarmEvent::Chat(chat) => app.write().await.log(format!("[MC] {}", chat.message()), LogKind::Chat),
        SwarmEvent::Disconnect(account, _) => {
            let name = account.username().to_string();
            let mut state = app.write().await;
            if let Some(row) = state.bots.iter_mut().find(|row| row.name == name) { row.status = "Dead".into(); }
            state.log(format!("[RustSwarm] {name} disconnected."), LogKind::Error);
        }
        SwarmEvent::Tick => {
            let message = { let mut state = app.write().await; state.pending_chat.pop() };
            if let Some(message) = message { for bot in swarm { bot.chat(message.clone()); } }
        }
        _ => {}
    }
    Ok(())
}
