mod bot;
mod brain;
mod state;
mod ui;

use eyre::{eyre, Result};
use std::{sync::Arc, thread};
use tokio::{
    runtime::Builder,
    sync::{mpsc, RwLock},
    task::LocalSet,
};

fn main() -> Result<()> {
    bot::ensure_allowed_targets_file()?;
    let (settings, config_warning) = state::AppSettings::load();
    let mut initial_state = state::AppState::with_settings(&settings);
    if let Some(warning) = config_warning {
        initial_state.log(warning, state::LogKind::Error);
    }
    let app_state = Arc::new(RwLock::new(initial_state));
    let (commands_tx, commands_rx) = mpsc::channel(128);

    // Azalea uses Tokio LocalSet internals. Keep the entire networking swarm on a
    // dedicated runtime thread so the native GUI never waits on network work.
    let worker_state = Arc::clone(&app_state);
    let worker = thread::Builder::new()
        .name("rustswarm-network".into())
        .spawn(move || -> Result<()> {
            let runtime = Builder::new_current_thread().enable_all().build()?;
            let local = LocalSet::new();
            runtime.block_on(local.run_until(bot::run(worker_state, commands_rx)));
            Ok(())
        })?;

    let gui_state = Arc::clone(&app_state);
    let gui_commands = commands_tx.clone();
    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1480.0, 920.0])
            .with_min_inner_size([1080.0, 700.0]),
        vsync: true,
        ..Default::default()
    };

    let gui_result = eframe::run_native(
        "RustSwarm",
        native_options,
        Box::new(move |creation_context| {
            Ok(Box::new(ui::RustSwarmApp::new(
                creation_context,
                gui_state,
                gui_commands,
                settings,
            )))
        }),
    );

    let _ = commands_tx.blocking_send(state::Command::Quit);
    worker
        .join()
        .map_err(|_| eyre!("Фоновый сетевой поток завершился аварийно"))??;
    gui_result.map_err(|error| eyre!(error.to_string()))?;
    Ok(())
}
