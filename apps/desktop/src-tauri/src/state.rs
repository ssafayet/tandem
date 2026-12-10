//! Process-wide state shared by commands, the helper event loop, tray and shortcuts.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tandem_protocol::{Display, Request, Sources};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{broadcast, Mutex as AsyncMutex};

use crate::error::AppResult;
use crate::helper::{HelperClient, HelperSignal};
use crate::session::SessionController;
use crate::settings::Settings;

pub struct ExportJob {
    pub project_dir: PathBuf,
    pub temp_path: PathBuf,
    pub final_path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub duration_nanos: i64,
}

pub struct AppState {
    pub app: AppHandle,
    pub settings: Mutex<Settings>,
    pub settings_path: PathBuf,
    pub cache_dir: PathBuf,
    helper: AsyncMutex<Option<Arc<HelperClient>>>,
    pub signals: broadcast::Sender<HelperSignal>,
    pub session: AsyncMutex<SessionController>,
    /// Every session snapshot the UI is sent, for callers that wait on a phase (control.rs).
    pub session_updates: broadcast::Sender<crate::session::SessionSnapshot>,
    /// Every export progress and result the UI is sent, likewise.
    pub export_updates: broadcast::Sender<crate::library::ExportUpdate>,
    pub exports: Mutex<HashMap<String, ExportJob>>,
    pub displays: Mutex<Vec<Display>>,
    pub windows: Mutex<Vec<tandem_protocol::Window>>,
    epoch: Instant,
    /// Set once Tandem is quitting: no helper is (re)started after this.
    exiting: AtomicBool,
    /// Set when a quit is waiting for the recording to be saved.
    pub quit_pending: AtomicBool,
    /// `http://127.0.0.1:<port>/<token>` for media files (see media.rs).
    pub media_base: std::sync::OnceLock<String>,
}

impl AppState {
    pub fn new(app: AppHandle) -> Arc<AppState> {
        let config_dir = app.path().app_config_dir().unwrap_or_else(|_| PathBuf::from("."));
        let cache_dir = app.path().app_cache_dir().unwrap_or_else(|_| std::env::temp_dir().join("tandem"));
        let settings_path = config_dir.join("settings.json");
        let settings = Settings::load(&settings_path);
        let (signals, _) = broadcast::channel(1024);
        let (session_updates, _) = broadcast::channel(64);
        let (export_updates, _) = broadcast::channel(256);
        Arc::new(AppState {
            app,
            settings: Mutex::new(settings),
            settings_path,
            cache_dir,
            helper: AsyncMutex::new(None),
            signals,
            session: AsyncMutex::new(SessionController::default()),
            session_updates,
            export_updates,
            exports: Mutex::new(HashMap::new()),
            displays: Mutex::new(Vec::new()),
            windows: Mutex::new(Vec::new()),
            epoch: Instant::now(),
            exiting: AtomicBool::new(false),
            quit_pending: AtomicBool::new(false),
            media_base: std::sync::OnceLock::new(),
        })
    }

    /// Monotonic nanoseconds for the session clock.
    pub fn now(&self) -> i64 {
        self.epoch.elapsed().as_nanos() as i64
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub fn update_settings(&self, f: impl FnOnce(&mut Settings)) -> Settings {
        let mut s = self.settings.lock().unwrap();
        f(&mut s);
        if let Err(e) = s.save(&self.settings_path) {
            eprintln!("[tandem] could not save settings: {e}");
        }
        let out = s.clone();
        drop(s);
        let _ = self.app.emit("settings", &out);
        out
    }

    /// The running helper, started on first use and restarted if it exited.
    pub async fn helper(&self) -> AppResult<Arc<HelperClient>> {
        if self.exiting.load(Ordering::SeqCst) {
            return Err(crate::error::AppError::helper_unavailable("exiting"));
        }
        let mut guard = self.helper.lock().await;
        if let Some(h) = guard.as_ref() {
            if h.is_alive() {
                return Ok(h.clone());
            }
        }
        let h = HelperClient::spawn(self.signals.clone()).await?;
        *guard = Some(h.clone());
        Ok(h)
    }

    pub async fn shutdown_helper(&self) {
        let h = self.helper.lock().await.take();
        if let Some(h) = h {
            h.shutdown().await;
        }
    }

    /// Called on process exit, on the main thread: never blocks.
    pub fn exit_now(&self) {
        self.exiting.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.helper.try_lock() {
            if let Some(h) = guard.take() {
                h.kill_now();
            }
        }
    }

    pub async fn list_sources(&self) -> AppResult<Sources> {
        let sources: Sources = self.helper().await?.call(Request::ListSources {}).await?;
        *self.displays.lock().unwrap() = sources.displays.clone();
        *self.windows.lock().unwrap() = sources.windows.clone();
        Ok(sources)
    }

    /// Aspect ratio of a screen source as it will be captured (pixels for displays).
    pub fn source_aspect(&self, source: &tandem_protocol::ScreenSource) -> Option<f64> {
        match source {
            tandem_protocol::ScreenSource::Display { id } => self
                .displays
                .lock()
                .unwrap()
                .iter()
                .find(|d| &d.id == id)
                .map(|d| d.pixel_width as f64 / d.pixel_height.max(1) as f64),
            tandem_protocol::ScreenSource::Window { id } => self
                .windows
                .lock()
                .unwrap()
                .iter()
                .find(|w| &w.id == id)
                .map(|w| w.width as f64 / w.height.max(1) as f64),
        }
    }

    pub fn display_aspect(&self, id: Option<&str>) -> f64 {
        let displays = self.displays.lock().unwrap();
        let d = id
            .and_then(|id| displays.iter().find(|d| d.id == id))
            .or_else(|| displays.iter().find(|d| d.is_main))
            .or(displays.first());
        d.map(|d| d.width as f64 / d.height.max(1) as f64).unwrap_or(16.0 / 10.0)
    }
}
