//! Screen and window capture with Windows.Graphics.Capture.
//!
//! The capture callback only keeps the newest frame (so the frame pool never starves); a
//! pacer thread reads it back to system memory at the recording frame rate. Like
//! ScreenCaptureKit, Windows sends no frames while nothing changes, so the pacer repeats the
//! last frame every second to keep keyframes and segments flowing.
//!
//! Tandem's windows are kept out of the picture with `WDA_EXCLUDEFROMCAPTURE` (set by the
//! app on its windows and by the bubble on its own), so nothing needs excluding here.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tandem_media::{image, Frame};
use tandem_protocol::{Rect, ScreenSource, ThumbnailParams, ThumbnailResult};
use windows::core::{factory, Interface, Ref};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::IsIconic;

use crate::sources;
use crate::util::{err, err_action, hns_to_nanos, now_nanos, Context, Result};

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice)> {
    let attempt = |driver: D3D_DRIVER_TYPE| -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        Ok((device.unwrap(), context.unwrap()))
    };
    let (device, context) = attempt(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| attempt(D3D_DRIVER_TYPE_WARP)).ctx("captureFailed", "Direct3D")?;
    let dxgi: IDXGIDevice = device.cast().ctx("captureFailed", "DXGI device")?;
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }.ctx("captureFailed", "WinRT Direct3D device")?;
    let winrt: IDirect3DDevice = inspectable.cast().ctx("captureFailed", "WinRT Direct3D device")?;
    // The capture callback (pool recreation) and the pacer (readback) share the device.
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        unsafe {
            let _ = mt.SetMultithreadProtected(true);
        }
    }
    Ok((device, context, winrt))
}

/// What a source resolves to: the capture item and where it is on the desktop.
pub struct Target {
    pub item: GraphicsCaptureItem,
    /// Physical pixels.
    pub rect: RECT,
    pub scale: f64,
}

impl Target {
    pub fn resolve(source: &ScreenSource) -> Result<Self> {
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().ctx("captureFailed", "capture interop")?;
        match source {
            ScreenSource::Display { id } => {
                let m = sources::monitor_by_id(id).ok_or_else(|| crate::util::not_found("The display"))?;
                let item = unsafe { interop.CreateForMonitor::<GraphicsCaptureItem>(m.handle) }.ctx("captureFailed", "capture display")?;
                Ok(Self { item, rect: m.rect, scale: m.scale })
            }
            ScreenSource::Window { id } => {
                let hwnd = sources::window_by_id(id).ok_or_else(|| crate::util::not_found("The window"))?;
                if unsafe { IsIconic(hwnd) }.as_bool() {
                    return Err(err_action("sourceNotFound", "The window is minimized.", "chooseSource"));
                }
                let rect = sources::window_rect(hwnd).ok_or_else(|| crate::util::not_found("The window"))?;
                let scale = sources::monitor_for_rect(&rect).map_or(1.0, |m| m.scale);
                let item = unsafe { interop.CreateForWindow::<GraphicsCaptureItem>(hwnd) }.ctx("captureFailed", "capture window")?;
                Ok(Self { item, rect, scale })
            }
        }
    }

    /// The source's frame in desktop points (`PreparedSession.screenFrame`).
    pub fn points(&self) -> Rect {
        sources::to_points(&self.rect, self.scale)
    }
}

struct Shared {
    pending: Mutex<Option<Direct3D11CaptureFrame>>,
    seq: AtomicU64,
    closed: AtomicBool,
}

/// Reads capture frames back into system memory.
struct Readback {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
}

impl Readback {
    fn read(&mut self, frame: &Direct3D11CaptureFrame) -> Result<Frame> {
        unsafe {
            let surface = frame.Surface().ctx("captureFailed", "frame surface")?;
            let access: IDirect3DDxgiInterfaceAccess = surface.cast().ctx("captureFailed", "frame surface")?;
            let tex: ID3D11Texture2D = access.GetInterface().ctx("captureFailed", "frame texture")?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            let content = frame.ContentSize().unwrap_or(SizeInt32 { Width: desc.Width as i32, Height: desc.Height as i32 });
            let (cw, ch) = ((content.Width.max(2) as u32).min(desc.Width), (content.Height.max(2) as u32).min(desc.Height));
            if !matches!(&self.staging, Some((_, w, h)) if *w == desc.Width && *h == desc.Height) {
                let sd = D3D11_TEXTURE2D_DESC {
                    Width: desc.Width,
                    Height: desc.Height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: desc.Format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut staging = None;
                self.device.CreateTexture2D(&sd, None, Some(&mut staging)).ctx("captureFailed", "staging texture")?;
                self.staging = Some((staging.unwrap(), desc.Width, desc.Height));
            }
            let staging = &self.staging.as_ref().unwrap().0;
            self.context.CopyResource(staging, &tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).ctx("captureFailed", "read frame")?;
            // Even sizes keep the encoder and chroma subsampling simple.
            let (w, h) = (cw & !1, ch & !1);
            let mut data = vec![0u8; (w * h * 4) as usize];
            let row = (w * 4) as usize;
            for y in 0..h as usize {
                let src = std::slice::from_raw_parts((mapped.pData as *const u8).add(y * mapped.RowPitch as usize), row);
                let dst = &mut data[y * row..(y + 1) * row];
                dst.copy_from_slice(src);
            }
            self.context.Unmap(staging, 0);
            for px in data.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
            Ok(Frame { data, width: w, height: h })
        }
    }
}

pub type OnFrame = Box<dyn FnMut(Arc<Frame>, i64) + Send>;
pub type OnClosed = Box<dyn FnMut() + Send>;

/// A running capture of one display or window.
pub struct ScreenCapture {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    pacer: Option<JoinHandle<()>>,
}

impl ScreenCapture {
    /// Start capturing; `on_frame` gets each frame (repeated after a second without change)
    /// with its host time, at most `fps` times a second. `on_closed` runs once if the window
    /// closes or the display goes away.
    pub fn start(target: &Target, fps: u32, show_cursor: bool, mut on_frame: OnFrame, on_closed: OnClosed) -> Result<Self> {
        let (device, context, winrt) = create_device()?;
        let size = target.item.Size().ctx("captureFailed", "source size")?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, FORMAT, 2, size).ctx("captureFailed", "frame pool")?;
        let session = pool.CreateCaptureSession(&target.item).ctx("captureFailed", "capture session")?;
        let _ = session.SetIsCursorCaptureEnabled(show_cursor);
        // Windows 11: no yellow border around what is being recorded.
        let _ = session.SetIsBorderRequired(false);
        let shared = Arc::new(Shared { pending: Mutex::new(None), seq: AtomicU64::new(0), closed: AtomicBool::new(false) });

        let s2 = shared.clone();
        let winrt2 = crate::util::AssertSend(winrt.clone());
        let last_size = Mutex::new(size);
        pool.FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, windows::core::IInspectable>::new(
            move |pool: Ref<Direct3D11CaptureFramePool>, _| {
                // Capture the whole wrapper, not just its field (edition 2021 closures).
                let device = &winrt2;
                let Some(pool) = pool.as_ref() else { return Ok(()) };
                let Ok(frame) = pool.TryGetNextFrame() else { return Ok(()) };
                // A window changed size: recreate the pool so frames are not cropped.
                if let Ok(cs) = frame.ContentSize() {
                    let mut last = last_size.lock().unwrap();
                    if cs.Width > 0 && cs.Height > 0 && (cs.Width != last.Width || cs.Height != last.Height) {
                        *last = cs;
                        let _ = pool.Recreate(&device.0, FORMAT, 2, cs);
                    }
                }
                *s2.pending.lock().unwrap() = Some(frame);
                s2.seq.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        ))
        .ctx("captureFailed", "frame handler")?;
        let s3 = shared.clone();
        let on_closed = Mutex::new(on_closed);
        target
            .item
            .Closed(&TypedEventHandler::<GraphicsCaptureItem, windows::core::IInspectable>::new(move |_, _| {
                if !s3.closed.swap(true, Ordering::SeqCst) {
                    (on_closed.lock().unwrap())();
                }
                Ok(())
            }))
            .ctx("captureFailed", "close handler")?;
        session.StartCapture().map_err(|e| err("captureFailed", format!("Screen capture did not start: {}", e.message())))?;

        let stop = Arc::new(AtomicBool::new(false));
        let (s4, stop2) = (shared.clone(), stop.clone());
        let interval = Duration::from_nanos(1_000_000_000 / fps.max(1) as u64);
        let d3d = crate::util::AssertSend((device, context));
        let pacer = crate::util::spawn("screen-pacer", move || {
            let d3d = d3d;
            let (device, context) = d3d.0;
            let mut rb = Readback { device, context, staging: None };
            let mut seen = 0u64;
            let mut last: Option<Arc<Frame>> = None;
            let mut last_sent = Instant::now();
            let mut next = Instant::now();
            while !stop2.load(Ordering::SeqCst) {
                let seq = s4.seq.load(Ordering::SeqCst);
                if seq != seen {
                    seen = seq;
                    let frame = s4.pending.lock().unwrap().take();
                    if let Some(frame) = frame {
                        let host = frame.SystemRelativeTime().map(|t| hns_to_nanos(t.Duration)).unwrap_or_else(|_| now_nanos());
                        match rb.read(&frame) {
                            Ok(f) => {
                                let f = Arc::new(f);
                                last = Some(f.clone());
                                last_sent = Instant::now();
                                on_frame(f, host);
                            }
                            Err(e) => crate::output::log(format!("frame readback failed: {}", e.message)),
                        }
                    }
                } else if let Some(f) = &last {
                    if last_sent.elapsed() >= Duration::from_secs(1) {
                        last_sent = Instant::now();
                        on_frame(f.clone(), now_nanos());
                    }
                }
                next += interval;
                let now = Instant::now();
                if next > now {
                    std::thread::sleep(next - now);
                } else {
                    next = now;
                }
            }
        });
        Ok(Self { session, pool, shared, stop, pacer: Some(pacer) })
    }

    /// The source went away (window closed, display unplugged).
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::SeqCst)
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(p) = self.pacer.take() {
            let _ = p.join();
        }
        let _ = self.session.Close();
        let _ = self.pool.Close();
        self.shared.pending.lock().unwrap().take();
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

/// One still of a display or window, as PNG.
pub fn thumbnail(p: &ThumbnailParams) -> Result<ThumbnailResult> {
    let target = Target::resolve(&p.source)?;
    let (tx, rx) = mpsc::sync_channel::<Arc<Frame>>(1);
    let mut capture = ScreenCapture::start(
        &target,
        30,
        false,
        Box::new(move |f, _| {
            let _ = tx.try_send(f);
        }),
        Box::new(|| {}),
    )?;
    let frame = rx.recv_timeout(Duration::from_secs(3));
    capture.stop();
    let frame = frame.map_err(|_| err_action("noFrames", "No picture arrived from this source.", "chooseSource"))?;
    let (w, h) = crate::camera::fit_within(frame.width, frame.height, p.max_size.max(16));
    let small = image::scale(Frame::as_ref(&frame), w, h);
    let path = Path::new(&p.path);
    crate::util::ensure_parent(path).ctx("writeFailed", "save thumbnail")?;
    image::write_png(path, small.as_ref()).ctx("writeFailed", "save thumbnail")?;
    Ok(ThumbnailResult { path: p.path.clone(), width: w, height: h })
}
