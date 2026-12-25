//! Structured error type shared across all core PAL traits.

use std::io;

/// Platform-independent error returned by core PAL operations.
#[derive(Debug, thiserror::Error)]
pub enum PalError {
    #[error("not found")]
    NotFound,
    #[error("permission denied")]
    PermissionDenied,
    #[error("already exists")]
    AlreadyExists,
    #[error("resource busy or timed out")]
    Busy,
    #[error("would block")]
    WouldBlock,
    #[error("unsupported on this platform: {0}")]
    Unsupported(&'static str),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    #[error("backend error: {0}")]
    Backend(String),
}

impl PalError {
    /// Classify a `std::io::Error` into the matching `PalError` variant.
    pub fn from_io(err: io::Error) -> Self {
        match err.kind() {
            io::ErrorKind::NotFound => Self::NotFound,
            io::ErrorKind::PermissionDenied => Self::PermissionDenied,
            io::ErrorKind::AlreadyExists => Self::AlreadyExists,
            io::ErrorKind::WouldBlock => Self::WouldBlock,
            io::ErrorKind::TimedOut => Self::Busy,
            io::ErrorKind::Unsupported => Self::Unsupported("os operation"),
            _ => Self::Io(err),
        }
    }

    /// True if the target resource does not exist.
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound)
            || matches!(self, Self::Io(e) if e.kind() == io::ErrorKind::NotFound)
    }

    /// True if the operation is unsupported on the running platform.
    pub fn is_unsupported(&self) -> bool {
        matches!(self, Self::Unsupported(_))
    }
}

/// Convenience result alias for core PAL operations.
pub type PalResult<T> = Result<T, PalError>;
