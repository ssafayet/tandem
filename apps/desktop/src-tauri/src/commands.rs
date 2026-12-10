//! Tauri commands: the UI's only way in. Every command returns `AppError` on failure.

use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use tandem_core::layout::Composition;
use tandem_core::project::Edits;
use tandem_protocol::*;
use tauri::{AppHandle, Manager, State};
use ts_rs::TS;

use crate::error::{AppError, AppResult};
use crate::library::{self, ProjectDetail, ProjectSummary};
use crate::session::{self, SessionSnapshot};
use crate::settings::Settings;
use crate::state::AppState;
use crate::{shortcuts, windows};

type S<'a> = State<'a, Arc<AppState>>;

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AppInfo {
    pub version: String,
    pub platform: String,
    pub os_version: Option<String>,
    pub capabilities: Option<Capabilities>,
    pub helper_error: Option<AppError>,
    pub settings: Settings,
    pub recordings_dir: String,
    pub shortcut_conflicts: Vec<String>,
    /// Prefix for media URLs; append the percent-encoded absolute path.
    pub media_base: Option<String>,
}

#[tauri::command]
pub async fn app_info(state: S<'_>) -> AppResult<AppInfo> {
    let (hello, helper_error) = match state.helper().await {
        Ok(h) => (h.hello.get().cloned(), None),
        Err(e) => (None, Some(e)),
    };
    let settings = state.settings();
    let conflicts = shortcuts::apply(&state.app, &settings.shortcuts, settings.prompter.enabled);
    Ok(AppInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        platform: std::env::consts::OS.into(),
        os_version: hello.as_ref().map(|h| h.os_version.clone()),
        capabilities: hello.map(|h| h.capabilities),
        helper_error,
        recordings_dir: settings.recordings_dir().to_string_lossy().into_owned(),
        settings,
        shortcut_conflicts: conflicts,
        media_base: state.media_base.get().cloned(),
    })
}

#[tauri::command]
pub async fn update_settings(state: S<'_>, settings: Settings) -> AppResult<Vec<String>> {
    let old = state.settings();
    let mut settings = settings;
    // The prompter's frame is saved by the app when the prompter closes, not by the UI, which
    // may hold an older copy.
    settings.prompter.frame = old.prompter.frame;
    let new = state.update_settings(|s| *s = settings);
    if let Some(dir) = &new.recordings_dir {
        let _ = state.app.asset_protocol_scope().allow_directory(dir, true);
    }
    if old.shortcuts != new.shortcuts || old.prompter.enabled != new.prompter.enabled {
        return Ok(shortcuts::apply(&state.app, &new.shortcuts, new.prompter.enabled));
    }
    Ok(Vec::new())
}

#[tauri::command]
pub async fn check_permissions(state: S<'_>) -> AppResult<Permissions> {
    state.helper().await?.call(Request::CheckPermissions {}).await
}

#[tauri::command]
pub async fn request_permission(state: S<'_>, kind: PermissionKind) -> AppResult<PermissionRequestResult> {
    state.helper().await?.call(Request::RequestPermission { kind }).await
}

#[tauri::command]
pub async fn open_permission_settings(state: S<'_>, kind: PermissionKind) -> AppResult<()> {
    state.helper().await?.call_value(Request::OpenPermissionSettings { kind }).await?;
    Ok(())
}

#[tauri::command]
pub async fn relaunch(app: AppHandle, state: S<'_>) -> AppResult<()> {
    state.shutdown_helper().await;
    app.restart();
}

#[tauri::command]
pub async fn list_sources(state: S<'_>) -> AppResult<Sources> {
    state.list_sources().await
}

/// PNG still of a display or window; returns a file path for `convertFileSrc`.
#[tauri::command]
pub async fn source_thumbnail(state: S<'_>, source: ScreenSource) -> AppResult<String> {
    let id = match &source {
        ScreenSource::Display { id } => format!("display-{id}"),
        ScreenSource::Window { id } => format!("window-{id}"),
    };
    let path = state.cache_dir.join("thumbnails").join(format!("{id}.png"));
    let r: ThumbnailResult = state
        .helper()
        .await?
        .call(Request::CaptureThumbnail(ThumbnailParams {
            source,
            max_size: 480,
            path: path.to_string_lossy().into_owned(),
        }))
        .await?;
    Ok(r.path)
}

#[tauri::command]
pub async fn set_camera_preview(state: S<'_>, visible: bool) -> AppResult<()> {
    let settings = state.settings();
    if visible && settings.camera_id.is_some() {
        let comp = state.session.lock().await.snapshot(state.now(), &settings).composition;
        session::show_bubble(&state, &comp, None).await
    } else {
        state.helper().await?.call_value(Request::HideCameraPreview {}).await?;
        Ok(())
    }
}

/// JPEG of the current camera frame for the setup preview; returns a file path.
#[tauri::command]
pub async fn camera_snapshot(state: S<'_>) -> AppResult<ThumbnailResult> {
    let device_id = state
        .settings()
        .camera_id
        .ok_or_else(|| AppError::new("noCamera", "No camera selected."))?;
    let path = state.cache_dir.join("camera-preview.jpg");
    state
        .helper()
        .await?
        .call(Request::CaptureCameraSnapshot(CameraSnapshotParams {
            device_id,
            max_size: 360,
            path: path.to_string_lossy().into_owned(),
        }))
        .await
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LayoutPreview {
    pub canvas: tandem_core::layout::CanvasSize,
    pub layers: Vec<Layer>,
}

/// Turn drawing on or off (the overlay takes the mouse while on).
#[tauri::command]
pub async fn set_drawing(state: S<'_>, on: bool) -> AppResult<()> {
    session::set_drawing(state.inner(), on).await
}

/// A finished stroke from the ink overlay.
#[tauri::command]
pub async fn add_ink_stroke(state: S<'_>, stroke: session::InkStrokeInput) -> AppResult<()> {
    session::add_ink_stroke(state.inner(), stroke).await
}

/// Clear the drawings on screen.
#[tauri::command]
pub async fn clear_ink(state: S<'_>) -> AppResult<()> {
    session::clear_ink(state.inner()).await
}

/// Where the recorded area sits inside the ink overlay window.
#[tauri::command]
pub async fn ink_layout(state: S<'_>) -> AppResult<session::InkLayout> {
    session::ink_layout(state.inner()).await
}

/// Read a script file chosen in the recorder. Scripts are text, so anything large is refused
/// rather than loaded into settings.
#[tauri::command]
pub async fn read_script_file(path: PathBuf) -> AppResult<String> {
    const MAX_BYTES: u64 = 1024 * 1024;
    let size = std::fs::metadata(&path).map_err(|e| AppError::new("fileError", format!("Cannot open the script: {e}")))?.len();
    if size > MAX_BYTES {
        return Err(AppError::new("scriptTooLarge", "That file is too large for a script (over 1 MB)."));
    }
    let bytes = std::fs::read(&path).map_err(|e| AppError::new("fileError", format!("Cannot read the script: {e}")))?;
    String::from_utf8(bytes).map_err(|_| AppError::new("scriptNotText", "That file is not plain text. Save the script as UTF-8 text or SRT."))
}

/// Parse a script as the prompter will, for the recorder's summary and errors.
#[tauri::command]
pub fn parse_script(text: String, wpm: u32) -> AppResult<tandem_core::prompter::Script> {
    tandem_core::prompter::parse(&text, wpm).map_err(|e| AppError::new("scriptInvalid", e.to_string()))
}

/// The recording's script, for the prompter window.
#[tauri::command]
pub async fn prompter_script(state: S<'_>) -> AppResult<tandem_core::prompter::Script> {
    session::prompter_script(state.inner()).await
}

/// Next line (1) or previous line (-1).
#[tauri::command]
pub async fn prompter_step(state: S<'_>, step: i32) -> AppResult<()> {
    session::prompter_step(state.inner(), step).await
}

/// Move and resize the prompter window together (its resize handles; see Prompter.tsx), in
/// desktop points. Kept to the size the current font needs to stay readable.
#[tauri::command]
pub fn set_prompter_frame(state: S<'_>, x: f64, y: f64, w: f64, h: f64) {
    let font = state.settings().prompter.font_size() as f64;
    windows::set_prompter_frame(&state.app, session::PointRect { x, y, w, h }, font);
}

#[tauri::command]
pub async fn set_prompter_visible(state: S<'_>, visible: bool) -> AppResult<()> {
    session::set_prompter_visible(state.inner(), visible).await
}

/// Allow full screen for the main window's wide views only. Returns true if this left full
/// screen, so the caller can wait for that before resizing.
#[tauri::command]
pub fn set_main_fullscreen_allowed(app: tauri::AppHandle, allowed: bool) -> bool {
    windows::set_main_fullscreen_allowed(&app, allowed)
}

/// The recording toolbar's layout panel opened (with its height) or closed (0).
#[tauri::command]
pub fn set_toolbar_panel(app: tauri::AppHandle, height: f64) {
    crate::windows::resize_toolbar(&app, height);
}

/// Final-frame layout for the current settings, from the same rules export uses.
#[tauri::command]
pub async fn layout_preview(state: S<'_>, composition: Composition, camera_aspect: Option<f64>) -> AppResult<LayoutPreview> {
    use crate::settings::RecordingMode;
    use tandem_core::layout::{resolve, CanvasSize, MediaShape};
    let settings = state.settings();
    let screen_aspect = match settings.mode {
        RecordingMode::CameraOnly => None,
        _ => Some(settings.screen_source.as_ref().and_then(|s| state.source_aspect(s)).unwrap_or(16.0 / 10.0)),
    };
    let camera_aspect = match settings.mode {
        RecordingMode::ScreenOnly => None,
        _ => Some(camera_aspect.filter(|a| a.is_finite() && *a > 0.0).unwrap_or(16.0 / 9.0)),
    };
    let aspect = screen_aspect.or(camera_aspect).unwrap_or(16.0 / 9.0);
    let canvas = CanvasSize::fit(aspect, settings.max_long_edge, settings.max_short_edge);
    let media = MediaShape { canvas, screen_aspect, camera_aspect };
    Ok(LayoutPreview { canvas, layers: resolve(&composition, &media) })
}

#[tauri::command]
pub async fn set_mic_meter(state: S<'_>, device_id: Option<String>) -> AppResult<()> {
    let h = state.helper().await?;
    match device_id {
        Some(device_id) => h.call_value(Request::StartMicMeter { device_id }).await?,
        None => h.call_value(Request::StopMicMeter {}).await?,
    };
    Ok(())
}

#[tauri::command]
pub async fn session_snapshot(state: S<'_>) -> AppResult<SessionSnapshot> {
    Ok(state.session.lock().await.snapshot(state.now(), &state.settings()))
}

#[tauri::command]
pub async fn start_recording(state: S<'_>) -> AppResult<()> {
    let st = state.inner().clone();
    session::reset(&st).await;
    session::start(&st).await
}

#[tauri::command]
pub async fn cancel_countdown(state: S<'_>) -> AppResult<()> {
    session::cancel_countdown(state.inner()).await
}

#[tauri::command]
pub async fn pause_recording(state: S<'_>) -> AppResult<()> {
    session::pause(state.inner()).await
}

#[tauri::command]
pub async fn resume_recording(state: S<'_>) -> AppResult<()> {
    session::resume(state.inner()).await
}

#[tauri::command]
pub async fn stop_recording(state: S<'_>) -> AppResult<String> {
    Ok(session::stop(state.inner()).await?.to_string_lossy().into_owned())
}

#[tauri::command]
pub async fn set_mic_muted(state: S<'_>, muted: bool) -> AppResult<()> {
    session::set_mic_muted(state.inner(), muted).await
}

#[tauri::command]
pub async fn set_composition(state: S<'_>, composition: Composition) -> AppResult<()> {
    session::set_composition(state.inner(), composition).await
}

#[tauri::command]
pub async fn dismiss_session(state: S<'_>) -> AppResult<()> {
    session::reset(state.inner()).await;
    Ok(())
}

#[tauri::command]
pub async fn list_projects(state: S<'_>) -> AppResult<Vec<ProjectSummary>> {
    Ok(library::list(&state))
}

#[tauri::command]
pub async fn get_project(dir: String) -> AppResult<ProjectDetail> {
    library::detail(&PathBuf::from(dir))
}

#[tauri::command]
pub async fn save_edits(dir: String, edits: Edits) -> AppResult<ProjectDetail> {
    library::save_edits(&PathBuf::from(dir), edits)
}

/// Render plan for unsaved edits (live preview while dragging in review). Writes nothing.
#[tauri::command]
pub async fn preview_plan(dir: String, edits: Edits) -> AppResult<RenderPlan> {
    let dir = PathBuf::from(dir);
    let p = tandem_core::project::Project::open(&dir)?;
    let m = p.manifest()?;
    let d = library::detail(&dir)?;
    Ok(library::plan_for(&m, &edits, &d.files, &d.ink))
}

#[tauri::command]
pub async fn rename_project(dir: String, title: String) -> AppResult<()> {
    library::rename(&PathBuf::from(dir), title)
}

#[tauri::command]
pub async fn recover_project(dir: String) -> AppResult<()> {
    library::recover(&PathBuf::from(dir)).map(|_| ())
}

#[tauri::command]
pub async fn trash_project(state: S<'_>, dir: String) -> AppResult<()> {
    let p = PathBuf::from(&dir);
    let busy = {
        let s = state.session.lock().await;
        s.phase().is_active() && s.snapshot(state.now(), &state.settings()).project_dir.as_deref() == Some(dir.as_str())
    };
    if busy {
        return Err(AppError::new("sessionState", "This recording is still in progress."));
    }
    library::trash(&p)
}

#[tauri::command]
pub async fn export_project(state: S<'_>, dir: String, destination: Option<String>) -> AppResult<String> {
    library::export(state.inner(), PathBuf::from(dir), destination.map(PathBuf::from)).await
}

#[tauri::command]
pub async fn cancel_export(state: S<'_>, job_id: String) -> AppResult<()> {
    library::cancel_export(state.inner(), job_id).await
}

#[tauri::command]
pub async fn reveal_path(path: String) -> AppResult<()> {
    tauri_plugin_opener::reveal_item_in_dir(path).map_err(|e| AppError::new("fileError", e.to_string()))
}

#[tauri::command]
pub async fn show_main_window(app: AppHandle) -> AppResult<()> {
    windows::show_main(&app, None);
    Ok(())
}
