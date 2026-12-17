mod bot;
mod state;
mod ui;

use eyre::Result;
use std::sync::Arc;
use tokio::sync::{mpsc, RwLock};

#[tokio::main]
async fn main() -> Result<()> {
    bot::ensure_allowed_targets_file()?;
    let state = Arc::new(RwLock::new(state::AppState::default()));
    let (commands_tx, commands_rx) = mpsc::channel(64);
    let bot_state = Arc::clone(&state);
    let ui_task = tokio::spawn(async move { ui::run(state, commands_tx).await });
    // Azalea uses Tokio LocalSet internals; keep its swarm future on this local executor
    // while the terminal UI remains isolated on a regular Tokio worker task.
    tokio::task::LocalSet::new().run_until(bot::run(bot_state, commands_rx)).await;
    ui_task.await??;
    Ok(())
}
