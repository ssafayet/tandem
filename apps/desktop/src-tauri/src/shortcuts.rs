//! Global keyboard shortcuts from settings. Conflicts are reported, never silently ignored.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

use crate::settings::{DrawMode, Shortcuts};
use crate::state::AppState;
use crate::{session, tray};

#[derive(Clone, Copy, Debug)]
enum Action {
    Record,
    Pause,
    Mute,
    Camera,
    Draw,
}

#[derive(Default)]
pub struct Registered(Mutex<HashMap<u32, Action>>);

pub fn plugin() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri_plugin_global_shortcut::Builder::new()
        .with_handler(|app, shortcut, event| {
            let action = app.try_state::<Registered>().and_then(|r| r.0.lock().unwrap().get(&shortcut.id()).copied());
            let Some(action) = action else { return };
            let state = app.state::<Arc<AppState>>().inner().clone();
            let pressed = event.state == ShortcutState::Pressed;
            if matches!(action, Action::Draw) && state.settings().draw_mode == DrawMode::Hold {
                // Hold to draw: on while the keys are down, off when they are released.
                tauri::async_runtime::spawn(async move {
                    let _ = session::set_drawing(&state, pressed).await;
                });
                return;
            }
            if !pressed {
                return;
            }
            tauri::async_runtime::spawn(async move {
                let _ = match action {
                    Action::Record => tray::toggle_record(&state).await,
                    Action::Pause => session::toggle_pause(&state).await,
                    Action::Mute => session::toggle_mute(&state).await,
                    Action::Camera => session::toggle_camera(&state).await,
                    Action::Draw => session::toggle_drawing(&state).await,
                };
            });
        })
        .build()
}

/// (Re)register all shortcuts. Returns the accelerators that could not be registered.
pub fn apply(app: &AppHandle, s: &Shortcuts) -> Vec<String> {
    let gs = app.global_shortcut();
    let _ = gs.unregister_all();
    let registered = app.state::<Registered>();
    let mut map = registered.0.lock().unwrap();
    map.clear();
    let mut failed = Vec::new();
    for (accel, action) in [
        (&s.record, Action::Record),
        (&s.pause, Action::Pause),
        (&s.mute, Action::Mute),
        (&s.camera, Action::Camera),
        (&s.draw, Action::Draw),
    ] {
        if accel.trim().is_empty() {
            continue;
        }
        match Shortcut::from_str(accel) {
            Ok(sc) => match gs.register(sc) {
                Ok(()) => {
                    map.insert(sc.id(), action);
                }
                Err(_) => failed.push(accel.clone()),
            },
            Err(_) => failed.push(accel.clone()),
        }
    }
    failed
}
