//! Small shared pieces: errors, the host clock, COM setup and string conversion.

use std::sync::OnceLock;

use tandem_protocol::HelperError;
use windows::core::HSTRING;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

pub type Result<T> = std::result::Result<T, HelperError>;

pub fn err(code: &str, message: impl Into<String>) -> HelperError {
    HelperError::new(code, message)
}

pub fn err_action(code: &str, message: impl Into<String>, action: &str) -> HelperError {
    let mut e = HelperError::new(code, message);
    e.action = Some(action.to_string());
    e
}

pub fn session_state(message: impl Into<String>) -> HelperError {
    err("sessionState", message)
}

pub fn not_found(what: &str) -> HelperError {
    err_action("sourceNotFound", format!("{what} is no longer available."), "chooseSource")
}

/// Wrap a Windows error with a protocol code and context.
pub trait Context<T> {
    fn ctx(self, code: &str, what: &str) -> Result<T>;
}

impl<T> Context<T> for windows::core::Result<T> {
    fn ctx(self, code: &str, what: &str) -> Result<T> {
        self.map_err(|e| err(code, format!("{what}: {} (0x{:08X})", e.message(), e.code().0 as u32)))
    }
}

impl<T> Context<T> for std::io::Result<T> {
    fn ctx(self, code: &str, what: &str) -> Result<T> {
        self.map_err(|e| err(code, format!("{what}: {e}")))
    }
}

/// Create the folder a requested output file goes into. The app names files in folders it
/// has not made (e.g. `<cache>/thumbnails/`), as the macOS helper creates them too.
pub fn ensure_parent(path: &std::path::Path) -> std::io::Result<()> {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => std::fs::create_dir_all(dir),
        _ => Ok(()),
    }
}

fn qpc_frequency() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut f = 0i64;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut f);
        }
        f.max(1)
    })
}

/// The host clock every track is mapped through: QueryPerformanceCounter in nanoseconds.
/// Windows.Graphics.Capture frame times and WASAPI QPC positions use the same clock.
pub fn now_nanos() -> i64 {
    let mut c = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
    }
    let f = qpc_frequency();
    ((c as i128) * 1_000_000_000 / f as i128) as i64
}

/// 100 ns units (Media Foundation, WinRT TimeSpan, WASAPI QPC positions) to nanoseconds.
pub fn hns_to_nanos(hns: i64) -> i64 {
    hns.saturating_mul(100)
}

pub fn nanos_to_hns(ns: i64) -> i64 {
    ns / 100
}

/// Join the multithreaded apartment on the calling thread (idempotent).
pub fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

pub fn wide(s: &str) -> HSTRING {
    HSTRING::from(s)
}

/// A NUL-terminated UTF-16 buffer to a String.
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Read a NUL-terminated wide string from a pointer (null → empty).
pub unsafe fn from_pwstr(p: windows::core::PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    p.to_string().unwrap_or_default()
}

/// Spawn a named thread that joins the MTA first.
pub fn spawn<F, T>(name: &str, f: F) -> std::thread::JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            com_init();
            f()
        })
        .expect("spawn thread")
}

/// Moves a COM object to another thread. Everything here runs in the multithreaded
/// apartment, where COM objects may be used from any thread; windows-rs cannot know that.
pub struct AssertSend<T>(pub T);

unsafe impl<T> Send for AssertSend<T> {}
