use serde::Serialize;
use tandem_core::project::ProjectError;
use tandem_protocol::HelperError;
use ts_rs::TS;

/// Every error the UI sees: a stable code, a sentence for people, and a suggested action.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AppError {
    pub code: String,
    pub message: String,
    pub recoverable: bool,
    pub action: Option<String>,
}

impl AppError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        AppError { code: code.into(), message: message.into(), recoverable: true, action: None }
    }

    pub fn with_action(mut self, action: &str) -> Self {
        self.action = Some(action.into());
        self
    }

    pub fn helper_unavailable(detail: impl std::fmt::Display) -> Self {
        AppError {
            code: "helperUnavailable".into(),
            message: format!("Tandem's capture engine is not running ({detail})."),
            recoverable: true,
            action: Some("retry".into()),
        }
    }
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for AppError {}

impl From<HelperError> for AppError {
    fn from(e: HelperError) -> Self {
        AppError { code: e.code, message: e.message, recoverable: e.recoverable, action: e.action }
    }
}

impl From<ProjectError> for AppError {
    fn from(e: ProjectError) -> Self {
        let code = match &e {
            ProjectError::NewerSchema { .. } => "newerSchema",
            ProjectError::NotAProject(_) => "notAProject",
            ProjectError::Json { .. } => "projectDamaged",
            ProjectError::Io { .. } => "fileError",
        };
        AppError::new(code, e.to_string())
    }
}

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        AppError::new("fileError", e.to_string())
    }
}

impl From<tauri::Error> for AppError {
    fn from(e: tauri::Error) -> Self {
        AppError::new("internal", e.to_string())
    }
}

pub type AppResult<T> = Result<T, AppError>;
