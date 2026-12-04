//! Protocol output. stdout carries protocol lines only; logs go to stderr.

use std::io::Write;
use std::sync::Mutex;

use serde::Serialize;
use tandem_protocol::{Event, EventEnvelope, HelperError, ResponseEnvelope};

static STDOUT: Mutex<()> = Mutex::new(());

fn write_line(line: &str) {
    let _guard = STDOUT.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(line.as_bytes());
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}

pub fn respond<T: Serialize>(id: u64, result: &T) {
    let env = ResponseEnvelope { id, result: Some(serde_json::to_value(result).unwrap_or_default()), error: None };
    write_line(&serde_json::to_string(&env).unwrap_or_default());
}

pub fn respond_error(id: u64, error: HelperError) {
    let env = ResponseEnvelope { id, result: None, error: Some(error) };
    write_line(&serde_json::to_string(&env).unwrap_or_default());
}

pub fn event(event: Event) {
    write_line(&serde_json::to_string(&EventEnvelope { event }).unwrap_or_default());
}

/// Log to stderr and to `%LOCALAPPDATA%\app.tandem.recorder\logs\helper.log` (the app's
/// log folder), since a bundled app shows no stderr.
pub fn log(message: impl AsRef<str>) {
    let line = format!("[tandem-capture] {}", message.as_ref());
    eprintln!("{line}");
    static FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);
    let mut file = FILE.lock().unwrap_or_else(|e| e.into_inner());
    if file.is_none() {
        *file = open_log();
    }
    if let Some(f) = file.as_mut() {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let _ = writeln!(f, "{secs} {line}");
    }
}

fn open_log() -> Option<std::fs::File> {
    let dir = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("app.tandem.recorder").join("logs");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("helper.log");
    // Start over past 2 MB.
    let append = std::fs::metadata(&path).map_or(true, |m| m.len() < 2 << 20);
    std::fs::OpenOptions::new().create(true).write(true).append(append).truncate(!append).open(path).ok()
}
