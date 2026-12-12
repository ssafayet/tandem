//! Control server for the `tandem` command line (crates/tandem-control, docs/CLI.md).
//!
//! Recording stays in the app, which holds the screen, camera and microphone permissions; the
//! CLI only asks. Loopback only, one JSON request and one JSON answer per connection, and a
//! random token from a file only this user can read. Requests go through the same session
//! controller and library code as the UI, so a recording started here behaves exactly like
//! one started from the recorder panel (the toolbar, bubble and countdown appear as usual).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tandem_control::{Command, ControlError, Endpoint, Mode, RecordOptions, Request, Response, CONTROL_VERSION, MAX_REQUEST_BYTES};
use tandem_core::session::SessionPhase;
use tandem_protocol::{Device, Permissions, ScreenSource, Sources};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast::error::RecvError;

use crate::error::{AppError, AppResult};
use crate::library;
use crate::session::{self, SessionSnapshot};
use crate::settings::{RecordingMode, Settings};
use crate::state::AppState;

/// Listen on loopback and publish the endpoint for the CLI.
pub fn start(state: Arc<AppState>) -> std::io::Result<()> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let endpoint = Endpoint {
        version: CONTROL_VERSION,
        port: listener.local_addr()?.port(),
        token: format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple()),
        pid: std::process::id(),
    };
    endpoint.write(&tandem_control::endpoint_path())?;
    let token: Arc<str> = endpoint.token.into();
    tauri::async_runtime::spawn(async move {
        let listener = match TcpListener::from_std(listener) {
            Ok(l) => l,
            Err(e) => return eprintln!("[tandem] control server failed: {e}"),
        };
        loop {
            let Ok((stream, _)) = listener.accept().await else { continue };
            let (state, token) = (state.clone(), token.clone());
            tauri::async_runtime::spawn(async move {
                if let Err(e) = serve(&state, stream, &token).await {
                    eprintln!("[tandem] control connection: {e}");
                }
            });
        }
    });
    Ok(())
}

/// Remove the endpoint file on quit, if it is still this process's.
pub fn stop() {
    let path = tandem_control::endpoint_path();
    if Endpoint::read(&path).is_ok_and(|e| e.pid == std::process::id()) {
        let _ = std::fs::remove_file(path);
    }
}

async fn serve(state: &Arc<AppState>, stream: TcpStream, token: &str) -> std::io::Result<()> {
    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    let mut reader = BufReader::new(read.take(MAX_REQUEST_BYTES));
    match tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line)).await {
        Ok(Ok(0)) | Err(_) => return Ok(()), // a reachability probe, or nothing sent
        Ok(r) => r?,
    };
    let response = match serde_json::from_str::<Request>(&line) {
        Err(e) => Response::err(ControlError::new("invalidRequest", format!("Not a Tandem control request: {e}"))),
        Ok(req) if !same(&req.token, token) => Response::err(ControlError::new("unauthorized", "Wrong control token.")),
        Ok(req) if req.version != CONTROL_VERSION => Response::err(ControlError::new(
            tandem_control::codes::VERSION_MISMATCH,
            format!("This Tandem speaks control version {CONTROL_VERSION}, the CLI sent {}.", req.version),
        )),
        Ok(req) => match dispatch(state, req.command).await {
            Ok(v) => Response::ok(v),
            Err(e) => Response::err(ControlError { code: e.code, message: e.message, action: e.action }),
        },
    };
    let mut out = serde_json::to_vec(&response).unwrap_or_default();
    out.push(b'\n');
    write.write_all(&out).await?;
    write.shutdown().await
}

/// Token comparison that does not stop at the first different byte.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn to_value<T: serde::Serialize>(v: T) -> AppResult<Value> {
    serde_json::to_value(v).map_err(|e| AppError::new("internal", e.to_string()))
}

async fn snapshot(state: &AppState) -> SessionSnapshot {
    state.session.lock().await.snapshot(state.now(), &state.settings())
}

async fn dispatch(state: &Arc<AppState>, command: Command) -> AppResult<Value> {
    match command {
        Command::Status => {
            let settings = state.settings();
            Ok(json!({
                "version": env!("CARGO_PKG_VERSION"),
                "platform": std::env::consts::OS,
                "recordingsDir": settings.recordings_dir(),
                "session": snapshot(state).await,
            }))
        }
        Command::Sources => to_value(state.list_sources().await?),
        Command::Permissions => {
            let p: Permissions = state.helper().await?.call(tandem_protocol::Request::CheckPermissions {}).await?;
            to_value(p)
        }
        Command::RecordStart { options, wait } => record_start(state, options, wait).await,
        Command::RecordPause => {
            session::pause(state).await?;
            to_value(snapshot(state).await)
        }
        Command::RecordResume => {
            session::resume(state).await?;
            to_value(snapshot(state).await)
        }
        Command::RecordCancel => {
            let phase = state.session.lock().await.phase();
            if !matches!(phase, SessionPhase::Preparing | SessionPhase::Countdown) {
                return Err(AppError::new(
                    "sessionState",
                    "Only a recording that is still counting down can be cancelled. Use `record stop` to save one in progress.",
                ));
            }
            session::cancel_countdown(state).await?;
            to_value(snapshot(state).await)
        }
        Command::SetMute { muted } => {
            if !state.session.lock().await.phase().is_capturing() {
                return Err(AppError::new("sessionState", "Nothing is recording."));
            }
            session::set_mic_muted(state, muted).await?;
            to_value(snapshot(state).await)
        }
        Command::RecordStop => {
            let dir = session::stop(state).await?;
            project_view(&dir)
        }
        Command::List => {
            let mut all = library::list(state);
            all.sort_by(|a, b| b.manifest.created_at.cmp(&a.manifest.created_at));
            to_value(all)
        }
        Command::Project { project } => project_view(&resolve_project(state, &project)?),
        Command::Export { project, output, wait } => export(state, &project, output, wait).await,
        Command::CancelExport { job_id } => {
            if !state.exports.lock().unwrap().contains_key(&job_id) {
                return Err(AppError::new("exportNotFound", "No export with that id is running."));
            }
            library::cancel_export(state, job_id).await?;
            Ok(json!({}))
        }
    }
}

/// A recording as the CLI shows it: everything but the render plan.
fn project_view(dir: &Path) -> AppResult<Value> {
    let d = library::detail(dir)?;
    Ok(json!({
        "dir": d.dir,
        "manifest": d.manifest,
        "edits": d.edits,
        "files": d.files,
        "inkStrokes": d.ink.len(),
    }))
}

async fn record_start(state: &Arc<AppState>, options: RecordOptions, wait: bool) -> AppResult<Value> {
    if state.session.lock().await.phase().is_active() {
        return Err(AppError::new("sessionState", "Tandem is already recording. Stop that recording first."));
    }
    let settings = with_options(state.settings(), &options, &state.list_sources().await?)?;
    let countdown = settings.countdown_seconds.min(10);
    // A finished recording's result is cleared first, as the recorder panel does.
    session::reset(state).await;
    let mut updates = state.session_updates.subscribe();
    session::start_with(state, settings).await?;
    if !wait {
        return to_value(snapshot(state).await);
    }
    // Preparing opens every device and waits for a first frame; then the countdown runs.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(countdown as u64 + 60);
    loop {
        let snap = snapshot(state).await;
        match snap.phase {
            SessionPhase::Recording | SessionPhase::Paused => return to_value(snap),
            SessionPhase::Preparing | SessionPhase::Countdown => {}
            _ => {
                return Err(snap.error.unwrap_or_else(|| AppError::new("cancelled", "The recording was cancelled before it began.")))
            }
        }
        match tokio::time::timeout_at(deadline, updates.recv()).await {
            Ok(Ok(_)) | Ok(Err(RecvError::Lagged(_))) => {}
            Ok(Err(RecvError::Closed)) | Err(_) => {
                return Err(AppError::new("timeout", "Recording did not begin in time. Check `tandem status`."))
            }
        }
    }
}

/// The app's settings with a CLI recording's choices applied. Sources are checked against
/// what is connected now; a source the settings name that has gone away is replaced by the
/// main display or default device, so an agent can record without choosing anything.
fn with_options(mut s: Settings, o: &RecordOptions, sources: &Sources) -> AppResult<Settings> {
    if let Some(mode) = o.mode {
        s.mode = match mode {
            Mode::ScreenAndCamera => RecordingMode::ScreenAndCamera,
            Mode::ScreenOnly => RecordingMode::ScreenOnly,
            Mode::CameraOnly => RecordingMode::CameraOnly,
        };
    }
    let not_found = |what: &str, id: &str, list: &str| {
        AppError::new("sourceNotFound", format!("No {what} \"{id}\". Run `tandem sources` to see the {list}.")).with_action("chooseSource")
    };
    let display_named = |id: &str| {
        let main = || sources.displays.iter().find(|d| d.is_main).or(sources.displays.first());
        match id {
            "main" => main(),
            id => sources.displays.iter().find(|d| d.id == id || d.name.eq_ignore_ascii_case(id)),
        }
        .map(|d| ScreenSource::Display { id: d.id.clone() })
    };

    if let Some(id) = &o.window {
        let w = sources.windows.iter().find(|w| &w.id == id).ok_or_else(|| not_found("window", id, "windows"))?;
        s.screen_source = Some(ScreenSource::Window { id: w.id.clone() });
    } else if let Some(id) = &o.display {
        s.screen_source = Some(display_named(id).ok_or_else(|| not_found("display", id, "displays"))?);
    } else if s.mode != RecordingMode::CameraOnly {
        let present = match &s.screen_source {
            Some(ScreenSource::Display { id }) => sources.displays.iter().any(|d| &d.id == id),
            Some(ScreenSource::Window { id }) => sources.windows.iter().any(|w| &w.id == id),
            None => false,
        };
        if !present {
            s.screen_source = display_named("main");
        }
    }

    let device = |list: &[Device], wanted: Option<&str>, saved: Option<&String>, what: &str, plural: &str| -> AppResult<Option<String>> {
        let default = || list.iter().find(|d| d.is_default).or(list.first()).map(|d| d.id.clone());
        match wanted {
            Some("default") => Ok(default()),
            Some(id) => list
                .iter()
                .find(|d| d.id == id || d.name.eq_ignore_ascii_case(id))
                .map(|d| Some(d.id.clone()))
                .ok_or_else(|| not_found(what, id, plural)),
            None if saved.is_some_and(|id| list.iter().any(|d| &d.id == id)) => Ok(saved.cloned()),
            None => Ok(default()),
        }
    };
    if s.mode != RecordingMode::ScreenOnly || o.camera.is_some() {
        s.camera_id = device(&sources.cameras, o.camera.as_deref(), s.camera_id.as_ref(), "camera", "cameras")?;
    }
    if o.no_microphone {
        s.microphone_enabled = false;
    } else {
        if o.microphone.is_some() {
            s.microphone_enabled = true;
        }
        if s.microphone_enabled {
            s.microphone_id =
                device(&sources.microphones, o.microphone.as_deref(), s.microphone_id.as_ref(), "microphone", "microphones")?;
        }
    }
    if let Some(v) = o.system_audio {
        s.system_audio = v;
    }
    if let Some(v) = o.show_cursor {
        s.show_cursor = v;
    }
    if let Some(v) = o.countdown {
        s.countdown_seconds = v.min(10);
    }
    if o.prompter == Some(false) {
        s.prompter.enabled = false;
    }
    Ok(s)
}

/// A recording named on the command line: an absolute folder path, an id, an exact title,
/// or `latest` (the most recently started).
fn resolve_project(state: &AppState, r: &str) -> AppResult<PathBuf> {
    let path = Path::new(r);
    if path.is_absolute() && path.is_dir() {
        tandem_core::project::Project::open(path)?;
        return Ok(path.to_path_buf());
    }
    let all = library::list(state);
    if r == "latest" {
        return all
            .iter()
            .max_by_key(|p| p.manifest.created_at)
            .map(|p| PathBuf::from(&p.dir))
            .ok_or_else(|| AppError::new("recordingNotFound", "There are no recordings yet."));
    }
    let matches: Vec<_> = all.iter().filter(|p| p.manifest.id == r || p.manifest.title == r).collect();
    match matches.as_slice() {
        [one] => Ok(PathBuf::from(&one.dir)),
        [] => Err(AppError::new("recordingNotFound", format!("No recording \"{r}\". Run `tandem list` to see them."))),
        _ => Err(AppError::new("ambiguous", format!("{} recordings are called \"{r}\". Use the id or the folder.", matches.len()))),
    }
}

async fn export(state: &Arc<AppState>, project: &str, output: Option<String>, wait: bool) -> AppResult<Value> {
    let dir = resolve_project(state, project)?;
    let title = tandem_core::project::Project::open(&dir)?.manifest()?.title;
    let stem = library::safe_file_name(&title);
    let destination = match output.map(PathBuf::from) {
        Some(p) if p.is_dir() => library::unique_path(&p, &stem),
        Some(p) if !p.is_absolute() => return Err(AppError::new("invalidPath", "The output path must be absolute.")),
        Some(p) if p.extension().is_none() => p.with_extension("mp4"),
        Some(p) => p,
        None => library::unique_path(dir.parent().unwrap_or(&dir), &stem),
    };
    let mut updates = state.export_updates.subscribe();
    let job_id = library::export(state, dir.clone(), Some(destination.clone())).await?;
    let started = json!({ "jobId": job_id, "projectDir": dir, "path": destination });
    if !wait {
        return Ok(started);
    }
    loop {
        match updates.recv().await {
            Ok(u) if u.job_id == job_id && u.done => {
                return match u.error {
                    Some(e) => Err(e),
                    None => Ok(json!({ "jobId": job_id, "projectDir": dir, "path": u.path })),
                };
            }
            Ok(_) => {}
            Err(RecvError::Lagged(_)) => {
                // The result may have been among the missed updates.
                if !state.exports.lock().unwrap().contains_key(&job_id) {
                    return if destination.exists() {
                        Ok(json!({ "jobId": job_id, "projectDir": dir, "path": destination }))
                    } else {
                        Err(AppError::new("exportFailed", "The export did not finish."))
                    };
                }
            }
            Err(RecvError::Closed) => return Err(AppError::new("exportFailed", "Tandem is quitting.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tandem_protocol::{Display, Window};

    fn sources() -> Sources {
        let display = |id: &str, name: &str, is_main| Display {
            id: id.into(),
            name: name.into(),
            x: 0,
            y: 0,
            width: 1512,
            height: 982,
            pixel_width: 3024,
            pixel_height: 1964,
            is_main,
        };
        let device = |id: &str, name: &str, is_default| Device { id: id.into(), name: name.into(), is_default };
        Sources {
            displays: vec![display("2", "Studio Display", false), display("1", "Built-in Retina Display", true)],
            windows: vec![serde_json::from_value::<Window>(json!({
                "id": "w9", "title": "Editor", "appName": "Code", "x": 0, "y": 0, "width": 800, "height": 600
            }))
            .unwrap()],
            cameras: vec![device("cam-a", "Desk Camera", false), device("cam-b", "FaceTime HD Camera", true)],
            microphones: vec![device("mic-a", "Studio Mic", true)],
        }
    }

    #[test]
    fn missing_sources_fall_back_to_main_and_defaults() {
        let s = with_options(Settings::default(), &RecordOptions::default(), &sources()).unwrap();
        assert_eq!(s.screen_source, Some(ScreenSource::Display { id: "1".into() }));
        assert_eq!(s.camera_id.as_deref(), Some("cam-b"));
        assert_eq!(s.microphone_id.as_deref(), Some("mic-a"));
    }

    #[test]
    fn saved_sources_that_still_exist_are_kept() {
        let saved = Settings {
            screen_source: Some(ScreenSource::Display { id: "2".into() }),
            camera_id: Some("cam-a".into()),
            ..Settings::default()
        };
        let s = with_options(saved, &RecordOptions::default(), &sources()).unwrap();
        assert_eq!(s.screen_source, Some(ScreenSource::Display { id: "2".into() }));
        assert_eq!(s.camera_id.as_deref(), Some("cam-a"));
    }

    #[test]
    fn options_choose_by_id_or_name() {
        let o = RecordOptions {
            mode: Some(Mode::ScreenOnly),
            display: Some("studio display".into()),
            no_microphone: true,
            countdown: Some(0),
            prompter: Some(false),
            ..Default::default()
        };
        let mut saved = Settings::default();
        saved.prompter.enabled = true;
        let s = with_options(saved, &o, &sources()).unwrap();
        assert_eq!(s.mode, RecordingMode::ScreenOnly);
        assert_eq!(s.screen_source, Some(ScreenSource::Display { id: "2".into() }));
        assert!(!s.microphone_enabled);
        assert_eq!(s.countdown_seconds, 0);
        assert!(!s.prompter.enabled);

        let o = RecordOptions { window: Some("w9".into()), camera: Some("Desk Camera".into()), ..Default::default() };
        let s = with_options(Settings::default(), &o, &sources()).unwrap();
        assert_eq!(s.screen_source, Some(ScreenSource::Window { id: "w9".into() }));
        assert_eq!(s.camera_id.as_deref(), Some("cam-a"));
    }

    #[test]
    fn unknown_sources_are_errors() {
        for o in [
            RecordOptions { display: Some("9".into()), ..Default::default() },
            RecordOptions { window: Some("nope".into()), ..Default::default() },
            RecordOptions { camera: Some("nope".into()), ..Default::default() },
            RecordOptions { microphone: Some("nope".into()), ..Default::default() },
        ] {
            assert_eq!(with_options(Settings::default(), &o, &sources()).unwrap_err().code, "sourceNotFound");
        }
    }

    #[test]
    fn tokens_compare_whole() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd"));
        assert!(!same("abc", "abcd"));
    }
}
