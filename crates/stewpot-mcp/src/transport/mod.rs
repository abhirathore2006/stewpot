//! Transports: stdio (newline-delimited JSON-RPC to a child process) and
//! Streamable HTTP (POST, with JSON or SSE replies) (MCP-2).

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::watch;

use crate::error::McpError;

pub(crate) mod http;
pub(crate) mod progress;
pub(crate) mod stdio;

use progress::Told;

/// Why a connection closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloseReason {
    /// True when we closed it ourselves; false for a crash or an expired session.
    pub intentional: bool,
    /// Human-readable reason.
    pub message: String,
}

/// One connection to a server. Request IDs are allocated by the client, which
/// guarantees they are unique per connection.
#[async_trait]
pub(crate) trait Transport: Send + Sync {
    /// Send a request and wait for the matching response object.
    /// Dropping the future abandons the request.
    async fn request(&self, id: u64, msg: Value) -> Result<Value, McpError>;

    /// Send a notification.
    async fn notify(&self, msg: Value) -> Result<(), McpError>;

    /// Watch for the connection closing. `None` while open.
    fn closed(&self) -> watch::Receiver<Option<CloseReason>>;

    /// The calls that want to hear how far the server is.
    fn told(&self) -> &Told;

    /// Set (or clear) the negotiated protocol version, sent as the
    /// `MCP-Protocol-Version` header by HTTP. Ignored by stdio.
    fn set_protocol_version(&self, _version: Option<&str>) {}

    /// Whether abandoning a request has to be told with `notifications/cancelled`.
    fn tells_cancelled(&self) -> bool {
        true
    }

    /// Learn which parameters of a tool go into headers. False if the tool may not be used.
    fn learn_tool(&self, _name: &str, _input_schema: &Value) -> bool {
        true
    }

    /// Close the connection on purpose.
    async fn shutdown(&self);

    /// Process ID of a stdio server.
    fn pid(&self) -> Option<u32> {
        None
    }

    /// True once closed.
    fn is_closed(&self) -> bool {
        self.closed().borrow().is_some()
    }
}
