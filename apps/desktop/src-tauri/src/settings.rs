//! User preferences, stored as JSON in the OS app-config directory.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tandem_core::layout::Composition;
use tandem_core::project::{read_json_with_backup, write_json_atomic};
use tandem_protocol::ScreenSource;

use crate::session::PointRect;
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum RecordingMode {
    ScreenAndCamera,
    ScreenOnly,
    CameraOnly,
}

/// How drawing on screen behaves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum DrawMode {
    /// The shortcut or pen button turns drawing on and off; strokes fade after a few seconds.
    #[default]
    Toggle,
    /// Drawing is on only while the shortcut is held; strokes fade.
    Hold,
    /// Turns on and off like `Toggle`, but strokes stay until cleared.
    Lock,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct Shortcuts {
    pub record: String,
    pub pause: String,
    pub mute: String,
    pub camera: String,
    pub draw: String,
    pub prompter_next: String,
    pub prompter_previous: String,
}

impl Default for Shortcuts {
    fn default() -> Self {
        Shortcuts {
            record: "Alt+Shift+R".into(),
            pause: "Alt+Shift+P".into(),
            mute: "Alt+Shift+M".into(),
            camera: "Alt+Shift+C".into(),
            draw: "Alt+Shift+D".into(),
            prompter_next: "Alt+Shift+N".into(),
            prompter_previous: "Alt+Shift+B".into(),
        }
    }
}

/// The teleprompter shown while recording. Only you see it: like every Tandem window it is
/// excluded from capture.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct PrompterSettings {
    pub enabled: bool,
    /// The script as loaded or typed: SRT or plain text, told apart by content.
    pub script: String,
    /// Name of the file it came from, if any, to show in the recorder.
    pub file_name: Option<String>,
    /// Speaking rate for timing plain text. SRT keeps its own timings.
    pub wpm: u32,
    /// Size of the current line, in points.
    pub font_size: u32,
    /// Where you last left the prompter window, in desktop points, gutter included. `None`
    /// opens it top-centre of the recorded display. Owned by the app: `update_settings` keeps
    /// the stored value rather than whatever the UI sends.
    pub frame: Option<PointRect>,
}

impl Default for PrompterSettings {
    fn default() -> Self {
        PrompterSettings {
            enabled: false,
            script: String::new(),
            file_name: None,
            wpm: tandem_core::prompter::DEFAULT_WPM,
            font_size: 30,
            frame: None,
        }
    }
}

impl PrompterSettings {
    pub const MIN_FONT: u32 = 18;
    pub const MAX_FONT: u32 = 56;

    pub fn font_size(&self) -> u32 {
        self.font_size.clamp(Self::MIN_FONT, Self::MAX_FONT)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct Settings {
    pub onboarding_complete: bool,
    pub recordings_dir: Option<String>,
    pub mode: RecordingMode,
    pub screen_source: Option<ScreenSource>,
    pub camera_id: Option<String>,
    pub microphone_id: Option<String>,
    pub microphone_enabled: bool,
    pub system_audio: bool,
    pub show_cursor: bool,
    pub composition: Composition,
    pub mirror_preview: bool,
    pub countdown_seconds: u32,
    /// Long edge × short edge box the output is fitted into.
    pub max_long_edge: u32,
    pub max_short_edge: u32,
    pub fps: u32,
    pub shortcuts: Shortcuts,
    pub draw_mode: DrawMode,
    pub prompter: PrompterSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            onboarding_complete: false,
            recordings_dir: None,
            mode: RecordingMode::ScreenAndCamera,
            screen_source: None,
            camera_id: None,
            microphone_id: None,
            microphone_enabled: true,
            system_audio: false,
            show_cursor: true,
            composition: Composition::default(),
            mirror_preview: true,
            countdown_seconds: 3,
            max_long_edge: 1920,
            max_short_edge: 1080,
            fps: 30,
            shortcuts: Shortcuts::default(),
            draw_mode: DrawMode::default(),
            prompter: PrompterSettings::default(),
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Settings {
        read_json_with_backup(path).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        write_json_atomic(path, self).map_err(|e| std::io::Error::other(e.to_string()))
    }

    pub fn recordings_dir(&self) -> PathBuf {
        self.recordings_dir.as_ref().map(PathBuf::from).unwrap_or_else(default_recordings_dir)
    }
}

pub fn default_recordings_dir() -> PathBuf {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default();
    let movies = if cfg!(target_os = "macos") { home.join("Movies") } else { home.join("Videos") };
    movies.join("Tandem")
}
