//! One recorded track: a worker thread that encodes what capture hands it and writes
//! durable segments, reporting each with `segmentCommitted`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::JoinHandle;

use tandem_media::audio::{to_i16, AudioFrame};
use tandem_media::color::bgra_to_nv12;
use tandem_media::mp4::{Codec, Committed, Sample, SegmentWriter};
use tandem_media::{image, Frame};
use tandem_protocol::{Event, HelperError, SegmentCommitted, TrackKind, TrackSummary};

use crate::encode::{AacEncoder, Encoded, H264Encoder};
use crate::output;
use crate::util::{err_action, Result};

enum Msg {
    Video(Arc<Frame>, i64),
    Audio(AudioFrame),
    Finish,
}

pub enum Encoder {
    Video { encoder: H264Encoder, width: u32, height: u32, fps: u32 },
    Audio { encoder: AacEncoder, sample_rate: u32, channels: u16 },
}

pub struct Track {
    pub kind: TrackKind,
    tx: SyncSender<Msg>,
    dropped: Arc<AtomicU32>,
    failed: Arc<AtomicBool>,
    worker: Option<JoinHandle<std::result::Result<TrackSummary, HelperError>>>,
}

impl Track {
    pub fn start(kind: TrackKind, project_dir: &Path, session_id: &str, segment_nanos: i64, encoder: Encoder) -> Result<Self> {
        let dir = project_dir.join("tracks").join(kind.dir_name());
        std::fs::create_dir_all(&dir).map_err(|e| {
            err_action("destinationUnavailable", format!("Cannot write to {}: {e}", dir.display()), "chooseFolder")
        })?;
        let (tx, rx) = mpsc::sync_channel(if kind.is_video() { 3 } else { 256 });
        let dropped = Arc::new(AtomicU32::new(0));
        let failed = Arc::new(AtomicBool::new(false));
        let w = Worker {
            kind,
            dir,
            session_id: session_id.to_string(),
            segment_nanos,
            encoder,
            writer: None,
            nv12: Vec::new(),
            last_key: None,
            failed: failed.clone(),
        };
        let w = crate::util::AssertSend(w);
        let worker = crate::util::spawn(&format!("track-{}", kind.dir_name()), move || {
            let mut w = w;
            w.0.run(rx)
        });
        Ok(Self { kind, tx, dropped, failed, worker: Some(worker) })
    }

    /// Queue a video frame. Dropped (and counted) when the encoder is behind.
    pub fn video(&self, frame: Arc<Frame>, pts: i64) {
        if self.failed.load(Ordering::Relaxed) {
            return;
        }
        if let Err(TrySendError::Full(_)) = self.tx.try_send(Msg::Video(frame, pts)) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Queue an audio frame; waits rather than drop audio (the queue is long).
    pub fn audio(&self, frame: AudioFrame) {
        if self.failed.load(Ordering::Relaxed) {
            return;
        }
        let _ = self.tx.send(Msg::Audio(frame));
    }

    /// Flush the encoder, write the last segment, and summarize.
    pub fn finish(mut self) -> std::result::Result<TrackSummary, HelperError> {
        let _ = self.tx.send(Msg::Finish);
        let result = self.worker.take().map(|w| w.join()).unwrap_or_else(|| Ok(Err(crate::util::err("internal", "track already finished"))));
        let mut summary = result.unwrap_or_else(|_| Err(crate::util::err("internal", "track worker crashed")))?;
        summary.dropped_frames += self.dropped.load(Ordering::Relaxed);
        Ok(summary)
    }

    /// Stop without finishing (the session was cancelled).
    pub fn abandon(mut self) {
        self.failed.store(true, Ordering::SeqCst);
        let _ = self.tx.try_send(Msg::Finish);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

struct Worker {
    kind: TrackKind,
    dir: PathBuf,
    session_id: String,
    segment_nanos: i64,
    encoder: Encoder,
    writer: Option<SegmentWriter>,
    nv12: Vec<u8>,
    last_key: Option<i64>,
    failed: Arc<AtomicBool>,
}

impl Worker {
    fn run(&mut self, rx: Receiver<Msg>) -> std::result::Result<TrackSummary, HelperError> {
        let mut error: Option<HelperError> = None;
        for msg in rx.iter() {
            let finish = matches!(msg, Msg::Finish);
            if error.is_none() {
                let r = match msg {
                    Msg::Video(frame, pts) => self.video(&frame, pts),
                    Msg::Audio(frame) => self.audio(frame),
                    Msg::Finish => self.finish(),
                };
                if let Err(e) = r {
                    output::log(format!("{} track failed: {}", self.kind.dir_name(), e.message));
                    self.failed.store(true, Ordering::SeqCst);
                    output::event(Event::SessionFailed { session_id: self.session_id.clone(), error: e.clone() });
                    error = Some(e);
                }
            }
            if finish {
                break;
            }
        }
        if let Some(e) = error {
            return Err(e);
        }
        let w = self.writer.as_ref();
        Ok(TrackSummary {
            kind: self.kind,
            segments: w.map_or(0, |w| w.segments()),
            duration_nanos: w.map_or(0, |w| w.end_nanos()),
            start_offset_nanos: w.and_then(|w| w.first_pts()).unwrap_or(0),
            dropped_frames: w.map_or(0, |w| w.dropped()),
        })
    }

    fn video(&mut self, frame: &Frame, pts: i64) -> Result<()> {
        let Encoder::Video { encoder, width, height, fps } = &mut self.encoder else { return Ok(()) };
        let (w, h) = (*width, *height);
        let fitted;
        let src = if frame.width == w && frame.height == h {
            frame
        } else {
            fitted = letterbox(frame, w, h);
            &fitted
        };
        self.nv12.resize((w * h * 3 / 2) as usize, 0);
        let (y, uv) = self.nv12.split_at_mut((w * h) as usize);
        bgra_to_nv12(src.as_ref(), y, uv);
        let step = 1_000_000_000 / (*fps).max(1) as i64;
        // Keyframes by time, not frame count: a still screen sends one frame a second.
        let force = self.last_key.is_none_or(|k| pts - k >= 2_000_000_000);
        if force {
            self.last_key = Some(pts);
        }
        let out = encoder.encode(&self.nv12, pts, step, force)?;
        self.write(out, step)
    }

    fn audio(&mut self, frame: AudioFrame) -> Result<()> {
        let Encoder::Audio { encoder, .. } = &mut self.encoder else { return Ok(()) };
        let mut pcm = Vec::with_capacity(frame.samples.len());
        to_i16(&frame.samples, &mut pcm);
        let out = encoder.encode(&pcm, frame.pts)?;
        self.write(out, 0)
    }

    fn finish(&mut self) -> Result<()> {
        let out = match &mut self.encoder {
            Encoder::Video { encoder, .. } => encoder.finish(),
            Encoder::Audio { encoder, .. } => encoder.finish(),
        }
        ?;
        let step = match &self.encoder {
            Encoder::Video { fps, .. } => 1_000_000_000 / (*fps).max(1) as i64,
            Encoder::Audio { .. } => 0,
        };
        self.write(out, step)?;
        if let Some(w) = self.writer.as_mut() {
            let committed = w.finish().map_err(|e| disk_error(&e))?;
            self.report(committed);
        }
        Ok(())
    }

    fn write(&mut self, out: Vec<Encoded>, default_duration: i64) -> Result<()> {
        for e in out {
            if self.writer.is_none() {
                let codec = match &self.encoder {
                    Encoder::Video { encoder, width, height, .. } => {
                        Codec::H264 { width: *width, height: *height, sequence_header: encoder.sequence_header() }
                    }
                    Encoder::Audio { sample_rate, channels, .. } => Codec::Aac { sample_rate: *sample_rate, channels: *channels },
                };
                self.writer = Some(SegmentWriter::new(&self.dir, codec, self.segment_nanos).map_err(|e| disk_error(&e))?);
            }
            let duration = if e.duration > 0 { e.duration } else { default_duration };
            let w = self.writer.as_mut().unwrap();
            let committed = w
                .push(Sample { data: &e.data, pts: e.pts, duration, keyframe: e.keyframe })
                .map_err(|e| disk_error(&e))?;
            self.report(committed);
        }
        Ok(())
    }

    fn report(&self, committed: Vec<Committed>) {
        for c in committed {
            output::event(Event::SegmentCommitted(SegmentCommitted {
                session_id: self.session_id.clone(),
                track: self.kind,
                index: c.index,
                file: format!("tracks/{}/{}", self.kind.dir_name(), c.name),
                start_nanos: c.start_nanos,
                duration_nanos: c.duration_nanos,
                bytes: c.bytes,
            }));
        }
    }
}

fn disk_error(e: &std::io::Error) -> HelperError {
    match e.kind() {
        // The muxer rejects malformed encoder output with these.
        std::io::ErrorKind::InvalidData | std::io::ErrorKind::InvalidInput => {
            crate::util::err("encoderFailed", format!("The encoder produced unusable output: {e}"))
        }
        _ => err_action("writeFailed", format!("Could not save the recording: {e}"), "checkDisk"),
    }
}

/// Fit `frame` inside `w`×`h` keeping its aspect ratio, centred on black.
fn letterbox(frame: &Frame, w: u32, h: u32) -> Frame {
    let s = (w as f64 / frame.width.max(1) as f64).min(h as f64 / frame.height.max(1) as f64);
    let (fw, fh) = (((frame.width as f64 * s).round() as u32).clamp(1, w), ((frame.height as f64 * s).round() as u32).clamp(1, h));
    let scaled = image::scale(frame.as_ref(), fw, fh);
    let mut out = Frame { data: vec![0u8; (w * h * 4) as usize], width: w, height: h };
    for px in out.data.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let (ox, oy) = ((w - fw) / 2, (h - fh) / 2);
    let row = (fw * 4) as usize;
    for y in 0..fh as usize {
        let src = &scaled.data[y * row..(y + 1) * row];
        let start = ((oy as usize + y) * w as usize + ox as usize) * 4;
        out.data[start..start + row].copy_from_slice(src);
    }
    out
}
