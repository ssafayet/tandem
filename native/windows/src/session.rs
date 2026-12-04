//! A recording session: prepare (open everything, wait for real frames), start, pause,
//! resume, stop. Mirrors `RecordingSession.swift`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tandem_media::audio::{AudioFramer, LevelMeter};
use tandem_media::image::fit_even;
use tandem_media::timeline::SessionTimeline;
use tandem_protocol::{
    AudioFormat, Event, PrepareSessionParams, PreparedSession, SessionClock, StopResult, TrackKind, VideoFormat,
};

use crate::audio::{AudioCapture, AudioSource, SAMPLE_RATE};
use crate::bubble::BubbleHandle;
use crate::camera::CameraHub;
use crate::encode::{AacEncoder, H264Encoder};
use crate::output;
use crate::screen::{ScreenCapture, Target};
use crate::track::{Encoder, Track};
use crate::util::{err, err_action, now_nanos, session_state, Result};

/// Audio frames re-anchor when the device clock is this far from the host clock.
const AUDIO_TOLERANCE: i64 = 40_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Idle,
    Prepared,
    Recording,
    Stopped,
}

/// State the capture threads share.
struct Live {
    timeline: Mutex<SessionTimeline>,
    mic_muted: AtomicBool,
    first_seen: Mutex<HashSet<TrackKind>>,
    tracks: Mutex<Vec<Arc<Track>>>,
    /// Last screen frame and its session time, held to the end at stop.
    last_screen: Mutex<Option<(Arc<tandem_media::Frame>, i64)>>,
}

impl Live {
    fn track(&self, kind: TrackKind) -> Option<Arc<Track>> {
        self.tracks.lock().unwrap().iter().find(|t| t.kind == kind).cloned()
    }
    fn seen(&self, kind: TrackKind) {
        self.first_seen.lock().unwrap().insert(kind);
    }
    fn map(&self, host: i64) -> Option<i64> {
        self.timeline.lock().unwrap().map(host)
    }
}

pub struct Session {
    pub id: String,
    params: PrepareSessionParams,
    cameras: Arc<CameraHub>,
    bubble: BubbleHandle,
    phase: Phase,
    live: Arc<Live>,
    screen: Option<ScreenCapture>,
    mic: Option<AudioCapture>,
    system: Option<AudioCapture>,
    camera_sub: Option<u64>,
    camera_lost_sub: Option<u64>,
    expected: HashSet<TrackKind>,
    fps: u32,
}

impl Session {
    pub fn new(params: PrepareSessionParams, cameras: Arc<CameraHub>, bubble: BubbleHandle) -> Self {
        Self {
            id: params.session_id.clone(),
            params,
            cameras,
            bubble,
            phase: Phase::Idle,
            live: Arc::new(Live {
                timeline: Mutex::new(SessionTimeline::new()),
                mic_muted: AtomicBool::new(false),
                first_seen: Mutex::new(HashSet::new()),
                tracks: Mutex::new(Vec::new()),
                last_screen: Mutex::new(None),
            }),
            screen: None,
            mic: None,
            system: None,
            camera_sub: None,
            camera_lost_sub: None,
            expected: HashSet::new(),
            fps: 30,
        }
    }

    pub fn is_live(&self) -> bool {
        matches!(self.phase, Phase::Prepared | Phase::Recording)
    }

    pub fn is_recording(&self) -> bool {
        self.phase == Phase::Recording
    }

    fn add_track(&self, kind: TrackKind, encoder: Encoder) -> Result<()> {
        let segment = self.params.segment_seconds.max(1) as i64 * 1_000_000_000;
        let dir = PathBuf::from(&self.params.project_dir);
        let t = Track::start(kind, &dir, &self.id, segment, encoder)?;
        self.live.tracks.lock().unwrap().push(Arc::new(t));
        Ok(())
    }

    pub fn prepare(&mut self) -> Result<PreparedSession> {
        let dir = PathBuf::from(&self.params.project_dir);
        let probe = dir.join(".tandem-write-test");
        if std::fs::write(&probe, b"").is_err() {
            return Err(err_action("destinationUnavailable", format!("Cannot write to {}.", dir.display()), "chooseFolder"));
        }
        let _ = std::fs::remove_file(&probe);
        let mut result = PreparedSession { screen: None, camera: None, microphone: None, system_audio: None, screen_frame: None };

        if let Some(cam) = self.params.camera.clone() {
            let fmt = self.cameras.acquire(&cam.device_id, "session", cam.max_height, cam.fps)?;
            let (w, h) = (fmt.width & !1, fmt.height & !1);
            let bitrate = (w as f64 * h as f64 * fmt.fps as f64 * 0.1) as u32;
            let encoder = H264Encoder::new(w, h, fmt.fps, bitrate)?;
            self.add_track(TrackKind::Camera, Encoder::Video { encoder, width: w, height: h, fps: fmt.fps })?;
            result.camera = Some(VideoFormat { width: w, height: h, fps: fmt.fps });
            self.expected.insert(TrackKind::Camera);
            let live = self.live.clone();
            self.camera_sub = Some(self.cameras.subscribe(Box::new(move |f| {
                live.seen(TrackKind::Camera);
                if let (Some(t), Some(pts)) = (live.track(TrackKind::Camera), live.map(f.host)) {
                    t.video(f.frame.clone(), pts);
                }
            })));
            let (live, id) = (self.live.clone(), self.id.clone());
            self.camera_lost_sub = Some(self.cameras.on_lost(Box::new(move |reason| {
                let _ = &live;
                output::event(Event::DeviceLost { session_id: Some(id.clone()), track: TrackKind::Camera, reason });
            })));
        }

        if let Some(mic) = self.params.microphone.clone() {
            let encoder = AacEncoder::new(SAMPLE_RATE, 1, 128_000)?;
            self.add_track(TrackKind::Microphone, Encoder::Audio { encoder, sample_rate: SAMPLE_RATE, channels: 1 })?;
            let live = self.live.clone();
            let mut framer = AudioFramer::new(SAMPLE_RATE, 1, 1024, AUDIO_TOLERANCE);
            let mut meter = LevelMeter::new(SAMPLE_RATE, 1, 15);
            let mut silent: Vec<f32> = Vec::new();
            let (live2, id) = (self.live.clone(), self.id.clone());
            self.mic = Some(AudioCapture::start(
                AudioSource::Microphone(mic.device_id.clone()),
                1,
                Box::new(move |host, samples| {
                    live.seen(TrackKind::Microphone);
                    for (peak_db, rms_db) in meter.push(samples) {
                        output::event(Event::MicLevel { peak_db, rms_db });
                    }
                    let Some(pts) = live.map(host) else { return };
                    let Some(t) = live.track(TrackKind::Microphone) else { return };
                    // Muted speech never reaches the encoder.
                    let data = if live.mic_muted.load(Ordering::Relaxed) {
                        silent.clear();
                        silent.resize(samples.len(), 0.0);
                        &silent[..]
                    } else {
                        samples
                    };
                    for f in framer.push(pts, data) {
                        t.audio(f);
                    }
                }),
                Box::new(move |reason| {
                    // Spec: a lost microphone pauses everything until the person decides.
                    live2.timeline.lock().unwrap().pause(now_nanos());
                    output::event(Event::DeviceLost { session_id: Some(id), track: TrackKind::Microphone, reason });
                }),
            )?);
            result.microphone = Some(AudioFormat { sample_rate: SAMPLE_RATE, channels: 1 });
            self.expected.insert(TrackKind::Microphone);
        }

        if let Some(sc) = self.params.screen.clone() {
            let target = Target::resolve(&sc.source)?;
            let (pw, ph) = (crate::sources::width(&target.rect), crate::sources::height(&target.rect));
            let (w, h) = fit_even(pw, ph, sc.max_width, sc.max_height);
            self.fps = sc.fps.max(1);
            if sc.capture_system_audio {
                let encoder = AacEncoder::new(SAMPLE_RATE, 2, 160_000)?;
                self.add_track(TrackKind::SystemAudio, Encoder::Audio { encoder, sample_rate: SAMPLE_RATE, channels: 2 })?;
                let live = self.live.clone();
                let mut framer = AudioFramer::new(SAMPLE_RATE, 2, 1024, AUDIO_TOLERANCE);
                let id = self.id.clone();
                self.system = Some(AudioCapture::start(
                    AudioSource::SystemLoopback,
                    2,
                    Box::new(move |host, samples| {
                        live.seen(TrackKind::SystemAudio);
                        let (Some(pts), Some(t)) = (live.map(host), live.track(TrackKind::SystemAudio)) else { return };
                        for f in framer.push(pts, samples) {
                            t.audio(f);
                        }
                    }),
                    Box::new(move |reason| {
                        output::event(Event::DeviceLost { session_id: Some(id), track: TrackKind::SystemAudio, reason });
                    }),
                )?);
                result.system_audio = Some(AudioFormat { sample_rate: SAMPLE_RATE, channels: 2 });
                self.expected.insert(TrackKind::SystemAudio);
            }
            let bitrate = (w as f64 * h as f64 * self.fps as f64 * 0.12) as u32;
            let encoder = H264Encoder::new(w, h, self.fps, bitrate)?;
            self.add_track(TrackKind::Screen, Encoder::Video { encoder, width: w, height: h, fps: self.fps })?;
            let live = self.live.clone();
            let (live2, id) = (self.live.clone(), self.id.clone());
            self.screen = Some(ScreenCapture::start(
                &target,
                self.fps,
                sc.show_cursor,
                Box::new(move |frame, host| {
                    live.seen(TrackKind::Screen);
                    let (Some(pts), Some(t)) = (live.map(host), live.track(TrackKind::Screen)) else { return };
                    *live.last_screen.lock().unwrap() = Some((frame.clone(), pts));
                    t.video(frame, pts);
                }),
                Box::new(move || {
                    // The window closed or the display went away: pause, like a lost mic,
                    // and let the person stop or pick another source.
                    live2.timeline.lock().unwrap().pause(now_nanos());
                    output::event(Event::DeviceLost {
                        session_id: Some(id.clone()),
                        track: TrackKind::Screen,
                        reason: "The recorded window or display is gone.".into(),
                    });
                }),
            )?);
            result.screen = Some(VideoFormat { width: w, height: h, fps: self.fps });
            result.screen_frame = Some(target.points());
            self.bubble.set_session_frame(Some(target.rect));
            self.expected.insert(TrackKind::Screen);
        }

        self.wait_for_first_samples(Duration::from_secs(4))?;
        self.phase = Phase::Prepared;
        Ok(result)
    }

    /// Spec: real frames/samples must arrive before the session is reported ready.
    fn wait_for_first_samples(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            let seen = self.live.first_seen.lock().unwrap().clone();
            if self.expected.is_subset(&seen) {
                return Ok(());
            }
            if Instant::now() > deadline {
                let mut missing: Vec<&str> = self.expected.difference(&seen).map(|k| k.dir_name()).collect();
                missing.sort();
                return Err(err_action("noFrames", format!("No data arrived from: {}.", missing.join(", ")), "chooseSource"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn active(&self) -> i64 {
        self.live.timeline.lock().unwrap().active(now_nanos())
    }

    pub fn start(&mut self) -> Result<SessionClock> {
        match self.phase {
            Phase::Recording => return Ok(SessionClock { active_nanos: self.active() }),
            Phase::Prepared => {}
            _ => return Err(session_state("Session is not prepared.")),
        }
        self.live.timeline.lock().unwrap().start(now_nanos());
        self.phase = Phase::Recording;
        Ok(SessionClock { active_nanos: 0 })
    }

    pub fn pause(&mut self) -> Result<SessionClock> {
        if self.phase != Phase::Recording {
            return Err(session_state("Session is not recording."));
        }
        self.live.timeline.lock().unwrap().pause(now_nanos());
        Ok(SessionClock { active_nanos: self.active() })
    }

    pub fn resume(&mut self) -> Result<SessionClock> {
        if self.phase != Phase::Recording {
            return Err(session_state("Session is not recording."));
        }
        if self.screen.as_ref().is_some_and(|s| s.is_closed()) {
            return Err(err_action("sourceNotFound", "The recorded window or display is gone.", "chooseSource"));
        }
        self.live.timeline.lock().unwrap().resume(now_nanos());
        Ok(SessionClock { active_nanos: self.active() })
    }

    pub fn set_mic_muted(&mut self, muted: bool) -> Result<()> {
        if !self.is_live() {
            return Err(session_state("Session is not active."));
        }
        self.live.mic_muted.store(muted, Ordering::SeqCst);
        Ok(())
    }

    fn stop_capture(&mut self) {
        if let Some(mut s) = self.screen.take() {
            s.stop();
        }
        if let Some(mut m) = self.mic.take() {
            m.stop();
        }
        if let Some(mut s) = self.system.take() {
            s.stop();
        }
        if let Some(id) = self.camera_sub.take() {
            self.cameras.unsubscribe(id);
        }
        if let Some(id) = self.camera_lost_sub.take() {
            self.cameras.unsubscribe(id);
        }
        if self.params.camera.is_some() {
            self.cameras.release("session");
        }
        self.bubble.set_session_frame(None);
    }

    pub fn stop(&mut self) -> Result<StopResult> {
        if !self.is_live() {
            return Err(session_state("Session is not recording."));
        }
        let now = now_nanos();
        let active = {
            let mut tl = self.live.timeline.lock().unwrap();
            let a = tl.active(now);
            // Close the timeline: anything captured later falls into an open pause.
            tl.pause(now);
            a
        };
        self.phase = Phase::Stopped;
        self.stop_capture();
        // Hold the last screen frame to the end so the screen track spans the session.
        if let (Some((frame, pts)), Some(t)) = (self.live.last_screen.lock().unwrap().take(), self.live.track(TrackKind::Screen)) {
            let end = active - 1_000_000_000 / self.fps as i64;
            if end > pts {
                t.video(frame, end);
            }
        }
        let tracks: Vec<Arc<Track>> = std::mem::take(&mut *self.live.tracks.lock().unwrap());
        let mut summaries = Vec::new();
        let mut failure = None;
        for t in tracks {
            match Arc::try_unwrap(t) {
                Ok(t) => match t.finish() {
                    Ok(s) => summaries.push(s),
                    Err(e) => failure = failure.or(Some(e)),
                },
                Err(_) => failure = failure.or(Some(err("internal", "A track was still in use at stop."))),
            }
        }
        if let Some(mut e) = failure {
            if e.code != "writeFailed" && e.code != "encoderFailed" {
                e.code = "writeFailed".into();
            }
            return Err(e);
        }
        summaries.sort_by_key(|s| s.kind.dir_name());
        Ok(StopResult { active_nanos: active, tracks: summaries })
    }

    pub fn cancel(&mut self) {
        self.phase = Phase::Stopped;
        self.stop_capture();
        let tracks: Vec<Arc<Track>> = std::mem::take(&mut *self.live.tracks.lock().unwrap());
        for t in tracks {
            if let Ok(t) = Arc::try_unwrap(t) {
                t.abandon();
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.phase != Phase::Stopped {
            self.cancel();
        }
    }
}
