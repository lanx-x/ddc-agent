use thiserror::Error;

#[derive(Debug, Error)]
pub enum DdcAgentError {
    #[error("No external DDC-capable displays found")]
    NoDisplaysFound,

    #[error("Display not found: {0}")]
    DisplayNotFound(String),

    #[error("Invalid input source: {0}")]
    InvalidInputSource(String),

    #[error("DDC communication error: {0}")]
    DdcError(String),

    #[error("DDC read failed and no cached input state is available for display {display_id}: {reason}")]
    InputUnavailable { display_id: String, reason: String },

    #[error("No input sources configured for cycling")]
    EmptyCycleList,

    #[error("State persistence error: {0}")]
    StateError(String),

    #[error("Unsupported platform: {0}")]
    UnsupportedPlatform(String),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, DdcAgentError>;
