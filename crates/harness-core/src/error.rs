//! Error types for the core runtime.

use thiserror::Error;

/// The crate's result alias.
pub type Result<T> = std::result::Result<T, CoreError>;

/// Everything that can go wrong inside the runtime. Kept coarse on purpose; the
/// daemon maps these onto protocol-level `session.error` events with a stable `code`.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("configuration error: {0}")]
    Config(String),

    #[error("provider error: {0}")]
    Provider(String),

    #[error("provider `{0}` is not configured or disabled")]
    UnknownProvider(String),

    #[error("session `{0}` not found")]
    UnknownSession(String),

    #[error("storage error: {0}")]
    Storage(#[from] rusqlite::Error),

    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),

    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl CoreError {
    /// A stable machine-readable code for the `session.error` protocol event.
    pub fn code(&self) -> &'static str {
        match self {
            CoreError::Config(_) => "config",
            CoreError::Provider(_) => "provider",
            CoreError::UnknownProvider(_) => "unknown_provider",
            CoreError::UnknownSession(_) => "unknown_session",
            CoreError::Storage(_) => "storage",
            CoreError::Serde(_) => "serde",
            CoreError::Http(_) => "http",
            CoreError::Other(_) => "internal",
        }
    }
}
