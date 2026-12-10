//! The control contract between the `tandem` command line and the running Tandem app.
//!
//! The app does the recording: macOS (and other systems) tie screen, camera and microphone
//! permission to the app, so a command line that captured by itself would need its own grants
//! in every terminal it runs from. Instead the app listens on loopback and the CLI asks it.
//!
//! Transport: TCP on `127.0.0.1`, one request line and one response line of JSON per
//! connection. The app writes [`Endpoint`] (port and a random token) to [`endpoint_path`],
//! readable only by the user; every request must carry the token. See `docs/CLI.md`.

use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The app's bundle identifier; its config folder is named after it.
pub const APP_IDENTIFIER: &str = "app.tandem.recorder";

/// Bumped when a request or response changes incompatibly.
pub const CONTROL_VERSION: u32 = 1;

/// Longest request line the app reads.
pub const MAX_REQUEST_BYTES: u64 = 64 * 1024;

/// Where a running app says how to reach it. Lives in the app's config folder (the same
/// folder Tauri gives the app), or `TANDEM_CONTROL_FILE` when set.
pub fn endpoint_path() -> PathBuf {
    if let Some(p) = std::env::var_os("TANDEM_CONTROL_FILE") {
        return PathBuf::from(p);
    }
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(APP_IDENTIFIER)
        .join("control.json")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Endpoint {
    pub version: u32,
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

impl Endpoint {
    /// Write atomically, readable only by the current user.
    pub fn write(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.part");
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(&serde_json::to_vec(self).map_err(io::Error::other)?)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    }

    pub fn read(path: &Path) -> io::Result<Endpoint> {
        let bytes = std::fs::read(path)?;
        serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

/// What a recording started from the CLI uses instead of the saved settings. Nothing here
/// is saved: the next recording from the app uses the app's own settings again.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecordOptions {
    pub mode: Option<Mode>,
    /// A display id from `sources`, or `main`.
    pub display: Option<String>,
    /// A window id from `sources`.
    pub window: Option<String>,
    /// A camera id from `sources`, or `default`.
    pub camera: Option<String>,
    /// A microphone id from `sources`, or `default`.
    pub microphone: Option<String>,
    /// Record without a microphone.
    pub no_microphone: bool,
    pub system_audio: Option<bool>,
    /// Seconds, at most 10.
    pub countdown: Option<u32>,
    pub show_cursor: Option<bool>,
    /// `Some(false)` leaves the teleprompter closed even if the app has a script loaded.
    pub prompter: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    ScreenAndCamera,
    ScreenOnly,
    CameraOnly,
}

/// One request. Serialized as `{"method": "...", "params": {...}}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "camelCase")]
pub enum Command {
    /// App version, recordings folder and the session snapshot.
    Status,
    /// Displays, windows, cameras and microphones.
    Sources,
    Permissions,
    /// Start a recording. With `wait`, answer once recording has begun (after the countdown)
    /// or failed; otherwise as soon as the countdown starts.
    #[serde(rename_all = "camelCase")]
    RecordStart {
        #[serde(default)]
        options: RecordOptions,
        #[serde(default)]
        wait: bool,
    },
    RecordPause,
    RecordResume,
    /// Stop and save. Answers with the saved project.
    RecordStop,
    /// Abandon a recording that has not started yet (during the countdown).
    RecordCancel,
    #[serde(rename_all = "camelCase")]
    SetMute { muted: bool },
    /// Every recording in the recordings folder, newest first.
    List,
    /// One recording: `project` is a path, an id, a title or `latest`.
    #[serde(rename_all = "camelCase")]
    Project { project: String },
    /// Render a recording to MP4. `output` is a file or an existing folder; by default the
    /// video goes next to the recording. With `wait`, answer when the file is written.
    #[serde(rename_all = "camelCase")]
    Export {
        project: String,
        #[serde(default)]
        output: Option<String>,
        #[serde(default)]
        wait: bool,
    },
    #[serde(rename_all = "camelCase")]
    CancelExport { job_id: String },
}

impl Command {
    /// Requests that may legitimately take minutes to answer.
    pub fn is_long(&self) -> bool {
        matches!(
            self,
            Command::RecordStart { wait: true, .. } | Command::RecordStop | Command::Export { wait: true, .. }
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub version: u32,
    pub token: String,
    #[serde(flatten)]
    pub command: Command,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlError {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
}

impl ControlError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        ControlError { code: code.into(), message: message.into(), action: None }
    }
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ControlError {}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Response {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ControlError>,
}

impl Response {
    pub fn ok(result: Value) -> Self {
        Response { ok: true, result: Some(result), error: None }
    }

    pub fn err(error: ControlError) -> Self {
        Response { ok: false, result: None, error: Some(error) }
    }
}

/// Error codes the client itself produces (the app's own codes come through unchanged).
pub mod codes {
    /// No app is listening.
    pub const NOT_RUNNING: &str = "notRunning";
    /// The app answered with something that is not a response.
    pub const BAD_RESPONSE: &str = "badResponse";
    /// The app speaks another version of this contract.
    pub const VERSION_MISMATCH: &str = "versionMismatch";
}

/// A connection target read from the endpoint file.
#[derive(Debug, Clone)]
pub struct Client {
    pub endpoint: Endpoint,
}

impl Client {
    /// Read the endpoint file and check that something is listening there.
    pub fn find(path: &Path) -> Result<Client, ControlError> {
        let not_running = || ControlError::new(codes::NOT_RUNNING, "Tandem is not running.");
        let endpoint = Endpoint::read(path).map_err(|_| not_running())?;
        if endpoint.version != CONTROL_VERSION {
            return Err(ControlError::new(
                codes::VERSION_MISMATCH,
                format!(
                    "The running Tandem speaks control version {}, this command line speaks {}. Use the CLI that came with the app.",
                    endpoint.version, CONTROL_VERSION
                ),
            ));
        }
        TcpStream::connect_timeout(&([127, 0, 0, 1], endpoint.port).into(), Duration::from_secs(2))
            .map_err(|_| not_running())?;
        Ok(Client { endpoint })
    }

    /// Send one command and wait for its answer.
    pub fn call(&self, command: Command) -> Result<Value, ControlError> {
        let long = command.is_long();
        let request = Request { version: CONTROL_VERSION, token: self.endpoint.token.clone(), command };
        let io_err = |e: io::Error| ControlError::new(codes::NOT_RUNNING, format!("Lost the connection to Tandem: {e}"));
        let mut stream = TcpStream::connect_timeout(&([127, 0, 0, 1], self.endpoint.port).into(), Duration::from_secs(5))
            .map_err(io_err)?;
        // Waiting for an export can take as long as the export; everything else is quick.
        stream
            .set_read_timeout(if long { None } else { Some(Duration::from_secs(120)) })
            .map_err(io_err)?;
        let mut line = serde_json::to_vec(&request).map_err(|e| ControlError::new("internal", e.to_string()))?;
        line.push(b'\n');
        stream.write_all(&line).map_err(io_err)?;
        let mut answer = String::new();
        BufReader::new(stream).read_line(&mut answer).map_err(io_err)?;
        let response: Response = serde_json::from_str(&answer)
            .map_err(|e| ControlError::new(codes::BAD_RESPONSE, format!("Tandem sent an unreadable answer: {e}")))?;
        match (response.ok, response.result, response.error) {
            (true, result, _) => Ok(result.unwrap_or(Value::Null)),
            (false, _, Some(e)) => Err(e),
            (false, _, None) => Err(ControlError::new(codes::BAD_RESPONSE, "Tandem reported an error without saying what.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wire_format() {
        let r = Request { version: 1, token: "t".into(), command: Command::Status };
        assert_eq!(serde_json::to_value(&r).unwrap(), json!({"version": 1, "token": "t", "method": "status"}));

        let r: Request = serde_json::from_value(json!({
            "version": 1, "token": "t", "method": "recordStart",
            "params": {"options": {"mode": "screenOnly", "display": "main", "noMicrophone": true}, "wait": true}
        }))
        .unwrap();
        let Command::RecordStart { options, wait } = r.command else { panic!("{r:?}") };
        assert!(wait);
        assert_eq!(options.mode, Some(Mode::ScreenOnly));
        assert_eq!(options.display.as_deref(), Some("main"));
        assert!(options.no_microphone);

        let r: Request = serde_json::from_value(json!({
            "version": 1, "token": "t", "method": "export", "params": {"project": "latest"}
        }))
        .unwrap();
        assert_eq!(r.command, Command::Export { project: "latest".into(), output: None, wait: false });

        let r: Request = serde_json::from_value(json!({
            "version": 1, "token": "t", "method": "cancelExport", "params": {"jobId": "j"}
        }))
        .unwrap();
        assert_eq!(r.command, Command::CancelExport { job_id: "j".into() });
    }

    #[test]
    fn endpoint_round_trips_privately() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nested").join("control.json");
        let e = Endpoint { version: CONTROL_VERSION, port: 4242, token: "secret".into(), pid: 7 };
        e.write(&path).unwrap();
        assert_eq!(Endpoint::read(&path).unwrap(), e);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn missing_or_dead_endpoint_is_not_running() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("control.json");
        assert_eq!(Client::find(&path).unwrap_err().code, codes::NOT_RUNNING);
        // A port nothing listens on: bind, note the port, close.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        Endpoint { version: CONTROL_VERSION, port, token: "t".into(), pid: 1 }.write(&path).unwrap();
        assert_eq!(Client::find(&path).unwrap_err().code, codes::NOT_RUNNING);
    }

    #[test]
    fn call_sends_the_token_and_reads_the_answer() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for answer in [json!({"ok": true, "result": {"phase": "idle"}}), json!({"ok": false, "error": {"code": "sessionState", "message": "Nothing is recording."}})] {
                let (stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                let req: Request = serde_json::from_str(&line).unwrap();
                assert_eq!(req.token, "tok");
                writeln!(&stream, "{answer}").unwrap();
            }
        });
        let client = Client { endpoint: Endpoint { version: CONTROL_VERSION, port, token: "tok".into(), pid: 1 } };
        assert_eq!(client.call(Command::Status).unwrap(), json!({"phase": "idle"}));
        assert_eq!(client.call(Command::RecordStop).unwrap_err().code, "sessionState");
        server.join().unwrap();
    }
}
