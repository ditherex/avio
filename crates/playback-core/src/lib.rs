//! Runtime component selection and clocked media playback.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod frame;
mod player;
mod registry;

pub use frame::*;
pub use player::*;
pub use registry::*;

/// An error reported by a component or the playback session.
#[derive(Debug)]
pub enum Error {
    /// A file or other input operation failed.
    Io(std::io::Error),
    /// No component could handle the requested operation or media.
    Unsupported(String),
    /// A component supplied malformed or inconsistent media.
    InvalidData(String),
    /// The operation is unavailable in the current playback state.
    InvalidState(String),
    /// A component or output device failed.
    Backend(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::Unsupported(message) => write!(formatter, "unsupported: {message}"),
            Self::InvalidData(message) => write!(formatter, "invalid media: {message}"),
            Self::InvalidState(message) => write!(formatter, "invalid playback state: {message}"),
            Self::Backend(message) => write!(formatter, "backend error: {message}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// A component or playback operation's result.
pub type Result<T> = std::result::Result<T, Error>;
