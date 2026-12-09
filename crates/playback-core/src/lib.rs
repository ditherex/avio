//! Runtime component selection and clocked media playback.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod frame;
mod player;
mod registry;
mod worker;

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

/// The category of an [Error], copyable into events and foreign interfaces.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorKind {
    /// See [Error::Io].
    Io,
    /// See [Error::Unsupported].
    Unsupported,
    /// See [Error::InvalidData].
    InvalidData,
    /// See [Error::InvalidState].
    InvalidState,
    /// See [Error::Backend].
    Backend,
}

impl Error {
    /// Returns the error's category.
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Io(_) => ErrorKind::Io,
            Self::Unsupported(_) => ErrorKind::Unsupported,
            Self::InvalidData(_) => ErrorKind::InvalidData,
            Self::InvalidState(_) => ErrorKind::InvalidState,
            Self::Backend(_) => ErrorKind::Backend,
        }
    }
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
