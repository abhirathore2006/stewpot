//! Typed error codes (PROTO-11).
//!
//! Every error carries a JSON-RPC numeric code, a stable string code and whether a
//! retry can succeed. Error messages never include secrets or host configuration
//! (SDK-18).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Stable error codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The message was not valid JSON.
    ParseError,
    /// The message was not a valid JSON-RPC request, or broke a size, depth or rate limit.
    InvalidRequest,
    /// No such method, or it is behind a flag that is off.
    MethodNotFound,
    /// Parameters did not match the schema.
    InvalidParams,
    /// An internal error.
    Internal,
    /// No valid credentials were presented.
    Unauthenticated,
    /// The credentials lack the scope this call needs.
    Forbidden,
    /// The session, task or other object does not exist or is not visible to this client.
    NotFound,
    /// The object is in a state that does not allow this call.
    Conflict,
    /// Too many requests.
    RateLimited,
    /// A deadline passed.
    Timeout,
    /// The protocol versions are incompatible.
    VersionMismatch,
    /// A dependency (provider, MCP server, sandbox) is unavailable.
    Unavailable,
    /// A budget was exhausted.
    BudgetExceeded,
    /// Policy rejected the call.
    PolicyRejected,
}

impl ErrorCode {
    /// JSON-RPC numeric code.
    pub fn rpc_code(self) -> i64 {
        match self {
            ErrorCode::ParseError => -32700,
            ErrorCode::InvalidRequest => -32600,
            ErrorCode::MethodNotFound => -32601,
            ErrorCode::InvalidParams => -32602,
            ErrorCode::Internal => -32603,
            ErrorCode::Unauthenticated => -32001,
            ErrorCode::Forbidden => -32003,
            ErrorCode::NotFound => -32004,
            ErrorCode::Conflict => -32009,
            ErrorCode::RateLimited => -32029,
            ErrorCode::Timeout => -32008,
            ErrorCode::VersionMismatch => -32010,
            ErrorCode::Unavailable => -32050,
            ErrorCode::BudgetExceeded => -32051,
            ErrorCode::PolicyRejected => -32052,
        }
    }

    /// Whether retrying the same call later can succeed.
    pub fn retryable(self) -> bool {
        matches!(
            self,
            ErrorCode::Internal | ErrorCode::RateLimited | ErrorCode::Timeout | ErrorCode::Unavailable
        )
    }
}

/// The `data` member of a JSON-RPC error.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ErrorData {
    /// Stable code.
    pub code: ErrorCode,
    /// Whether a retry can succeed.
    pub retryable: bool,
    /// Suggested wait before retrying, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
}

/// A protocol error.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RpcError {
    /// JSON-RPC numeric code.
    pub code: i64,
    /// Human-readable message. Never contains secrets.
    pub message: String,
    /// Typed detail.
    pub data: ErrorData,
}

impl RpcError {
    /// Build an error from a code and message.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        RpcError {
            code: code.rpc_code(),
            message: message.into(),
            data: ErrorData { code, retryable: code.retryable(), retry_after_ms: None },
        }
    }

    /// The stable code.
    pub fn kind(&self) -> ErrorCode {
        self.data.code
    }

    /// Shorthand constructors.
    pub fn not_found(what: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, what)
    }
    /// Invalid parameters.
    pub fn invalid_params(why: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidParams, why)
    }
    /// Missing scope.
    pub fn forbidden(why: impl Into<String>) -> Self {
        Self::new(ErrorCode::Forbidden, why)
    }
    /// Internal error.
    pub fn internal(why: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, why)
    }
    /// A method whose feature is off (FLG-8).
    pub fn feature_off(method: &str, flag: &str) -> Self {
        Self::new(ErrorCode::MethodNotFound, format!("{method} is not there, because the feature {flag} is off"))
    }
    /// State conflict.
    pub fn conflict(why: impl Into<String>) -> Self {
        Self::new(ErrorCode::Conflict, why)
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.data.code, self.message)
    }
}

impl std::error::Error for RpcError {}
