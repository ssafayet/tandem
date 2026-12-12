//! The serialized session controller: one recording at a time, driven by commands, shortcuts
//! and helper events. Platform-neutral: everything native goes through the helper protocol.

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tandem_core::layout::{snap_bubble, CanvasSize, Composition, CompositionEvent, LayoutKind};
use tandem_core::project::{Edits, JournalEntry, Manifest, Project, ProjectState, AudioInfo, TrackRecord, VideoInfo};
use tandem_core::prompter::{self, Script};
use tandem_core::session::{ActiveClock, SessionInput, SessionPhase};
use tandem_protocol::*;
use tauri::Emitter;
use ts_rs::TS;

use crate::error::{AppError, AppResult};
use crate::settings::{DrawMode, RecordingMode, Settings};
use crate::state::AppState;
use crate::windows;

pub const SEGMENT_SECONDS: u32 = 5;

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SessionSnapshot {
    pub phase: SessionPhase,
    pub project_dir: Option<String>,
    /// Recorded time at the moment this snapshot was taken.
    #[ts(type = "number")]
    pub active_nanos: i64,
    pub countdown: Option<u32>,
    pub mic_muted: bool,
    pub has_camera: bool,
    pub has_microphone: bool,
    pub composition: Composition,
    /// Drawing over the screen is possible in this session.
    pub can_draw: bool,
    /// The ink overlay has the mouse.
    pub drawing: bool,
    /// Locked drawings are on screen and can be cleared.
    pub can_clear: bool,
    /// This session has a script to prompt from (see `prompter_script`).
    pub has_prompter: bool,
    pub prompter_visible: bool,
    /// Added to recorded time to get the script's time: moved by next/previous line.
    #[ts(type = "number")]
    pub prompter_offset_nanos: i64,
    pub warning: Option<String>,
    pub error: Option<AppError>,
}

/// A rectangle in desktop points (top-left origin, y down).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PointRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Where the recorded area sits inside the ink overlay, in the overlay's own points.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct InkLayout {
    pub target: PointRect,
    /// True when a single window is recorded (drawing outside it is not kept).
    pub window: bool,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct InkPointInput {
    /// Normalized to the recorded area.
    pub x: f64,
    pub y: f64,
    /// Milliseconds on the overlay's clock; only differences matter.
    pub ms: f64,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct InkStrokeInput {
    pub tool: InkTool,
    pub color: String,
    /// Fraction of the recorded area's height.
    pub width: f64,
    pub points: Vec<InkPointInput>,
}

/// The script this session prompts from, fixed when recording starts so editing it in the
/// recorder mid-take changes nothing on screen.
struct Prompter {
    script: Script,
    offset_nanos: i64,
    visible: bool,
}

/// The ink overlay and the recorded area, in desktop points.
#[derive(Debug, Clone, Copy)]
struct InkTarget {
    overlay: PointRect,
    target: PointRect,
    window: bool,
}

struct Active {
    project: Project,
    manifest: Manifest,
    edits: Edits,
    clock: ActiveClock,
    composition: Composition,
    canvas: CanvasSize,
    mic_muted: bool,
    has_camera: bool,
    has_mic: bool,
    countdown_task: Option<tokio::task::JoinHandle<()>>,
    ink: Vec<InkStroke>,
    ink_target: Option<InkTarget>,
    prompter: Option<Prompter>,
    /// The settings this recording started with: the app's own, or those with a CLI
    /// recording's overrides applied (see control.rs). Never saved.
    settings: Settings,
}

pub struct SessionController {
    phase: SessionPhase,
    drawing: bool,
    active: Option<Active>,
    countdown: Option<u32>,
    warning: Option<String>,
    error: Option<AppError>,
    last_project: Option<PathBuf>,
}

impl Default for SessionController {
    fn default() -> Self {
        SessionController { phase: SessionPhase::Idle, drawing: false, active: None, countdown: None, warning: None, error: None, last_project: None }
    }
}

impl SessionController {
    fn go(&mut self, input: SessionInput) -> AppResult<()> {
        self.phase = self
            .phase
            .next(input)
            .map_err(|e| AppError::new("sessionState", e.to_string()))?;
        Ok(())
    }

    pub fn phase(&self) -> SessionPhase {
        self.phase
    }

    pub fn snapshot(&self, now: i64, settings: &Settings) -> SessionSnapshot {
        let a = self.active.as_ref();
        SessionSnapshot {
            phase: self.phase,
            project_dir: a
                .map(|a| a.project.dir.clone())
                .or_else(|| self.last_project.clone())
                .map(|p| p.to_string_lossy().into_owned()),
            active_nanos: a.map_or(0, |a| a.clock.active(now)),
            countdown: self.countdown,
            mic_muted: a.map_or(false, |a| a.mic_muted),
            has_camera: a.map_or(settings.mode != RecordingMode::ScreenOnly, |a| a.has_camera),
            has_microphone: a.map_or(settings.microphone_enabled, |a| a.has_mic),
            composition: a.map_or(settings.composition, |a| a.composition),
            can_draw: a.map_or(false, |a| a.ink_target.is_some()),
            drawing: self.drawing,
            can_clear: a.map_or(false, |a| a.ink.iter().any(|k| k.persistent && k.cleared_nanos.is_none())),
            has_prompter: a.map_or(false, |a| a.prompter.is_some()),
            prompter_visible: a.and_then(|a| a.prompter.as_ref()).map_or(false, |p| p.visible),
            prompter_offset_nanos: a.and_then(|a| a.prompter.as_ref()).map_or(0, |p| p.offset_nanos),
            warning: self.warning.clone(),
            error: self.error.clone(),
        }
    }

    /// Record a composition change on the live timeline (journal first, then edits).
    fn push_composition(&mut self, now: i64, comp: Composition) {
        let Some(a) = self.active.as_mut() else { return };
        let comp = comp.normalized(a.canvas.aspect());
        a.composition = comp;
        if self.phase.is_capturing() {
            let ev = CompositionEvent { at_nanos: a.clock.active(now), composition: comp };
            let _ = a.project.append_journal(&JournalEntry::Composition(ev.clone()));
            // Several changes at the same instant collapse into the last one.
            if a.edits.events.last().map_or(false, |l| l.at_nanos == ev.at_nanos) {
                a.edits.events.pop();
            }
            a.edits.events.push(ev);
        } else {
            a.edits.apply_to_whole(comp);
        }
    }
}

pub async fn emit(state: &AppState) {
    let snap = {
        let s = state.session.lock().await;
        s.snapshot(state.now(), &state.settings())
    };
    crate::tray::refresh(&state.app, snap.phase);
    let _ = state.app.emit("session", &snap);
    let _ = state.session_updates.send(snap);
}

fn even_canvas(settings: &Settings, aspect: f64) -> CanvasSize {
    CanvasSize::fit(aspect, settings.max_long_edge, settings.max_short_edge)
}

/// Full start with the app's settings: validate → create project → prepare helper →
/// countdown → record.
pub async fn start(state: &Arc<AppState>) -> AppResult<()> {
    start_with(state, state.settings()).await
}

/// Start with settings that apply to this recording only (nothing is saved).
pub async fn start_with(state: &Arc<AppState>, settings: Settings) -> AppResult<()> {
    {
        let mut s = state.session.lock().await;
        if s.phase.is_active() {
            return Ok(()); // duplicate request: keep current state
        }
        s.go(SessionInput::Prepare)?;
        s.error = None;
        s.warning = None;
    }
    emit(state).await;
    match prepare(state, &settings).await {
        Ok(()) => {
            emit(state).await;
            Ok(())
        }
        Err(e) => {
            let mut s = state.session.lock().await;
            if let Some(a) = s.active.take() {
                // Nothing was recorded yet: remove the empty project.
                let _ = std::fs::remove_dir_all(&a.project.dir);
            }
            s.phase = SessionPhase::Idle;
            s.countdown = None;
            s.error = Some(e.clone());
            drop(s);
            emit(state).await;
            windows::show_main(&state.app, None);
            Err(e)
        }
    }
}

async fn prepare(state: &Arc<AppState>, settings: &Settings) -> AppResult<()> {
    let helper = state.helper().await?;
    let use_screen = settings.mode != RecordingMode::CameraOnly;
    let use_camera = settings.mode != RecordingMode::ScreenOnly;

    let screen = if use_screen {
        let source = settings
            .screen_source
            .clone()
            .ok_or_else(|| AppError::new("noSource", "Choose a screen or window to record.").with_action("chooseSource"))?;
        Some(ScreenCaptureConfig {
            source,
            max_width: settings.max_long_edge,
            max_height: settings.max_short_edge,
            fps: settings.fps,
            show_cursor: settings.show_cursor,
            capture_system_audio: settings.system_audio,
        })
    } else {
        None
    };
    let camera = if use_camera {
        let id = settings
            .camera_id
            .clone()
            .ok_or_else(|| AppError::new("noCamera", "Choose a camera, or switch to Screen only.").with_action("chooseCamera"))?;
        Some(CameraCaptureConfig { device_id: id, max_height: 720, fps: 30 })
    } else {
        None
    };
    let microphone = if settings.microphone_enabled {
        let id = settings
            .microphone_id
            .clone()
            .ok_or_else(|| AppError::new("noMicrophone", "Choose a microphone or turn it off.").with_action("chooseMicrophone"))?;
        Some(MicrophoneCaptureConfig { device_id: id })
    } else {
        None
    };

    let root = settings.recordings_dir();
    std::fs::create_dir_all(&root).map_err(|e| {
        AppError::new("destinationUnavailable", format!("Cannot use {}: {e}", root.display())).with_action("chooseFolder")
    })?;
    let mut manifest = Manifest::new(
        chrono::Local::now().format("Recording %Y-%m-%d %H.%M").to_string(),
        env!("CARGO_PKG_VERSION"),
        CanvasSize { width: 1920, height: 1080 },
    );
    let edits = Edits::new(settings.composition);
    let project = Project::create(&root, &manifest, &edits)?;
    let session_id = manifest.session_id.clone();

    // A script that cannot be read never blocks a recording; the toolbar says why it is missing.
    let (script, script_warning) = if settings.prompter.enabled && !settings.prompter.script.trim().is_empty() {
        match prompter::parse(&settings.prompter.script, settings.prompter.wpm) {
            Ok(script) => (Some(script), None),
            Err(e) => (None, Some(format!("The teleprompter is off for this recording. {e}"))),
        }
    } else {
        (None, None)
    };

    {
        let mut s = state.session.lock().await;
        if script_warning.is_some() {
            s.warning = script_warning;
        }
        s.active = Some(Active {
            project: Project { dir: project.dir.clone() },
            manifest: manifest.clone(),
            edits: edits.clone(),
            clock: ActiveClock::default(),
            composition: settings.composition,
            canvas: manifest.canvas,
            mic_muted: false,
            has_camera: camera.is_some(),
            has_mic: microphone.is_some(),
            countdown_task: None,
            ink: Vec::new(),
            ink_target: None,
            prompter: script.map(|script| Prompter { script, offset_nanos: 0, visible: true }),
            settings: settings.clone(),
        });
    }

    let prepared: PreparedSession = helper
        .call(Request::PrepareSession(PrepareSessionParams {
            session_id: session_id.clone(),
            project_dir: project.dir.to_string_lossy().into_owned(),
            screen: screen.clone(),
            camera: camera.clone(),
            microphone: microphone.clone(),
            segment_seconds: SEGMENT_SECONDS,
        }))
        .await?;

    // The output keeps the source's aspect ratio for the whole recording.
    let aspect = prepared
        .screen
        .as_ref()
        .or(prepared.camera.as_ref())
        .map(|f| f.width as f64 / f.height.max(1) as f64)
        .unwrap_or(16.0 / 9.0);
    let canvas = even_canvas(settings, aspect);
    manifest.canvas = canvas;
    let video = |f: &Option<VideoFormat>, name: String| {
        f.as_ref().map(|f| VideoInfo { name, width: f.width, height: f.height, fps: f.fps })
    };
    let sources = state.displays.lock().unwrap().clone();
    let screen_name = match screen.as_ref().map(|s| &s.source) {
        Some(ScreenSource::Display { id }) => sources.iter().find(|d| &d.id == id).map(|d| d.name.clone()).unwrap_or("Display".into()),
        Some(ScreenSource::Window { .. }) => "Window".into(),
        None => String::new(),
    };
    manifest.sources.screen = video(&prepared.screen, screen_name);
    manifest.sources.camera = video(&prepared.camera, "Camera".into());
    manifest.sources.microphone = prepared.microphone.as_ref().map(|a| AudioInfo { name: "Microphone".into(), sample_rate: a.sample_rate, channels: a.channels });
    manifest.sources.system_audio = prepared.system_audio.as_ref().map(|a| AudioInfo { name: "System audio".into(), sample_rate: a.sample_rate, channels: a.channels });
    let composition = settings.composition.normalized(canvas.aspect());

    {
        let mut s = state.session.lock().await;
        let a = s.active.as_mut().expect("active session");
        a.canvas = canvas;
        a.composition = composition;
        a.edits = Edits::new(composition);
        a.manifest = manifest.clone();
        a.project.write_manifest(&manifest)?;
        a.project.write_edits(&a.edits)?;
        s.go(SessionInput::Prepared)?;
        s.countdown = Some(settings.countdown_seconds);
    }

    // The bubble follows the recording's coordinate space; keep it in sync with the layout.
    // Camera-only keeps the bubble as a self-view (there is no screen track to leak into).
    let self_view = settings.mode == RecordingMode::CameraOnly;
    if camera.is_some() && (self_view || (composition.layout == LayoutKind::Bubble && composition.camera_visible)) {
        let _ = show_bubble(state, &composition, None).await;
    }
    windows::hide_main(&state.app);
    // The prompter opens with the countdown, so the first line can be read before it ends.
    if state.session.lock().await.active.as_ref().map_or(false, |a| a.prompter.is_some()) {
        show_prompter(state, settings);
    }
    windows::show_countdown(&state.app);

    let st = state.clone();
    let countdown = settings.countdown_seconds.min(10);
    let task = tokio::spawn(async move {
        let mut n = countdown;
        while n > 0 {
            {
                let mut s = st.session.lock().await;
                if s.phase != SessionPhase::Countdown {
                    return;
                }
                s.countdown = Some(n);
            }
            emit(&st).await;
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            n -= 1;
        }
        if let Err(e) = begin(&st).await {
            eprintln!("[tandem] start failed: {e}");
            let _ = abort(&st, Some(e)).await;
        }
    });
    if let Some(a) = state.session.lock().await.active.as_mut() {
        a.countdown_task = Some(task);
    }
    Ok(())
}

/// Countdown finished: start persisting media.
async fn begin(state: &Arc<AppState>) -> AppResult<()> {
    let session_id = {
        let s = state.session.lock().await;
        if s.phase != SessionPhase::Countdown {
            return Ok(());
        }
        s.active.as_ref().map(|a| a.manifest.session_id.clone()).unwrap_or_default()
    };
    let helper = state.helper().await?;
    let _: SessionClock = helper.call(Request::StartSession { session_id }).await?;
    {
        let mut s = state.session.lock().await;
        let now = state.now();
        s.go(SessionInput::CountdownFinished)?;
        s.countdown = None;
        if let Some(a) = s.active.as_mut() {
            a.clock.start(now);
            a.project.append_journal(&JournalEntry::SessionStarted { at: chrono::Utc::now() })?;
            if a.manifest.sources.screen.is_some() {
                a.ink_target = ink_target(state, &a.settings);
            }
        }
    }
    windows::close_countdown(&state.app);
    let target = state.session.lock().await.active.as_ref().and_then(|a| a.ink_target);
    if let Some(t) = target {
        windows::show_ink(&state.app, t.overlay.x, t.overlay.y, t.overlay.w, t.overlay.h);
    }
    windows::show_toolbar(&state.app);
    emit(state).await;
    Ok(())
}

/// Leave a prepared/counting-down session without recording anything.
pub async fn cancel_countdown(state: &Arc<AppState>) -> AppResult<()> {
    let (session_id, dir) = {
        let mut s = state.session.lock().await;
        if !matches!(s.phase, SessionPhase::Countdown | SessionPhase::Preparing) {
            return Ok(());
        }
        s.go(SessionInput::Cancel)?;
        s.countdown = None;
        match s.active.take() {
            Some(a) => {
                if let Some(t) = a.countdown_task {
                    t.abort();
                }
                (a.manifest.session_id, a.project.dir)
            }
            None => return Ok(()),
        }
    };
    if let Ok(h) = state.helper().await {
        let _ = h.call_value(Request::CancelSession { session_id }).await;
    }
    let _ = std::fs::remove_dir_all(dir);
    windows::close_countdown(&state.app);
    close_prompter(state);
    windows::show_main(&state.app, None);
    emit(state).await;
    Ok(())
}

pub async fn pause(state: &Arc<AppState>) -> AppResult<()> {
    let id = {
        let s = state.session.lock().await;
        if s.phase != SessionPhase::Recording {
            return Ok(());
        }
        s.active.as_ref().map(|a| a.manifest.session_id.clone()).unwrap_or_default()
    };
    let clock: SessionClock = state.helper().await?.call(Request::PauseSession { session_id: id }).await?;
    {
        let mut s = state.session.lock().await;
        s.go(SessionInput::Pause)?;
        let now = state.now();
        if let Some(a) = s.active.as_mut() {
            a.clock.pause(now);
            let _ = a.project.append_journal(&JournalEntry::Paused { active_nanos: clock.active_nanos });
        }
    }
    emit(state).await;
    Ok(())
}

pub async fn resume(state: &Arc<AppState>) -> AppResult<()> {
    let id = {
        let s = state.session.lock().await;
        if s.phase != SessionPhase::Paused {
            return Ok(());
        }
        s.active.as_ref().map(|a| a.manifest.session_id.clone()).unwrap_or_default()
    };
    let clock: SessionClock = state.helper().await?.call(Request::ResumeSession { session_id: id }).await?;
    {
        let mut s = state.session.lock().await;
        s.go(SessionInput::Resume)?;
        s.warning = None;
        let now = state.now();
        if let Some(a) = s.active.as_mut() {
            a.clock.resume(now);
            let _ = a.project.append_journal(&JournalEntry::Resumed { active_nanos: clock.active_nanos });
        }
    }
    emit(state).await;
    Ok(())
}

pub async fn toggle_pause(state: &Arc<AppState>) -> AppResult<()> {
    let phase = state.session.lock().await.phase;
    match phase {
        SessionPhase::Recording => pause(state).await,
        SessionPhase::Paused => resume(state).await,
        _ => Ok(()),
    }
}

pub async fn set_mic_muted(state: &Arc<AppState>, muted: bool) -> AppResult<()> {
    let id = {
        let s = state.session.lock().await;
        match s.active.as_ref() {
            Some(a) if a.has_mic && s.phase.is_active() => a.manifest.session_id.clone(),
            _ => return Ok(()),
        }
    };
    let _: serde_json::Value = state.helper().await?.call(Request::SetMicrophoneMuted { session_id: id, muted }).await?;
    if let Some(a) = state.session.lock().await.active.as_mut() {
        a.mic_muted = muted;
    }
    emit(state).await;
    Ok(())
}

pub async fn toggle_mute(state: &Arc<AppState>) -> AppResult<()> {
    let muted = state.session.lock().await.active.as_ref().map_or(false, |a| a.mic_muted);
    set_mic_muted(state, !muted).await
}

/// Change the live composition (layout, bubble, visibility). Recorded as a timed event.
pub async fn set_composition(state: &Arc<AppState>, comp: Composition) -> AppResult<()> {
    let (comp, has_camera) = {
        let mut s = state.session.lock().await;
        let now = state.now();
        if s.active.is_none() {
            drop(s);
            let canvas_aspect = state.display_aspect(None);
            let comp = comp.normalized(canvas_aspect);
            state.update_settings(|st| st.composition = comp);
            emit(state).await;
            return Ok(());
        }
        s.push_composition(now, comp);
        let a = s.active.as_ref().unwrap();
        (a.composition, a.has_camera)
    };
    state.update_settings(|st| {
        // Remember layout preferences, not one-off visibility.
        st.composition = Composition { camera_visible: true, ..comp };
    });
    if has_camera {
        if comp.layout == LayoutKind::Bubble && comp.camera_visible {
            let _ = show_bubble(state, &comp, None).await;
        } else if let Ok(h) = state.helper().await {
            let _ = h.call_value(Request::HideCameraPreview {}).await;
        }
    }
    emit(state).await;
    Ok(())
}

pub async fn toggle_camera(state: &Arc<AppState>) -> AppResult<()> {
    let comp = {
        let s = state.session.lock().await;
        match s.active.as_ref() {
            Some(a) if a.has_camera => a.composition,
            _ => return Ok(()),
        }
    };
    set_composition(state, Composition { camera_visible: !comp.camera_visible, ..comp }).await
}

/// Show the floating bubble at the composition's bubble position.
pub async fn show_bubble(state: &AppState, comp: &Composition, display_id: Option<String>) -> AppResult<()> {
    // The recording's camera while one is in progress; the chosen one otherwise.
    let session_settings = state.session.lock().await.active.as_ref().map(|a| a.settings.clone());
    let settings = session_settings.unwrap_or_else(|| state.settings());
    let Some(device_id) = settings.camera_id.clone() else { return Ok(()) };
    let helper = state.helper().await?;
    let _: serde_json::Value = helper
        .call(Request::ShowCameraPreview(CameraPreviewParams {
            device_id,
            shape: comp.bubble.shape,
            mirrored: settings.mirror_preview,
            placement: Some(BubblePlacement {
                display_id,
                center_x: comp.bubble.center_x,
                center_y: comp.bubble.center_y,
                size: comp.bubble.size,
            }),
        }))
        .await?;
    Ok(())
}

/// The person dropped the bubble: snap it, store it, and move the native bubble to match.
pub async fn on_bubble_moved(state: &Arc<AppState>, placement: BubblePlacement) {
    let (comp, recording) = {
        let mut s = state.session.lock().await;
        let now = state.now();
        match s.active.as_ref() {
            Some(a) => {
                let mut c = a.composition;
                c.bubble.center_x = placement.center_x;
                c.bubble.center_y = placement.center_y;
                c.bubble.size = placement.size;
                c.bubble = snap_bubble(c.bubble.clone(), a.canvas.aspect());
                s.push_composition(now, c);
                (s.active.as_ref().unwrap().composition, true)
            }
            None => {
                let aspect = state.display_aspect(placement.display_id.as_deref());
                let mut c = state.settings().composition;
                c.bubble.center_x = placement.center_x;
                c.bubble.center_y = placement.center_y;
                c.bubble.size = placement.size;
                c.bubble = snap_bubble(c.bubble, aspect);
                (c.normalized(aspect), false)
            }
        }
    };
    state.update_settings(|st| st.composition.bubble = comp.bubble);
    let display = if recording { None } else { placement.display_id };
    let _ = show_bubble(state, &comp, display).await;
    emit(state).await;
}

pub async fn on_segment(state: &Arc<AppState>, seg: SegmentCommitted) {
    let s = state.session.lock().await;
    if let Some(a) = s.active.as_ref() {
        if a.manifest.session_id == seg.session_id {
            let _ = a.project.append_journal(&JournalEntry::Segment {
                track: seg.track,
                index: seg.index,
                file: seg.file,
                start_nanos: seg.start_nanos,
                duration_nanos: seg.duration_nanos,
            });
        }
    }
}

pub async fn on_device_lost(state: &Arc<AppState>, track: TrackKind, reason: String) {
    {
        let mut s = state.session.lock().await;
        let now = state.now();
        if !s.phase.is_capturing() {
            return;
        }
        match track {
            TrackKind::Camera => {
                if let Some(c) = s.active.as_ref().map(|a| a.composition) {
                    s.push_composition(now, Composition { camera_visible: false, ..c });
                }
                s.warning = Some(format!("{reason} The camera is hidden; screen and audio continue."));
            }
            TrackKind::Microphone | TrackKind::Screen => {
                // The helper has already paused capture.
                if s.phase == SessionPhase::Recording {
                    let _ = s.go(SessionInput::Pause);
                    if let Some(a) = s.active.as_mut() {
                        a.clock.pause(now);
                    }
                }
                s.warning = Some(format!("{reason} Recording is paused — resume to continue, or stop to save."));
            }
            TrackKind::SystemAudio => {
                s.warning = Some(reason);
            }
        }
    }
    emit(state).await;
}

/// Stop, finalize tracks and open review. Returns the project directory.
pub async fn stop(state: &Arc<AppState>) -> AppResult<PathBuf> {
    let session_id = {
        let mut s = state.session.lock().await;
        match s.phase {
            SessionPhase::Recording | SessionPhase::Paused => {}
            SessionPhase::Countdown | SessionPhase::Preparing => {
                drop(s);
                cancel_countdown(state).await?;
                return Err(AppError::new("cancelled", "Nothing was recorded."));
            }
            _ => return Err(AppError::new("sessionState", "Nothing is recording.")),
        }
        s.go(SessionInput::Stop)?;
        s.drawing = false;
        s.active.as_ref().map(|a| a.manifest.session_id.clone()).unwrap_or_default()
    };
    emit(state).await;
    windows::close_toolbar(&state.app);
    windows::close_ink(&state.app);
    close_prompter(state);
    let result: AppResult<StopResult> = match state.helper().await {
        Ok(h) => h.call(Request::StopSession { session_id }).await,
        Err(e) => Err(e),
    };
    let dir = finalize(state, result.as_ref().ok()).await?;
    if let Err(e) = result {
        let mut s = state.session.lock().await;
        s.warning = Some(format!("The recording was saved, but finishing reported a problem: {}", e.message));
    }
    emit(state).await;
    windows::show_main(&state.app, Some(&dir));
    Ok(dir)
}

/// Turn the active project's segments into track files and mark it ready (or recovered).
async fn finalize(state: &Arc<AppState>, result: Option<&StopResult>) -> AppResult<PathBuf> {
    let mut active = {
        let mut s = state.session.lock().await;
        s.active.take().ok_or_else(|| AppError::new("sessionState", "No active session."))?
    };
    if let Some(t) = active.countdown_task.take() {
        t.abort();
    }
    let dir = active.project.dir.clone();
    let project = Project { dir: dir.clone() };
    let edits = active.edits.clone();
    let mut manifest = active.manifest.clone();
    let pauses = active.clock.pauses().to_vec();
    let ink = std::mem::take(&mut active.ink);
    let result = result.cloned();
    let outcome = tokio::task::spawn_blocking(move || -> AppResult<Manifest> {
        project.write_edits(&edits)?;
        match result {
            Some(r) => {
                if !ink.is_empty() {
                    project.write_ink(&ink)?;
                }
                let _ = project.append_journal(&JournalEntry::Stopped { active_nanos: r.active_nanos });
                manifest.tracks.clear();
                for t in &r.tracks {
                    let joined = project.finalize_track(t.kind)?;
                    manifest.tracks.push(TrackRecord {
                        kind: t.kind,
                        file: joined.map(|_| Project::final_track_rel(t.kind)),
                        segments: t.segments,
                        duration_nanos: t.duration_nanos,
                        start_offset_nanos: t.start_offset_nanos,
                        dropped_frames: t.dropped_frames,
                    });
                }
                manifest.duration_nanos = r.active_nanos;
                manifest.pauses = pauses;
                manifest.state = ProjectState::Ready;
                project.write_manifest(&manifest)?;
                let _ = project.append_journal(&JournalEntry::Finalized);
                Ok(manifest)
            }
            None => project.recover(SEGMENT_SECONDS).map_err(Into::into),
        }
    })
    .await
    .map_err(|e| AppError::new("internal", e.to_string()))?;

    let mut s = state.session.lock().await;
    match outcome {
        Ok(_) => {
            let _ = s.go(SessionInput::Finalized);
            s.last_project = Some(dir.clone());
            Ok(dir)
        }
        Err(e) => {
            s.phase = SessionPhase::Failed;
            s.error = Some(e.clone());
            Err(e)
        }
    }
}

/// Something went wrong mid-session: keep what was committed.
pub async fn abort(state: &Arc<AppState>, error: Option<AppError>) -> AppResult<()> {
    let phase = state.session.lock().await.phase;
    if matches!(phase, SessionPhase::Countdown | SessionPhase::Preparing) {
        cancel_countdown(state).await?;
    } else if phase.is_capturing() || phase == SessionPhase::Finalizing {
        {
            let mut s = state.session.lock().await;
            let _ = s.go(SessionInput::Fail);
            s.drawing = false;
        }
        windows::close_toolbar(&state.app);
        windows::close_ink(&state.app);
        close_prompter(state);
        let dir = finalize(state, None).await.ok();
        let mut s = state.session.lock().await;
        s.phase = SessionPhase::Failed;
        s.error = error.or(Some(AppError::new("sessionFailed", "Recording stopped unexpectedly. What was captured has been saved.")));
        drop(s);
        windows::show_main(&state.app, dir.as_deref());
    }
    emit(state).await;
    Ok(())
}

/// Called when Completed/Failed is acknowledged by the UI.
pub async fn reset(state: &Arc<AppState>) {
    {
        let mut s = state.session.lock().await;
        if matches!(s.phase, SessionPhase::Completed | SessionPhase::Failed) {
            let _ = s.go(SessionInput::Reset);
        }
        s.error = None;
        s.warning = None;
    }
    emit(state).await;
}

/// Open the prompter at the top of the display being recorded, just under the menu bar: as
/// close to the camera as the screen allows, so your eyes stay near the lens.
fn show_prompter(state: &AppState, settings: &Settings) {
    let display = ink_target(state, settings).map(|t| t.overlay).or_else(|| {
        let d = state.displays.lock().unwrap().iter().find(|d| d.is_main).cloned()?;
        Some(PointRect { x: d.x as f64, y: d.y as f64, w: d.width as f64, h: d.height as f64 })
    });
    windows::show_prompter(&state.app, display, settings.prompter.frame, settings.prompter.font_size() as f64);
}

/// Close the prompter, remembering where it was left for the next recording.
fn close_prompter(state: &AppState) {
    if let Some(frame) = windows::prompter_frame(&state.app) {
        if state.settings().prompter.frame != Some(frame) {
            state.update_settings(|s| s.prompter.frame = Some(frame));
        }
    }
    windows::close_prompter(&state.app);
}

/// The session's script, for the prompter window.
pub async fn prompter_script(state: &Arc<AppState>) -> AppResult<Script> {
    state
        .session
        .lock()
        .await
        .active
        .as_ref()
        .and_then(|a| a.prompter.as_ref())
        .map(|p| p.script.clone())
        .ok_or_else(|| AppError::new("sessionState", "There is no script for this recording."))
}

/// Jump the script to the next line (`step > 0`) or back (`step < 0`). Recording time is not
/// touched: only the script's offset from it moves. Works while paused, to line up a retake.
pub async fn prompter_step(state: &Arc<AppState>, step: i32) -> AppResult<()> {
    {
        let mut s = state.session.lock().await;
        let live = matches!(s.phase, SessionPhase::Countdown | SessionPhase::Recording | SessionPhase::Paused);
        let now = state.now();
        let Some(a) = s.active.as_mut().filter(|_| live) else { return Ok(()) };
        let active = a.clock.active(now);
        let Some(p) = a.prompter.as_mut() else { return Ok(()) };
        let t = (active + p.offset_nanos).max(0);
        let target = if step > 0 {
            prompter::next_start(&p.script.cues, t)
        } else {
            prompter::previous_start(&p.script.cues, t)
        };
        let Some(target) = target else { return Ok(()) };
        p.offset_nanos = target - active;
        if !p.visible {
            p.visible = true;
            windows::set_prompter_visible(&state.app, true);
        }
    }
    emit(state).await;
    Ok(())
}

pub async fn set_prompter_visible(state: &Arc<AppState>, visible: bool) -> AppResult<()> {
    {
        let mut s = state.session.lock().await;
        let Some(p) = s.active.as_mut().and_then(|a| a.prompter.as_mut()) else { return Ok(()) };
        if p.visible == visible {
            return Ok(());
        }
        p.visible = visible;
        windows::set_prompter_visible(&state.app, visible);
    }
    emit(state).await;
    Ok(())
}

/// The display to cover with the ink overlay and the recorded area inside it, from the
/// latest source list. None when the source is unknown (then drawing is not offered).
fn ink_target(state: &AppState, settings: &Settings) -> Option<InkTarget> {
    let rect = |x: i32, y: i32, w: u32, h: u32| PointRect { x: x as f64, y: y as f64, w: w as f64, h: h as f64 };
    let displays = state.displays.lock().unwrap().clone();
    match settings.screen_source.as_ref()? {
        ScreenSource::Display { id } => {
            let d = displays.iter().find(|d| &d.id == id)?;
            let r = rect(d.x, d.y, d.width, d.height);
            Some(InkTarget { overlay: r, target: r, window: false })
        }
        ScreenSource::Window { id } => {
            let w = state.windows.lock().unwrap().iter().find(|w| &w.id == id).cloned()?;
            let target = rect(w.x, w.y, w.width, w.height);
            let (cx, cy) = (target.x + target.w / 2.0, target.y + target.h / 2.0);
            let d = displays
                .iter()
                .find(|d| {
                    let r = rect(d.x, d.y, d.width, d.height);
                    cx >= r.x && cx < r.x + r.w && cy >= r.y && cy < r.y + r.h
                })
                .or_else(|| displays.iter().find(|d| d.is_main))?;
            Some(InkTarget { overlay: rect(d.x, d.y, d.width, d.height), target, window: true })
        }
    }
}

pub async fn ink_layout(state: &Arc<AppState>) -> AppResult<InkLayout> {
    let t = state
        .session
        .lock()
        .await
        .active
        .as_ref()
        .and_then(|a| a.ink_target)
        .ok_or_else(|| AppError::new("sessionState", "Drawing is not available."))?;
    // Measure from where the system actually put the overlay (it may keep clear of the menu bar).
    let (ox, oy) = windows::ink_origin(&state.app).unwrap_or((t.overlay.x, t.overlay.y));
    Ok(InkLayout {
        target: PointRect { x: t.target.x - ox, y: t.target.y - oy, ..t.target },
        window: t.window,
    })
}

pub async fn set_drawing(state: &Arc<AppState>, on: bool) -> AppResult<()> {
    {
        let mut s = state.session.lock().await;
        let available = s.phase.is_capturing() && s.active.as_ref().map_or(false, |a| a.ink_target.is_some());
        let on = on && available;
        if s.drawing == on {
            return Ok(());
        }
        s.drawing = on;
        windows::set_ink_interactive(&state.app, on);
    }
    emit(state).await;
    Ok(())
}

pub async fn toggle_drawing(state: &Arc<AppState>) -> AppResult<()> {
    let on = state.session.lock().await.drawing;
    set_drawing(state, !on).await
}

/// Stamp a finished stroke on the recording timeline and journal it.
///
/// The overlay reports point times on its own clock; only the gaps between them are used.
/// The last point is "now" on the session clock, so the app stays the one authority on time.
pub async fn add_ink_stroke(state: &Arc<AppState>, input: InkStrokeInput) -> AppResult<()> {
    let mut s = state.session.lock().await;
    let now = state.now();
    if !s.phase.is_capturing() {
        return Ok(()); // finished after Stop: nothing to attach it to
    }
    let Some(a) = s.active.as_mut() else { return Ok(()) };
    let persistent = state.settings().draw_mode == DrawMode::Lock;
    let stroke = stamp_stroke(input, a.clock.active(now), uuid::Uuid::new_v4().to_string(), persistent);
    if stroke.points.is_empty() {
        return Ok(());
    }
    a.project.append_journal(&JournalEntry::Ink(stroke.clone()))?;
    a.ink.push(stroke);
    drop(s);
    if persistent {
        emit(state).await; // the toolbar offers Clear
    }
    Ok(())
}

/// Clear every drawing on screen now; they fade out in the video from this moment.
pub async fn clear_ink(state: &Arc<AppState>) -> AppResult<()> {
    {
        let mut s = state.session.lock().await;
        let now = state.now();
        if !s.phase.is_capturing() {
            return Ok(());
        }
        let Some(a) = s.active.as_mut() else { return Ok(()) };
        let at = a.clock.active(now);
        a.project.append_journal(&JournalEntry::InkCleared { at_nanos: at })?;
        tandem_protocol::clear_ink(&mut a.ink, at);
    }
    let _ = state.app.emit("ink-cleared", ());
    emit(state).await;
    Ok(())
}

fn stamp_stroke(input: InkStrokeInput, active_now: i64, id: String, persistent: bool) -> InkStroke {
    let last_ms = input.points.last().map_or(0.0, |p| p.ms);
    let mut prev = 0_i64;
    let points = input
        .points
        .iter()
        .filter(|p| p.x.is_finite() && p.y.is_finite() && p.ms.is_finite())
        .map(|p| {
            let t = (active_now - ((last_ms - p.ms).max(0.0) * 1e6) as i64).max(0).max(prev);
            prev = t;
            InkPoint { x: p.x, y: p.y, t_nanos: t }
        })
        .collect();
    let color = if input.color.len() == 7 && input.color.starts_with('#') && input.color[1..].chars().all(|c| c.is_ascii_hexdigit()) {
        input.color
    } else {
        "#7c5cff".to_string()
    };
    InkStroke { id, tool: input.tool, color, width: input.width.clamp(0.0005, 0.1), points, persistent, cleared_nanos: None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strokes_end_now_on_the_session_clock() {
        let input = InkStrokeInput {
            tool: InkTool::Pen,
            color: "#FF2D55".into(),
            width: 0.004,
            points: vec![
                InkPointInput { x: 0.1, y: 0.1, ms: 1000.0 },
                InkPointInput { x: 0.2, y: 0.2, ms: 1250.0 },
                InkPointInput { x: f64::NAN, y: 0.2, ms: 1300.0 },
                InkPointInput { x: 0.3, y: 0.3, ms: 1500.0 },
            ],
        };
        let k = stamp_stroke(input, 10_000_000_000, "a".into(), false);
        let t: Vec<i64> = k.points.iter().map(|p| p.t_nanos).collect();
        assert_eq!(t, [9_500_000_000, 9_750_000_000, 10_000_000_000]);
        assert_eq!(k.color, "#FF2D55");
    }

    #[test]
    fn stroke_times_never_go_negative_and_bad_colors_are_replaced() {
        let input = InkStrokeInput {
            tool: InkTool::Highlighter,
            color: "red; drop".into(),
            width: 5.0,
            points: vec![InkPointInput { x: 0.0, y: 0.0, ms: 0.0 }, InkPointInput { x: 1.0, y: 1.0, ms: 2000.0 }],
        };
        let k = stamp_stroke(input, 500_000_000, "b".into(), true);
        assert!(k.persistent);
        assert_eq!(k.points[0].t_nanos, 0);
        assert_eq!(k.points[1].t_nanos, 500_000_000);
        assert_eq!(k.color, "#7c5cff");
        assert_eq!(k.width, 0.1);
    }
}
