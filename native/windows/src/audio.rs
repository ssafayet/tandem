//! Microphone and system audio with WASAPI (shared mode), plus the level meter.
//!
//! Every capture delivers interleaved `f32` at [`SAMPLE_RATE`] with the requested channel
//! count, stamped with the QPC time of its first sample. Windows converts formats for us
//! when it can (AUTOCONVERTPCM); otherwise we convert from the device's mix format.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::Duration;

use tandem_media::audio::{remix, LevelMeter, Resampler};
use tandem_protocol::{Device, Event};
use windows::core::{GUID, HSTRING};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};

use crate::output;
use crate::util::{self, err, err_action, hns_to_nanos, Context, Result};

pub const SAMPLE_RATE: u32 = 48_000;

fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ctx("captureFailed", "audio device list")
}

fn device_id(d: &IMMDevice) -> Option<String> {
    unsafe {
        let p = d.GetId().ok()?;
        let s = util::from_pwstr(p);
        CoTaskMemFree(Some(p.0 as *const _));
        Some(s)
    }
}

fn device_name(d: &IMMDevice) -> String {
    unsafe {
        let Ok(store) = d.OpenPropertyStore(STGM_READ) else { return String::new() };
        let Ok(v) = store.GetValue(&PKEY_Device_FriendlyName) else { return String::new() };
        windows::core::BSTR::try_from(&v).map(|b| b.to_string()).unwrap_or_default()
    }
}

pub fn list_microphones() -> Vec<Device> {
    let Ok(e) = enumerator() else { return Vec::new() };
    let default = unsafe { e.GetDefaultAudioEndpoint(eCapture, eConsole) }.ok().and_then(|d| device_id(&d));
    let Ok(list) = (unsafe { e.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) }) else { return Vec::new() };
    let n = unsafe { list.GetCount() }.unwrap_or(0);
    let mut out: Vec<Device> = (0..n)
        .filter_map(|i| unsafe { list.Item(i) }.ok())
        .filter_map(|d| {
            let id = device_id(&d)?;
            Some(Device { is_default: default.as_deref() == Some(id.as_str()), name: device_name(&d), id })
        })
        .collect();
    out.sort_by_key(|d| !d.is_default);
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioSource {
    /// Endpoint id from [`list_microphones`]; empty or "default" for the default microphone.
    Microphone(String),
    /// What the default output device plays.
    SystemLoopback,
}

pub type OnData = Box<dyn FnMut(i64, &[f32]) + Send>;
pub type OnLost = Box<dyn FnOnce(String) + Send>;

/// A running capture; stops when dropped.
pub struct AudioCapture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AudioCapture {
    /// Open the device and start delivering audio on a capture thread.
    pub fn start(source: AudioSource, channels: u16, on_data: OnData, on_lost: OnLost) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
        let stop2 = stop.clone();
        let thread = util::spawn("audio", move || {
            let stream = match Stream::open(&source, channels) {
                Ok(s) => {
                    let _ = ready_tx.send(Ok(()));
                    s
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            stream.run(&stop2, on_data, on_lost);
        });
        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => Ok(Self { stop, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                stop.store(true, Ordering::SeqCst);
                Err(err("deviceBusy", "The audio device did not open in time."))
            }
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone, Copy, Debug)]
enum SampleFormat {
    F32,
    I16,
    I24,
    I32,
}

struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    format: SampleFormat,
    device_channels: u16,
    device_rate: u32,
    channels: u16,
    /// Plays silence on the output device during loopback, since WASAPI loopback delivers no
    /// packets while nothing plays.
    keep_alive: Option<(IAudioClient, IAudioRenderClient, u32)>,
}

/// WAVEFORMATEXTENSIBLE for float32 at our rate.
fn float_format(channels: u16) -> WAVEFORMATEXTENSIBLE {
    let mut f = WAVEFORMATEXTENSIBLE::default();
    f.Format.wFormatTag = WAVE_FORMAT_EXTENSIBLE as u16;
    f.Format.nChannels = channels;
    f.Format.nSamplesPerSec = SAMPLE_RATE;
    f.Format.wBitsPerSample = 32;
    f.Format.nBlockAlign = channels * 4;
    f.Format.nAvgBytesPerSec = SAMPLE_RATE * channels as u32 * 4;
    f.Format.cbSize = (std::mem::size_of::<WAVEFORMATEXTENSIBLE>() - std::mem::size_of::<WAVEFORMATEX>()) as u16;
    f.Samples.wValidBitsPerSample = 32;
    f.dwChannelMask = if channels == 1 { 0x4 } else { 0x3 };
    f.SubFormat = KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
    f
}

/// Sample format of a WAVEFORMATEX(TENSIBLE).
unsafe fn parse_format(f: *const WAVEFORMATEX) -> Option<(SampleFormat, u16, u32)> {
    let w = &*f;
    let tag = w.wFormatTag as u32;
    let bits = w.wBitsPerSample;
    let float = if tag == WAVE_FORMAT_EXTENSIBLE {
        let ext = &*(f as *const WAVEFORMATEXTENSIBLE);
        let sub: GUID = ext.SubFormat;
        if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
            true
        } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
            false
        } else {
            return None;
        }
    } else if tag == WAVE_FORMAT_IEEE_FLOAT {
        true
    } else if tag == WAVE_FORMAT_PCM {
        false
    } else {
        return None;
    };
    let fmt = match (float, bits) {
        (true, 32) => SampleFormat::F32,
        (false, 16) => SampleFormat::I16,
        (false, 24) => SampleFormat::I24,
        (false, 32) => SampleFormat::I32,
        _ => return None,
    };
    Some((fmt, w.nChannels, w.nSamplesPerSec))
}

impl Stream {
    fn open(source: &AudioSource, channels: u16) -> Result<Self> {
        unsafe {
            let e = enumerator()?;
            let device = match source {
                AudioSource::Microphone(id) if id.is_empty() || id == "default" => e.GetDefaultAudioEndpoint(eCapture, eConsole),
                AudioSource::Microphone(id) => e.GetDevice(&HSTRING::from(id.as_str())),
                AudioSource::SystemLoopback => e.GetDefaultAudioEndpoint(eRender, eConsole),
            }
            .map_err(|_| err_action("sourceNotFound", "The audio device is no longer available.", "chooseSource"))?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).ctx("deviceBusy", "open audio device")?;
            let loopback = matches!(source, AudioSource::SystemLoopback);
            let base = if loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
            let buffer_hns = 2_000_000; // 200 ms
            let wanted = float_format(channels);
            let converted = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                base | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                buffer_hns,
                0,
                &wanted.Format,
                None,
            );
            let (format, device_channels, device_rate, client) = if converted.is_ok() {
                (SampleFormat::F32, channels, SAMPLE_RATE, client)
            } else {
                // A fresh client in the device's own format; we convert.
                let client: IAudioClient = device.Activate(CLSCTX_ALL, None).ctx("deviceBusy", "open audio device")?;
                let mix = client.GetMixFormat().ctx("deviceBusy", "audio format")?;
                let parsed = parse_format(mix);
                let r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, base, buffer_hns, 0, mix, None);
                CoTaskMemFree(Some(mix as *const _));
                r.ctx("deviceBusy", "start audio device")?;
                let (f, ch, rate) = parsed.ok_or_else(|| err("captureFailed", "Unsupported audio format."))?;
                (f, ch, rate, client)
            };
            let capture: IAudioCaptureClient = client.GetService().ctx("captureFailed", "audio capture service")?;
            let keep_alive = if loopback { silent_renderer(&device).ok() } else { None };
            client.Start().ctx("captureFailed", "start audio capture")?;
            Ok(Self { client, capture, format, device_channels, device_rate, channels, keep_alive })
        }
    }

    fn run(self, stop: &AtomicBool, mut on_data: OnData, on_lost: OnLost) {
        let mut resampler = (self.device_rate != SAMPLE_RATE).then(|| Resampler::new(self.device_rate, SAMPLE_RATE, self.channels));
        let mut buf: Vec<f32> = Vec::new();
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
            if let Some((client, render, frames)) = &self.keep_alive {
                unsafe {
                    let padding = client.GetCurrentPadding().unwrap_or(*frames);
                    let n = frames.saturating_sub(padding);
                    if n > 0 && render.GetBuffer(n).is_ok() {
                        let _ = render.ReleaseBuffer(n, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
                    }
                }
            }
            loop {
                let packet = match unsafe { self.capture.GetNextPacketSize() } {
                    Ok(n) => n,
                    Err(e) => {
                        let reason = if e.code() == AUDCLNT_E_DEVICE_INVALIDATED {
                            "The audio device was disconnected.".to_string()
                        } else {
                            format!("Audio capture stopped: {}", e.message())
                        };
                        unsafe {
                            let _ = self.client.Stop();
                        }
                        on_lost(reason);
                        return;
                    }
                };
                if packet == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let (mut frames, mut flags, mut qpc) = (0u32, 0u32, 0u64);
                if unsafe { self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc)) }.is_err() {
                    break;
                }
                let n = frames as usize * self.device_channels as usize;
                buf.clear();
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    buf.resize(n, 0.0);
                } else {
                    unsafe { convert(self.format, data, n, &mut buf) };
                }
                unsafe {
                    let _ = self.capture.ReleaseBuffer(frames);
                }
                let mut samples = if self.device_channels != self.channels {
                    remix(&buf, self.device_channels, self.channels)
                } else {
                    std::mem::take(&mut buf)
                };
                if let Some(r) = resampler.as_mut() {
                    samples = r.process(&samples);
                }
                on_data(hns_to_nanos(qpc as i64), &samples);
                if buf.capacity() == 0 {
                    buf = samples;
                }
            }
        }
        unsafe {
            let _ = self.client.Stop();
            if let Some((client, _, _)) = &self.keep_alive {
                let _ = client.Stop();
            }
        }
    }
}

unsafe fn convert(format: SampleFormat, data: *const u8, n: usize, out: &mut Vec<f32>) {
    out.reserve(n);
    match format {
        SampleFormat::F32 => out.extend_from_slice(std::slice::from_raw_parts(data as *const f32, n)),
        SampleFormat::I16 => {
            out.extend(std::slice::from_raw_parts(data as *const i16, n).iter().map(|&s| s as f32 / 32768.0))
        }
        SampleFormat::I32 => {
            out.extend(std::slice::from_raw_parts(data as *const i32, n).iter().map(|&s| s as f32 / 2_147_483_648.0))
        }
        SampleFormat::I24 => {
            let bytes = std::slice::from_raw_parts(data, n * 3);
            out.extend(bytes.as_chunks::<3>().0.iter().map(|b| {
                let v = ((b[0] as i32) << 8 | (b[1] as i32) << 16 | (b[2] as i32) << 24) >> 8;
                v as f32 / 8_388_608.0
            }))
        }
    }
}

/// A render stream that plays silence, so loopback keeps delivering packets.
unsafe fn silent_renderer(device: &IMMDevice) -> windows::core::Result<(IAudioClient, IAudioRenderClient, u32)> {
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    let mix = client.GetMixFormat()?;
    let r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 2_000_000, 0, mix, None);
    CoTaskMemFree(Some(mix as *const _));
    r?;
    let render: IAudioRenderClient = client.GetService()?;
    let frames = client.GetBufferSize()?;
    if render.GetBuffer(frames).is_ok() {
        let _ = render.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
    }
    client.Start()?;
    Ok((client, render, frames))
}

/// The microphone meter shown while choosing a microphone: `micLevel` events at 15 Hz.
pub struct MicMeter {
    _capture: AudioCapture,
}

impl MicMeter {
    pub fn start(device_id: &str) -> Result<Self> {
        let mut meter = LevelMeter::new(SAMPLE_RATE, 1, 15);
        let capture = AudioCapture::start(
            AudioSource::Microphone(device_id.to_string()),
            1,
            Box::new(move |_, samples| {
                for (peak_db, rms_db) in meter.push(samples) {
                    output::event(Event::MicLevel { peak_db, rms_db });
                }
            }),
            Box::new(|reason| output::log(format!("meter stopped: {reason}"))),
        )?;
        Ok(Self { _capture: capture })
    }
}
