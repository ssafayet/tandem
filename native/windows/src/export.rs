//! Export: decode the per-track files with Media Foundation, draw each output frame with the
//! shared compositor (`tandem_media::compose`, the same rules as the macOS exporter and the
//! review player), mix the audio, encode H.264 + AAC and write a fast-start MP4.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::rc::Rc;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tandem_media::audio::{mix_into, remix, to_i16};
use tandem_media::color::bgra_to_nv12;
use tandem_media::compose::Compositor;
use tandem_media::mp4::{Codec, Mp4Writer, Sample};
use tandem_media::{Frame, FrameRef};
use tandem_protocol::{Event, ExportParams, HelperError, RenderPlan};
use windows::core::{Interface, GUID, HSTRING};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;

use crate::encode::{AacEncoder, Encoded, H264Encoder};
use crate::gpu::{Canvas, Gpu, GpuFrame, Nv12Converter};
use crate::mf;
use crate::output;
use crate::util::{err, hns_to_nanos, Context, Result};

const RATE: u32 = 48_000;
/// A camera frame older than this is a gap (the camera stopped): draw nothing rather than a
/// frozen face.
const CAMERA_HOLD: i64 = 400_000_000;

pub struct ExportJob {
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ExportJob {
    pub fn start(p: ExportParams) -> Result<Self> {
        if p.plan.duration_nanos <= 0 {
            return Err(err("invalidParams", "Nothing to export: duration is zero."));
        }
        let exists = |f: &Option<String>| f.as_deref().is_some_and(|p| Path::new(p).is_file());
        if !exists(&p.tracks.screen) && !exists(&p.tracks.camera) {
            return Err(err("exportFailed", "The recording has no video to export."));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let (c2, d2) = (cancel.clone(), done.clone());
        let thread = crate::util::spawn("export", move || {
            let job_id = p.job_id.clone();
            let out = PathBuf::from(&p.output_path);
            let error = match run(&p, &c2) {
                Ok(()) => None,
                Err(e) => {
                    let _ = std::fs::remove_file(&out);
                    Some(e)
                }
            };
            output::event(Event::ExportFinished { job_id, error });
            d2.store(true, Ordering::SeqCst);
        });
        Ok(Self { cancel, done, thread: Some(thread) })
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn is_finished(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    pub fn wait(mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn cancelled() -> HelperError {
    err("cancelled", "Export cancelled.")
}

fn failed(e: impl std::fmt::Display) -> HelperError {
    err("exportFailed", format!("Export failed: {e}"))
}

fn run(p: &ExportParams, cancel: &AtomicBool) -> Result<()> {
    // TANDEM_EXPORT_CPU=1 forces the CPU path (for comparison, or a misbehaving driver).
    let gpu = if std::env::var_os("TANDEM_EXPORT_CPU").is_some() {
        None
    } else {
        match Gpu::new() {
            Ok(g) => Some(Rc::new(g)),
            Err(e) => {
                output::log(format!("export on the CPU: {}", e.message));
                None
            }
        }
    };
    if let Some(gpu) = gpu {
        crate::gpu::describe(&gpu);
        match run_with(p, cancel, Some(gpu)) {
            Ok(()) => return Ok(()),
            Err(e) if e.code == "cancelled" => return Err(e),
            // Driver reset, GPU switched, a decoder or format the GPU path cannot take...
            // The CPU path handles every file the recorder writes.
            Err(e) => output::log(format!("GPU export failed ({}); exporting on the CPU instead", e.message)),
        }
    }
    run_with(p, cancel, None)
}

fn run_with(p: &ExportParams, cancel: &AtomicBool, gpu: Option<Rc<Gpu>>) -> Result<()> {
    let began = Instant::now();
    let plan = &p.plan;
    let (w, h, fps) = (plan.width & !1, plan.height & !1, plan.fps.max(1));
    let start = plan.source_start_nanos;
    let duration = plan.duration_nanos;
    let mut screen = p.tracks.screen.as_deref().map(|f| VideoSource::open(f, plan.screen_offset_nanos, start, gpu.clone())).transpose()?;
    let mut camera = p.tracks.camera.as_deref().map(|f| VideoSource::open(f, plan.camera_offset_nanos, start, gpu.clone())).transpose()?;
    let mut mic = p.tracks.microphone.as_deref().map(|f| AudioSource::open(f, start)).transpose()?;
    let mut system = p.tracks.system_audio.as_deref().map(|f| AudioSource::open(f, start)).transpose()?;
    let has_audio = mic.is_some() || system.is_some();

    let bitrate = p.video_bitrate.max(500_000);
    let mut painter = match gpu {
        Some(gpu) => Painter::gpu(gpu, w, h, fps, bitrate)?,
        None => Painter::Cpu { compositor: Compositor::new(w, h), nv12: vec![0u8; (w * h * 3 / 2) as usize], encoder: H264Encoder::new(w, h, fps, bitrate)? },
    };
    let mut audio = if has_audio { Some(AacEncoder::new(RATE, 2, p.audio_bitrate.max(96_000))?) } else { None };
    let mut out = Output { path: PathBuf::from(&p.output_path), writer: None, has_audio, width: w, height: h, pending_audio: Vec::new() };

    let frames = ((duration as i128 * fps as i128 + 999_999_999) / 1_000_000_000) as i64;
    let step = 1_000_000_000 / fps as i64;
    let total_samples = (duration as i128 * RATE as i128 / 1_000_000_000) as u64;
    let mut audio_pos = 0u64;
    let mut last_progress = Instant::now();
    let (mg, sg) = (plan.audio.microphone_gain.clamp(0.0, 2.0) as f32, plan.audio.system_audio_gain.clamp(0.0, 2.0) as f32);

    let mut feed_audio = |until: u64, audio: &mut Option<AacEncoder>, out: &mut Output, mic: &mut Option<AudioSource>, system: &mut Option<AudioSource>| -> Result<()> {
        let Some(enc) = audio.as_mut() else { return Ok(()) };
        while audio_pos < until {
            let n = 1024u64;
            let mut block = vec![0f32; n as usize * 2];
            if let Some(m) = mic.as_mut() {
                mix_into(&mut block, &m.range(audio_pos, n)?, mg);
            }
            if let Some(s) = system.as_mut() {
                mix_into(&mut block, &s.range(audio_pos, n)?, sg);
            }
            let mut pcm = Vec::with_capacity(block.len());
            to_i16(&block, &mut pcm);
            let pts = (audio_pos as i128 * 1_000_000_000 / RATE as i128) as i64;
            let encoded = enc.encode(&pcm, pts)?;
            out.audio(encoded)?;
            audio_pos += n;
        }
        Ok(())
    };

    let mut timing = Timing::default();
    let result = (|| -> Result<()> {
        for i in 0..frames {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            let t = (i as i128 * 1_000_000_000 / fps as i128) as i64;
            let src_t = start + t;
            let t0 = Instant::now();
            let s = match screen.as_mut() {
                Some(v) => v.frame_at(src_t, i64::MAX)?,
                None => None,
            };
            let c = match camera.as_mut() {
                Some(v) => v.frame_at(src_t, CAMERA_HOLD)?,
                None => None,
            };
            let t1 = Instant::now();
            let encoded = painter.frame(plan, t, step, i % (fps as i64 * 2) == 0, s.as_ref(), c.as_ref())?;
            out.video(painter.encoder(), encoded)?;
            timing.decode += t1 - t0;
            timing.paint += t1.elapsed();
            let until = ((i + 1) as u128 * RATE as u128 / fps as u128) as u64;
            feed_audio(until.min(total_samples), &mut audio, &mut out, &mut mic, &mut system)?;
            if last_progress.elapsed().as_millis() >= 250 {
                last_progress = Instant::now();
                output::event(Event::ExportProgress { job_id: p.job_id.clone(), fraction: (i + 1) as f64 / frames.max(1) as f64 });
            }
        }
        feed_audio(total_samples, &mut audio, &mut out, &mut mic, &mut system)?;
        let rest = painter.encoder().finish()?;
        out.video(painter.encoder(), rest)?;
        if let Some(a) = audio.as_mut() {
            let rest = a.finish()?;
            out.audio(rest)?;
        }
        out.finish()
    })();
    if result.is_err() {
        out.abort();
    } else {
        output::event(Event::ExportProgress { job_id: p.job_id.clone(), fraction: 1.0 });
        let secs = began.elapsed().as_secs_f64();
        let per = |d: Duration| d.as_secs_f64() * 1000.0 / frames.max(1) as f64;
        output::log(format!(
            "export: {frames} frames {w}x{h} in {secs:.1}s ({:.0} fps) on the {}; per frame: decode {:.1} ms, draw+encode {:.1} ms",
            frames as f64 / secs.max(0.001),
            painter.describe(),
            per(timing.decode),
            per(timing.paint),
        ));
    }
    result
}

#[derive(Default)]
struct Timing {
    decode: Duration,
    paint: Duration,
}

/// A decoded picture: in system memory, or a texture on the export GPU.
enum Pic {
    Cpu(Arc<Frame>),
    Gpu(Rc<GpuFrame>),
}

/// Draws each output frame and encodes it.
// One per export, so the size of the larger variant does not matter.
#[allow(clippy::large_enum_variant)]
enum Painter {
    Cpu {
        compositor: Compositor,
        nv12: Vec<u8>,
        encoder: H264Encoder,
    },
    Gpu {
        gpu: Rc<Gpu>,
        canvas: Canvas,
        /// None: the GPU cannot write NV12; the canvas is read back and converted on the CPU.
        conv: Option<Nv12Converter>,
        /// The encoder takes GPU textures (same GPU, Direct3D 11 aware).
        direct: bool,
        encoder: H264Encoder,
        bgra: Vec<u8>,
        nv12: Vec<u8>,
    },
}

impl Painter {
    fn gpu(gpu: Rc<Gpu>, w: u32, h: u32, fps: u32, bitrate: u32) -> Result<Self> {
        let canvas = Canvas::new(&gpu, w, h)?;
        // TANDEM_GPU_NV12_OFF=1 exercises the path for GPUs whose video processor cannot
        // write NV12.
        let conv = match Nv12Converter::new(&gpu, &canvas, fps).and_then(|c| match std::env::var_os("TANDEM_GPU_NV12_OFF") {
            Some(_) => Err(crate::util::err("gpuUnavailable", "NV12 on the GPU turned off")),
            None => Ok(c),
        }) {
            Ok(c) => Some(c),
            Err(e) => {
                output::log(format!("NV12 conversion on the CPU: {}", e.message));
                None
            }
        };
        let direct = conv.as_ref().and_then(|c| H264Encoder::new_gpu(w, h, fps, bitrate, &gpu, &|| c.black(&gpu)).ok());
        let (encoder, direct) = match direct {
            Some(e) => (e, true),
            None => (H264Encoder::new(w, h, fps, bitrate)?, false),
        };
        Ok(Painter::Gpu { gpu, canvas, conv, direct, encoder, bgra: Vec::new(), nv12: vec![0u8; (w * h * 3 / 2) as usize] })
    }

    fn encoder(&mut self) -> &mut H264Encoder {
        match self {
            Painter::Cpu { encoder, .. } | Painter::Gpu { encoder, .. } => encoder,
        }
    }

    fn describe(&self) -> &'static str {
        match self {
            Painter::Cpu { .. } => "CPU",
            Painter::Gpu { conv: None, .. } => "GPU (NV12 and encoder input on the CPU)",
            Painter::Gpu { direct: false, .. } => "GPU (encoder input read back)",
            Painter::Gpu { .. } => "GPU",
        }
    }

    fn frame(&mut self, plan: &RenderPlan, t: i64, step: i64, key: bool, s: Option<&Pic>, c: Option<&Pic>) -> Result<Vec<Encoded>> {
        match self {
            Painter::Cpu { compositor, nv12, encoder } => {
                let cpu = |p: Option<&Pic>| match p {
                    Some(Pic::Cpu(f)) => Some(f.clone()),
                    _ => None,
                };
                let (s, c) = (cpu(s), cpu(c));
                let canvas = compositor.render(plan, t, s.as_deref().map(Frame::as_ref), c.as_deref().map(Frame::as_ref));
                let (w, h) = (plan.width & !1, plan.height & !1);
                let (y, uv) = nv12.split_at_mut((w * h) as usize);
                bgra_to_nv12(FrameRef::new(canvas, w, h), y, uv);
                encoder.encode(nv12, t, step, key)
            }
            Painter::Gpu { gpu, canvas, conv, direct, encoder, bgra, nv12 } => {
                let tex = |p: Option<&Pic>| match p {
                    Some(Pic::Gpu(f)) => Some(f.clone()),
                    _ => None,
                };
                let (s, c) = (tex(s), tex(c));
                canvas.render(gpu, plan, t, s.as_deref(), c.as_deref())?;
                match conv {
                    Some(conv) if *direct => {
                        let nv12_tex = conv.convert(gpu)?;
                        encoder.encode_sample(&crate::gpu::texture_sample(&nv12_tex, t, step)?, key)
                    }
                    Some(conv) => {
                        conv.convert_to_memory(gpu, nv12)?;
                        encoder.encode(nv12, t, step, key)
                    }
                    None => {
                        canvas.read_bgra(gpu, bgra)?;
                        let (w, h) = (canvas.width, canvas.height);
                        let (y, uv) = nv12.split_at_mut((w * h) as usize);
                        bgra_to_nv12(FrameRef::new(bgra, w, h), y, uv);
                        encoder.encode(nv12, t, step, key)
                    }
                }
            }
        }
    }
}


/// The output file, created once the encoder has produced its first keyframe.
struct Output {
    path: PathBuf,
    writer: Option<Mp4Writer>,
    has_audio: bool,
    width: u32,
    height: u32,
    /// Audio encoded before the video writer existed.
    pending_audio: Vec<Encoded>,
}

impl Output {
    fn video(&mut self, enc: &H264Encoder, out: Vec<Encoded>) -> Result<()> {
        for e in out {
            if self.writer.is_none() {
                let video = Codec::H264 { width: self.width, height: self.height, sequence_header: enc.sequence_header() };
                let audio = self.has_audio.then_some(Codec::Aac { sample_rate: RATE, channels: 2 });
                self.writer = Some(Mp4Writer::create(&self.path, Some(video), audio).map_err(failed)?);
                for a in std::mem::take(&mut self.pending_audio) {
                    self.writer.as_mut().unwrap().push_audio(Sample { data: &a.data, pts: a.pts, duration: a.duration, keyframe: true }).map_err(failed)?;
                }
            }
            let w = self.writer.as_mut().unwrap();
            w.push_video(Sample { data: &e.data, pts: e.pts, duration: e.duration, keyframe: e.keyframe }).map_err(failed)?;
        }
        Ok(())
    }

    fn audio(&mut self, out: Vec<Encoded>) -> Result<()> {
        match self.writer.as_mut() {
            None => self.pending_audio.extend(out),
            Some(w) => {
                for a in out {
                    w.push_audio(Sample { data: &a.data, pts: a.pts, duration: a.duration, keyframe: true }).map_err(failed)?;
                }
            }
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        match self.writer.take() {
            Some(w) => w.finish().map_err(failed),
            None => Err(err("exportFailed", "The encoder produced no video.")),
        }
    }

    fn abort(&mut self) {
        if let Some(w) = self.writer.take() {
            w.abort();
        }
    }
}

fn open_reader(path: &str, video: bool, gpu: Option<&Gpu>) -> Result<IMFSourceReader> {
    unsafe {
        let attrs = match gpu {
            Some(g) if video => crate::gpu::reader_attributes(g)?,
            _ => mf::attributes(1)?,
        };
        if video && gpu.is_none() {
            let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
        }
        MFCreateSourceReaderFromURL(&HSTRING::from(path), &attrs).map_err(|e| err("exportFailed", format!("Cannot open {path}: {}", e.message())))
    }
}

fn seek(reader: &IMFSourceReader, file_t: i64) {
    let pos = PROPVARIANT::from(crate::util::nanos_to_hns(file_t.max(0)));
    unsafe {
        let _ = reader.SetCurrentPosition(&GUID::zeroed(), &pos);
    }
}

/// Sequential frames of one video track, looked up by session time.
struct VideoSource {
    reader: IMFSourceReader,
    width: u32,
    height: u32,
    crop: (u32, u32),
    stride: i32,
    /// session time = file time + shift.
    shift: i64,
    cur: Option<(i64, Pic)>,
    ahead: Option<(i64, Pic)>,
    eof: bool,
    gpu: Option<Rc<Gpu>>,
    /// GPU frames; one is free whenever neither `cur` nor `ahead` holds it.
    pool: Vec<Rc<GpuFrame>>,
}

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const ALL: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;

impl VideoSource {
    fn open(path: &str, offset: i64, start: i64, gpu: Option<Rc<Gpu>>) -> Result<Self> {
        let reader = open_reader(path, true, gpu.as_deref())?;
        unsafe {
            let _ = reader.SetStreamSelection(ALL, false);
            reader.SetStreamSelection(VIDEO, true).ctx("exportFailed", "video stream")?;
            let native = reader.GetNativeMediaType(VIDEO, 0).ctx("exportFailed", "video format")?;
            let (w, h) = mf::unpack(native.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0));
            let t = mf::video_type(&MFVideoFormat_RGB32, w, h, 30)?;
            let _ = t.DeleteItem(&MF_MT_FRAME_RATE);
            reader.SetCurrentMediaType(VIDEO, None, &t).ctx("exportFailed", "decode video")?;
            let cur = reader.GetCurrentMediaType(VIDEO).ctx("exportFailed", "video format")?;
            let (cw, ch) = mf::unpack(cur.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(mf::pack(w, h)));
            // Top-down unless the type says otherwise (negative stride).
            let stride = cur.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or((cw * 4) as i32);
            // Decoders pad to whole macroblocks (1080 → 1088); the aperture is the real picture.
            let crop = match mf::blob(&cur.cast().ctx("exportFailed", "video format")?, &MF_MT_MINIMUM_DISPLAY_APERTURE) {
                Some(b) if b.len() >= std::mem::size_of::<MFVideoArea>() => {
                    let a = &*(b.as_ptr() as *const MFVideoArea);
                    ((a.Area.cx as u32).min(cw), (a.Area.cy as u32).min(ch))
                }
                _ => (w.min(cw).max(1), h.min(ch).max(1)),
            };
            let mut s = Self { reader, width: cw, height: ch, crop, stride, shift: 0, cur: None, ahead: None, eof: false, gpu, pool: Vec::new() };
            // Where does the file's timeline start? Media Foundation may or may not honour
            // the first fragment's decode time; anchor the first sample at the track offset.
            if let Some((ts, f)) = s.read()? {
                s.shift = if ts.abs() < 2_000_000 && offset > 2_000_000 { offset } else { 0 };
                s.ahead = Some((ts + s.shift, f));
            }
            if start > offset + 1_000_000_000 {
                seek(&s.reader, start - s.shift - 500_000_000);
                s.ahead = None;
                s.eof = false;
            }
            Ok(s)
        }
    }

    /// The frame showing at session time `t`, if it is not older than `hold`.
    fn frame_at(&mut self, t: i64, hold: i64) -> Result<Option<Pic>> {
        loop {
            if self.ahead.is_none() && !self.eof {
                self.ahead = self.read()?.map(|(ts, f)| (ts + self.shift, f));
            }
            match &self.ahead {
                Some((ts, _)) if *ts <= t => self.cur = self.ahead.take(),
                _ => break,
            }
        }
        Ok(match &self.cur {
            Some((ts, f)) if t - ts <= hold => Some(match f {
                Pic::Cpu(f) => Pic::Cpu(f.clone()),
                Pic::Gpu(f) => Pic::Gpu(f.clone()),
            }),
            _ => None,
        })
    }

    fn read(&mut self) -> Result<Option<(i64, Pic)>> {
        loop {
            let (mut flags, mut ts) = (0u32, 0i64);
            let mut sample: Option<IMFSample> = None;
            unsafe { self.reader.ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)) }
                .ctx("exportFailed", "decode video")?;
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                self.eof = true;
                return Ok(None);
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                if let Ok(cur) = unsafe { self.reader.GetCurrentMediaType(VIDEO) } {
                    let (cw, ch) = mf::unpack(unsafe { cur.GetUINT64(&MF_MT_FRAME_SIZE) }.unwrap_or(mf::pack(self.width, self.height)));
                    self.width = cw;
                    self.height = ch;
                    self.crop = (self.crop.0.min(cw), self.crop.1.min(ch));
                    self.stride = unsafe { cur.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.map(|s| s as i32).unwrap_or(self.stride);
                }
            }
            let Some(sample) = sample else { continue };
            if let Some(f) = self.picture(&sample)? {
                return Ok(Some((hns_to_nanos(ts), f)));
            }
        }
    }

    fn picture(&mut self, sample: &IMFSample) -> Result<Option<Pic>> {
        let Some(gpu) = self.gpu.clone() else { return Ok(self.to_frame(sample).map(|f| Pic::Cpu(Arc::new(f)))) };
        let (w, h) = self.crop;
        if let Some((tex, index, format, tw, th)) = crate::gpu::sample_texture(sample) {
            let f = self.free_frame(&gpu, w.min(tw), h.min(th), format)?;
            f.copy_from(&gpu, &tex, index);
            return Ok(Some(Pic::Gpu(f)));
        }
        // A software decoder: upload its pixels.
        let Some(frame) = self.to_frame(sample) else { return Ok(None) };
        let f = self.free_frame(&gpu, frame.width, frame.height, DXGI_FORMAT_B8G8R8A8_UNORM)?;
        f.upload(&gpu, &frame.data, frame.width * 4);
        Ok(Some(Pic::Gpu(f)))
    }

    /// A pooled GPU frame that neither `cur` nor `ahead` holds.
    fn free_frame(&mut self, gpu: &Gpu, w: u32, h: u32, format: DXGI_FORMAT) -> Result<Rc<GpuFrame>> {
        self.pool.retain(|f| f.matches(w, h, format) || Rc::strong_count(f) > 1);
        if let Some(f) = self.pool.iter().find(|f| Rc::strong_count(f) == 1 && f.matches(w, h, format)) {
            return Ok(f.clone());
        }
        let f = Rc::new(GpuFrame::new(gpu, w, h, format)?);
        self.pool.push(f.clone());
        Ok(f)
    }

    fn to_frame(&self, sample: &IMFSample) -> Option<Frame> {
        let (w, h) = self.crop;
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer().ok()?;
            let mut out = vec![0u8; (w * h * 4) as usize];
            let row = (w * 4) as usize;
            let mut copy = |scan0: *const u8, pitch: isize| {
                for y in 0..h as isize {
                    let src = std::slice::from_raw_parts(scan0.offset(y * pitch), row);
                    let dst = &mut out[y as usize * row..(y as usize + 1) * row];
                    dst.copy_from_slice(src);
                    for px in dst.as_chunks_mut::<4>().0 {
                        px[3] = 255;
                    }
                }
            };
            if let Ok(b2) = buffer.cast::<IMF2DBuffer>() {
                let mut scan0: *mut u8 = std::ptr::null_mut();
                let mut pitch = 0i32;
                if b2.Lock2D(&mut scan0, &mut pitch).is_ok() {
                    copy(scan0, pitch as isize);
                    let _ = b2.Unlock2D();
                    return Some(Frame { data: out, width: w, height: h });
                }
            }
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut ptr, None, Some(&mut len)).ok()?;
            let pitch = self.stride as isize;
            if (len as usize) < pitch.unsigned_abs() * self.height as usize {
                let _ = buffer.Unlock();
                return None;
            }
            let scan0 = if pitch < 0 { ptr.offset(-pitch * (self.height as isize - 1)) } else { ptr };
            copy(scan0, pitch);
            let _ = buffer.Unlock();
            Some(Frame { data: out, width: w, height: h })
        }
    }
}

/// Decoded audio of one track as stereo 48 kHz, served by output sample index.
struct AudioSource {
    reader: IMFSourceReader,
    channels: u16,
    /// Session time of output sample 0.
    start: i64,
    /// session time = file time + shift (see `open`).
    shift: i64,
    /// Samples (stereo frames) buffered, starting at output frame `buf_start`.
    buf: Vec<f32>,
    buf_start: u64,
    eof: bool,
}

impl AudioSource {
    fn open(path: &str, start: i64) -> Result<Self> {
        let reader = open_reader(path, false, None)?;
        unsafe {
            let _ = reader.SetStreamSelection(ALL, false);
            reader.SetStreamSelection(AUDIO, true).ctx("exportFailed", "audio stream")?;
            let native = reader.GetNativeMediaType(AUDIO, 0).ctx("exportFailed", "audio format")?;
            let channels = native.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(2).clamp(1, 8);
            let t = mf::audio_pcm_type(&MFAudioFormat_Float, RATE, channels, 32)?;
            reader.SetCurrentMediaType(AUDIO, None, &t).ctx("exportFailed", "decode audio")?;
            // Media Foundation may ignore the first fragment's decode time and start the
            // track at zero; then shift it back to where the file says it starts, as the
            // video sources do.
            let mut shift = 0;
            if let Some(first) = tandem_media::mp4::first_decode_time(Path::new(path)).ok().flatten().filter(|t| *t > 2_000_000) {
                let (mut flags, mut ts) = (0u32, 0i64);
                let mut sample: Option<IMFSample> = None;
                if reader.ReadSample(AUDIO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)).is_ok()
                    && sample.is_some()
                    && hns_to_nanos(ts).abs() < 2_000_000
                {
                    shift = first;
                }
                seek(&reader, (start - shift - 500_000_000).max(0));
            } else if start > 1_000_000_000 {
                seek(&reader, start - 500_000_000);
            }
            Ok(Self { reader, channels: channels as u16, start, shift, buf: Vec::new(), buf_start: 0, eof: false })
        }
    }

    /// `n` stereo frames from output frame `from`; silence where the track has nothing.
    fn range(&mut self, from: u64, n: u64) -> Result<Vec<f32>> {
        // Drop what is behind.
        if from > self.buf_start {
            let skip = ((from - self.buf_start) as usize * 2).min(self.buf.len());
            self.buf.drain(..skip);
            self.buf_start = from;
        }
        while !self.eof && (self.buf_start + (self.buf.len() / 2) as u64) < from + n {
            self.read_chunk()?;
        }
        let mut out = vec![0f32; n as usize * 2];
        if from >= self.buf_start {
            let offset = (from - self.buf_start) as usize * 2;
            let avail = self.buf.len().saturating_sub(offset).min(out.len());
            out[..avail].copy_from_slice(&self.buf[offset..offset + avail]);
        }
        Ok(out)
    }

    fn read_chunk(&mut self) -> Result<()> {
        let (mut flags, mut ts) = (0u32, 0i64);
        let mut sample: Option<IMFSample> = None;
        unsafe { self.reader.ReadSample(AUDIO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)) }
            .ctx("exportFailed", "decode audio")?;
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            self.eof = true;
            return Ok(());
        }
        let Some(sample) = sample else { return Ok(()) };
        let bytes = mf::sample_bytes(&sample)?;
        let floats: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        let stereo = if self.channels == 2 { floats } else { remix(&floats, self.channels, 2) };
        // Where this chunk lands on the output timeline.
        let at = (hns_to_nanos(ts) + self.shift - self.start) as i128 * RATE as i128 / 1_000_000_000;
        let end = self.buf_start as i128 + (self.buf.len() / 2) as i128;
        if at > end {
            // A gap: fill with silence (at most a minute; beyond that it is a bad timestamp).
            let gap = ((at - end) as usize).min(RATE as usize * 60);
            self.buf.resize(self.buf.len() + gap * 2, 0.0);
            self.buf.extend_from_slice(&stereo);
        } else {
            // Overlap (or audio before the window start): keep only what is new.
            let skip = (((end - at) as usize) * 2).min(stereo.len());
            self.buf.extend_from_slice(&stereo[skip..]);
        }
        Ok(())
    }
}
