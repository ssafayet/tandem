//! Cameras with the Media Foundation source reader.
//!
//! A camera can only be opened once at a time on many drivers, so one reader serves every
//! user (the bubble, a recording session, a snapshot). Frames are converted to BGRA and
//! shared: the latest one is kept for the bubble and snapshots, and sinks get each frame.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tandem_media::{image, Frame};
use tandem_protocol::{CameraSnapshotParams, Device, ThumbnailResult, VideoFormat};
use windows::core::{Interface, HSTRING};
use windows::Win32::Media::MediaFoundation::*;

use crate::mf;
use crate::output::log;
use crate::util::{self, err, err_action, hns_to_nanos, now_nanos, Context, Result};

pub fn list() -> Vec<Device> {
    let mut out = Vec::new();
    unsafe {
        let Ok(attrs) = mf::attributes(1) else { return out };
        if attrs.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID).is_err() {
            return out;
        }
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        if MFEnumDeviceSources(&attrs, &mut list, &mut count).is_err() || list.is_null() {
            return out;
        }
        for (i, a) in std::slice::from_raw_parts_mut(list, count as usize).iter_mut().enumerate() {
            if let Some(a) = a.take() {
                let attrs: IMFAttributes = a.cast().unwrap();
                let name = mf::string(&attrs, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME).unwrap_or_else(|| format!("Camera {}", i + 1));
                if let Some(id) = mf::string(&attrs, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK) {
                    out.push(Device { id, name, is_default: i == 0 });
                }
            }
        }
        windows::Win32::System::Com::CoTaskMemFree(Some(list as *const _));
    }
    out
}

/// A camera frame in BGRA with its host-clock time.
#[derive(Clone)]
pub struct CameraFrame {
    pub frame: Arc<Frame>,
    pub host: i64,
}

pub type Sink = Box<dyn FnMut(&CameraFrame) + Send>;
pub type LostHandler = Box<dyn FnMut(String) + Send>;

#[derive(Default)]
struct Shared {
    latest: Mutex<Option<CameraFrame>>,
    seq: AtomicU64,
    sinks: Mutex<Vec<(u64, Sink)>>,
    on_lost: Mutex<Vec<(u64, LostHandler)>>,
}

struct Open {
    device_id: String,
    users: HashSet<&'static str>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    format: VideoFormat,
}

/// How long closing waits for the camera thread before leaving it to finish on its own.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

impl Open {
    fn alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Never blocks for long. Shutting the source down from here while the camera thread
    /// is inside ReadSample deadlocks both (seen when security software holds the camera),
    /// so the camera thread shuts its own source down once ReadSample returns.
    fn close(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let Some(t) = self.thread.take() else { return };
        let deadline = Instant::now() + CLOSE_WAIT;
        while !t.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if t.is_finished() {
            let _ = t.join();
        } else {
            log(format!("camera {} did not stop in time; it closes when the device responds", self.device_id));
        }
    }
}

/// How long the camera stays open after the last snapshot. The setup preview asks several
/// times a second; opening the camera for each would show a frame every second or so.
const SNAPSHOT_KEEP: Duration = Duration::from_secs(3);

#[derive(Default)]
pub struct CameraHub {
    open: Mutex<Option<Open>>,
    shared: Mutex<Arc<Shared>>,
    next_id: AtomicU64,
    /// When the snapshot user lets the camera go; `Some` while it holds it. Locked before
    /// `open`, never after.
    snapshot_until: Mutex<Option<Instant>>,
}

impl CameraHub {
    /// Open `device_id` for `user` (or join it if it is already open). Returns its format.
    pub fn acquire(&self, device_id: &str, user: &'static str, max_height: u32, fps: u32) -> Result<VideoFormat> {
        let mut open = self.open.lock().unwrap();
        if let Some(o) = open.as_mut() {
            if o.device_id == device_id && o.alive() {
                o.users.insert(user);
                return Ok(o.format.clone());
            }
            if o.device_id != device_id && o.users.contains("session") && user != "session" {
                return Err(util::session_state("The camera cannot change during a recording."));
            }
        }
        // Another camera, or this one stopped (unplugged): open it again, and move every
        // user over.
        let mut users = HashSet::new();
        if let Some(o) = open.take() {
            users = o.users.clone();
            o.close();
        }
        users.insert(user);
        let shared = self.shared.lock().unwrap().clone();
        *shared.latest.lock().unwrap() = None;
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<Result<VideoFormat>>();
        let (id, s2, stop2) = (device_id.to_string(), shared.clone(), stop.clone());
        let thread = util::spawn("camera", move || match Reader::open(&id, max_height.max(240), fps.max(1)) {
            Ok(reader) => {
                let _ = tx.send(Ok(reader.format.clone()));
                reader.run(&s2, &stop2);
            }
            Err(e) => {
                let _ = tx.send(Err(e));
            }
        });
        let format = match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(f)) => f,
            Ok(Err(e)) => {
                let _ = thread.join();
                return Err(e);
            }
            Err(_) => {
                stop.store(true, Ordering::SeqCst);
                return Err(err_action("deviceBusy", "The camera did not open in time.", "chooseSource"));
            }
        };
        *open = Some(Open { device_id: device_id.to_string(), users, stop, thread: Some(thread), format: format.clone() });
        Ok(format)
    }

    pub fn release(&self, user: &'static str) {
        let mut open = self.open.lock().unwrap();
        if let Some(o) = open.as_mut() {
            o.users.remove(user);
            if o.users.is_empty() {
                if let Some(o) = open.take() {
                    o.close();
                }
            }
        }
    }

    pub fn latest(&self) -> Option<CameraFrame> {
        self.shared.lock().unwrap().latest.lock().unwrap().clone()
    }

    /// Increases with every frame.
    pub fn seq(&self) -> u64 {
        self.shared.lock().unwrap().seq.load(Ordering::SeqCst)
    }

    pub fn subscribe(&self, sink: Sink) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.shared.lock().unwrap().sinks.lock().unwrap().push((id, sink));
        id
    }

    pub fn on_lost(&self, handler: LostHandler) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.shared.lock().unwrap().on_lost.lock().unwrap().push((id, handler));
        id
    }

    pub fn unsubscribe(&self, id: u64) {
        let shared = self.shared.lock().unwrap().clone();
        shared.sinks.lock().unwrap().retain(|(i, _)| *i != id);
        shared.on_lost.lock().unwrap().retain(|(i, _)| *i != id);
    }

    /// A JPEG still of the camera, for the device picker and the setup preview, which asks
    /// several times a second. The camera stays open until `SNAPSHOT_KEEP` after the last
    /// request, so only the first one waits for it to start.
    pub fn snapshot(self: &Arc<Self>, p: &CameraSnapshotParams) -> Result<ThumbnailResult> {
        let start = self.seq();
        if self.hold_for_snapshot(&p.device_id)? {
            // Skip the first frames: auto exposure needs a moment after the camera starts.
            let deadline = Instant::now() + Duration::from_secs(4);
            let mut first: Option<Instant> = None;
            loop {
                let seq = self.seq();
                if seq > start && first.is_none() {
                    first = Some(Instant::now());
                }
                if let Some(f) = first {
                    if seq >= start + 8 || f.elapsed() > Duration::from_millis(1500) {
                        break;
                    }
                }
                if Instant::now() > deadline {
                    return Err(err_action("noFrames", "The camera sent no picture.", "chooseSource"));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        } else {
            // Already running; a request right after a failed start may still be waiting.
            let deadline = Instant::now() + Duration::from_secs(2);
            while self.latest().is_none() {
                if Instant::now() > deadline {
                    return Err(err_action("noFrames", "The camera sent no picture.", "chooseSource"));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let f = self.latest().ok_or_else(|| err("noFrames", "The camera sent no picture."))?;
        let (w, h) = fit_within(f.frame.width, f.frame.height, p.max_size.max(16));
        let small = image::scale(tandem_media::Frame::as_ref(&f.frame), w, h);
        let path = Path::new(&p.path);
        util::ensure_parent(path).ctx("writeFailed", "save camera snapshot")?;
        image::write_jpeg(path, small.as_ref(), 85).ctx("writeFailed", "save camera snapshot")?;
        Ok(ThumbnailResult { path: p.path.clone(), width: w, height: h })
    }

    /// Keep `device_id` open for snapshots until `SNAPSHOT_KEEP` from now. Returns whether
    /// the snapshot user had to open (or join) it just now.
    fn hold_for_snapshot(self: &Arc<Self>, device_id: &str) -> Result<bool> {
        let mut until = self.snapshot_until.lock().unwrap();
        let held = until.is_some() && {
            let open = self.open.lock().unwrap();
            open.as_ref().is_some_and(|o| o.device_id == device_id && o.alive() && o.users.contains("snapshot"))
        };
        if !held {
            self.acquire(device_id, "snapshot", 720, 30)?;
        }
        let reaper_needed = until.is_none();
        *until = Some(Instant::now() + SNAPSHOT_KEEP);
        if reaper_needed {
            let hub = Arc::clone(self);
            util::spawn("camera-snapshot", move || loop {
                std::thread::sleep(Duration::from_millis(250));
                let mut until = hub.snapshot_until.lock().unwrap();
                if until.is_none_or(|t| Instant::now() >= t) {
                    *until = None;
                    // Still under the lock, so a request arriving now opens it again.
                    hub.release("snapshot");
                    return;
                }
            });
        }
        Ok(!held)
    }
}

/// Scale `w`×`h` down so the longer side is at most `max`.
pub fn fit_within(w: u32, h: u32, max: u32) -> (u32, u32) {
    let s = (max as f64 / w.max(h).max(1) as f64).min(1.0);
    (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1))
}

enum Conversion {
    /// The reader converts to RGB32 for us.
    Rgb32,
    Nv12,
    Yuy2,
}

struct Reader {
    reader: IMFSourceReader,
    source: IMFMediaSource,
    format: VideoFormat,
    conversion: Conversion,
    /// Row direction of RGB32 output from a plain (not 2D) buffer: positive is top-down.
    rgb_stride_sign: isize,
    logged_layout: bool,
}

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

impl Reader {
    fn open(device_id: &str, max_height: u32, fps: u32) -> Result<Self> {
        unsafe {
            let attrs = mf::attributes(2)?;
            attrs.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID).ctx("captureFailed", "camera")?;
            attrs
                .SetString(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, &HSTRING::from(device_id))
                .ctx("captureFailed", "camera")?;
            let source = MFCreateDeviceSource(&attrs).map_err(|e| {
                if e.code().0 as u32 == 0x80070005 {
                    err_action("permissionDenied", "Windows blocked camera access.", "openPermissionSettings")
                } else {
                    err_action("sourceNotFound", "The camera is no longer available.", "chooseSource")
                }
            })?;
            let rattrs = mf::attributes(2)?;
            let _ = rattrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
            let reader = MFCreateSourceReaderFromMediaSource(&source, &rattrs).ctx("deviceBusy", "open camera")?;

            // Largest size up to max_height that keeps the frame rate; uncompressed first.
            let mut best: Option<((bool, u32, bool, i64), IMFMediaType)> = None;
            for i in 0..512 {
                let Ok(t) = reader.GetNativeMediaType(STREAM, i) else { break };
                let Ok(size) = t.GetUINT64(&MF_MT_FRAME_SIZE) else { continue };
                let (w, h) = mf::unpack(size);
                let rate = t.GetUINT64(&MF_MT_FRAME_RATE).map(mf::unpack).unwrap_or((30, 1));
                let rate = rate.0 as f64 / rate.1.max(1) as f64;
                let sub = t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
                if h > max_height || w == 0 || h == 0 {
                    continue;
                }
                let uncompressed = sub == MFVideoFormat_NV12 || sub == MFVideoFormat_YUY2;
                // Last: the rate nearest the one asked for (30 over 60 when 30 is wanted).
                let score = (rate + 0.5 >= fps as f64, h, uncompressed, -((rate - fps as f64).abs() * 100.0) as i64);
                if best.as_ref().is_none_or(|(s, _)| score > *s) {
                    best = Some((score, t));
                }
            }
            let (_, native) = best.ok_or_else(|| err_action("deviceBusy", "The camera offers no usable format.", "chooseSource"))?;
            reader.SetCurrentMediaType(STREAM, None, &native).ctx("deviceBusy", "camera format")?;
            let rate = native.GetUINT64(&MF_MT_FRAME_RATE).map(mf::unpack).unwrap_or((30, 1));
            // The rate the camera delivers: the reader does not convert frame rates.
            let rate = ((rate.0 as f64 / rate.1.max(1) as f64).round() as u32).max(1);

            // Partial types (major type and subtype only): the reader fills in size and
            // rate from the native type.
            let rgb = partial_type(&MFVideoFormat_RGB32)?;
            let conversion = if reader.SetCurrentMediaType(STREAM, None, &rgb).is_ok() {
                Conversion::Rgb32
            } else {
                let sub = native.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
                if sub == MFVideoFormat_NV12 {
                    Conversion::Nv12
                } else if sub == MFVideoFormat_YUY2 {
                    Conversion::Yuy2
                } else {
                    // Compressed (MJPG): ask the reader to decode to NV12 at least.
                    let nv12 = partial_type(&MFVideoFormat_NV12)?;
                    reader.SetCurrentMediaType(STREAM, None, &nv12).ctx("deviceBusy", "camera format")?;
                    Conversion::Nv12
                }
            };
            let _ = reader.SetStreamSelection(STREAM, true);
            let (w, h) = current_size(&reader).unwrap_or_else(|| mf::unpack(native.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0)));
            let rgb_stride_sign = current_stride_sign(&reader);
            Ok(Self {
                reader,
                source,
                format: VideoFormat { width: w, height: h, fps: rate },
                conversion,
                rgb_stride_sign,
                logged_layout: false,
            })
        }
    }

    fn run(mut self, shared: &Shared, stop: &AtomicBool) {
        let mut offset: Option<i64> = None;
        let mut lost: Option<String> = None;
        while !stop.load(Ordering::SeqCst) {
            let (mut flags, mut ts) = (0u32, 0i64);
            let mut sample: Option<IMFSample> = None;
            let r = unsafe { self.reader.ReadSample(STREAM, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)) };
            // Closed while waiting: a late frame must not reach a newer reader's users.
            if stop.load(Ordering::SeqCst) {
                break;
            }
            if let Err(e) = r {
                lost = Some(format!("The camera stopped: {}", e.message()));
                break;
            }
            if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 | MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
                lost = Some("The camera was disconnected.".into());
                break;
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                if let Some((w, h)) = unsafe { current_size(&self.reader) } {
                    log(format!("camera format changed to {w}x{h}"));
                    self.format.width = w;
                    self.format.height = h;
                }
                self.rgb_stride_sign = unsafe { current_stride_sign(&self.reader) };
            }
            let Some(sample) = sample else { continue };
            let Some(frame) = self.read_frame(&sample) else { continue };
            // Device timestamps are usually already on the system (QPC) clock, which keeps
            // capture latency out of the camera's timing. Otherwise anchor them to the
            // host clock once, so frame spacing stays exact.
            let ts = hns_to_nanos(ts);
            let host = ts + *offset.get_or_insert_with(|| {
                let lag = now_nanos() - ts;
                if (0..1_000_000_000).contains(&lag) {
                    0
                } else {
                    lag
                }
            });
            let cf = CameraFrame { frame: Arc::new(frame), host };
            *shared.latest.lock().unwrap() = Some(cf.clone());
            shared.seq.fetch_add(1, Ordering::SeqCst);
            for (_, sink) in shared.sinks.lock().unwrap().iter_mut() {
                sink(&cf);
            }
        }
        unsafe {
            let _ = self.source.Shutdown();
        }
        if let Some(reason) = lost {
            if !stop.load(Ordering::SeqCst) {
                log(&reason);
                for (_, h) in shared.on_lost.lock().unwrap().iter_mut() {
                    h(reason.clone());
                }
            }
        }
    }

    fn read_frame(&mut self, sample: &IMFSample) -> Option<Frame> {
        let (w, h) = (self.format.width, self.format.height);
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer().ok()?;
            let mut out = vec![0u8; (w * h * 4) as usize];
            if let Ok(b2) = buffer.cast::<IMF2DBuffer>() {
                let mut scan0: *mut u8 = std::ptr::null_mut();
                let mut pitch = 0i32;
                if b2.Lock2D(&mut scan0, &mut pitch).is_ok() {
                    self.log_layout("2D buffer", pitch as isize);
                    let len = b2.GetContiguousLength().unwrap_or(0) as usize;
                    self.copy(scan0, pitch as isize, w, h, self.plane_rows(len, pitch.unsigned_abs() as usize), &mut out);
                    let _ = b2.Unlock2D();
                    return Some(Frame { data: out, width: w, height: h });
                }
            }
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut ptr, None, Some(&mut len)).ok()?;
            let pitch = match self.conversion {
                // Media Foundation video is top-down unless the type's stride is negative.
                Conversion::Rgb32 => self.rgb_stride_sign * (w * 4) as isize,
                Conversion::Nv12 => w as isize,
                Conversion::Yuy2 => (w * 2) as isize,
            };
            self.log_layout("plain buffer", pitch);
            let start = if pitch < 0 { ptr.offset(-pitch * (h as isize - 1)) } else { ptr };
            let px = (w * h) as usize;
            let need = match self.conversion {
                Conversion::Rgb32 => px * 4,
                Conversion::Nv12 => px * 3 / 2,
                Conversion::Yuy2 => px * 2,
            };
            if (len as usize) < need {
                let _ = buffer.Unlock();
                return None;
            }
            self.copy(start, pitch, w, h, self.plane_rows(len as usize, pitch.unsigned_abs()), &mut out);
            let _ = buffer.Unlock();
            Some(Frame { data: out, width: w, height: h })
        }
    }

    fn log_layout(&mut self, buffer: &str, pitch: isize) {
        if !self.logged_layout {
            self.logged_layout = true;
            let conv = match self.conversion {
                Conversion::Rgb32 => "RGB32",
                Conversion::Nv12 => "NV12",
                Conversion::Yuy2 => "YUY2",
            };
            log(format!("camera frames: {conv}, {buffer}, pitch {pitch}, {}x{}", self.format.width, self.format.height));
        }
    }

    /// Rows in the NV12 luma plane: decoders may pad the height (1080 → 1088), which
    /// moves the chroma plane down. Found from the buffer length.
    fn plane_rows(&self, len: usize, pitch: usize) -> usize {
        let h = self.format.height as usize;
        if !matches!(self.conversion, Conversion::Nv12) || pitch == 0 {
            return h;
        }
        let rows = len * 2 / 3 / pitch;
        if rows >= h && rows <= h + 64 {
            rows
        } else {
            h
        }
    }

    /// Convert from a locked buffer whose top row is at `scan0`, rows `pitch` bytes apart;
    /// for NV12 the chroma plane starts `luma_rows` rows down.
    unsafe fn copy(&self, scan0: *const u8, pitch: isize, w: u32, h: u32, luma_rows: usize, out: &mut [u8]) {
        let row = (w * 4) as usize;
        match self.conversion {
            Conversion::Rgb32 => {
                for y in 0..h as isize {
                    let src = std::slice::from_raw_parts(scan0.offset(y * pitch), row);
                    let dst = &mut out[y as usize * row..(y as usize + 1) * row];
                    dst.copy_from_slice(src);
                    // RGB32's fourth byte is padding, often zero: make it opaque.
                    for px in dst.as_chunks_mut::<4>().0 {
                        px[3] = 255;
                    }
                }
            }
            Conversion::Nv12 => {
                let p = pitch.unsigned_abs();
                let y = std::slice::from_raw_parts(scan0, p * h as usize);
                let uv = std::slice::from_raw_parts(scan0.add(p * luma_rows), p * h as usize / 2);
                tandem_media::color::nv12_to_bgra(y, p, uv, p, w, h, out);
            }
            Conversion::Yuy2 => {
                let p = pitch.unsigned_abs();
                let src = std::slice::from_raw_parts(scan0, p * h as usize);
                tandem_media::color::yuy2_to_bgra(src, p, w, h, out);
            }
        }
    }
}

fn partial_type(subtype: &windows::core::GUID) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType().ctx("captureFailed", "MFCreateMediaType")?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ctx("captureFailed", "media type")?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype).ctx("captureFailed", "media type")?;
        Ok(t)
    }
}

/// The frame size the reader delivers now.
unsafe fn current_size(reader: &IMFSourceReader) -> Option<(u32, u32)> {
    let t = reader.GetCurrentMediaType(STREAM).ok()?;
    let (w, h) = mf::unpack(t.GetUINT64(&MF_MT_FRAME_SIZE).ok()?);
    (w > 0 && h > 0).then_some((w, h))
}

/// Sign of the output type's default stride: -1 for bottom-up, else 1 (top-down, the
/// Media Foundation default when the type does not say).
unsafe fn current_stride_sign(reader: &IMFSourceReader) -> isize {
    let stride = reader.GetCurrentMediaType(STREAM).ok().and_then(|t| t.GetUINT32(&MF_MT_DEFAULT_STRIDE).ok()).map(|s| s as i32);
    if stride.is_some_and(|s| s < 0) {
        -1
    } else {
        1
    }
}
