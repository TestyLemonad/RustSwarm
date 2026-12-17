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
    let bot_task = tokio::spawn(async move { bot::run(bot_state, commands_rx).await });
    let ui_task = tokio::spawn(async move { ui::run(state, commands_tx).await });
    let ui_result = ui_task.await?;
    // The UI sends Quit before returning; let the worker cancel the swarm cleanly.
    ui_result?;
    bot_task.await?;
    Ok(())
}
