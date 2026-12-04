//! Loopback HTTP server for recordings, thumbnails and camera previews.
//!
//! The webview used to load these through Tauri's `asset://` protocol. On macOS, wry delivers
//! custom-protocol responses from a background thread, and when WebKit cancels a request in
//! the meantime (video playback and seeking cancel range requests all the time) WebKit raises
//! an Objective-C exception that aborts the app. A plain HTTP server turns a cancelled request
//! into a closed socket instead, and behaves the same on every platform.
//!
//! Only `127.0.0.1` is bound, every URL carries a random token, and only files inside the
//! allowed roots (recordings and cache folders) are served, read-only.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub type Roots = Arc<dyn Fn() -> Vec<PathBuf> + Send + Sync>;

/// Start serving; returns the URL prefix, e.g. `http://127.0.0.1:49152/<token>`.
pub fn start(roots: Roots) -> io::Result<String> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    let token = uuid::Uuid::new_v4().simple().to_string();
    let prefix = format!("/{token}/");
    std::thread::Builder::new().name("tandem-media".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let roots = roots.clone();
            let prefix = prefix.clone();
            let _ = std::thread::Builder::new().name("tandem-media-conn".into()).spawn(move || {
                // A dropped connection is normal (WebKit cancels range requests); ignore it.
                let _ = serve(stream, &prefix, &roots());
            });
        }
    })?;
    Ok(format!("http://127.0.0.1:{port}/{token}"))
}

struct Request {
    head_only: bool,
    target: String,
    range: Option<String>,
}

fn read_request(stream: &TcpStream) -> io::Result<Option<Request>> {
    let mut reader = BufReader::new(stream.take(16 * 1024));
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let mut range = None;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 || h == "\r\n" || h == "\n" {
            break;
        }
        if let Some((name, value)) = h.split_once(':') {
            if name.trim().eq_ignore_ascii_case("range") {
                range = Some(value.trim().to_string());
            }
        }
    }
    match method {
        "GET" | "HEAD" => Ok(Some(Request { head_only: method == "HEAD", target: target.to_string(), range })),
        _ => Ok(Some(Request { head_only: true, target: String::new(), range: None })),
    }
}

fn serve(mut stream: TcpStream, prefix: &str, roots: &[PathBuf]) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let Some(req) = read_request(&stream)? else { return Ok(()) };
    let Some(path) = resolve(&req.target, prefix, roots) else {
        return respond_empty(&mut stream, "404 Not Found", &[]);
    };
    let mut file = match File::open(&path) {
        Ok(f) => f,
        Err(_) => return respond_empty(&mut stream, "404 Not Found", &[]),
    };
    let len = file.metadata()?.len();
    let mime = mime_for(&path);
    let (status, start, count) = match req.range.as_deref() {
        None => ("200 OK", 0, len),
        Some(r) => match parse_range(r, len) {
            Some((s, e)) => ("206 Partial Content", s, e - s + 1),
            None => return respond_empty(&mut stream, "416 Range Not Satisfiable", &[format!("Content-Range: bytes */{len}")]),
        },
    };
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {count}\r\nAccept-Ranges: bytes\r\n\
         Access-Control-Allow-Origin: *\r\nCache-Control: no-store\r\nConnection: close\r\n"
    );
    if status.starts_with("206") {
        head.push_str(&format!("Content-Range: bytes {start}-{}/{len}\r\n", start + count - 1));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if !req.head_only && count > 0 {
        file.seek(SeekFrom::Start(start))?;
        io::copy(&mut file.take(count), &mut stream)?;
    }
    stream.flush()
}

fn respond_empty(stream: &mut TcpStream, status: &str, extra: &[String]) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n");
    for h in extra {
        head.push_str(h);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())
}

/// `/<token>/<percent-encoded absolute path>` → a file inside one of the roots.
fn resolve(target: &str, prefix: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    let target = target.split(['?', '#']).next()?;
    let encoded = target.strip_prefix(prefix)?;
    let path = PathBuf::from(percent_decode(encoded)?);
    let real = path.canonicalize().ok()?;
    let allowed = roots.iter().filter_map(|r| r.canonicalize().ok()).any(|r| real.starts_with(&r));
    (allowed && real.is_file()).then_some(real)
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// A single `bytes=` range → inclusive `(start, end)` within `len`.
fn parse_range(header: &str, len: u64) -> Option<(u64, u64)> {
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') || len == 0 {
        return None; // multipart ranges are never needed by the media player
    }
    let (a, b) = spec.split_once('-')?;
    let (start, end) = match (a.trim(), b.trim()) {
        ("", suffix) => {
            let n: u64 = suffix.parse().ok()?;
            (len.saturating_sub(n), len - 1)
        }
        (s, "") => (s.parse().ok()?, len - 1),
        (s, e) => (s.parse().ok()?, e.parse::<u64>().ok()?.min(len - 1)),
    };
    (start <= end && start < len).then_some((start, end))
}

fn mime_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("mp4") | Some("m4v") => "video/mp4",
        Some("m4a") => "audio/mp4",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-", 10), Some((0, 9)));
        assert_eq!(parse_range("bytes=2-4", 10), Some((2, 4)));
        assert_eq!(parse_range("bytes=8-99", 10), Some((8, 9)));
        assert_eq!(parse_range("bytes=-3", 10), Some((7, 9)));
        assert_eq!(parse_range("bytes=10-", 10), None);
        assert_eq!(parse_range("bytes=5-2", 10), None);
        assert_eq!(parse_range("bytes=0-1,4-5", 10), None);
        assert_eq!(parse_range("items=0-1", 10), None);
    }

    #[test]
    fn only_files_inside_roots_with_the_token() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("rec");
        std::fs::create_dir_all(&root).unwrap();
        let inside = root.join("a b.mp4");
        std::fs::write(&inside, b"x").unwrap();
        let outside = tmp.path().join("secret.txt");
        std::fs::write(&outside, b"x").unwrap();
        let enc = |p: &Path| p.to_string_lossy().replace('%', "%25").replace(' ', "%20");
        let roots = vec![root.clone()];
        let ok = resolve(&format!("/tok/{}?v=1", enc(&inside)), "/tok/", &roots);
        assert_eq!(ok, Some(inside.canonicalize().unwrap()));
        assert_eq!(resolve(&format!("/tok/{}", enc(&outside)), "/tok/", &roots), None);
        assert_eq!(resolve(&format!("/tok/{}/../secret.txt", enc(&root)), "/tok/", &roots), None);
        assert_eq!(resolve(&format!("/bad/{}", enc(&inside)), "/tok/", &roots), None);
    }

    #[test]
    fn serves_ranges_over_http() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("v.mp4");
        std::fs::write(&file, b"0123456789").unwrap();
        let root = tmp.path().to_path_buf();
        let base = start(Arc::new(move || vec![root.clone()])).unwrap();
        let url = format!("{base}/{}", file.to_string_lossy().replace('/', "%2F"));
        let (host, path) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
        let mut s = TcpStream::connect(host).unwrap();
        write!(s, "GET /{path} HTTP/1.1\r\nHost: {host}\r\nRange: bytes=3-5\r\n\r\n").unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 206"), "{resp}");
        assert!(resp.contains("Content-Range: bytes 3-5/10"));
        assert!(resp.contains("Content-Type: video/mp4"));
        assert!(resp.ends_with("\r\n\r\n345"));
    }
}
