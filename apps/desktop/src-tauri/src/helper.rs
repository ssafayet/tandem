//! Client for the platform capture helper process (see crates/tandem-protocol).

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::Value;
use tandem_protocol::{Event, HelperError, HelperLine, Request, RequestEnvelope, PROTOCOL_VERSION};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{broadcast, oneshot, Mutex as AsyncMutex};

use crate::error::{AppError, AppResult};

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, HelperError>>>>>;

/// Something the app should react to from the helper.
#[derive(Debug, Clone)]
pub enum HelperSignal {
    Event(Event),
    /// The process exited. Any session in progress must be recovered from disk.
    Exited,
}

pub struct HelperClient {
    stdin: AsyncMutex<ChildStdin>,
    child: AsyncMutex<Child>,
    pending: Pending,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
    pub hello: std::sync::OnceLock<tandem_protocol::HelloResult>,
}

/// Where the helper binary lives: next to the app executable (bundled sidecar or dev build),
/// or `TANDEM_HELPER` when set.
pub fn helper_path() -> PathBuf {
    if let Ok(p) = std::env::var("TANDEM_HELPER") {
        return PathBuf::from(p);
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().map(PathBuf::from).unwrap_or_default();
    let name = if cfg!(windows) { "tandem-capture.exe" } else { "tandem-capture" };
    dir.join(name)
}

impl HelperClient {
    pub async fn spawn(signals: broadcast::Sender<HelperSignal>) -> AppResult<Arc<HelperClient>> {
        let path = helper_path();
        let mut cmd = Command::new(&path);
        // A console program started from a GUI app would open a console window.
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(false)
            .spawn()
            .map_err(|e| AppError::helper_unavailable(format!("{}: {e}", path.display())))?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let pending: Pending = Arc::default();
        let alive = Arc::new(AtomicBool::new(true));

        {
            let pending = pending.clone();
            let alive = alive.clone();
            let signals = signals.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    match serde_json::from_str::<HelperLine>(&line) {
                        Ok(HelperLine::Response(r)) => {
                            if let Some(tx) = pending.lock().unwrap().remove(&r.id) {
                                let _ = tx.send(match (r.error, r.result) {
                                    (Some(e), _) => Err(e),
                                    (None, v) => Ok(v.unwrap_or(Value::Null)),
                                });
                            }
                        }
                        Ok(HelperLine::Event(e)) => {
                            let _ = signals.send(HelperSignal::Event(e.event));
                        }
                        Err(e) => eprintln!("[tandem] unparsable helper line ({e}): {line}"),
                    }
                }
                alive.store(false, Ordering::SeqCst);
                for (_, tx) in pending.lock().unwrap().drain() {
                    let _ = tx.send(Err(HelperError::new("helperExited", "The capture engine stopped.")));
                }
                let _ = signals.send(HelperSignal::Exited);
            });
        }

        let client = Arc::new(HelperClient {
            stdin: AsyncMutex::new(stdin),
            child: AsyncMutex::new(child),
            pending,
            next_id: AtomicU64::new(1),
            alive,
            hello: std::sync::OnceLock::new(),
        });
        let hello: tandem_protocol::HelloResult =
            client.call(Request::Hello { protocol_version: PROTOCOL_VERSION }).await?;
        if hello.protocol_version != PROTOCOL_VERSION {
            return Err(AppError::new("protocolMismatch", "The capture engine does not match this version of Tandem."));
        }
        let _ = client.hello.set(hello);
        Ok(client)
    }

    /// Synchronous last resort for process exit: closing our end makes the helper stop and
    /// exit on its own; the kill makes sure it does not outlive us.
    pub fn kill_now(&self) {
        if let Ok(mut child) = self.child.try_lock() {
            let _ = child.start_kill();
        }
        self.alive.store(false, Ordering::SeqCst);
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn timeout_for(req: &Request) -> Option<Duration> {
        match req {
            // Waits for the person to answer an OS prompt.
            Request::RequestPermission { .. } => None,
            Request::PrepareSession(_) => Some(Duration::from_secs(20)),
            Request::StopSession { .. } => Some(Duration::from_secs(60)),
            Request::ListSources {} | Request::CaptureThumbnail(_) => Some(Duration::from_secs(15)),
            _ => Some(Duration::from_secs(10)),
        }
    }

    pub async fn call<T: DeserializeOwned>(&self, req: Request) -> AppResult<T> {
        let value = self.call_value(req).await?;
        serde_json::from_value(value).map_err(|e| AppError::new("protocolMismatch", format!("Unexpected reply from the capture engine: {e}")))
    }

    pub async fn call_value(&self, req: Request) -> AppResult<Value> {
        if !self.is_alive() {
            return Err(AppError::helper_unavailable("exited"));
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let timeout = Self::timeout_for(&req);
        let method = req.method();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let mut line = serde_json::to_vec(&RequestEnvelope { id, request: req }).expect("requests serialize");
        line.push(b'\n');
        {
            let mut stdin = self.stdin.lock().await;
            if let Err(e) = stdin.write_all(&line).await {
                self.pending.lock().unwrap().remove(&id);
                return Err(AppError::helper_unavailable(e));
            }
            let _ = stdin.flush().await;
        }
        let result = match timeout {
            Some(t) => match tokio::time::timeout(t, rx).await {
                Ok(r) => r,
                Err(_) => {
                    self.pending.lock().unwrap().remove(&id);
                    return Err(AppError::new("timeout", format!("The capture engine did not answer ({method}).")));
                }
            },
            None => rx.await,
        };
        match result {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(e.into()),
            Err(_) => Err(AppError::helper_unavailable("no reply")),
        }
    }

    /// Ask the helper to exit; kill it if it does not within a few seconds.
    pub async fn shutdown(&self) {
        if self.is_alive() {
            let _ = tokio::time::timeout(Duration::from_secs(5), self.call_value(Request::Shutdown {})).await;
        }
        let mut child = self.child.lock().await;
        if tokio::time::timeout(Duration::from_secs(3), child.wait()).await.is_err() {
            let _ = child.kill().await;
        }
    }
}
