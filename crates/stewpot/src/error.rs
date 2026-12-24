//! SDK errors (PROTO-11).

use stewpot_protocol::{ErrorCode, RpcError};

/// An error from a client call.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The core answered with a typed protocol error.
    #[error("{0}")]
    Rpc(RpcError),
    /// The transport failed (WebSocket handshake, bad URL, I/O).
    #[error("transport error: {0}")]
    Transport(String),
    /// The connection is closed; no answer will come.
    #[error("connection closed")]
    Closed,
    /// A message could not be encoded or decoded.
    #[error("could not decode: {0}")]
    Decode(#[from] serde_json::Error),
    /// The core process could not be started.
    #[error("could not start the core: {0}")]
    Spawn(std::io::Error),
}

impl Error {
    /// The stable protocol error code, for [`Error::Rpc`].
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            Error::Rpc(e) => Some(e.kind()),
            _ => None,
        }
    }

    /// Whether retrying the same call on this client can succeed. Only protocol
    /// errors that the core marks retryable are; a closed connection is not.
    pub fn retryable(&self) -> bool {
        match self {
            Error::Rpc(e) => e.data.retryable,
            _ => false,
        }
    }
}

const ALL_CODES: [ErrorCode; 15] = [
    ErrorCode::ParseError,
    ErrorCode::InvalidRequest,
    ErrorCode::MethodNotFound,
    ErrorCode::InvalidParams,
    ErrorCode::Internal,
    ErrorCode::Unauthenticated,
    ErrorCode::Forbidden,
    ErrorCode::NotFound,
    ErrorCode::Conflict,
    ErrorCode::RateLimited,
    ErrorCode::Timeout,
    ErrorCode::VersionMismatch,
    ErrorCode::Unavailable,
    ErrorCode::BudgetExceeded,
    ErrorCode::PolicyRejected,
];

/// Decode the `error` member of a response. Errors without typed `data` (from a
/// non-conforming peer) are mapped from their numeric code, falling back to
/// `internal`.
pub(crate) fn decode_rpc_error(v: &serde_json::Value) -> RpcError {
    if let Ok(e) = serde_json::from_value::<RpcError>(v.clone()) {
        return e;
    }
    let num = v.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
    let message = v.get("message").and_then(|m| m.as_str()).unwrap_or("unknown error");
    let code = ALL_CODES.into_iter().find(|c| c.rpc_code() == num).unwrap_or(ErrorCode::Internal);
    let mut e = RpcError::new(code, message);
    e.code = num;
    e
}
