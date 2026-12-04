//! `tandem-conformance <helper-binary> [--record SECONDS] [--no-camera] [--no-mic] [--export]`
//!
//! Exercises a platform helper exactly as the app does. Every new port must pass this.
//! Without `--record` it only checks the read-only calls (no capture, no prompts).

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tandem_core::layout::{build_render_plan, CanvasSize, Composition, MediaShape, PlanInput};
use tandem_core::project::{Edits, Manifest, Project};
use tandem_protocol::*;

struct Helper {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    next_id: u64,
    events: Vec<Event>,
}

impl Helper {
    fn spawn(path: &str) -> Helper {
        let mut child = Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap_or_else(|e| fail(&format!("cannot start helper {path}: {e}")));
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Helper { child, stdin, lines: rx, next_id: 1, events: Vec::new() }
    }

    fn call(&mut self, request: Request, timeout: Duration) -> Result<Value, HelperError> {
        let id = self.next_id;
        self.next_id += 1;
        let method = request.method();
        let line = serde_json::to_string(&RequestEnvelope { id, request }).unwrap();
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self
                .lines
                .recv_timeout(left)
                .unwrap_or_else(|_| fail(&format!("{method}: no response within {timeout:?}")));
            match serde_json::from_str::<HelperLine>(&line) {
                Ok(HelperLine::Response(r)) if r.id == id => {
                    return match (r.result, r.error) {
                        (_, Some(e)) => Err(e),
                        (Some(v), None) => Ok(v),
                        (None, None) => fail(&format!("{method}: response has neither result nor error")),
                    }
                }
                Ok(HelperLine::Response(r)) => fail(&format!("{method}: unexpected response id {}", r.id)),
                Ok(HelperLine::Event(e)) => self.events.push(e.event),
                Err(e) => fail(&format!("{method}: stdout line is not protocol JSON ({e}): {line}")),
            }
        }
    }

    fn ok<T: serde::de::DeserializeOwned>(&mut self, request: Request) -> T {
        let method = request.method();
        let v = self.call(request, Duration::from_secs(20)).unwrap_or_else(|e| fail(&format!("{method}: {e}")));
        serde_json::from_value(v).unwrap_or_else(|e| fail(&format!("{method}: result does not match contract: {e}")))
    }

    fn drain_events(&mut self, for_dur: Duration) {
        let end = Instant::now() + for_dur;
        while let Ok(line) = self.lines.recv_timeout(end.saturating_duration_since(Instant::now())) {
            if let Ok(HelperLine::Event(e)) = serde_json::from_str::<HelperLine>(&line) {
                self.events.push(e.event);
            }
        }
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("✗ {msg}");
    std::process::exit(1)
}

fn pass(msg: &str) {
    println!("✓ {msg}");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let helper_path = args.get(1).unwrap_or_else(|| fail("usage: tandem-conformance <helper> [--record SECONDS] [--no-camera] [--no-mic] [--export]"));
    let record_secs: Option<u64> = args.iter().position(|a| a == "--record").map(|i| {
        args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(12)
    });
    let use_camera = !args.iter().any(|a| a == "--no-camera");
    let use_mic = !args.iter().any(|a| a == "--no-mic");
    let do_export = args.iter().any(|a| a == "--export");

    let mut h = Helper::spawn(helper_path);

    let hello: HelloResult = h.ok(Request::Hello { protocol_version: PROTOCOL_VERSION });
    if hello.protocol_version != PROTOCOL_VERSION {
        fail(&format!("protocol {} != {}", hello.protocol_version, PROTOCOL_VERSION));
    }
    pass(&format!("hello: {} helper {} on {}", hello.platform, hello.helper_version, hello.os_version));
    println!("  capabilities: {:?}", hello.capabilities);

    let perms: Permissions = h.ok(Request::CheckPermissions {});
    pass(&format!("checkPermissions: {perms:?}"));

    match h.call(Request::Hello { protocol_version: PROTOCOL_VERSION }, Duration::from_secs(5)) {
        Ok(_) => pass("repeat hello is accepted"),
        Err(e) => fail(&format!("repeat hello failed: {e}")),
    }
    // Unknown methods must produce an error response, not a crash.
    {
        let id = h.next_id;
        h.next_id += 1;
        writeln!(h.stdin, "{}", json!({"id": id, "method": "noSuchMethod", "params": {}})).unwrap();
        h.stdin.flush().unwrap();
        let line = h.lines.recv_timeout(Duration::from_secs(5)).unwrap_or_else(|_| fail("unknown method: no reply"));
        let v: Value = serde_json::from_str(&line).unwrap_or_else(|_| fail("unknown method: bad JSON"));
        if v["id"] != id || v["error"]["code"] != "unknownMethod" {
            fail(&format!("unknown method must return error code unknownMethod, got {line}"));
        }
        pass("unknown method → unknownMethod error");
    }

    if !perms.screen.usable() {
        println!("! screen permission is {:?}; skipping source checks", perms.screen);
        finish(h);
        return;
    }
    let sources: Sources = h.ok(Request::ListSources {});
    if sources.displays.is_empty() {
        fail("listSources returned no displays");
    }
    pass(&format!(
        "listSources: {} displays, {} windows, {} cameras, {} microphones",
        sources.displays.len(),
        sources.windows.len(),
        sources.cameras.len(),
        sources.microphones.len()
    ));
    if sources.windows.iter().any(|w| w.app_name.to_lowercase().contains("tandem")) {
        fail("listSources must not offer Tandem's own windows");
    }

    let tmp = std::env::temp_dir().join(format!("tandem-conformance-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let display = sources.displays.iter().find(|d| d.is_main).unwrap_or(&sources.displays[0]).clone();
    let thumb_path = tmp.join("thumb.png");
    let t: ThumbnailResult = h.ok(Request::CaptureThumbnail(ThumbnailParams {
        source: ScreenSource::Display { id: display.id.clone() },
        max_size: 320,
        path: thumb_path.to_string_lossy().into(),
    }));
    let png = std::fs::read(&thumb_path).unwrap_or_else(|_| fail("thumbnail file not written"));
    if !png.starts_with(b"\x89PNG") || t.width.max(t.height) > 320 {
        fail("thumbnail is not a PNG within max_size");
    }
    pass(&format!("captureThumbnail: {}x{}", t.width, t.height));

    let Some(secs) = record_secs else {
        finish(h);
        return;
    };

    // ── Recording ──
    let camera = use_camera
        .then(|| sources.cameras.iter().find(|c| c.is_default).or(sources.cameras.first()).cloned())
        .flatten()
        .filter(|_| perms.camera.usable());
    let mic = use_mic
        .then(|| sources.microphones.iter().find(|c| c.is_default).or(sources.microphones.first()).cloned())
        .flatten()
        .filter(|_| perms.microphone.usable());
    let aspect = display.pixel_width as f64 / display.pixel_height as f64;
    let canvas = CanvasSize::fit(aspect, 1920, 1080);
    let manifest = Manifest::new("conformance".into(), "test", canvas);
    let project = Project::create(&tmp, &manifest, &Edits::new(Composition::default())).unwrap();
    let session_id = manifest.session_id.clone();
    let prepared: PreparedSession = h.ok(Request::PrepareSession(PrepareSessionParams {
        session_id: session_id.clone(),
        project_dir: project.dir.to_string_lossy().into(),
        screen: Some(ScreenCaptureConfig {
            source: ScreenSource::Display { id: display.id.clone() },
            max_width: 1920,
            max_height: 1080,
            fps: 30,
            show_cursor: true,
            capture_system_audio: hello.capabilities.system_audio,
        }),
        camera: camera.as_ref().map(|c| CameraCaptureConfig { device_id: c.id.clone(), max_height: 720, fps: 30 }),
        microphone: mic.as_ref().map(|m| MicrophoneCaptureConfig { device_id: m.id.clone() }),
        segment_seconds: 5,
    }));
    pass(&format!("prepareSession: {prepared:?}"));

    let _: SessionClock = h.ok(Request::StartSession { session_id: session_id.clone() });
    let _: SessionClock = h.ok(Request::StartSession { session_id: session_id.clone() });
    pass("startSession (idempotent)");
    let half = Duration::from_secs(secs / 2);
    h.drain_events(half);
    let paused: SessionClock = h.ok(Request::PauseSession { session_id: session_id.clone() });
    h.drain_events(Duration::from_secs(2));
    let _: SessionClock = h.ok(Request::ResumeSession { session_id: session_id.clone() });
    h.drain_events(Duration::from_secs(secs) - half);
    let stop: StopResult = h.ok(Request::StopSession { session_id: session_id.clone() });
    pass(&format!("stopSession: active {:.2}s, tracks {:?}", stop.active_nanos as f64 / 1e9, stop.tracks));

    let expected = secs as f64;
    let got = stop.active_nanos as f64 / 1e9;
    if (got - expected).abs() > 1.0 {
        fail(&format!("active time {got:.2}s should exclude the 2 s pause (expected ≈{expected}s)"));
    }
    if paused.active_nanos <= 0 {
        fail("pause reported no active time");
    }
    pass("pause removed from the timeline");

    let committed: Vec<&SegmentCommitted> = h
        .events
        .iter()
        .filter_map(|e| if let Event::SegmentCommitted(s) = e { Some(s) } else { None })
        .collect();
    let mut kinds = vec![TrackKind::Screen];
    if camera.is_some() {
        kinds.push(TrackKind::Camera);
    }
    if mic.is_some() {
        kinds.push(TrackKind::Microphone);
    }
    for kind in &kinds {
        let n = committed.iter().filter(|s| s.track == *kind && s.index.is_some()).count();
        if n == 0 {
            fail(&format!("no committed segments for {kind:?}"));
        }
        for s in committed.iter().filter(|s| s.track == *kind) {
            if !project.dir.join(&s.file).exists() {
                fail(&format!("committed segment missing on disk: {}", s.file));
            }
        }
        let n = project.finalize_track(*kind).unwrap().unwrap_or_else(|| fail(&format!("{kind:?} has no media")));
        let file = project.dir.join(Project::final_track_rel(*kind));
        let head = std::fs::read(&file).unwrap();
        if head.len() < 12 || &head[4..8] != b"ftyp" {
            fail(&format!("{kind:?} track does not start with an ftyp box"));
        }
        pass(&format!("{kind:?}: {n} segments → {} ({} KB)", file.display(), head.len() / 1024));
    }

    if do_export {
        let to_aspect = |f: &Option<VideoFormat>| f.as_ref().map(|v| v.width as f64 / v.height as f64);
        let media = MediaShape {
            canvas,
            screen_aspect: to_aspect(&prepared.screen),
            camera_aspect: to_aspect(&prepared.camera),
        };
        // A diagonal stroke over the first second exercises the exporter's ink drawing.
        let ink = [InkStroke {
            id: "conformance".into(),
            tool: InkTool::Pen,
            color: "#ff2d55".into(),
            width: 0.02,
            points: (0..=10)
                .map(|i| InkPoint { x: 0.2 + 0.06 * i as f64, y: 0.2 + 0.06 * i as f64, t_nanos: i * 100_000_000 })
                .collect(),
            persistent: false,
            cleared_nanos: None,
        }];
        let plan = build_render_plan(PlanInput {
            media,
            fps: 30,
            background: "#101014",
            source_duration_nanos: stop.active_nanos,
            trim: None,
            events: &[],
            fallback: Composition::default().normalized(canvas.aspect()),
            audio: AudioMix { microphone_gain: 1.0, system_audio_gain: 1.0 },
            screen_offset_nanos: 0,
            camera_offset_nanos: 0,
            ink: &ink,
        });
        let file = |k: TrackKind| {
            let p: PathBuf = project.dir.join(Project::final_track_rel(k));
            p.exists().then(|| p.to_string_lossy().into_owned())
        };
        let out = project.dir.join("exports/conformance.mp4");
        let job = "job-1".to_string();
        let _: Value = h.ok(Request::StartExport(ExportParams {
            job_id: job.clone(),
            tracks: TrackFiles {
                screen: file(TrackKind::Screen),
                camera: file(TrackKind::Camera),
                microphone: file(TrackKind::Microphone),
                system_audio: file(TrackKind::SystemAudio),
            },
            plan,
            output_path: out.to_string_lossy().into(),
            video_bitrate: 8_000_000,
            audio_bitrate: 160_000,
        }));
        let started = Instant::now();
        loop {
            if let Some(err) = h.events.iter().find_map(|e| match e {
                Event::ExportFinished { job_id, error } if *job_id == job => Some(error.clone()),
                _ => None,
            }) {
                if let Some(e) = err {
                    fail(&format!("export failed: {e}"));
                }
                break;
            }
            if started.elapsed() > Duration::from_secs(secs * 4 + 30) {
                fail("export did not finish in time");
            }
            h.drain_events(Duration::from_millis(250));
        }
        pass(&format!("export: {} in {:.1}s", out.display(), started.elapsed().as_secs_f64()));
    }
    println!("  project kept at {}", project.dir.display());
    finish(h);
}

fn finish(mut h: Helper) {
    let _: Value = h.ok(Request::Shutdown {});
    let start = Instant::now();
    loop {
        if let Ok(Some(status)) = h.child.try_wait() {
            if !status.success() {
                fail(&format!("helper exited with {status} after shutdown"));
            }
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            let _ = h.child.kill();
            fail("helper did not exit after shutdown");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    pass("shutdown");
}
