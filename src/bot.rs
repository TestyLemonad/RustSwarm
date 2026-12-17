//! Worker boundary for the dashboard. Real multiplayer swarm connections and automated
//! combat are intentionally not implemented: they can disrupt public servers and target
//! players. This worker provides a safe local dashboard/test mode instead.
use crate::state::{AppState, Command, LogKind};
use std::sync::Arc;
use tokio::sync::{mpsc, RwLock};

pub async fn run(state: Arc<RwLock<AppState>>, mut rx: mpsc::Receiver<Command>) {
    while let Some(command) = rx.recv().await {
        let mut app = state.write().await;
        match command {
            Command::Connect { address, version, count } => {
                app.address = address;
                app.version = version;
                app.bots.clear();
                app.log(format!("[RustSwarm] Network connections are disabled in this safe dashboard build; requested {count} client(s) were not started."), LogKind::Error);
            }
            Command::Attack { nickname } => app.log(format!("[RustSwarm] Combat targeting for {nickname} is disabled."), LogKind::Error),
            Command::Stop => { app.target = None; for bot in &mut app.bots { bot.action = "Idle".into(); } app.log("[RustSwarm] Local actions stopped.", LogKind::System); }
            Command::Mode(mode) => { app.mode = mode.clone(); app.log(format!("[RustSwarm] PvP mode set to {mode} (display setting only)."), LogKind::System); }
            Command::Chat(message) => app.log(format!("[RustSwarm] Chat sending is disabled; message not sent: {message}"), LogKind::Error),
            Command::Quit => { app.quit = true; app.log("[RustSwarm] Shutting down.", LogKind::System); break; }
        }
    }
}
