//! Displays, windows, cameras and microphones.
//!
//! Inside the helper all geometry is in physical pixels (the process is per-monitor DPI
//! aware). The protocol reports desktop points: each rectangle divided by the scale of the
//! monitor it is on, so `pixelWidth / width` is that monitor's scale and the app can place
//! its overlays on the matching monitor.

use std::path::PathBuf;

use tandem_protocol::{Display, Rect, Sources, Window};
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromRect, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindow, GetWindowLongPtrW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, GWL_EXSTYLE, GW_OWNER, WS_EX_TOOLWINDOW,
};

use crate::util::{from_wide, wide};

const MONITORINFOF_PRIMARY: u32 = 1;

#[derive(Clone, Debug)]
pub struct MonitorInfo {
    pub handle: HMONITOR,
    /// GDI device name, e.g. `\\.\DISPLAY1`. Stable while the display stays connected.
    pub id: String,
    pub name: String,
    /// Physical pixels, virtual-desktop coordinates.
    pub rect: RECT,
    pub scale: f64,
    pub primary: bool,
}

pub fn list() -> Sources {
    let mons = monitors();
    let displays = mons
        .iter()
        .map(|m| {
            let p = to_points(&m.rect, m.scale);
            Display {
                id: m.id.clone(),
                name: m.name.clone(),
                x: p.x.round() as i32,
                y: p.y.round() as i32,
                width: p.width.round() as u32,
                height: p.height.round() as u32,
                pixel_width: width(&m.rect),
                pixel_height: height(&m.rect),
                is_main: m.primary,
            }
        })
        .collect();
    Sources {
        displays,
        windows: windows(&mons),
        cameras: crate::camera::list(),
        microphones: crate::audio::list_microphones(),
    }
}

pub fn width(r: &RECT) -> u32 {
    (r.right - r.left).max(0) as u32
}

pub fn height(r: &RECT) -> u32 {
    (r.bottom - r.top).max(0) as u32
}

/// A physical rectangle in desktop points.
pub fn to_points(r: &RECT, scale: f64) -> Rect {
    let s = if scale > 0.0 { scale } else { 1.0 };
    Rect {
        x: r.left as f64 / s,
        y: r.top as f64 / s,
        width: (r.right - r.left) as f64 / s,
        height: (r.bottom - r.top) as f64 / s,
    }
}

pub fn monitors() -> Vec<MonitorInfo> {
    unsafe extern "system" fn collect(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = &mut *(data.0 as *mut Vec<HMONITOR>);
        list.push(h);
        BOOL(1)
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut handles as *mut _ as isize));
    }
    let names = friendly_names();
    let mut out = Vec::new();
    for (i, h) in handles.into_iter().enumerate() {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !unsafe { GetMonitorInfoW(h, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool() {
            continue;
        }
        let id = from_wide(&info.szDevice);
        let name = names.iter().find(|(dev, _)| dev == &id).map(|(_, n)| n.clone()).filter(|n| !n.is_empty());
        out.push(MonitorInfo {
            handle: h,
            name: name.unwrap_or_else(|| format!("Display {}", i + 1)),
            id,
            rect: info.monitorInfo.rcMonitor,
            scale: monitor_scale(h),
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
    }
    // Main display first, like the macOS list.
    out.sort_by_key(|m| !m.primary);
    out
}

pub fn monitor_scale(h: HMONITOR) -> f64 {
    let (mut x, mut y) = (96u32, 96u32);
    unsafe {
        if GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_err() {
            return 1.0;
        }
    }
    (x.max(1) as f64) / 96.0
}

pub fn monitor_by_id(id: &str) -> Option<MonitorInfo> {
    monitors().into_iter().find(|m| m.id == id)
}

/// The monitor a rectangle is mostly on (nearest if none).
pub fn monitor_for_rect(r: &RECT) -> Option<MonitorInfo> {
    let h = unsafe { MonitorFromRect(r, MONITOR_DEFAULTTONEAREST) };
    monitors().into_iter().find(|m| m.handle == h)
}

/// GDI device name → the monitor's friendly name ("DELL U2720Q").
fn friendly_names() -> Vec<(String, String)> {
    let mut out = Vec::new();
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != ERROR_SUCCESS {
            return out;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None) != ERROR_SUCCESS {
            return out;
        }
        for p in paths.iter().take(np as usize) {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            source.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            source.header.adapterId = p.sourceInfo.adapterId;
            source.header.id = p.sourceInfo.id;
            if DisplayConfigGetDeviceInfo(&mut source.header) != 0 {
                continue;
            }
            let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
            target.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
            target.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
            target.header.adapterId = p.targetInfo.adapterId;
            target.header.id = p.targetInfo.id;
            if DisplayConfigGetDeviceInfo(&mut target.header) != 0 {
                continue;
            }
            out.push((from_wide(&source.viewGdiDeviceName), from_wide(&target.monitorFriendlyDeviceName)));
        }
    }
    out
}

/// Folder of the helper executable: Tandem's install folder. Windows of any process
/// running from there are Tandem's own and never offered as sources.
fn own_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(|p| p.to_path_buf())
}

pub fn process_path(pid: u32) -> Option<PathBuf> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

/// The FileDescription of an executable ("Google Chrome"), else its file stem.
fn app_name(path: &std::path::Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    unsafe {
        let p = wide(&path.to_string_lossy());
        let size = GetFileVersionInfoSizeW(PCWSTR(p.as_ptr()), None);
        if size == 0 {
            return stem;
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoW(PCWSTR(p.as_ptr()), None, size, data.as_mut_ptr().cast()).is_err() {
            return stem;
        }
        let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        let q = wide(r"\VarFileInfo\Translation");
        if !VerQueryValueW(data.as_ptr().cast(), PCWSTR(q.as_ptr()), &mut ptr, &mut len).as_bool() || len < 4 {
            return stem;
        }
        let lang = *(ptr as *const u16);
        let cp = *(ptr as *const u16).add(1);
        let q = wide(&format!(r"\StringFileInfo\{lang:04x}{cp:04x}\FileDescription"));
        if !VerQueryValueW(data.as_ptr().cast(), PCWSTR(q.as_ptr()), &mut ptr, &mut len).as_bool() || len == 0 {
            return stem;
        }
        let s = std::slice::from_raw_parts(ptr as *const u16, len as usize);
        let desc = from_wide(s).trim().to_string();
        if desc.is_empty() {
            stem
        } else {
            desc
        }
    }
}

pub fn window_by_id(id: &str) -> Option<HWND> {
    let raw: isize = id.parse().ok()?;
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    unsafe { IsWindow(Some(hwnd)).as_bool() }.then_some(hwnd)
}

/// The visible frame of a window (without the invisible resize border), physical pixels.
pub fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe {
        DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut RECT as *mut _, std::mem::size_of::<RECT>() as u32)
            .ok()?;
    }
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4).is_ok() && cloaked != 0
    }
}

fn windows(mons: &[MonitorInfo]) -> Vec<Window> {
    unsafe extern "system" fn collect(h: HWND, data: LPARAM) -> BOOL {
        let list = &mut *(data.0 as *mut Vec<HWND>);
        list.push(h);
        BOOL(1)
    }
    let mut handles: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut handles as *mut _ as isize));
    }
    let own = own_dir();
    let me = std::process::id();
    let mut out = Vec::new();
    for hwnd in handles {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() || is_cloaked(hwnd) {
                continue;
            }
            if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                continue;
            }
            if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
                continue;
            }
            let mut class = [0u16; 128];
            let n = GetClassNameW(hwnd, &mut class);
            let class = String::from_utf16_lossy(&class[..n.max(0) as usize]);
            if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
                continue;
            }
            let mut title = [0u16; 512];
            let n = GetWindowTextW(hwnd, &mut title);
            let title = String::from_utf16_lossy(&title[..n.max(0) as usize]).trim().to_string();
            if title.is_empty() {
                continue;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == me {
                continue;
            }
            let path = process_path(pid);
            if let (Some(own), Some(path)) = (&own, &path) {
                if path.starts_with(own) {
                    continue;
                }
            }
            let Some(r) = window_rect(hwnd) else { continue };
            if width(&r) < 50 || height(&r) < 50 {
                continue;
            }
            let h = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
            let scale = mons.iter().find(|m| m.handle == h).map_or(1.0, |m| m.scale);
            let p = to_points(&r, scale);
            out.push(Window {
                id: (hwnd.0 as isize).to_string(),
                app_name: path.as_deref().map(app_name).unwrap_or_default(),
                title,
                x: p.x.round() as i32,
                y: p.y.round() as i32,
                width: p.width.round() as u32,
                height: p.height.round() as u32,
            });
        }
    }
    out
}
