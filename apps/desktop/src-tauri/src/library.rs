//! Recording list, review edits, render plans and exports.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use tandem_core::layout::{build_render_plan, MediaShape, PlanInput};
use tandem_protocol::InkStroke;
use tandem_core::project::{scan_projects, Edits, ExportRecord, Manifest, Project, ProjectState};
use tandem_protocol::{ExportParams, RenderPlan, Request, TrackFiles, TrackKind};
use tauri::Emitter;
use ts_rs::TS;

use crate::error::{AppError, AppResult};
use crate::state::{AppState, ExportJob};

pub const EXPORT_BACKGROUND: &str = "#0f0d17";

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProjectSummary {
    pub dir: String,
    pub manifest: Manifest,
    /// Needs recovery: was recording when the app stopped.
    pub interrupted: bool,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProjectDetail {
    pub dir: String,
    pub manifest: Manifest,
    pub edits: Edits,
    pub files: TrackFiles,
    pub plan: RenderPlan,
    /// Every stroke drawn while recording, including ones the edits hide or remove.
    pub ink: Vec<InkStroke>,
    pub read_only: bool,
}

pub fn list(state: &AppState) -> Vec<ProjectSummary> {
    let root = state.settings().recordings_dir();
    scan_projects(&root)
        .into_iter()
        .filter_map(|dir| {
            let p = Project::open(&dir).ok()?;
            let manifest = p.manifest().ok()?;
            Some(ProjectSummary {
                dir: dir.to_string_lossy().into_owned(),
                interrupted: manifest.state == ProjectState::Recording,
                manifest,
            })
        })
        .collect()
}

fn track_files(dir: &Path, m: &Manifest) -> TrackFiles {
    let file = |k: TrackKind| {
        m.track(k)
            .and_then(|t| t.file.as_ref())
            .map(|f| dir.join(f))
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().into_owned())
    };
    TrackFiles {
        screen: file(TrackKind::Screen),
        camera: file(TrackKind::Camera),
        microphone: file(TrackKind::Microphone),
        system_audio: file(TrackKind::SystemAudio),
    }
}

pub fn plan_for(m: &Manifest, edits: &Edits, files: &TrackFiles, ink: &[InkStroke]) -> RenderPlan {
    // Ink lives on the screen; without a screen track there is nothing to draw it on.
    let ink = if files.screen.is_some() { edits.ink.visible(ink) } else { Vec::new() };
    let aspect = |v: &Option<tandem_core::project::VideoInfo>| v.as_ref().map(|v| v.width as f64 / v.height.max(1) as f64);
    let media = MediaShape {
        canvas: m.canvas,
        screen_aspect: files.screen.as_ref().and(aspect(&m.sources.screen)),
        camera_aspect: files.camera.as_ref().and(aspect(&m.sources.camera)),
    };
    let fps = m.sources.screen.as_ref().map_or(30, |s| s.fps).max(1);
    build_render_plan(PlanInput {
        media,
        fps,
        background: EXPORT_BACKGROUND,
        source_duration_nanos: m.duration_nanos,
        trim: edits.trim,
        events: &edits.events,
        fallback: edits.base,
        audio: edits.audio.clone(),
        screen_offset_nanos: 0,
        camera_offset_nanos: 0,
        ink: &ink,
    })
}

pub fn detail(dir: &Path) -> AppResult<ProjectDetail> {
    let p = Project::open(dir)?;
    let (manifest, read_only) = match p.manifest() {
        Ok(m) => (m, false),
        Err(e) => return Err(e.into()),
    };
    let edits = p.edits().unwrap_or_else(|_| Edits::new(Default::default()));
    let files = track_files(dir, &manifest);
    let ink = p.ink();
    let plan = plan_for(&manifest, &edits, &files, &ink);
    Ok(ProjectDetail { dir: dir.to_string_lossy().into_owned(), manifest, edits, files, plan, ink, read_only })
}

pub fn save_edits(dir: &Path, mut edits: Edits) -> AppResult<ProjectDetail> {
    let p = Project::open(dir)?;
    let manifest = p.manifest()?;
    let aspect = manifest.canvas.aspect();
    edits.base = edits.base.normalized(aspect);
    for e in &mut edits.events {
        e.composition = e.composition.normalized(aspect);
    }
    edits.events.sort_by_key(|e| e.at_nanos);
    edits.revision = p.edits().map(|e| e.revision + 1).unwrap_or(1);
    p.write_edits(&edits)?;
    detail(dir)
}

pub fn rename(dir: &Path, title: String) -> AppResult<()> {
    let p = Project::open(dir)?;
    let mut m = p.manifest()?;
    let t = title.trim();
    if t.is_empty() {
        return Err(AppError::new("invalidTitle", "A recording needs a name."));
    }
    m.title = t.chars().take(200).collect();
    p.write_manifest(&m)?;
    Ok(())
}

pub fn recover(dir: &Path) -> AppResult<Manifest> {
    Ok(Project::open(dir)?.recover(crate::session::SEGMENT_SECONDS)?)
}

pub(crate) fn safe_file_name(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '-' } else { c })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() { "Tandem recording".into() } else { trimmed.into() }
}

pub(crate) fn unique_path(dir: &Path, stem: &str) -> PathBuf {
    let mut p = dir.join(format!("{stem}.mp4"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{stem} ({n}).mp4"));
        n += 1;
    }
    p
}

/// Start rendering. `destination` is a full file path; when omitted the MP4 goes next to
/// the project in the recordings folder with a unique name.
pub async fn export(state: &Arc<AppState>, dir: PathBuf, destination: Option<PathBuf>) -> AppResult<String> {
    let d = detail(&dir)?;
    if d.files.screen.is_none() && d.files.camera.is_none() {
        return Err(AppError::new("exportFailed", "This recording has no video to export."));
    }
    let final_path = match destination {
        Some(p) => p,
        None => unique_path(dir.parent().unwrap_or(&dir), &safe_file_name(&d.manifest.title)),
    };
    let parent = final_path.parent().ok_or_else(|| AppError::new("destinationUnavailable", "Choose another folder."))?;
    std::fs::create_dir_all(parent)?;
    let job_id = uuid::Uuid::new_v4().to_string();
    // Rendered beside the destination, renamed into place only after it validates.
    let temp_path = parent.join(format!(".tandem-export-{job_id}.mp4"));
    let (w, h) = (d.plan.width, d.plan.height);
    let pixels = (w as u64 * h as u64 * d.plan.fps as u64) as f64;
    state.exports.lock().unwrap().insert(
        job_id.clone(),
        ExportJob {
            project_dir: dir.clone(),
            temp_path: temp_path.clone(),
            final_path: final_path.clone(),
            width: w,
            height: h,
            duration_nanos: d.plan.duration_nanos,
        },
    );
    let req = Request::StartExport(ExportParams {
        job_id: job_id.clone(),
        tracks: d.files,
        plan: d.plan,
        output_path: temp_path.to_string_lossy().into_owned(),
        video_bitrate: (pixels * 0.1) as u32,
        audio_bitrate: 160_000,
    });
    if let Err(e) = state.helper().await?.call_value(req).await {
        state.exports.lock().unwrap().remove(&job_id);
        return Err(e);
    }
    Ok(job_id)
}

pub async fn cancel_export(state: &Arc<AppState>, job_id: String) -> AppResult<()> {
    let _ = state.helper().await?.call_value(Request::CancelExport { job_id }).await?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ExportUpdate {
    pub job_id: String,
    pub project_dir: String,
    pub fraction: f64,
    pub done: bool,
    pub path: Option<String>,
    pub error: Option<AppError>,
}

pub fn on_export_progress(state: &AppState, job_id: String, fraction: f64) {
    let dir = state.exports.lock().unwrap().get(&job_id).map(|j| j.project_dir.to_string_lossy().into_owned());
    if let Some(project_dir) = dir {
        publish(state, ExportUpdate { job_id, project_dir, fraction, done: false, path: None, error: None });
    }
}

pub fn on_export_finished(state: &AppState, job_id: String, error: Option<tandem_protocol::HelperError>) {
    let Some(job) = state.exports.lock().unwrap().remove(&job_id) else { return };
    let mut update = ExportUpdate {
        job_id: job_id.clone(),
        project_dir: job.project_dir.to_string_lossy().into_owned(),
        fraction: 1.0,
        done: true,
        path: None,
        error: error.map(Into::into),
    };
    if update.error.is_none() {
        let valid = std::fs::metadata(&job.temp_path).map(|m| m.len() > 1024).unwrap_or(false);
        if !valid {
            update.error = Some(AppError::new("exportFailed", "The exported file is empty."));
        } else if let Err(e) = std::fs::rename(&job.temp_path, &job.final_path) {
            update.error = Some(AppError::new("exportFailed", format!("Could not save the video: {e}")));
        } else {
            update.path = Some(job.final_path.to_string_lossy().into_owned());
            if let Ok(p) = Project::open(&job.project_dir) {
                if let Ok(mut m) = p.manifest() {
                    m.exports.push(ExportRecord {
                        id: job_id,
                        path: job.final_path.to_string_lossy().into_owned(),
                        created_at: chrono::Utc::now(),
                        width: job.width,
                        height: job.height,
                        duration_nanos: job.duration_nanos,
                    });
                    let _ = p.write_manifest(&m);
                }
            }
        }
    }
    if update.error.is_some() {
        let _ = std::fs::remove_file(&job.temp_path);
    }
    publish(state, update);
}

fn publish(state: &AppState, update: ExportUpdate) {
    let _ = state.app.emit("export", &update);
    let _ = state.export_updates.send(update);
}

pub fn trash(dir: &Path) -> AppResult<()> {
    Project::open(dir)?;
    trash::delete(dir).map_err(|e| AppError::new("fileError", format!("Could not move to Trash: {e}")))
}
