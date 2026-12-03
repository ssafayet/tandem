//! `.tandem` project packages: manifest, edits, journal, track finalization and recovery.
//!
//! ```text
//! 2026-12-04 10.15.03.tandem/
//!   project.json      manifest (atomic, with project.json.bak)
//!   edits.json        trim, composition events, gains (atomic, with .bak)
//!   journal.jsonl     append-only durable checkpoints
//!   ink.json          strokes drawn while recording (atomic, with .bak; rebuilt from the journal)
//!   tracks/<kind>/    init.mp4 + seg-00000.m4s… while recording; <kind>.mp4 once finalized
//!   thumbnails/  exports/
//! ```

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, Utc};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tandem_protocol::{clear_ink, AudioMix, InkStroke, TrackKind, TIME_BASE};
use ts_rs::TS;
use uuid::Uuid;

use crate::layout::{CanvasSize, Composition, CompositionEvent, Trim};

pub const PROJECT_EXTENSION: &str = "tandem";
pub const SCHEMA_VERSION: u32 = 1;
pub const MANIFEST: &str = "project.json";
pub const EDITS: &str = "edits.json";
pub const JOURNAL: &str = "journal.jsonl";
pub const INK: &str = "ink.json";

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("file error at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("{path} is not valid: {source}")]
    Json { path: PathBuf, source: serde_json::Error },
    #[error("this project was made by a newer Tandem (schema {found}); open it read-only or update Tandem")]
    NewerSchema { found: u32 },
    #[error("not a Tandem project: {0}")]
    NotAProject(PathBuf),
}

pub type Result<T> = std::result::Result<T, ProjectError>;

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> ProjectError + '_ {
    move |source| ProjectError::Io { path: path.to_path_buf(), source }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ProjectState {
    /// A session is (or was, if the app died) writing to this project.
    Recording,
    /// Finalized normally.
    Ready,
    /// Recovered after an interruption; the tail may be missing.
    Recovered,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct VideoInfo {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AudioInfo {
    pub name: String,
    pub sample_rate: u32,
    pub channels: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SourceInfo {
    pub screen: Option<VideoInfo>,
    pub camera: Option<VideoInfo>,
    pub microphone: Option<AudioInfo>,
    pub system_audio: Option<AudioInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TrackRecord {
    pub kind: TrackKind,
    /// Finalized file relative to the project, e.g. `tracks/screen/screen.mp4`.
    pub file: Option<String>,
    pub segments: u32,
    #[ts(type = "number")]
    pub duration_nanos: i64,
    #[ts(type = "number")]
    pub start_offset_nanos: i64,
    pub dropped_frames: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ExportRecord {
    pub id: String,
    pub path: String,
    #[ts(type = "string")]
    pub created_at: DateTime<Utc>,
    pub width: u32,
    pub height: u32,
    #[ts(type = "number")]
    pub duration_nanos: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Manifest {
    pub schema_version: u32,
    pub id: String,
    pub title: String,
    #[ts(type = "string")]
    pub created_at: DateTime<Utc>,
    #[ts(type = "number")]
    pub time_base: i64,
    pub compositor_version: u32,
    pub app_version: String,
    pub session_id: String,
    pub state: ProjectState,
    pub canvas: CanvasSize,
    pub sources: SourceInfo,
    pub tracks: Vec<TrackRecord>,
    #[ts(type = "number")]
    pub duration_nanos: i64,
    /// `[active time at pause, wall duration]` pairs; informational.
    #[ts(type = "Array<[number, number]>")]
    pub pauses: Vec<(i64, i64)>,
    /// Set after crash recovery, explaining what may be missing.
    pub recovery_note: Option<String>,
    pub exports: Vec<ExportRecord>,
}

impl Manifest {
    pub fn new(title: String, app_version: &str, canvas: CanvasSize) -> Self {
        Manifest {
            schema_version: SCHEMA_VERSION,
            id: Uuid::new_v4().to_string(),
            title,
            created_at: Utc::now(),
            time_base: TIME_BASE,
            compositor_version: crate::layout::COMPOSITOR_VERSION,
            app_version: app_version.to_string(),
            session_id: Uuid::new_v4().to_string(),
            state: ProjectState::Recording,
            canvas,
            sources: SourceInfo::default(),
            tracks: Vec::new(),
            duration_nanos: 0,
            pauses: Vec::new(),
            recovery_note: None,
            exports: Vec::new(),
        }
    }

    pub fn track(&self, kind: TrackKind) -> Option<&TrackRecord> {
        self.tracks.iter().find(|t| t.kind == kind)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Edits {
    pub schema_version: u32,
    pub trim: Option<Trim>,
    /// Composition used when no event applies.
    pub base: Composition,
    /// Timestamped changes recorded live or made in review, sorted by time.
    pub events: Vec<CompositionEvent>,
    pub audio: AudioMix,
    /// Which drawings to keep. Strokes themselves are recorded data, kept in `ink.json`.
    #[serde(default)]
    pub ink: InkEdits,
    /// Increments on every save; exports record which revision they rendered.
    pub revision: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct InkEdits {
    /// Hide every drawing in review and export.
    pub hidden: bool,
    /// Ids of strokes removed in review.
    pub removed: Vec<String>,
}

impl InkEdits {
    /// The strokes that should be drawn.
    pub fn visible(&self, strokes: &[InkStroke]) -> Vec<InkStroke> {
        if self.hidden {
            return Vec::new();
        }
        strokes.iter().filter(|k| !self.removed.contains(&k.id)).cloned().collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InkFile {
    schema_version: u32,
    strokes: Vec<InkStroke>,
}

impl Edits {
    pub fn new(base: Composition) -> Self {
        Edits {
            schema_version: SCHEMA_VERSION,
            trim: None,
            base,
            events: vec![CompositionEvent { at_nanos: 0, composition: base }],
            audio: AudioMix { microphone_gain: 1.0, system_audio_gain: 1.0 },
            ink: InkEdits::default(),
            revision: 0,
        }
    }

    /// Replace all events with a single composition ("Apply layout to whole video").
    pub fn apply_to_whole(&mut self, comp: Composition) {
        self.base = comp;
        self.events = vec![CompositionEvent { at_nanos: 0, composition: comp }];
    }
}

/// One line of `journal.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum JournalEntry {
    SessionStarted { at: DateTime<Utc> },
    Segment { track: TrackKind, index: Option<u32>, file: String, start_nanos: i64, duration_nanos: i64 },
    Paused { active_nanos: i64 },
    Resumed { active_nanos: i64 },
    Composition(CompositionEvent),
    Ink(InkStroke),
    /// Everything drawn so far was cleared from the screen at this active time.
    InkCleared { at_nanos: i64 },
    Stopped { active_nanos: i64 },
    Finalized,
}

pub struct Project {
    pub dir: PathBuf,
}

impl Project {
    pub fn open(dir: impl Into<PathBuf>) -> Result<Project> {
        let dir = dir.into();
        if !dir.join(MANIFEST).exists() && !dir.join(format!("{MANIFEST}.bak")).exists() {
            return Err(ProjectError::NotAProject(dir));
        }
        Ok(Project { dir })
    }

    /// Create a new project directory with a date-time name inside `root`.
    pub fn create(root: &Path, manifest: &Manifest, edits: &Edits) -> Result<Project> {
        fs::create_dir_all(root).map_err(io_err(root))?;
        let stamp = manifest.created_at.with_timezone(&Local).format("%Y-%m-%d %H.%M.%S");
        let mut dir = root.join(format!("Tandem {stamp}.{PROJECT_EXTENSION}"));
        let mut n = 2;
        while dir.exists() {
            dir = root.join(format!("Tandem {stamp} ({n}).{PROJECT_EXTENSION}"));
            n += 1;
        }
        for sub in ["thumbnails", "exports"] {
            fs::create_dir_all(dir.join(sub)).map_err(io_err(&dir))?;
        }
        for kind in TrackKind::ALL {
            let p = dir.join("tracks").join(kind.dir_name());
            fs::create_dir_all(&p).map_err(io_err(&p))?;
        }
        let project = Project { dir };
        project.write_manifest(manifest)?;
        project.write_edits(edits)?;
        Ok(project)
    }

    pub fn manifest(&self) -> Result<Manifest> {
        let m: Manifest = read_json_with_backup(&self.dir.join(MANIFEST))?;
        if m.schema_version > SCHEMA_VERSION {
            return Err(ProjectError::NewerSchema { found: m.schema_version });
        }
        Ok(m)
    }

    pub fn write_manifest(&self, m: &Manifest) -> Result<()> {
        write_json_atomic(&self.dir.join(MANIFEST), m)
    }

    pub fn edits(&self) -> Result<Edits> {
        read_json_with_backup(&self.dir.join(EDITS))
    }

    pub fn write_edits(&self, e: &Edits) -> Result<()> {
        write_json_atomic(&self.dir.join(EDITS), e)
    }

    /// Strokes drawn while recording: `ink.json`, or the journal if the session never
    /// finished writing it.
    pub fn ink(&self) -> Vec<InkStroke> {
        let path = self.dir.join(INK);
        if path.exists() || path.with_extension("json.bak").exists() {
            if let Ok(f) = read_json_with_backup::<InkFile>(&path) {
                return f.strokes;
            }
        }
        // Replay in order so each clear applies to what was on screen at that moment.
        let mut strokes = Vec::new();
        for e in self.journal() {
            match e {
                JournalEntry::Ink(k) => strokes.push(k),
                JournalEntry::InkCleared { at_nanos } => clear_ink(&mut strokes, at_nanos),
                _ => {}
            }
        }
        strokes
    }

    pub fn write_ink(&self, strokes: &[InkStroke]) -> Result<()> {
        let mut strokes = strokes.to_vec();
        strokes.sort_by_key(|k| k.start_nanos());
        write_json_atomic(&self.dir.join(INK), &InkFile { schema_version: SCHEMA_VERSION, strokes })
    }

    pub fn track_dir(&self, kind: TrackKind) -> PathBuf {
        self.dir.join("tracks").join(kind.dir_name())
    }

    pub fn final_track_rel(kind: TrackKind) -> String {
        format!("tracks/{0}/{0}.mp4", kind.dir_name())
    }

    pub fn append_journal(&self, entry: &JournalEntry) -> Result<()> {
        let path = self.dir.join(JOURNAL);
        let mut f = OpenOptions::new().create(true).append(true).open(&path).map_err(io_err(&path))?;
        let mut line = serde_json::to_vec(entry).expect("journal entries serialize");
        line.push(b'\n');
        f.write_all(&line).map_err(io_err(&path))?;
        f.sync_data().map_err(io_err(&path))
    }

    /// Read the journal, skipping a torn final line.
    pub fn journal(&self) -> Vec<JournalEntry> {
        let Ok(text) = fs::read_to_string(self.dir.join(JOURNAL)) else { return Vec::new() };
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    /// Concatenate `init.mp4` + committed segments into `<kind>.mp4`, then remove the pieces.
    ///
    /// Returns the number of segments joined, or `None` when the track has no media.
    /// Idempotent: an already-finalized track is left alone.
    pub fn finalize_track(&self, kind: TrackKind) -> Result<Option<u32>> {
        let dir = self.track_dir(kind);
        let final_path = self.dir.join(Self::final_track_rel(kind));
        let segments = committed_segments(&dir)?;
        let init = dir.join("init.mp4");
        if final_path.exists() && segments.is_empty() {
            return Ok(Some(0));
        }
        if !init.exists() || segments.is_empty() {
            return Ok(None);
        }
        let part = final_path.with_extension("mp4.part");
        {
            let mut out = File::create(&part).map_err(io_err(&part))?;
            for src in std::iter::once(&init).chain(segments.iter()) {
                let mut f = File::open(src).map_err(io_err(src))?;
                io::copy(&mut f, &mut out).map_err(io_err(&part))?;
            }
            out.sync_all().map_err(io_err(&part))?;
        }
        fs::rename(&part, &final_path).map_err(io_err(&final_path))?;
        sync_dir(&dir);
        for p in std::iter::once(&init).chain(segments.iter()) {
            let _ = fs::remove_file(p);
        }
        Ok(Some(segments.len() as u32))
    }

    /// Bring an interrupted project to a playable state without touching committed media.
    pub fn recover(&self, segment_seconds: u32) -> Result<Manifest> {
        let mut m = self.manifest()?;
        if m.state != ProjectState::Recording {
            return Ok(m);
        }
        let journal = self.journal();
        let mut duration = 0;
        for kind in TrackKind::ALL {
            let dir = self.track_dir(kind);
            // Partial writes never became segments; drop them.
            if let Ok(rd) = fs::read_dir(&dir) {
                for e in rd.flatten() {
                    if e.path().extension().map_or(false, |x| x == "part") {
                        let _ = fs::remove_file(e.path());
                    }
                }
            }
            let Some(count) = self.finalize_track(kind)? else { continue };
            let track_end = journal
                .iter()
                .filter_map(|e| match e {
                    JournalEntry::Segment { track, index: Some(_), start_nanos, duration_nanos, .. }
                        if *track == kind => Some(start_nanos + duration_nanos),
                    _ => None,
                })
                .max()
                .unwrap_or(0);
            duration = duration.max(track_end);
            let rec = TrackRecord {
                kind,
                file: Some(Self::final_track_rel(kind)),
                segments: count,
                duration_nanos: track_end,
                start_offset_nanos: 0,
                dropped_frames: 0,
            };
            match m.tracks.iter_mut().find(|t| t.kind == kind) {
                Some(t) => {
                    t.file = rec.file;
                    t.duration_nanos = t.duration_nanos.max(track_end);
                    t.segments = t.segments.max(count);
                }
                None => m.tracks.push(rec),
            }
        }
        m.duration_nanos = m.duration_nanos.max(duration);
        m.state = ProjectState::Recovered;
        m.recovery_note = Some(format!(
            "Tandem stopped unexpectedly. Everything up to the last {segment_seconds}-second checkpoint was kept; the final few seconds may be missing."
        ));
        // Composition changes made live are kept in the journal; restore them into edits.
        if let Ok(mut edits) = self.edits() {
            let mut events: Vec<CompositionEvent> = journal
                .iter()
                .filter_map(|e| match e {
                    JournalEntry::Composition(c) => Some(c.clone()),
                    _ => None,
                })
                .collect();
            if !events.is_empty() {
                events.sort_by_key(|e| e.at_nanos);
                edits.events.retain(|e| e.at_nanos == 0);
                edits.events.extend(events.into_iter().filter(|e| e.at_nanos > 0));
                self.write_edits(&edits)?;
            }
        }
        // Strokes drawn live are only in the journal until the session finishes.
        if !self.dir.join(INK).exists() {
            let strokes = self.ink();
            if !strokes.is_empty() {
                self.write_ink(&strokes)?;
            }
        }
        self.write_manifest(&m)?;
        Ok(m)
    }
}

/// Segment files with final names (`seg-00000.m4s`), sorted by index.
pub fn committed_segments(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut segs: Vec<(u32, PathBuf)> = match fs::read_dir(dir) {
        Ok(rd) => rd
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let idx = name.strip_prefix("seg-")?.strip_suffix(".m4s")?.parse().ok()?;
                Some((idx, e.path()))
            })
            .collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(ProjectError::Io { path: dir.to_path_buf(), source: e }),
    };
    segs.sort_by_key(|(i, _)| *i);
    // Stop at the first gap: later segments cannot be decoded in order without it.
    let mut out = Vec::new();
    for (expected, (idx, p)) in segs.into_iter().enumerate() {
        if idx as usize != expected {
            break;
        }
        out.push(p);
    }
    Ok(out)
}

/// Write through a temp file + fsync + rename, keeping the previous version as `.bak`.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    let data = serde_json::to_vec_pretty(value).expect("project types serialize");
    {
        let mut f = File::create(&tmp).map_err(io_err(&tmp))?;
        f.write_all(&data).map_err(io_err(&tmp))?;
        f.sync_all().map_err(io_err(&tmp))?;
    }
    if path.exists() {
        let bak = path.with_extension("json.bak");
        fs::copy(path, &bak).map_err(io_err(&bak))?;
    }
    fs::rename(&tmp, path).map_err(io_err(path))?;
    if let Some(parent) = path.parent() {
        sync_dir(parent);
    }
    Ok(())
}

/// Read JSON, falling back to the `.bak` copy if the main file is missing or damaged.
pub fn read_json_with_backup<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let parse = |p: &Path| -> Result<T> {
        let bytes = fs::read(p).map_err(io_err(p))?;
        serde_json::from_slice(&bytes).map_err(|source| ProjectError::Json { path: p.to_path_buf(), source })
    };
    match parse(path) {
        Ok(v) => Ok(v),
        Err(primary) => parse(&path.with_extension("json.bak")).map_err(|_| primary),
    }
}

fn sync_dir(dir: &Path) {
    if let Ok(f) = File::open(dir) {
        let _ = f.sync_all();
    }
}

/// Every `.tandem` directory directly inside `root`, newest first.
pub fn scan_projects(root: &Path) -> Vec<PathBuf> {
    let mut out: Vec<(std::time::SystemTime, PathBuf)> = fs::read_dir(root)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir() && p.extension().map_or(false, |x| x == PROJECT_EXTENSION))
                .map(|p| (fs::metadata(&p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), p))
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out.into_iter().map(|(_, p)| p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_project(root: &Path) -> Project {
        let m = Manifest::new("t".into(), "0.0.0", CanvasSize { width: 1920, height: 1080 });
        Project::create(root, &m, &Edits::new(Composition::default())).unwrap()
    }

    fn write(p: &Path, bytes: &[u8]) {
        fs::write(p, bytes).unwrap();
    }

    #[test]
    fn create_and_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let p = new_project(tmp.path());
        assert!(p.dir.to_string_lossy().ends_with(".tandem"));
        assert!(p.track_dir(TrackKind::SystemAudio).is_dir());
        let mut m = p.manifest().unwrap();
        m.title = "Demo".into();
        p.write_manifest(&m).unwrap();
        assert_eq!(p.manifest().unwrap().title, "Demo");
        assert!(p.dir.join("project.json.bak").exists());
        // Second project in the same second gets a distinct name.
        let q = new_project(tmp.path());
        assert_ne!(p.dir, q.dir);
    }

    #[test]
    fn damaged_manifest_falls_back_to_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let p = new_project(tmp.path());
        let m = p.manifest().unwrap();
        p.write_manifest(&m).unwrap(); // creates .bak
        write(&p.dir.join(MANIFEST), b"{ torn");
        assert_eq!(p.manifest().unwrap().id, m.id);
    }

    #[test]
    fn newer_schema_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let p = new_project(tmp.path());
        let mut m = p.manifest().unwrap();
        m.schema_version = 99;
        p.write_manifest(&m).unwrap();
        assert!(matches!(p.manifest(), Err(ProjectError::NewerSchema { found: 99 })));
    }

    #[test]
    fn finalize_concatenates_in_order_and_stops_at_gap() {
        let tmp = tempfile::tempdir().unwrap();
        let p = new_project(tmp.path());
        let d = p.track_dir(TrackKind::Screen);
        write(&d.join("init.mp4"), b"I");
        write(&d.join("seg-00001.m4s"), b"B");
        write(&d.join("seg-00000.m4s"), b"A");
        write(&d.join("seg-00003.m4s"), b"D"); // gap at 2
        write(&d.join("seg-00004.m4s.part"), b"X");
        assert_eq!(p.finalize_track(TrackKind::Screen).unwrap(), Some(2));
        let out = fs::read(p.dir.join(Project::final_track_rel(TrackKind::Screen))).unwrap();
        assert_eq!(out, b"IAB");
        assert!(!d.join("init.mp4").exists());
        // Idempotent.
        assert_eq!(p.finalize_track(TrackKind::Screen).unwrap(), Some(0));
        assert_eq!(p.finalize_track(TrackKind::Camera).unwrap(), None);
    }

    #[test]
    fn recovery_rebuilds_tracks_and_events() {
        let tmp = tempfile::tempdir().unwrap();
        let p = new_project(tmp.path());
        let d = p.track_dir(TrackKind::Microphone);
        write(&d.join("init.mp4"), b"I");
        write(&d.join("seg-00000.m4s"), b"A");
        write(&d.join("seg-00001.m4s.part"), b"half");
        let s = 1_000_000_000;
        p.append_journal(&JournalEntry::Segment {
            track: TrackKind::Microphone,
            index: Some(0),
            file: "tracks/microphone/seg-00000.m4s".into(),
            start_nanos: 0,
            duration_nanos: 5 * s,
        })
        .unwrap();
        let moved = Composition { camera_visible: false, ..Composition::default() };
        p.append_journal(&JournalEntry::Composition(CompositionEvent { at_nanos: 2 * s, composition: moved }))
            .unwrap();
        let stroke = InkStroke {
            id: "k1".into(),
            tool: tandem_protocol::InkTool::Pen,
            color: "#ff0000".into(),
            width: 0.005,
            points: vec![tandem_protocol::InkPoint { x: 0.5, y: 0.5, t_nanos: 3 * s }],
            persistent: true,
            cleared_nanos: None,
        };
        p.append_journal(&JournalEntry::Ink(stroke.clone())).unwrap();
        p.append_journal(&JournalEntry::InkCleared { at_nanos: 4 * s }).unwrap();
        let stroke = InkStroke { cleared_nanos: Some(4 * s), ..stroke };
        // Torn final journal line.
        let mut f = OpenOptions::new().append(true).open(p.dir.join(JOURNAL)).unwrap();
        f.write_all(b"{\"type\":\"seg").unwrap();

        let m = p.recover(5).unwrap();
        assert_eq!(m.state, ProjectState::Recovered);
        assert_eq!(m.duration_nanos, 5 * s);
        assert!(m.recovery_note.is_some());
        assert!(!d.join("seg-00001.m4s.part").exists());
        assert_eq!(fs::read(p.dir.join("tracks/microphone/microphone.mp4")).unwrap(), b"IA");
        let e = p.edits().unwrap();
        assert_eq!(e.events.len(), 2);
        assert!(!e.events[1].composition.camera_visible);
        assert!(p.dir.join(INK).exists());
        assert_eq!(p.ink(), vec![stroke]);
        // Recovering twice changes nothing.
        assert_eq!(p.recover(5).unwrap().state, ProjectState::Recovered);
    }

    #[test]
    fn old_edits_without_ink_still_load_and_ink_edits_filter() {
        let tmp = tempfile::tempdir().unwrap();
        let p = new_project(tmp.path());
        let mut v = serde_json::to_value(p.edits().unwrap()).unwrap();
        v.as_object_mut().unwrap().remove("ink");
        fs::write(p.dir.join(EDITS), serde_json::to_vec(&v).unwrap()).unwrap();
        let e = p.edits().unwrap();
        assert_eq!(e.ink, InkEdits::default());

        let k = |id: &str| InkStroke {
            id: id.into(),
            tool: tandem_protocol::InkTool::Highlighter,
            color: "#ffffff".into(),
            width: 0.01,
            points: vec![],
            persistent: false,
            cleared_nanos: None,
        };
        let strokes = vec![k("a"), k("b")];
        let only_b = InkEdits { hidden: false, removed: vec!["a".into()] };
        assert_eq!(only_b.visible(&strokes), vec![k("b")]);
        assert!(InkEdits { hidden: true, removed: vec![] }.visible(&strokes).is_empty());
        p.write_ink(&strokes).unwrap();
        assert_eq!(p.ink().len(), 2);
    }
}
