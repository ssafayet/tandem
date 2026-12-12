//! Reads requests from stdin and runs them one at a time, in arrival order.

use std::collections::HashMap;
use std::io::BufRead;
use std::sync::mpsc;
use std::sync::Arc;

use serde::Serialize;
use tandem_protocol::{
    Capabilities, HelloResult, Request, RequestEnvelope, PROTOCOL_VERSION,
};
use windows::Graphics::Capture::GraphicsCaptureSession;
use windows::Win32::Media::timeBeginPeriod;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

use crate::audio::MicMeter;
use crate::bubble::Bubble;
use crate::camera::CameraHub;
use crate::export::ExportJob;
use crate::output::{self, log};
use crate::session::Session;
use crate::util::{self, err, Result};
use crate::{encode, mf, permissions, sources};

const METHODS: &[&str] = &[
    "hello", "checkPermissions", "requestPermission", "openPermissionSettings", "listSources",
    "captureThumbnail", "showCameraPreview", "hideCameraPreview", "captureCameraSnapshot",
    "startMicMeter", "stopMicMeter", "prepareSession", "startSession", "pauseSession",
    "resumeSession", "setMicrophoneMuted", "stopSession", "cancelSession", "startExport",
    "cancelExport", "shutdown",
];

enum Incoming {
    Request(u64, Box<Request>),
    Eof,
}

#[derive(Serialize)]
struct Empty {}

pub fn run() {
    unsafe {
        // Physical pixels everywhere inside the helper; converted to points only on output.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // 1 ms timer resolution keeps frame pacing even.
        timeBeginPeriod(1);
    }
    util::com_init();
    mf::startup();
    log(format!("tandem-capture {} on {}", env!("CARGO_PKG_VERSION"), permissions::os_version()));

    let (tx, rx) = mpsc::channel::<Incoming>();
    std::thread::Builder::new()
        .name("stdin".into())
        .spawn(move || read_loop(tx))
        .expect("stdin thread");

    let mut helper = Helper::new();
    for msg in rx {
        match msg {
            Incoming::Request(id, req) => {
                if helper.handle(id, *req) {
                    break;
                }
            }
            Incoming::Eof => {
                // The app quit or crashed: keep committed media safe and leave.
                log("stdin closed; shutting down");
                helper.shutdown();
                break;
            }
        }
    }
    std::process::exit(0);
}

fn read_loop(tx: mpsc::Sender<Incoming>) {
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let value: serde_json::Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => {
                log(format!("ignoring malformed line: {}", &line[..line.len().min(200)]));
                continue;
            }
        };
        let (Some(id), Some(method)) = (value.get("id").and_then(|v| v.as_u64()), value.get("method").and_then(|v| v.as_str()))
        else {
            log(format!("ignoring line without id/method: {}", &line[..line.len().min(200)]));
            continue;
        };
        if !METHODS.contains(&method) {
            output::respond_error(id, err("unknownMethod", format!("Unknown method {method}.")));
            continue;
        }
        let mut value = value.clone();
        if value.get("params").is_none() {
            value["params"] = serde_json::json!({});
        }
        match serde_json::from_value::<RequestEnvelope>(value) {
            Ok(env) => {
                if tx.send(Incoming::Request(env.id, Box::new(env.request))).is_err() {
                    return;
                }
            }
            Err(e) => output::respond_error(id, err("invalidParams", format!("{method}: {e}"))),
        }
    }
    let _ = tx.send(Incoming::Eof);
}

struct Helper {
    cameras: Arc<CameraHub>,
    bubble: Bubble,
    meter: Option<MicMeter>,
    session: Option<Session>,
    exports: HashMap<String, ExportJob>,
}

impl Helper {
    fn new() -> Self {
        let cameras = Arc::new(CameraHub::default());
        let bubble = Bubble::start(cameras.clone());
        Self { cameras, bubble, meter: None, session: None, exports: HashMap::new() }
    }

    /// Run one request and respond. Returns true when the helper should exit.
    fn handle(&mut self, id: u64, req: Request) -> bool {
        let shutdown = matches!(req, Request::Shutdown {});
        let method = req.method();
        match self.run(req) {
            Ok(v) => output::respond(id, &v),
            Err(e) => {
                log(format!("{method} failed: {} ({})", e.message, e.code));
                output::respond_error(id, e);
            }
        }
        if shutdown {
            self.shutdown();
        }
        shutdown
    }

    fn run(&mut self, req: Request) -> Result<serde_json::Value> {
        let json = |v: &dyn erased::Ser| v.to_value();
        self.exports.retain(|_, job| !job.is_finished());
        match req {
            Request::Hello { protocol_version } => {
                if protocol_version != PROTOCOL_VERSION {
                    let mut e = err(
                        "protocolMismatch",
                        format!("Helper speaks protocol {PROTOCOL_VERSION}, core sent {protocol_version}"),
                    );
                    e.recoverable = false;
                    return Err(e);
                }
                let supported = GraphicsCaptureSession::IsSupported().unwrap_or(false);
                let build = permissions::os_build();
                Ok(json(&HelloResult {
                    protocol_version: PROTOCOL_VERSION,
                    platform: "windows".into(),
                    helper_version: env!("CARGO_PKG_VERSION").into(),
                    os_version: permissions::os_version(),
                    capabilities: Capabilities {
                        display_capture: supported,
                        window_capture: supported,
                        system_audio: true,
                        camera_bubble: true,
                        // WDA_EXCLUDEFROMCAPTURE needs Windows 10 2004 (build 19041).
                        exclude_own_windows: build >= 19041,
                        hardware_encoder: encode::hardware_h264_available(),
                        screen_permission_needs_relaunch: false,
                    },
                }))
            }
            Request::CheckPermissions {} => Ok(json(&permissions::check())),
            Request::RequestPermission { kind } => Ok(json(&permissions::request(kind))),
            Request::OpenPermissionSettings { kind } => {
                permissions::open_settings(kind);
                Ok(json(&Empty {}))
            }
            Request::ListSources {} => Ok(json(&sources::list())),
            Request::CaptureThumbnail(p) => Ok(json(&crate::screen::thumbnail(&p)?)),
            Request::ShowCameraPreview(p) => {
                permissions::require_camera()?;
                self.bubble.show(p)?;
                Ok(json(&Empty {}))
            }
            Request::HideCameraPreview {} => {
                self.bubble.hide();
                Ok(json(&Empty {}))
            }
            Request::CaptureCameraSnapshot(p) => {
                permissions::require_camera()?;
                Ok(json(&self.cameras.snapshot(&p)?))
            }
            Request::StartMicMeter { device_id } => {
                permissions::require_microphone()?;
                self.meter = None;
                self.meter = Some(MicMeter::start(&device_id)?);
                Ok(json(&Empty {}))
            }
            Request::StopMicMeter {} => {
                self.meter = None;
                Ok(json(&Empty {}))
            }
            Request::PrepareSession(p) => {
                if let Some(s) = &self.session {
                    if s.is_live() {
                        return Err(util::session_state(format!("Another session ({}) is still active.", s.id)));
                    }
                }
                if p.camera.is_some() {
                    permissions::require_camera()?;
                }
                if p.microphone.is_some() {
                    permissions::require_microphone()?;
                }
                let mut s = Session::new(p, self.cameras.clone(), self.bubble.handle());
                match s.prepare() {
                    Ok(prepared) => {
                        self.session = Some(s);
                        Ok(json(&prepared))
                    }
                    Err(e) => {
                        s.cancel();
                        Err(e)
                    }
                }
            }
            Request::StartSession { session_id } => Ok(json(&self.live(&session_id)?.start()?)),
            Request::PauseSession { session_id } => Ok(json(&self.live(&session_id)?.pause()?)),
            Request::ResumeSession { session_id } => Ok(json(&self.live(&session_id)?.resume()?)),
            Request::SetMicrophoneMuted { session_id, muted } => {
                self.live(&session_id)?.set_mic_muted(muted)?;
                Ok(json(&Empty {}))
            }
            Request::StopSession { session_id } => {
                let result = self.live(&session_id)?.stop();
                self.session = None;
                Ok(json(&result?))
            }
            Request::CancelSession { session_id } => {
                if self.session.as_ref().is_some_and(|s| s.id == session_id) {
                    if let Some(mut s) = self.session.take() {
                        s.cancel();
                    }
                }
                Ok(json(&Empty {}))
            }
            Request::StartExport(p) => {
                let job_id = p.job_id.clone();
                let job = ExportJob::start(p)?;
                self.exports.insert(job_id, job);
                Ok(json(&Empty {}))
            }
            Request::CancelExport { job_id } => {
                if let Some(job) = self.exports.get(&job_id) {
                    job.cancel();
                }
                Ok(json(&Empty {}))
            }
            Request::Shutdown {} => Ok(json(&Empty {})),
        }
    }

    fn live(&mut self, session_id: &str) -> Result<&mut Session> {
        match &mut self.session {
            Some(s) if s.id == session_id => Ok(s),
            _ => Err(err("sessionNotFound", format!("No session {session_id}."))),
        }
    }

    fn shutdown(&mut self) {
        for job in self.exports.values() {
            job.cancel();
        }
        for (_, job) in self.exports.drain() {
            job.wait();
        }
        if let Some(mut s) = self.session.take() {
            if s.is_recording() {
                let _ = s.stop();
            } else {
                s.cancel();
            }
        }
        self.bubble.hide();
        self.meter = None;
    }
}

/// `serde_json::to_value` behind a trait object, so `run` can serialize any result type.
mod erased {
    pub trait Ser {
        fn to_value(&self) -> serde_json::Value;
    }
    impl<T: serde::Serialize> Ser for T {
        fn to_value(&self) -> serde_json::Value {
            serde_json::to_value(self).unwrap_or_default()
        }
    }
}
