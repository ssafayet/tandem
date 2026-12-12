//! The floating camera preview: a borderless, always-on-top layered window owned by the
//! helper and excluded from capture (`WDA_EXCLUDEFROMCAPTURE`), so it never lands in the
//! screen track. Drag to move, scroll to resize; on release it reports a raw placement that
//! the core snaps and sends back. Mirrors `CameraBubble.swift`.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use tandem_media::image;
use tandem_protocol::{BubblePlacement, BubbleShape, CameraPreviewParams, Event};
use tiny_skia::{FillRule, FilterQuality, Paint, PathBuilder, Pattern, Pixmap, SpreadMode, Stroke, Transform};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::camera::CameraHub;
use crate::output;
use crate::sources;
use crate::util::Result;

const WM_APPLY: u32 = WM_APP + 1;
const WM_HIDE: u32 = WM_APP + 2;
const TIMER_FRAME: usize = 1;
const TIMER_REPORT: usize = 2;

struct State {
    device: Option<String>,
    shape: BubbleShape,
    mirrored: bool,
    placement: Option<BubblePlacement>,
    /// Physical rectangle of the source being recorded. While set, placements are
    /// normalized to it so the bubble maps 1:1 onto the recording.
    session_frame: Option<RECT>,
    visible: bool,
    last_seq: u64,
    drag: Option<POINT>,
}

/// Lets a session tell the bubble what is being recorded.
#[derive(Clone)]
pub struct BubbleHandle {
    state: Arc<Mutex<State>>,
    hwnd: Arc<AtomicIsize>,
}

impl BubbleHandle {
    pub fn set_session_frame(&self, frame: Option<RECT>) {
        let visible = {
            let mut s = self.state.lock().unwrap();
            s.session_frame = frame;
            s.visible
        };
        if visible {
            post(&self.hwnd, WM_APPLY);
        }
    }
}

pub struct Bubble {
    handle: BubbleHandle,
    cameras: Arc<CameraHub>,
}

fn post(hwnd: &AtomicIsize, msg: u32) {
    let h = hwnd.load(Ordering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), msg, WPARAM(0), LPARAM(0));
        }
    }
}

struct Ctx {
    state: Arc<Mutex<State>>,
    cameras: Arc<CameraHub>,
    surface: Option<Surface>,
}

/// A top-down 32-bit DIB the layered window is updated from.
struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    size: i32,
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

impl Bubble {
    /// Create the (hidden) window on its own UI thread.
    pub fn start(cameras: Arc<CameraHub>) -> Self {
        let state = Arc::new(Mutex::new(State {
            device: None,
            shape: BubbleShape::Circle,
            mirrored: true,
            placement: None,
            session_frame: None,
            visible: false,
            last_seq: 0,
            drag: None,
        }));
        let hwnd = Arc::new(AtomicIsize::new(0));
        let (tx, rx) = mpsc::channel();
        let (s2, h2, c2) = (state.clone(), hwnd.clone(), cameras.clone());
        std::thread::Builder::new()
            .name("bubble".into())
            .spawn(move || ui_thread(s2, h2, c2, tx))
            .expect("bubble thread");
        let _ = rx.recv();
        Self { handle: BubbleHandle { state, hwnd }, cameras }
    }

    pub fn handle(&self) -> BubbleHandle {
        self.handle.clone()
    }

    pub fn show(&self, p: CameraPreviewParams) -> Result<()> {
        let current = self.handle.state.lock().unwrap().device.clone();
        if current.as_deref() != Some(p.device_id.as_str()) {
            if current.is_some() {
                self.cameras.release("bubble");
            }
            self.cameras.acquire(&p.device_id, "bubble", 720, 30)?;
        }
        {
            let mut s = self.handle.state.lock().unwrap();
            s.device = Some(p.device_id.clone());
            s.shape = p.shape;
            s.mirrored = p.mirrored;
            s.placement = Some(p.placement.or(s.placement.clone()).unwrap_or(BubblePlacement {
                display_id: None,
                center_x: 0.12,
                center_y: 0.82,
                size: 0.18,
            }));
            s.visible = true;
            s.last_seq = 0;
        }
        post(&self.handle.hwnd, WM_APPLY);
        Ok(())
    }

    pub fn hide(&self) {
        let had = {
            let mut s = self.handle.state.lock().unwrap();
            s.visible = false;
            s.device.take().is_some()
        };
        if had {
            self.cameras.release("bubble");
        }
        post(&self.handle.hwnd, WM_HIDE);
    }
}

fn ui_thread(state: Arc<Mutex<State>>, hwnd_out: Arc<AtomicIsize>, cameras: Arc<CameraHub>, ready: mpsc::Sender<()>) {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: w!("TandemCameraBubble"),
            hCursor: LoadCursorW(None, IDC_SIZEALL).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&class);
        let ctx = Box::into_raw(Box::new(Ctx { state, cameras, surface: None }));
        let ex_style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        // Created without WS_EX_LAYERED: see the capture exclusion below.
        let hwnd = CreateWindowExW(
            ex_style,
            w!("TandemCameraBubble"),
            w!("Tandem Camera"),
            WS_POPUP,
            0,
            0,
            180,
            180,
            None,
            None,
            Some(instance.into()),
            None,
        );
        let Ok(hwnd) = hwnd else {
            output::log("could not create the camera bubble window");
            let _ = ready.send(());
            return;
        };
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx as isize);
        // Never in any capture, including our own screen track. Windows refuses this for a
        // per-pixel-alpha layered window (ERROR_NOT_ENOUGH_MEMORY), but keeps it when the
        // window becomes layered afterwards, so exclude first and layer second.
        if let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
            output::log(format!("camera bubble cannot be excluded from capture: {e}"));
        }
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex_style | WS_EX_LAYERED).0 as isize);
        SetTimer(Some(hwnd), TIMER_FRAME, 33, None);
        hwnd_out.store(hwnd.0 as isize, Ordering::SeqCst);
        let _ = ready.send(());
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe fn ctx<'a>(hwnd: HWND) -> Option<&'a mut Ctx> {
    let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Ctx;
    p.as_mut()
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(c) = ctx(hwnd) else { return DefWindowProcW(hwnd, msg, wparam, lparam) };
    match msg {
        WM_APPLY => {
            apply(hwnd, c);
            LRESULT(0)
        }
        WM_HIDE => {
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_FRAME => {
            let (visible, last) = {
                let s = c.state.lock().unwrap();
                (s.visible, s.last_seq)
            };
            let seq = c.cameras.seq();
            if visible && seq != last {
                c.state.lock().unwrap().last_seq = seq;
                render(hwnd, c, None);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_REPORT => {
            let _ = KillTimer(Some(hwnd), TIMER_REPORT);
            report(hwnd, c);
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_LBUTTONDOWN => {
            let mut p = POINT::default();
            let mut r = RECT::default();
            if GetCursorPos(&mut p).is_ok() && GetWindowRect(hwnd, &mut r).is_ok() {
                c.state.lock().unwrap().drag = Some(POINT { x: p.x - r.left, y: p.y - r.top });
                SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let drag = c.state.lock().unwrap().drag;
            if let Some(off) = drag {
                let mut p = POINT::default();
                if GetCursorPos(&mut p).is_ok() {
                    let _ = SetWindowPos(hwnd, None, p.x - off.x, p.y - off.y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            let was = c.state.lock().unwrap().drag.take().is_some();
            if msg == WM_LBUTTONUP {
                let _ = ReleaseCapture();
            }
            if was {
                report(hwnd, c);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as u16 as i16) as f64 / 120.0;
            resize(hwnd, c, 1.0 + delta * 0.08);
            LRESULT(0)
        }
        WM_DESTROY => {
            let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Ctx;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            if !p.is_null() {
                drop(Box::from_raw(p));
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// The rectangle placements are normalized against (physical pixels) and its scale.
fn reference(hwnd: HWND, s: &State) -> (RECT, f64) {
    if let Some(f) = s.session_frame {
        let scale = sources::monitor_for_rect(&f).map_or(1.0, |m| m.scale);
        return (f, scale);
    }
    if let Some(m) = s.placement.as_ref().and_then(|p| p.display_id.as_deref()).and_then(sources::monitor_by_id) {
        return (m.rect, m.scale);
    }
    let mut r = RECT::default();
    let current = if unsafe { IsWindowVisible(hwnd) }.as_bool() && unsafe { GetWindowRect(hwnd, &mut r) }.is_ok() {
        sources::monitor_for_rect(&r)
    } else {
        None
    };
    let m = current.or_else(|| sources::monitors().into_iter().find(|m| m.primary));
    m.map_or((RECT { left: 0, top: 0, right: 1920, bottom: 1080 }, 1.0), |m| (m.rect, m.scale))
}

fn apply(hwnd: HWND, c: &mut Ctx) {
    let (rect, visible) = {
        let s = c.state.lock().unwrap();
        let Some(p) = s.placement.clone() else { return };
        let (r, scale) = reference(hwnd, &s);
        let (w, h) = ((r.right - r.left) as f64, (r.bottom - r.top) as f64);
        let d = (p.size * w.min(h)).max(64.0 * scale).round() as i32;
        let cx = r.left as f64 + p.center_x * w;
        let cy = r.top as f64 + p.center_y * h;
        let x = (cx - d as f64 / 2.0).round() as i32;
        let y = (cy - d as f64 / 2.0).round() as i32;
        (RECT { left: x, top: y, right: x + d, bottom: y + d }, s.visible)
    };
    if !visible {
        return;
    }
    render(hwnd, c, Some(rect));
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

fn resize(hwnd: HWND, c: &mut Ctx, factor: f64) {
    {
        let mut s = c.state.lock().unwrap();
        // Keep the current centre: take it from the window, not the stored placement.
        if let Some(cur) = current_placement(hwnd, &s) {
            s.placement = Some(cur);
        }
        if let Some(p) = s.placement.as_mut() {
            p.size = (p.size * factor).clamp(0.12, 0.35);
        }
    }
    apply(hwnd, c);
    unsafe {
        SetTimer(Some(hwnd), TIMER_REPORT, 250, None);
    }
}

/// The window's current placement, normalized like `reference`.
fn current_placement(hwnd: HWND, s: &State) -> Option<BubblePlacement> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    let (mx, my) = ((r.left + r.right) as f64 / 2.0, (r.top + r.bottom) as f64 / 2.0);
    let monitor = sources::monitor_for_rect(&r);
    let reff = s.session_frame.or(monitor.as_ref().map(|m| m.rect)).unwrap_or(r);
    let (w, h) = ((reff.right - reff.left).max(1) as f64, (reff.bottom - reff.top).max(1) as f64);
    Some(BubblePlacement {
        display_id: if s.session_frame.is_none() { monitor.map(|m| m.id) } else { None },
        center_x: (mx - reff.left as f64) / w,
        center_y: (my - reff.top as f64) / h,
        size: (r.right - r.left) as f64 / w.min(h),
    })
}

fn report(hwnd: HWND, c: &mut Ctx) {
    let p = {
        let mut s = c.state.lock().unwrap();
        let Some(p) = current_placement(hwnd, &s) else { return };
        s.placement = Some(p.clone());
        p
    };
    output::event(Event::CameraPreviewMoved { placement: p });
}

/// Draw the bubble and push it to the layered window, optionally moving it to `rect`.
fn render(hwnd: HWND, c: &mut Ctx, rect: Option<RECT>) {
    let rect = match rect {
        Some(r) => r,
        None => {
            let mut r = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut r) }.is_err() {
                return;
            }
            r
        }
    };
    let d = (rect.right - rect.left).max(16);
    let (shape, mirrored) = {
        let s = c.state.lock().unwrap();
        (s.shape, s.mirrored)
    };
    let Some(mut canvas) = Pixmap::new(d as u32, d as u32) else { return };
    let size = d as f32;
    let radius = if shape == BubbleShape::Circle { size / 2.0 } else { size * 0.22 };
    let Some(path) = rounded(0.0, 0.0, size, size, radius) else { return };

    // Pixels stay in BGRA order throughout: the camera frames are BGRA and the layered
    // window wants BGRA, and the only constant colours used are greys.
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    paint.set_color_rgba8(26, 26, 26, 255);
    canvas.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    if let Some(f) = c.cameras.latest() {
        let (fw, fh) = (f.frame.width as f32, f.frame.height as f32);
        let s = (size / fw).max(size / fh);
        let (sw, sh) = ((fw * s).round().max(1.0) as u32, (fh * s).round().max(1.0) as u32);
        let scaled = image::scale(tandem_media::Frame::as_ref(&f.frame), sw, sh);
        if let Some(src) = tiny_skia::IntSize::from_wh(sw, sh).and_then(|sz| Pixmap::from_vec(scaled.data, sz)) {
            let (ox, oy) = ((size - sw as f32) / 2.0, (size - sh as f32) / 2.0);
            let t = if mirrored {
                Transform::from_row(-1.0, 0.0, 0.0, 1.0, ox + sw as f32, oy)
            } else {
                Transform::from_translate(ox, oy)
            };
            let p = Paint {
                anti_alias: true,
                shader: Pattern::new(src.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, 1.0, t),
                ..Default::default()
            };
            canvas.fill_path(&path, &p, FillRule::Winding, Transform::identity(), None);
        }
    }
    if let Some(ring) = rounded(1.0, 1.0, size - 2.0, size - 2.0, (radius - 1.0).max(0.0)) {
        let mut p = Paint { anti_alias: true, ..Default::default() };
        p.set_color_rgba8(255, 255, 255, 90);
        canvas.stroke_path(&ring, &p, &Stroke { width: 2.0, ..Default::default() }, Transform::identity(), None);
    }
    present(hwnd, c, &canvas, rect);
}

fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w / 2.0).min(h / 2.0);
    let k = 0.552_284_8 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn present(hwnd: HWND, c: &mut Ctx, canvas: &Pixmap, rect: RECT) {
    let d = canvas.width() as i32;
    unsafe {
        if c.surface.as_ref().is_none_or(|s| s.size != d) {
            c.surface = None;
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            ReleaseDC(None, screen);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: d,
                biHeight: -d, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return;
            };
            let old = SelectObject(dc, bitmap.into());
            c.surface = Some(Surface { dc, bitmap, old, bits: bits as *mut u8, size: d });
        }
        let s = c.surface.as_ref().unwrap();
        // tiny-skia stores premultiplied pixels, which is what a layered window needs.
        std::ptr::copy_nonoverlapping(canvas.data().as_ptr(), s.bits, canvas.data().len());
        let pos = POINT { x: rect.left, y: rect.top };
        let size = SIZE { cx: d, cy: d };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let _ = UpdateLayeredWindow(hwnd, None, Some(&pos), Some(&size), Some(s.dc), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
    }
}
