//! Window management. No Tandem window may appear in a recording: on macOS the helper
//! excludes the app's process from capture; on Windows each window asks to be left out
//! (`hidden_from_capture`, checked by `check_excluded`).

use std::path::Path;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Navigate {
    route: &'static str,
    dir: Option<String>,
}

pub fn show_main(app: &AppHandle, review: Option<&Path>) {
    let app2 = app.clone();
    let review = review.map(|p| p.to_string_lossy().into_owned());
    let _ = app.run_on_main_thread(move || {
        if let Some(w) = app2.get_webview_window("main") {
            if let Some(dir) = review {
                let _ = w.emit("navigate", Navigate { route: "review", dir: Some(dir) });
            }
            let _ = w.show();
            let _ = w.unminimize();
            let _ = w.set_focus();
        }
    });
}

pub fn hide_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.hide();
    }
}

fn overlay(app: &AppHandle, label: &str, route: &str, w: f64, h: f64) -> Option<WebviewWindow> {
    if let Some(existing) = app.get_webview_window(label) {
        return Some(existing);
    }
    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(format!("index.html#/{route}").into()))
        .title("Tandem")
        .inner_size(w, h)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .visible_on_all_workspaces(true)
        .skip_taskbar(true)
        .visible(false);
    hidden_from_capture(builder)
        .build()
        .map_err(|e| eprintln!("[tandem] cannot open {label}: {e}"))
        .ok()
        .inspect(check_excluded)
}

/// Windows: keep the window out of every screen capture, ours included
/// (`WDA_EXCLUDEFROMCAPTURE`, Windows 10 2004+). It must be asked for while the window is
/// created: once WebView2 is attached, `SetWindowDisplayAffinity` fails (and turns a
/// transparent window white), so it cannot be added afterwards. The main window gets the
/// same through `tauri.windows.conf.json`. Elsewhere the helper handles exclusion.
fn hidden_from_capture<'a, R: Runtime, M: Manager<R>>(b: WebviewWindowBuilder<'a, R, M>) -> WebviewWindowBuilder<'a, R, M> {
    if cfg!(windows) {
        b.content_protected(true)
    } else {
        b
    }
}

/// Windows: log, to `tandem.log`, a window that is not excluded from capture after all,
/// for example on Windows 10 before version 2004, which lacks `WDA_EXCLUDEFROMCAPTURE`.
#[cfg(windows)]
pub fn check_excluded(w: &WebviewWindow) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE};
    let Ok(h) = w.hwnd() else { return };
    let mut affinity = 0u32;
    // SAFETY: a live top-level window handle owned by this process.
    let read = unsafe { GetWindowDisplayAffinity(HWND(h.0), &mut affinity) };
    if read.is_err() || affinity != WDA_EXCLUDEFROMCAPTURE.0 {
        let msg = format!("window '{}' is not excluded from capture (affinity {affinity:#x}); it may appear in recordings", w.label());
        eprintln!("[tandem] {msg}");
        if let Ok(dir) = w.app_handle().path().app_log_dir() {
            let _ = std::fs::create_dir_all(&dir);
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("tandem.log")) {
                use std::io::Write;
                let _ = writeln!(f, "{} {msg}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
            }
        }
    }
}

#[cfg(not(windows))]
pub fn check_excluded(_w: &WebviewWindow) {}

pub fn show_countdown(app: &AppHandle) {
    let app2 = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(w) = overlay(&app2, "countdown", "countdown", 220.0, 220.0) {
            let _ = w.center();
            let _ = w.show();
            let _ = w.set_focus();
        }
    });
}

pub fn close_countdown(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("countdown") {
        let _ = w.close();
    }
}

const TOOLBAR_W: f64 = 420.0;

/// Keep the toolbar above the ink overlay, which comes to the front of the ordinary
/// always-on-top level whenever drawing starts. macOS only; elsewhere topmost windows keep
/// their creation order, and the toolbar is created after the overlay.
#[cfg(target_os = "macos")]
fn raise_above_overlays(w: &WebviewWindow) {
    const NS_STATUS_WINDOW_LEVEL: isize = 25;
    if let Ok(ptr) = w.ns_window() {
        // SAFETY: `ns_window` is the live NSWindow of this webview window and we are on the
        // main thread (callers run inside `run_on_main_thread`).
        unsafe {
            let window = &*(ptr as *mut objc2::runtime::AnyObject);
            let _: () = objc2::msg_send![window, setLevel: NS_STATUS_WINDOW_LEVEL];
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn raise_above_overlays(_w: &WebviewWindow) {}
const TOOLBAR_H: f64 = 64.0;

pub fn show_toolbar(app: &AppHandle) {
    let app2 = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(w) = overlay(&app2, "toolbar", "toolbar", TOOLBAR_W, TOOLBAR_H) else { return };
        if let Ok(Some(monitor)) = w.primary_monitor() {
            let scale = monitor.scale_factor();
            let size = monitor.size().to_logical::<f64>(scale);
            let pos = monitor.position().to_logical::<f64>(scale);
            let x = pos.x + (size.width - TOOLBAR_W) / 2.0;
            let y = pos.y + size.height - TOOLBAR_H - 96.0;
            let _ = w.set_position(tauri::LogicalPosition::new(x, y));
        }
        raise_above_overlays(&w);
        let _ = w.show();
    });
}

/// Grow or shrink the toolbar window to fit its layout panel, keeping the toolbar itself
/// where it is: the panel opens upwards, kept below the menu bar.
pub fn resize_toolbar(app: &AppHandle, panel_height: f64) {
    let app2 = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(w) = app2.get_webview_window("toolbar") else { return };
        let Ok(scale) = w.scale_factor() else { return };
        let (Ok(pos), Ok(size)) = (w.outer_position(), w.inner_size()) else { return };
        let pos = pos.to_logical::<f64>(scale);
        let size = size.to_logical::<f64>(scale);
        let new_h = TOOLBAR_H + panel_height.clamp(0.0, 600.0).round();
        let mut y = pos.y + size.height - new_h;
        if let Ok(Some(m)) = w.current_monitor() {
            let top = m.position().to_logical::<f64>(scale).y + 28.0;
            y = y.max(top);
        }
        let _ = w.set_size(tauri::LogicalSize::new(TOOLBAR_W, new_h));
        let _ = w.set_position(tauri::LogicalPosition::new(pos.x, y));
    });
}

/// Transparent, click-through drawing layer over the display being recorded. Created before
/// the toolbar so the toolbar stays above it. Like every Tandem window it is excluded from
/// capture: strokes reach the video through the render plan, not the screen track.
pub fn show_ink(app: &AppHandle, x: f64, y: f64, w: f64, h: f64) {
    let app2 = app.clone();
    let _ = app.run_on_main_thread(move || {
        if app2.get_webview_window("ink").is_some() {
            return;
        }
        let builder = WebviewWindowBuilder::new(&app2, "ink", WebviewUrl::App("index.html#/ink".into()))
            .title("Tandem drawing")
            .position(x, y)
            .inner_size(w, h)
            .resizable(false)
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .always_on_top(true)
            .visible_on_all_workspaces(true)
            .skip_taskbar(true)
            .focused(false)
            .visible(false);
        match hidden_from_capture(builder).build() {
            Ok(win) => {
                check_excluded(&win);
                // Click-through from the start. On Windows this also makes the window layered,
                // which it then stays (see `set_click_through`).
                let _ = win.set_ignore_cursor_events(true);
                place_over_display(&win, x, y, w, h);
                let _ = win.show();
            }
            Err(e) => eprintln!("[tandem] cannot open the drawing layer: {e}"),
        }
    });
}

/// Drawing on: the layer takes the mouse and keyboard. Off: clicks pass through again.
/// Focus moves to the overlay so Esc works; when drawing ends it goes back to the app that
/// had it, so you can keep typing where you were (essential for hold-to-draw).
pub fn set_ink_interactive(app: &AppHandle, on: bool) {
    let app2 = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(w) = app2.get_webview_window("ink") {
            set_click_through(&w, !on);
            if on {
                focus::remember_frontmost();
                let _ = w.set_focus();
                // Focusing can make tao rewrite the window's styles from its own flags.
                set_click_through(&w, false);
            } else {
                focus::restore_frontmost();
            }
        }
    });
}

/// Windows: toggle only `WS_EX_TRANSPARENT` and keep `WS_EX_LAYERED`, as Electron's
/// `setIgnoreMouseEvents` does for transparent windows. tao's `set_ignore_cursor_events`
/// adds and removes both, and a WebView2 window that leaves the layered state and comes back
/// stays opaque white.
#[cfg(windows)]
fn set_click_through(w: &WebviewWindow, on: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, WS_EX_LAYERED, WS_EX_TRANSPARENT,
    };
    let Ok(h) = w.hwnd() else { return };
    let hwnd = HWND(h.0);
    // SAFETY: a live top-level window handle owned by this process, on the main thread.
    unsafe {
        let old = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let mut new = old | WS_EX_LAYERED.0;
        if on {
            new |= WS_EX_TRANSPARENT.0;
        } else {
            new &= !WS_EX_TRANSPARENT.0;
        }
        if new != old {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new as isize);
            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
        }
    }
}

#[cfg(not(windows))]
fn set_click_through(w: &WebviewWindow, on: bool) {
    let _ = w.set_ignore_cursor_events(on);
}

#[cfg(target_os = "macos")]
mod focus {
    use std::sync::Mutex;

    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    static PREVIOUS: Mutex<Option<i32>> = Mutex::new(None);

    /// Main thread only.
    pub fn remember_frontmost() {
        // SAFETY: plain AppKit queries on the main thread; null results are checked.
        let pid = unsafe {
            let ws: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
            if ws.is_null() {
                return;
            }
            let front: *mut AnyObject = msg_send![ws, frontmostApplication];
            if front.is_null() {
                return;
            }
            let pid: i32 = msg_send![front, processIdentifier];
            pid
        };
        if pid != std::process::id() as i32 {
            *PREVIOUS.lock().unwrap() = Some(pid);
        }
    }

    /// Main thread only.
    pub fn restore_frontmost() {
        let Some(pid) = PREVIOUS.lock().unwrap().take() else { return };
        // SAFETY: as above; the app may have quit, in which case the lookup returns null.
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: pid];
            if !app.is_null() {
                let _: bool = msg_send![app, activateWithOptions: 0usize];
            }
        }
    }
}

#[cfg(windows)]
mod focus {
    use std::sync::Mutex;

    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};

    static PREVIOUS: Mutex<Option<isize>> = Mutex::new(None);

    pub fn remember_frontmost() {
        // SAFETY: plain queries of the foreground window.
        let h = unsafe { GetForegroundWindow() };
        if !h.is_invalid() {
            *PREVIOUS.lock().unwrap() = Some(h.0 as isize);
        }
    }

    pub fn restore_frontmost() {
        let Some(h) = PREVIOUS.lock().unwrap().take() else { return };
        // SAFETY: the window may be gone; SetForegroundWindow then just fails. We hold the
        // foreground (the drawing layer had focus), so Windows lets us hand it back.
        unsafe {
            let _ = SetForegroundWindow(HWND(h as *mut _));
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod focus {
    pub fn remember_frontmost() {}
    pub fn restore_frontmost() {}
}

/// Cover a display given in desktop points. macOS uses one point space for every display.
/// On Windows each display has its own scale, and the helper reports a display's origin as
/// its physical origin divided by that scale; find that monitor and use its physical frame.
#[cfg(not(windows))]
fn place_over_display(win: &WebviewWindow, x: f64, y: f64, _w: f64, _h: f64) {
    let _ = win.set_position(tauri::LogicalPosition::new(x, y));
}

#[cfg(windows)]
fn place_over_display(win: &WebviewWindow, x: f64, y: f64, w: f64, h: f64) {
    let monitors = win.available_monitors().unwrap_or_default();
    let found = monitors.iter().find(|m| {
        let s = m.scale_factor();
        let p = m.position();
        (p.x as f64 / s - x).abs() < 2.0 && (p.y as f64 / s - y).abs() < 2.0
    });
    match found {
        Some(m) => {
            let _ = win.set_position(*m.position());
            let _ = win.set_size(*m.size());
        }
        None => {
            let _ = win.set_position(tauri::LogicalPosition::new(x, y));
            let _ = win.set_size(tauri::LogicalSize::new(w, h));
        }
    }
}

/// Top-left of the ink window in desktop points, as the system actually placed it.
pub fn ink_origin(app: &AppHandle) -> Option<(f64, f64)> {
    let w = app.get_webview_window("ink")?;
    let scale = w.scale_factor().ok()?;
    let p = w.inner_position().ok()?.to_logical::<f64>(scale);
    Some((p.x, p.y))
}

pub fn close_ink(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("ink") {
        let _ = w.close();
    }
}

pub fn close_toolbar(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("toolbar") {
        let _ = w.close();
    }
}
