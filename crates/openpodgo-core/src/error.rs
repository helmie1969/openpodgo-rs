//! Crate-wide error type.

use crate::usb_transport::TransportError;

/// Errors produced by the POD Go library.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Failure in the USB transport layer.
    #[error(transparent)]
    Transport(#[from] TransportError),
    /// Could not establish an application session with the device.
    #[error("session error: {0}")]
    Session(String),
    /// The device rejected the operation (status != 0 in the response).
    #[error("open rejected: status={status:?} code={code:?}")]
    DeviceStatus { status: Option<i64>, code: Option<i64> },
    /// Malformed or unexpected data.
    #[error("decode error: {0}")]
    Decode(String),
    /// Invalid argument / precondition (slot out of range, empty slot, ...).
    #[error("{0}")]
    Invalid(String),
    /// The preset uses models outside the catalog: cannot be exported.
    #[error("unknown model: {0}")]
    UnknownModel(String),
    /// Creating this controller requires RE against the pedal (spec 09).
    #[error("controller assignment not supported: {0}")]
    ControllerAssignUnsupported(String),
    /// An operation needs an open session.
    #[error("not connected; call connect() first")]
    NotConnected,
    /// MIDI output failure.
    #[error("MIDI error: {0}")]
    Midi(String),
    /// Filesystem / JSON I/O.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn decode_err(msg: impl Into<String>) -> Error {
    Error::Decode(msg.into())
}

pub(crate) fn invalid(msg: impl Into<String>) -> Error {
    Error::Invalid(msg.into())
}
