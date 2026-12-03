//! Tandem desktop shell. Platform-neutral: all capture work goes through the helper.

mod commands;
mod error;
mod helper;
mod library;
mod session;
mod settings;
mod shortcuts;
mod state;
mod tray;
mod windows;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use helper::HelperSignal;
use tandem_protocol::Event;
use tauri::{Emitter, Manager, RunEvent, WindowEvent};

use state::AppState;

pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(shortcuts::plugin())
        .manage(shortcuts::Registered::default())
        .setup(|app| {
            let state = AppState::new(app.handle().clone());
            app.manage(state.clone());

            // Recordings and cached thumbnails are served to the webview via the asset protocol.
            let scope = app.asset_protocol_scope();
            let _ = scope.allow_directory(state.settings().recordings_dir(), true);
            let _ = scope.allow_directory(&state.cache_dir, true);

            tray::build(app.handle())?;
            spawn_event_loop(state.clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the main window keeps Tandem in the menu bar; recordings continue.
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            commands::update_settings,
            commands::check_permissions,
            commands::request_permission,
            commands::open_permission_settings,
            commands::relaunch,
            commands::list_sources,
            commands::source_thumbnail,
            commands::set_camera_preview,
            commands::set_mic_meter,
            commands::camera_snapshot,
            commands::layout_preview,
            commands::set_toolbar_panel,
            commands::set_drawing,
            commands::add_ink_stroke,
            commands::clear_ink,
            commands::ink_layout,
            commands::session_snapshot,
            commands::start_recording,
            commands::cancel_countdown,
            commands::pause_recording,
            commands::resume_recording,
            commands::stop_recording,
            commands::set_mic_muted,
            commands::set_composition,
            commands::dismiss_session,
            commands::list_projects,
            commands::get_project,
            commands::save_edits,
            commands::preview_plan,
            commands::rename_project,
            commands::recover_project,
            commands::trash_project,
            commands::export_project,
            commands::cancel_export,
            commands::reveal_path,
            commands::show_main_window,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Tandem");

    app.run(|app, event| match event {
        RunEvent::ExitRequested { api, code, .. } => {
            let state = app.state::<Arc<AppState>>().inner().clone();
            if state.quit_pending.load(Ordering::SeqCst) {
                return; // Second request, from our own `app.exit` below: let it through.
            }
            let recording = state.session.try_lock().map(|s| s.phase().is_active()).unwrap_or(true);
            eprintln!("[tandem] exit requested (code {code:?}, recording {recording})");
            if recording {
                // Never lose a take on quit: stop and save first, then exit.
                api.prevent_exit();
                state.quit_pending.store(true, Ordering::SeqCst);
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = session::stop(&state).await;
                    state.shutdown_helper().await;
                    app.exit(0);
                });
            }
        }
        RunEvent::Exit => {
            eprintln!("[tandem] exiting");
            app.state::<Arc<AppState>>().exit_now();
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => windows::show_main(app, None),
        _ => {}
    });
}

fn spawn_event_loop(state: Arc<AppState>) {
    let mut rx = state.signals.subscribe();
    tauri::async_runtime::spawn(async move {
        loop {
            let signal = match rx.recv().await {
                Ok(s) => s,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    eprintln!("[tandem] dropped {n} helper events");
                    continue;
                }
                Err(_) => break,
            };
            match signal {
                HelperSignal::Event(Event::SegmentCommitted(seg)) => session::on_segment(&state, seg).await,
                HelperSignal::Event(Event::MicLevel { peak_db, rms_db }) => {
                    let _ = state.app.emit("mic-level", serde_json::json!({ "peakDb": peak_db, "rmsDb": rms_db }));
                }
                HelperSignal::Event(Event::CameraPreviewMoved { placement }) => {
                    let st = state.clone();
                    tauri::async_runtime::spawn(async move { session::on_bubble_moved(&st, placement).await });
                }
                HelperSignal::Event(Event::DeviceLost { track, reason, .. }) => {
                    session::on_device_lost(&state, track, reason).await
                }
                HelperSignal::Event(Event::CaptureWarning { message, .. }) => {
                    let _ = state.app.emit("warning", message);
                }
                HelperSignal::Event(Event::SessionFailed { error, .. }) => {
                    let st = state.clone();
                    tauri::async_runtime::spawn(async move { session::abort(&st, Some(error.into())).await });
                }
                HelperSignal::Event(Event::ExportProgress { job_id, fraction }) => {
                    library::on_export_progress(&state, job_id, fraction)
                }
                HelperSignal::Event(Event::ExportFinished { job_id, error }) => {
                    library::on_export_finished(&state, job_id, error)
                }
                HelperSignal::Exited => {
                    let _ = state.app.emit("helper-exited", ());
                    let st = state.clone();
                    tauri::async_runtime::spawn(async move {
                        let active = st.session.lock().await.phase().is_active();
                        if active {
                            let _ = session::abort(
                                &st,
                                Some(error::AppError::new(
                                    "helperExited",
                                    "The capture engine stopped unexpectedly. Everything up to the last checkpoint was saved.",
                                )),
                            )
                            .await;
                        }
                    });
                }
            }
        }
    });
}
