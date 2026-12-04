//! Tandem helper protocol, version 1.
//!
//! This crate is the **porting contract**. A platform capture helper (macOS: Swift,
//! Windows/Linux: future) is a separate executable that the Tandem core spawns and talks to
//! over its stdin/stdout using JSON Lines:
//!
//! * core → helper: [`RequestEnvelope`] `{"id":1,"method":"listSources","params":{}}`
//! * helper → core: [`ResponseEnvelope`] `{"id":1,"result":{..}}` or `{"id":1,"error":{..}}`
//! * helper → core: [`EventEnvelope`] `{"event":"micLevel","data":{..}}`
//!
//! The helper writes human-readable logs to stderr only. All timestamps are integer
//! nanoseconds ([`TIME_BASE`]). All geometry sent to renderers is normalized to `0..=1`.
//!
//! See `docs/PROTOCOL.md` for behavioural requirements and `docs/PORTING.md` for a checklist.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub mod render;
pub use render::*;

/// Bumped on any incompatible change. The core refuses helpers with a different major value.
pub const PROTOCOL_VERSION: u32 = 1;
/// Ticks per second for every `*_nanos` field.
pub const TIME_BASE: i64 = 1_000_000_000;

// ───────────────────────────── Envelopes ─────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub id: u64,
    #[serde(flatten)]
    pub request: Request,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResponseEnvelope {
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<HelperError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventEnvelope {
    #[serde(flatten)]
    pub event: Event,
}

/// Any line the helper may print on stdout.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum HelperLine {
    Response(ResponseEnvelope),
    Event(EventEnvelope),
}

// ───────────────────────────── Requests ─────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Request {
    /// First call. → [`HelloResult`]
    Hello { protocol_version: u32 },
    /// Read permission state without prompting. → [`Permissions`]
    CheckPermissions {},
    /// Trigger the OS prompt if it has never been shown. → [`PermissionRequestResult`]
    RequestPermission { kind: PermissionKind },
    /// Open the OS settings page for this permission. → `{}`
    OpenPermissionSettings { kind: PermissionKind },
    /// Enumerate displays, windows, cameras and microphones. → [`Sources`]
    ListSources {},
    /// Write a PNG still of a screen source to `path`. → [`ThumbnailResult`]
    CaptureThumbnail(ThumbnailParams),
    /// Show (or update) the floating, capture-excluded camera bubble. → `{}`
    ShowCameraPreview(CameraPreviewParams),
    /// Hide the bubble and release the camera if no session uses it. → `{}`
    HideCameraPreview {},
    /// Write a small JPEG of the latest camera frame (opening the camera if needed) for the
    /// setup panel's composition preview. Throttled by the caller (≤ 10/s). The helper closes
    /// a camera opened only for snapshots after a few seconds without requests. → [`ThumbnailResult`]
    CaptureCameraSnapshot(CameraSnapshotParams),
    /// Start emitting [`Event::MicLevel`] for a device outside of a session. → `{}`
    StartMicMeter { device_id: String },
    StopMicMeter {},
    /// Open devices, verify that real frames/samples arrive, allocate writers. → [`PreparedSession`]
    PrepareSession(PrepareSessionParams),
    /// Begin persisting media. Idempotent. → [`SessionClock`]
    StartSession { session_id: String },
    /// Stop persisting; paused material never reaches disk. → [`SessionClock`]
    PauseSession { session_id: String },
    ResumeSession { session_id: String },
    /// Muted microphone audio is replaced by silence *before* it is written. → `{}`
    SetMicrophoneMuted { session_id: String, muted: bool },
    /// Finish all writers; every segment is committed before this returns. → [`StopResult`]
    StopSession { session_id: String },
    /// Discard a prepared-but-not-started session and close devices. → `{}`
    CancelSession { session_id: String },
    /// Render a composite file. Returns immediately; progress arrives as events. → `{}`
    StartExport(ExportParams),
    CancelExport { job_id: String },
    /// Release everything and exit with status 0. → `{}`
    Shutdown {},
}

impl Request {
    pub fn method(&self) -> &'static str {
        match self {
            Request::Hello { .. } => "hello",
            Request::CheckPermissions {} => "checkPermissions",
            Request::RequestPermission { .. } => "requestPermission",
            Request::OpenPermissionSettings { .. } => "openPermissionSettings",
            Request::ListSources {} => "listSources",
            Request::CaptureThumbnail(_) => "captureThumbnail",
            Request::ShowCameraPreview(_) => "showCameraPreview",
            Request::HideCameraPreview {} => "hideCameraPreview",
            Request::CaptureCameraSnapshot(_) => "captureCameraSnapshot",
            Request::StartMicMeter { .. } => "startMicMeter",
            Request::StopMicMeter {} => "stopMicMeter",
            Request::PrepareSession(_) => "prepareSession",
            Request::StartSession { .. } => "startSession",
            Request::PauseSession { .. } => "pauseSession",
            Request::ResumeSession { .. } => "resumeSession",
            Request::SetMicrophoneMuted { .. } => "setMicrophoneMuted",
            Request::StopSession { .. } => "stopSession",
            Request::CancelSession { .. } => "cancelSession",
            Request::StartExport(_) => "startExport",
            Request::CancelExport { .. } => "cancelExport",
            Request::Shutdown {} => "shutdown",
        }
    }
}

// ───────────────────────────── Shared types ─────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HelloResult {
    pub protocol_version: u32,
    /// `macos`, `windows` or `linux`.
    pub platform: String,
    pub helper_version: String,
    pub os_version: String,
    pub capabilities: Capabilities,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Capabilities {
    pub display_capture: bool,
    pub window_capture: bool,
    pub system_audio: bool,
    /// The helper can show a floating camera preview excluded from capture.
    pub camera_bubble: bool,
    /// Own windows can be excluded from display capture.
    pub exclude_own_windows: bool,
    pub hardware_encoder: bool,
    /// Granting screen capture needs an app relaunch before it takes effect.
    pub screen_permission_needs_relaunch: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum PermissionKind {
    Screen,
    Camera,
    Microphone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum PermissionStatus {
    Granted,
    Denied,
    NotDetermined,
    /// Blocked by policy (MDM, parental controls); the user cannot change it.
    Restricted,
    /// The platform does not gate this capability.
    NotRequired,
}

impl PermissionStatus {
    pub fn usable(self) -> bool {
        matches!(self, PermissionStatus::Granted | PermissionStatus::NotRequired)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Permissions {
    pub screen: PermissionStatus,
    pub camera: PermissionStatus,
    pub microphone: PermissionStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PermissionRequestResult {
    pub status: PermissionStatus,
    /// True when the OS recorded consent but this process must restart to use it.
    pub relaunch_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Display {
    pub id: String,
    pub name: String,
    /// Origin in global desktop points, top-left of the main display at (0, 0), y down.
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    /// Logical size (points).
    pub width: u32,
    pub height: u32,
    /// Physical pixel size.
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub is_main: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Window {
    pub id: String,
    pub app_name: String,
    pub title: String,
    /// Origin in global desktop points, like [`Display::x`].
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Sources {
    pub displays: Vec<Display>,
    pub windows: Vec<Window>,
    pub cameras: Vec<Device>,
    pub microphones: Vec<Device>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
#[ts(export)]
pub enum ScreenSource {
    Display { id: String },
    Window { id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ThumbnailParams {
    pub source: ScreenSource,
    pub max_size: u32,
    /// Absolute path of the PNG to write.
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ThumbnailResult {
    pub path: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CameraSnapshotParams {
    pub device_id: String,
    pub max_size: u32,
    /// Absolute path of the JPEG to write (atomically replaced).
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum BubbleShape {
    Circle,
    RoundedSquare,
}

/// Where the floating bubble sits, normalized to the *visible frame* of the display it is on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct BubblePlacement {
    pub display_id: Option<String>,
    /// Centre, normalized `0..=1` of the display (origin top-left).
    pub center_x: f64,
    pub center_y: f64,
    /// Diameter as a fraction of the display's shorter edge.
    pub size: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CameraPreviewParams {
    pub device_id: String,
    pub shape: BubbleShape,
    pub mirrored: bool,
    /// `None` keeps the current position (or a default corner on first show).
    pub placement: Option<BubblePlacement>,
}

// ───────────────────────────── Sessions ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum TrackKind {
    Screen,
    Camera,
    Microphone,
    SystemAudio,
}

impl TrackKind {
    pub const ALL: [TrackKind; 4] =
        [TrackKind::Screen, TrackKind::Camera, TrackKind::Microphone, TrackKind::SystemAudio];

    /// Folder name under `tracks/`.
    pub fn dir_name(self) -> &'static str {
        match self {
            TrackKind::Screen => "screen",
            TrackKind::Camera => "camera",
            TrackKind::Microphone => "microphone",
            TrackKind::SystemAudio => "system",
        }
    }

    pub fn is_video(self) -> bool {
        matches!(self, TrackKind::Screen | TrackKind::Camera)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ScreenCaptureConfig {
    pub source: ScreenSource,
    /// Output is scaled to fit inside this box, keeping aspect ratio.
    pub max_width: u32,
    pub max_height: u32,
    pub fps: u32,
    pub show_cursor: bool,
    pub capture_system_audio: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CameraCaptureConfig {
    pub device_id: String,
    pub max_height: u32,
    pub fps: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MicrophoneCaptureConfig {
    pub device_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PrepareSessionParams {
    pub session_id: String,
    /// Absolute path of the `.tandem` project directory. `tracks/<kind>/` already exist.
    pub project_dir: String,
    pub screen: Option<ScreenCaptureConfig>,
    pub camera: Option<CameraCaptureConfig>,
    pub microphone: Option<MicrophoneCaptureConfig>,
    /// Target segment length. Segments must start with a keyframe.
    pub segment_seconds: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct VideoFormat {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PreparedSession {
    pub screen: Option<VideoFormat>,
    pub camera: Option<VideoFormat>,
    pub microphone: Option<AudioFormat>,
    pub system_audio: Option<AudioFormat>,
    /// Bounds of the captured source in global logical coordinates, used to map the bubble.
    pub screen_frame: Option<Rect>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SessionClock {
    /// Media time persisted so far (pauses excluded).
    #[ts(type = "number")]
    pub active_nanos: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TrackSummary {
    pub kind: TrackKind,
    pub segments: u32,
    #[ts(type = "number")]
    pub duration_nanos: i64,
    /// Offset of this track's first sample from the session origin.
    #[ts(type = "number")]
    pub start_offset_nanos: i64,
    pub dropped_frames: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StopResult {
    #[ts(type = "number")]
    pub active_nanos: i64,
    pub tracks: Vec<TrackSummary>,
}

// ───────────────────────────── Export ─────────────────────────────

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TrackFiles {
    pub screen: Option<String>,
    pub camera: Option<String>,
    pub microphone: Option<String>,
    pub system_audio: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ExportParams {
    pub job_id: String,
    /// Absolute paths of finalized per-track files.
    pub tracks: TrackFiles,
    pub plan: RenderPlan,
    /// Absolute path the helper writes to. The core renames it into place afterwards.
    pub output_path: String,
    pub video_bitrate: u32,
    pub audio_bitrate: u32,
}

// ───────────────────────────── Events ─────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "event", content = "data", rename_all = "camelCase", rename_all_fields = "camelCase")]
#[ts(export)]
pub enum Event {
    /// A segment file is complete, fsynced and renamed to its final name.
    SegmentCommitted(SegmentCommitted),
    /// ~15 Hz while a meter or session is active.
    MicLevel { peak_db: f32, rms_db: f32 },
    /// The user finished dragging or resizing the bubble.
    CameraPreviewMoved { placement: BubblePlacement },
    /// A device or source disappeared. The helper has already paused if required.
    DeviceLost { session_id: Option<String>, track: TrackKind, reason: String },
    CaptureWarning { session_id: Option<String>, code: String, message: String },
    /// The session cannot continue; committed segments remain valid.
    SessionFailed { session_id: String, error: HelperError },
    ExportProgress { job_id: String, fraction: f64 },
    ExportFinished { job_id: String, error: Option<HelperError> },
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SegmentCommitted {
    pub session_id: String,
    pub track: TrackKind,
    /// `None` for the initialization segment (`init.mp4`).
    pub index: Option<u32>,
    /// Path relative to the project directory.
    pub file: String,
    #[ts(type = "number")]
    pub start_nanos: i64,
    #[ts(type = "number")]
    pub duration_nanos: i64,
    #[ts(type = "number")]
    pub bytes: u64,
}

// ───────────────────────────── Errors ─────────────────────────────

/// Stable, machine-readable failure. `code` values are listed in `docs/PROTOCOL.md`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HelperError {
    pub code: String,
    pub message: String,
    pub recoverable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
}

impl HelperError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into(), recoverable: true, action: None }
    }
}

impl std::fmt::Display for HelperError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for HelperError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_wire_shape() {
        let env = RequestEnvelope { id: 7, request: Request::ListSources {} };
        assert_eq!(
            serde_json::to_string(&env).unwrap(),
            r#"{"id":7,"method":"listSources","params":{}}"#
        );
        let env = RequestEnvelope {
            id: 8,
            request: Request::SetMicrophoneMuted { session_id: "s".into(), muted: true },
        };
        assert_eq!(
            serde_json::to_string(&env).unwrap(),
            r#"{"id":8,"method":"setMicrophoneMuted","params":{"sessionId":"s","muted":true}}"#
        );
    }

    #[test]
    fn helper_lines_parse() {
        let r: HelperLine = serde_json::from_str(r#"{"id":1,"result":{"a":1}}"#).unwrap();
        assert!(matches!(r, HelperLine::Response(ResponseEnvelope { id: 1, .. })));
        let e: HelperLine =
            serde_json::from_str(r#"{"event":"micLevel","data":{"peakDb":-3.0,"rmsDb":-12.0}}"#)
                .unwrap();
        assert!(matches!(e, HelperLine::Event(EventEnvelope { event: Event::MicLevel { .. } })));
    }

    #[test]
    fn method_names_match_serde() {
        let req = Request::PauseSession { session_id: "x".into() };
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["method"], req.method());
    }
}
