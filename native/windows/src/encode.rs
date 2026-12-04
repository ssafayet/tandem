//! H.264 and AAC encoding with Media Foundation transforms.
//!
//! Hardware H.264 encoders are asynchronous MFTs (they ask for input and announce output
//! through events); the software ones are synchronous. [`Mft`] drives both. A hardware
//! encoder is only used after a short trial encode succeeds, since some drivers refuse
//! system-memory input; otherwise the Microsoft software encoder is used.

use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::{Interface, GUID};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Variant::VARIANT;

use crate::mf;
use crate::output::log;
use crate::util::{err, hns_to_nanos, Context, Result};

/// One encoded access unit / audio frame.
pub struct Encoded {
    pub data: Vec<u8>,
    pub pts: i64,
    pub duration: i64,
    pub keyframe: bool,
}

/// A configured transform, synchronous or asynchronous.
struct Mft {
    transform: IMFTransform,
    /// Shut down on drop, so a hardware encoder session is released at once.
    activate: Option<IMFActivate>,
    /// An output sample ProcessOutput did not fill, reused for the next call.
    spare: Option<IMFSample>,
    events: Option<IMFMediaEventGenerator>,
    need_input: u32,
    provides_samples: bool,
    output_size: u32,
    drained: bool,
}

const STALL: Duration = Duration::from_secs(5);

impl Mft {
    fn activate(activate: &IMFActivate, what: &str) -> Result<Self> {
        let transform: IMFTransform = unsafe { activate.ActivateObject() }.ctx("encoderFailed", what)?;
        match Self::new(transform) {
            Ok(mut m) => {
                m.activate = Some(activate.clone());
                Ok(m)
            }
            Err(e) => {
                unsafe {
                    let _ = activate.ShutdownObject();
                }
                Err(e)
            }
        }
    }

    fn new(transform: IMFTransform) -> Result<Self> {
        let is_async = unsafe { transform.GetAttributes().ok().and_then(|a| a.GetUINT32(&MF_TRANSFORM_ASYNC).ok()) } == Some(1);
        let events = if is_async {
            unsafe {
                let attrs = transform.GetAttributes().ctx("encoderFailed", "encoder attributes")?;
                attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).ctx("encoderFailed", "unlock async encoder")?;
            }
            Some(transform.cast::<IMFMediaEventGenerator>().ctx("encoderFailed", "encoder events")?)
        } else {
            None
        };
        Ok(Self {
            transform,
            activate: None,
            spare: None,
            events,
            need_input: 0,
            provides_samples: false,
            output_size: 0,
            drained: false,
        })
    }

    /// Call once the media types are set.
    fn begin(&mut self) -> Result<()> {
        unsafe {
            let info = self.transform.GetOutputStreamInfo(0).ctx("encoderFailed", "output stream info")?;
            let flags = MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32;
            self.provides_samples = info.dwFlags & flags != 0;
            self.output_size = info.cbSize;
            self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).ctx("encoderFailed", "begin streaming")?;
            self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).ctx("encoderFailed", "start of stream")?;
        }
        Ok(())
    }

    fn push(&mut self, sample: &IMFSample) -> Result<Vec<IMFSample>> {
        let mut out = Vec::new();
        if self.events.is_some() {
            let deadline = Instant::now() + STALL;
            loop {
                self.pump(&mut out)?;
                if self.need_input > 0 {
                    break;
                }
                if Instant::now() > deadline {
                    return Err(err("encoderFailed", "The encoder stopped accepting frames."));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            unsafe { self.transform.ProcessInput(0, sample, 0) }.ctx("encoderFailed", "encode")?;
            self.need_input -= 1;
            self.pump(&mut out)?;
        } else {
            loop {
                match unsafe { self.transform.ProcessInput(0, sample, 0) } {
                    Ok(()) => break,
                    Err(e) if e.code() == MF_E_NOTACCEPTING => {
                        let before = out.len();
                        self.pull(&mut out)?;
                        if out.len() == before {
                            return Err(err("encoderFailed", "The encoder refused a frame."));
                        }
                    }
                    Err(e) => return Err(e).ctx("encoderFailed", "encode"),
                }
            }
            self.pull(&mut out)?;
        }
        Ok(out)
    }

    /// Finish the stream and collect what the encoder still holds.
    fn drain(&mut self) -> Result<Vec<IMFSample>> {
        let mut out = Vec::new();
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).ctx("encoderFailed", "drain")?;
        }
        if self.events.is_some() {
            let deadline = Instant::now() + STALL;
            while !self.drained && Instant::now() < deadline {
                self.pump(&mut out)?;
                std::thread::sleep(Duration::from_millis(1));
            }
        } else {
            self.pull(&mut out)?;
        }
        Ok(out)
    }

    /// Synchronous: take outputs until the encoder needs more input.
    fn pull(&mut self, out: &mut Vec<IMFSample>) -> Result<()> {
        while let Some(s) = self.process_output()? {
            out.push(s);
        }
        Ok(())
    }

    /// Asynchronous: handle every queued event without waiting.
    fn pump(&mut self, out: &mut Vec<IMFSample>) -> Result<()> {
        let Some(events) = self.events.clone() else { return Ok(()) };
        loop {
            let ev = match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(ev) => ev,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                Err(e) => return Err(e).ctx("encoderFailed", "encoder event"),
            };
            let ty = unsafe { ev.GetType() }.unwrap_or(0) as i32;
            if ty == METransformNeedInput.0 {
                self.need_input += 1;
            } else if ty == METransformHaveOutput.0 {
                if let Some(s) = self.process_output()? {
                    out.push(s);
                }
            } else if ty == METransformDrainComplete.0 {
                self.drained = true;
            } else if ty == MEError.0 {
                let status = unsafe { ev.GetStatus() }.unwrap_or_default();
                return Err(err("encoderFailed", format!("The encoder failed (0x{:08X}).", status.0 as u32)));
            }
        }
    }

    fn process_output(&mut self) -> Result<Option<IMFSample>> {
        for _ in 0..3 {
            let sample = if self.provides_samples {
                None
            } else if let Some(s) = self.spare.take() {
                Some(s)
            } else {
                // cbSize is the encoder's own bound; 1 MB when it gives none.
                let size = if self.output_size > 0 { self.output_size } else { 1 << 20 };
                Some(mf::empty_sample(size)?)
            };
            let mut buf = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(sample),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            };
            let mut status = 0u32;
            let r = unsafe { self.transform.ProcessOutput(0, std::slice::from_mut(&mut buf), &mut status) };
            let sample = ManuallyDrop::into_inner(buf.pSample);
            drop(ManuallyDrop::into_inner(buf.pEvents));
            match r {
                Ok(()) => return Ok(sample),
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                    if !self.provides_samples {
                        self.spare = sample;
                    }
                    return Ok(None);
                }
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => unsafe {
                    // The encoder changed its output format (often: now it knows SPS/PPS).
                    let t = self.transform.GetOutputAvailableType(0, 0).ctx("encoderFailed", "new output type")?;
                    self.transform.SetOutputType(0, &t, 0).ctx("encoderFailed", "set new output type")?;
                    let info = self.transform.GetOutputStreamInfo(0).ctx("encoderFailed", "output stream info")?;
                    self.output_size = info.cbSize;
                    self.spare = None;
                },
                Err(e) => return Err(e).ctx("encoderFailed", "read encoded output"),
            }
        }
        Ok(None)
    }
}

impl Drop for Mft {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
            if let Some(a) = self.activate.take() {
                let _ = a.ShutdownObject();
            }
        }
    }
}

fn set_codec(api: &ICodecAPI, key: &GUID, value: impl Into<VARIANT>) -> bool {
    let v: VARIANT = value.into();
    unsafe { api.SetValue(key, &v).is_ok() }
}

fn h264_candidates(hardware: bool) -> Vec<IMFActivate> {
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    let flags = if hardware {
        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER
    } else {
        MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER
    };
    mf::enum_transforms(MFT_CATEGORY_VIDEO_ENCODER, flags, None, Some(output))
}

/// Hardware H.264 encoders that run on the GPU with this adapter LUID (MFTEnum2, Windows 10
/// 1703+). Empty where MFTEnum2 is missing or the GPU has no encoder (common for one of the
/// two GPUs in a laptop).
fn h264_hardware_on(luid: windows::Win32::Foundation::LUID) -> Vec<IMFActivate> {
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    unsafe {
        let Ok(attrs) = mf::attributes(1) else { return Vec::new() };
        let bytes = std::slice::from_raw_parts(&luid as *const _ as *const u8, std::mem::size_of_val(&luid));
        if attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, bytes).is_err() {
            return Vec::new();
        }
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
        if MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, flags, None, Some(&output), &attrs, &mut list, &mut count).is_err() || list.is_null() {
            return Vec::new();
        }
        let items = std::slice::from_raw_parts_mut(list, count as usize);
        let result = items.iter_mut().filter_map(|a| a.take()).collect();
        windows::Win32::System::Com::CoTaskMemFree(Some(list as *const _));
        result
    }
}

pub fn hardware_h264_available() -> bool {
    std::env::var_os("TANDEM_SOFTWARE_ENCODER").is_none() && !h264_candidates(true).is_empty()
}

/// Trial results per hardware encoder index and size, so the trial runs once per process.
type TrialKey = (usize, u32, u32);
static TRIALS: Mutex<Option<HashMap<TrialKey, bool>>> = Mutex::new(None);

pub struct H264Encoder {
    mft: Mft,
    codec: Option<ICodecAPI>,
    width: u32,
    height: u32,
    fps: u32,
}

impl H264Encoder {
    /// `width`/`height` even. Prefers a hardware encoder that passes a trial encode.
    pub fn new(width: u32, height: u32, fps: u32, bitrate: u32) -> Result<Self> {
        if std::env::var_os("TANDEM_SOFTWARE_ENCODER").is_none() {
            for (i, activate) in h264_candidates(true).iter().enumerate() {
                let key = (i, width, height);
                let known = TRIALS.lock().unwrap().get_or_insert_with(HashMap::new).get(&key).copied();
                if known == Some(false) {
                    continue;
                }
                if known.is_none() {
                    let ok = Self::configure(activate, width, height, fps, bitrate).and_then(|mut e| e.trial()).is_ok();
                    TRIALS.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, ok);
                    if !ok {
                        log(format!("hardware H.264 encoder #{i} failed its trial at {width}x{height}; skipping it"));
                        continue;
                    }
                }
                // A fresh instance: the trial ended its stream.
                let fresh = h264_candidates(true);
                if let Some(a) = fresh.get(i) {
                    if let Ok(e) = Self::configure(a, width, height, fps, bitrate) {
                        log(format!("H.264: hardware encoder at {width}x{height}"));
                        return Ok(e);
                    }
                }
            }
        }
        let mut last = err("encoderFailed", "No H.264 encoder is available.");
        for activate in h264_candidates(false) {
            match Self::configure(&activate, width, height, fps, bitrate) {
                Ok(e) => {
                    log(format!("H.264: software encoder at {width}x{height}"));
                    return Ok(e);
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// A hardware encoder on the export GPU that takes NV12 textures directly, if that GPU has
    /// one and it passes a trial with GPU frames. `black` makes NV12 textures for the trial.
    pub fn new_gpu(width: u32, height: u32, fps: u32, bitrate: u32, gpu: &crate::gpu::Gpu, black: &dyn Fn() -> Result<ID3D11Texture2D>) -> Result<Self> {
        if std::env::var_os("TANDEM_SOFTWARE_ENCODER").is_some() {
            return Err(err("encoderFailed", "software encoding requested"));
        }
        let mut last = err("encoderFailed", "no hardware encoder on this GPU");
        for (i, activate) in h264_hardware_on(gpu.luid).iter().enumerate() {
            let attempt = Self::configure_with(activate, width, height, fps, bitrate, Some(&gpu.manager)).and_then(|mut e| {
                e.trial_with(&|pts, dur| crate::gpu::texture_sample(&black()?, pts, dur))?;
                drop(e);
                // A fresh instance from a fresh activation object: the trial ended its stream
                // and shut its activation object down.
                let fresh = h264_hardware_on(gpu.luid);
                let a = fresh.get(i).ok_or_else(|| err("encoderFailed", "the encoder went away"))?;
                Self::configure_with(a, width, height, fps, bitrate, Some(&gpu.manager))
            });
            match attempt {
                Ok(e) => {
                    log(format!("H.264: hardware encoder at {width}x{height}, GPU frames"));
                    return Ok(e);
                }
                Err(e) => {
                    log(format!("H.264: GPU-frame encoding unavailable: {}", e.message));
                    last = e;
                }
            }
        }
        Err(last)
    }

    fn configure(activate: &IMFActivate, width: u32, height: u32, fps: u32, bitrate: u32) -> Result<Self> {
        Self::configure_with(activate, width, height, fps, bitrate, None)
    }

    fn configure_with(activate: &IMFActivate, width: u32, height: u32, fps: u32, bitrate: u32, d3d: Option<&IMFDXGIDeviceManager>) -> Result<Self> {
        unsafe {
            let mut mft = Mft::activate(activate, "create H.264 encoder")?;
            let t = &mft.transform;
            if let Some(manager) = d3d {
                // The device goes in before any media type.
                let aware = t.GetAttributes().ok().and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).ok()) == Some(1);
                if !aware {
                    return Err(err("encoderFailed", "the encoder does not take Direct3D 11 frames"));
                }
                t.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize).ctx("encoderFailed", "give the encoder the GPU")?;
            }
            // Encoders read these when the types are negotiated, so they go first.
            let codec = t.cast::<ICodecAPI>().ok();
            if let Some(api) = &codec {
                set_codec(api, &CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32);
                set_codec(api, &CODECAPI_AVEncCommonMeanBitRate, bitrate);
                set_codec(api, &CODECAPI_AVEncMPVGOPSize, fps.max(1) * 2);
                if !set_codec(api, &CODECAPI_AVEncMPVDefaultBPictureCount, 0u32) {
                    log("H.264: encoder refused B-frame count 0");
                }
                set_codec(api, &CODECAPI_AVLowLatencyMode, true);
            }
            let out = mf::video_type(&MFVideoFormat_H264, width, height, fps)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate).ctx("encoderFailed", "bitrate")?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32).ctx("encoderFailed", "profile")?;
            t.SetOutputType(0, &out, 0).ctx("encoderFailed", "H.264 output type")?;
            let inp = mf::video_type(&MFVideoFormat_NV12, width, height, fps)?;
            if t.SetInputType(0, &inp, 0).is_err() {
                // Some encoders want one of their own NV12 types with our size filled in.
                let mut set = false;
                for i in 0..32 {
                    let Ok(avail) = t.GetInputAvailableType(0, i) else { break };
                    if avail.GetGUID(&MF_MT_SUBTYPE).ok() != Some(MFVideoFormat_NV12) {
                        continue;
                    }
                    let _ = avail.SetUINT64(&MF_MT_FRAME_SIZE, mf::pack(width, height));
                    let _ = avail.SetUINT64(&MF_MT_FRAME_RATE, mf::pack(fps.max(1), 1));
                    if t.SetInputType(0, &avail, 0).is_ok() {
                        set = true;
                        break;
                    }
                }
                if !set {
                    return Err(err("encoderFailed", "The H.264 encoder does not accept NV12 input."));
                }
            }
            mft.begin()?;
            Ok(Self { mft, codec, width, height, fps })
        }
    }

    /// Encode a few black frames; fails if the encoder errors, produces nothing, or
    /// reorders frames (B-frames it would not turn off), which the muxer cannot take.
    fn trial(&mut self) -> Result<()> {
        let frame = black_nv12(self.width, self.height);
        self.trial_with(&|pts, dur| mf::sample_from(&frame, pts, dur))
    }

    fn trial_with(&mut self, sample: &dyn Fn(i64, i64) -> Result<IMFSample>) -> Result<()> {
        let step = 1_000_000_000 / self.fps.max(1) as i64;
        let mut out = Vec::new();
        for i in 0..8 {
            out.extend(self.encode_sample(&sample(i * step, step)?, i == 0)?);
        }
        out.extend(self.finish()?);
        if out.is_empty() {
            return Err(err("encoderFailed", "The encoder produced no output."));
        }
        if out.windows(2).any(|w| w[1].pts <= w[0].pts) {
            return Err(err("encoderFailed", "The encoder reorders frames."));
        }
        Ok(())
    }

    /// Encode one NV12 frame (`width * height * 3 / 2` bytes) at `pts` ns.
    pub fn encode(&mut self, nv12: &[u8], pts: i64, duration: i64, force_keyframe: bool) -> Result<Vec<Encoded>> {
        self.encode_sample(&mf::sample_from(nv12, pts, duration)?, force_keyframe)
    }

    /// Encode a prepared sample (system memory, or a GPU texture for a `new_gpu` encoder).
    pub fn encode_sample(&mut self, sample: &IMFSample, force_keyframe: bool) -> Result<Vec<Encoded>> {
        if force_keyframe {
            if let Some(api) = &self.codec {
                set_codec(api, &CODECAPI_AVEncVideoForceKeyFrame, 1u32);
            }
        }
        let out = self.mft.push(sample)?;
        out.iter().map(to_encoded_video).collect()
    }

    pub fn finish(&mut self) -> Result<Vec<Encoded>> {
        let out = self.mft.drain()?;
        out.iter().map(to_encoded_video).collect()
    }

    /// SPS + PPS (Annex B), once the encoder reports them.
    pub fn sequence_header(&self) -> Option<Vec<u8>> {
        let t = unsafe { self.mft.transform.GetOutputCurrentType(0) }.ok()?;
        mf::blob(&t.cast().ok()?, &MF_MT_MPEG_SEQUENCE_HEADER).filter(|b| !b.is_empty())
    }
}

fn black_nv12(width: u32, height: u32) -> Vec<u8> {
    let y = (width * height) as usize;
    let mut v = vec![16u8; y + y / 2];
    v[y..].fill(128);
    v
}

/// IDR present: NAL unit type 5 in an Annex B access unit.
fn has_idr(data: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            if data[i + 3] & 0x1f == 5 {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

fn to_encoded_video(s: &IMFSample) -> Result<Encoded> {
    let data = mf::sample_bytes(s)?;
    let pts = hns_to_nanos(unsafe { s.GetSampleTime() }.unwrap_or(0));
    let duration = hns_to_nanos(unsafe { s.GetSampleDuration() }.unwrap_or(0));
    let clean = unsafe { s.GetUINT32(&MFSampleExtension_CleanPoint) }.ok() == Some(1);
    let keyframe = clean || has_idr(&data);
    Ok(Encoded { data, pts, duration, keyframe })
}

pub struct AacEncoder {
    mft: Mft,
    sample_rate: u32,
    channels: u32,
    /// Fallback times for outputs without a timestamp.
    next_pts: Option<i64>,
}

impl AacEncoder {
    /// AAC-LC from 16-bit PCM. `bitrate` is snapped to 96/128/160/192 kbit/s.
    pub fn new(sample_rate: u32, channels: u32, bitrate: u32) -> Result<Self> {
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_AAC };
        let list = mf::enum_transforms(
            MFT_CATEGORY_AUDIO_ENCODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(output),
        );
        let mut last = err("encoderFailed", "No AAC encoder is available.");
        for activate in &list {
            for input_first in [true, false] {
                match Self::configure(activate, sample_rate, channels, bitrate, input_first) {
                    Ok(e) => return Ok(e),
                    Err(e) => last = e,
                }
            }
        }
        Err(last)
    }

    fn configure(activate: &IMFActivate, sample_rate: u32, channels: u32, bitrate: u32, input_first: bool) -> Result<Self> {
        unsafe {
            let mut mft = Mft::activate(activate, "create AAC encoder")?;
            let t = &mft.transform;
            let inp = mf::audio_pcm_type(&MFAudioFormat_PCM, sample_rate, channels, 16)?;
            let out = MFCreateMediaType().ctx("encoderFailed", "MFCreateMediaType")?;
            let bytes = [12_000u32, 16_000, 20_000, 24_000].into_iter().min_by_key(|b| (*b as i64 - bitrate as i64 / 8).abs()).unwrap_or(16_000);
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).ctx("encoderFailed", "media type")?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC).ctx("encoderFailed", "media type")?;
            out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).ctx("encoderFailed", "bits")?;
            out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate).ctx("encoderFailed", "sample rate")?;
            out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels).ctx("encoderFailed", "channels")?;
            out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes).ctx("encoderFailed", "bitrate")?;
            out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0).ctx("encoderFailed", "payload")?;
            out.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29).ctx("encoderFailed", "profile")?;
            if input_first {
                t.SetInputType(0, &inp, 0).ctx("encoderFailed", "AAC input type")?;
                t.SetOutputType(0, &out, 0).ctx("encoderFailed", "AAC output type")?;
            } else {
                t.SetOutputType(0, &out, 0).ctx("encoderFailed", "AAC output type")?;
                t.SetInputType(0, &inp, 0).ctx("encoderFailed", "AAC input type")?;
            }
            mft.begin()?;
            Ok(Self { mft, sample_rate, channels, next_pts: None })
        }
    }

    /// Encode interleaved 16-bit samples starting at `pts` ns.
    pub fn encode(&mut self, pcm: &[i16], pts: i64) -> Result<Vec<Encoded>> {
        let frames = pcm.len() as i64 / self.channels.max(1) as i64;
        let duration = frames * 1_000_000_000 / self.sample_rate as i64;
        let bytes = unsafe { std::slice::from_raw_parts(pcm.as_ptr() as *const u8, pcm.len() * 2) };
        let sample = mf::sample_from(bytes, pts, duration)?;
        if self.next_pts.is_none() {
            self.next_pts = Some(pts);
        }
        let out = self.mft.push(&sample)?;
        out.iter().map(|s| self.encoded_from(s)).collect()
    }

    pub fn finish(&mut self) -> Result<Vec<Encoded>> {
        let out = self.mft.drain()?;
        out.iter().map(|s| self.encoded_from(s)).collect()
    }

    fn encoded_from(&mut self, s: &IMFSample) -> Result<Encoded> {
        let data = mf::sample_bytes(s)?;
        let frame = 1024 * 1_000_000_000 / self.sample_rate as i64;
        let pts = match unsafe { s.GetSampleTime() } {
            Ok(t) => hns_to_nanos(t),
            Err(_) => self.next_pts.unwrap_or(0),
        };
        self.next_pts = Some(pts + frame);
        Ok(Encoded { data, pts, duration: frame, keyframe: true })
    }
}
