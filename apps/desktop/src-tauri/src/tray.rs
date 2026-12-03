//! Menu-bar (tray) icon: start/stop from anywhere, open recordings, quit.

use std::sync::Arc;

use tandem_core::session::SessionPhase;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager};

use crate::state::AppState;
use crate::{session, windows};

pub struct TrayItems {
    record: MenuItem<tauri::Wry>,
    pause: MenuItem<tauri::Wry>,
}

pub fn build(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open Tandem", true, None::<&str>)?;
    let record = MenuItem::with_id(app, "record", "Start Recording", true, None::<&str>)?;
    let pause = MenuItem::with_id(app, "pause", "Pause", false, None::<&str>)?;
    let library = MenuItem::with_id(app, "library", "Recordings…", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Tandem", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&open, &sep, &record, &pause, &sep2, &library, &quit])?;
    app.manage(TrayItems { record, pause });

    let icon = Image::from_bytes(include_bytes!("../icons/tray-template.png"))?;
    TrayIconBuilder::with_id("tandem")
        .icon_templated(icon)
        .tooltip("Tandem")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| {
            let state = app.state::<Arc<AppState>>().inner().clone();
            match event.id.as_ref() {
                "open" => windows::show_main(app, None),
                "library" => {
                    windows::show_main(app, None);
                    let _ = app.emit("navigate", serde_json::json!({ "route": "library" }));
                }
                "record" => {
                    tauri::async_runtime::spawn(async move {
                        let _ = toggle_record(&state).await;
                    });
                }
                "pause" => {
                    tauri::async_runtime::spawn(async move {
                        let _ = session::toggle_pause(&state).await;
                    });
                }
                "quit" => app.exit(0),
                _ => {}
            }
        })
        .build(app)?;
    Ok(())
}

/// Record shortcut / menu: start when idle, stop when recording, cancel during countdown.
pub async fn toggle_record(state: &Arc<AppState>) -> crate::error::AppResult<()> {
    let phase = state.session.lock().await.phase();
    match phase {
        SessionPhase::Recording | SessionPhase::Paused => session::stop(state).await.map(|_| ()),
        SessionPhase::Countdown | SessionPhase::Preparing => session::cancel_countdown(state).await,
        SessionPhase::Finalizing => Ok(()),
        _ => {
            session::reset(state).await;
            session::start(state).await
        }
    }
}

pub fn refresh(app: &AppHandle, phase: SessionPhase) {
    let Some(items) = app.try_state::<TrayItems>() else { return };
    let (record, pause_text, pause_enabled) = match phase {
        SessionPhase::Recording => ("Stop Recording", "Pause", true),
        SessionPhase::Paused => ("Stop Recording", "Resume", true),
        SessionPhase::Countdown | SessionPhase::Preparing => ("Cancel", "Pause", false),
        SessionPhase::Finalizing => ("Saving…", "Pause", false),
        _ => ("Start Recording", "Pause", false),
    };
    let _ = items.record.set_text(record);
    let _ = items.record.set_enabled(phase != SessionPhase::Finalizing);
    let _ = items.pause.set_text(pause_text);
    let _ = items.pause.set_enabled(pause_enabled);
}
