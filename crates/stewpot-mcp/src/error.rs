//! Errors from the MCP client.

/// An MCP client error.
#[derive(Clone, Debug, thiserror::Error)]
pub enum McpError {
    /// The server specification is unusable.
    #[error("invalid MCP server spec: {0}")]
    InvalidSpec(String),
    /// The server process could not be started.
    #[error("could not start MCP server: {0}")]
    Spawn(String),
    /// The connection is gone (the process exited, or the HTTP session expired).
    #[error("MCP connection closed: {0}")]
    Closed(String),
    /// An I/O or HTTP transport failure.
    #[error("MCP transport error: {0}")]
    Transport(String),
    /// The HTTP server answered with a non-success status.
    #[error("MCP server answered HTTP {status}: {body}")]
    Http {
        /// Status code.
        status: u16,
        /// Start of the body, for diagnostics.
        body: String,
    },
    /// The user has to sign in, or to sign in again.
    #[error("{why}. The user can sign in with: stewpot mcp login {server}")]
    SignIn {
        /// Server name.
        server: String,
        /// What is wrong, without anything the server said.
        why: String,
    },
    /// The server asked the user something in a way that is not allowed.
    #[error("{0}")]
    Question(String),
    /// The server broke the protocol (malformed message, missing fields).
    #[error("MCP protocol error: {0}")]
    Protocol(String),
    /// The server answered with a JSON-RPC error.
    #[error("MCP error {code}: {message}")]
    Rpc {
        /// JSON-RPC error code.
        code: i64,
        /// Error message from the server.
        message: String,
        /// Its `data`, or null.
        data: serde_json::Value,
    },
    /// No protocol revision both sides support.
    #[error("MCP server speaks unsupported protocol revision {0}")]
    UnsupportedVersion(String),
    /// The request timed out.
    #[error("MCP request timed out")]
    Timeout,
    /// The request was cancelled.
    #[error("MCP request cancelled")]
    Cancelled,
    /// The calling session is no longer attached to this server.
    #[error("session is not attached to MCP server {0}")]
    Detached(String),
    /// A server that runs in the sandbox failed, perhaps because of it.
    #[error("{why}.\n{help}")]
    Confined {
        /// What happened.
        why: String,
        /// What the user can do.
        help: String,
    },
    /// The server is down (crashed or failed to start) and not yet restarted.
    #[error("MCP server {server} is unavailable: {reason}")]
    Unavailable {
        /// Server name.
        server: String,
        /// Why.
        reason: String,
    },
}

impl McpError {
    /// JSON-RPC "method not found".
    pub const METHOD_NOT_FOUND: i64 = -32601;

    /// True for a JSON-RPC "method not found" error.
    pub fn is_method_not_found(&self) -> bool {
        matches!(self, McpError::Rpc { code, .. } if *code == Self::METHOD_NOT_FOUND)
    }
}
