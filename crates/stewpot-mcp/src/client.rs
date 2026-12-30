//! The MCP client: one connection, request IDs, timeouts, cancellation, and the
//! `tools/list` and `tools/call` methods.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::confine::ServerRun;
use stewpot_core::questions::AskUser;
use stewpot_protocol::McpServerSpec;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::error::McpError;
use crate::jsonrpc;
use crate::questions;
use crate::revision::{self, Negotiated};
use crate::sign_in::SignIns;
use crate::tools::{CallTarget, RemoteTool};
use crate::transport::http::HttpTransport;
use crate::transport::stdio::StdioTransport;
use crate::transport::{CloseReason, Transport};

/// Most `tools/list` pages followed before giving up on a server.
const MAX_PAGES: usize = 100;
/// Most tools accepted from one server.
const MAX_TOOLS: usize = 2000;
/// Most bytes in the definition of one tool, and of all from one server. Both are kept as long as the session.
const MAX_TOOL_BYTES: usize = 256 * 1024;
const MAX_ALL_TOOLS_BYTES: usize = 4 * 1024 * 1024;

/// Times a call is sent again because the server asks for it.
const MAX_ROUNDS: usize = 10;

/// Client settings.
#[derive(Clone, Debug)]
pub struct ClientOptions {
    /// Default request timeout.
    pub request_timeout: Duration,
    /// How long to wait for a `server/discover` reply before falling back.
    pub discover_timeout: Duration,
    /// Try the 2026-07-28 revision first.
    pub try_stateless: bool,
    /// Extra environment variable names a stdio server may inherit, on top of
    /// the core's default allowlist (SEC-3).
    pub env_allow: Vec<String>,
    /// Where the user's sign-ins to servers over HTTP are kept (MCP-8). Without it, none is used.
    pub sign_ins: Option<SignIns>,
    /// Say that pages of MCP Apps are shown.
    pub pages: bool,
    /// How a server on this computer is started.
    pub run: ServerRun,
    /// `clientInfo.name`.
    pub client_name: String,
    /// `clientInfo.version`.
    pub client_version: String,
}

impl Default for ClientOptions {
    fn default() -> Self {
        ClientOptions {
            request_timeout: Duration::from_secs(60),
            discover_timeout: Duration::from_secs(10),
            try_stateless: true,
            env_allow: Vec::new(),
            sign_ins: None,
            pages: false,
            run: ServerRun::default(),
            client_name: "stewpot".into(),
            client_version: env!("CARGO_PKG_VERSION").into(),
        }
    }
}

/// Per-call settings.
#[derive(Clone, Default)]
pub struct CallOptions {
    /// Timeout; the client default when `None`.
    pub timeout: Option<Duration>,
    /// Cancels the request and sends `notifications/cancelled`.
    pub cancel: Option<CancellationToken>,
    /// W3C `traceparent` of the caller, sent in `_meta` of a tool call (MCP-9).
    pub traceparent: Option<String>,
    /// Puts the server's questions to the user (MCP-5). Without it, the server is told that nobody
    /// can be asked. The time the user takes does not count against `timeout`.
    pub ask: Option<Arc<dyn AskUser>>,
    /// Gets a line whenever the server says how far a tool call is (MCP-24).
    pub progress: Option<tokio::sync::mpsc::UnboundedSender<String>>,
}

/// A connected, negotiated MCP client.
pub struct McpClient {
    server: String,
    transport: Arc<dyn Transport>,
    next_id: AtomicU64,
    negotiated: OnceLock<Negotiated>,
    opts: ClientOptions,
}

impl std::fmt::Debug for McpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpClient")
            .field("server", &self.server)
            .field("negotiated", &self.negotiated.get())
            .finish_non_exhaustive()
    }
}

/// The environment for a stdio server: the allowlist plus the spec's `env` (SEC-3).
pub fn server_env(spec: &McpServerSpec, env_allow: &[String]) -> std::collections::BTreeMap<String, String> {
    let mut env = stewpot_core::sandbox::allowlisted_env(env_allow);
    env.extend(spec.env.iter().map(|(k, v)| (k.clone(), v.clone())));
    env
}

impl McpClient {
    /// Connect to the server `spec` describes and negotiate a revision.
    pub async fn connect(spec: &McpServerSpec, opts: ClientOptions) -> Result<Self, McpError> {
        revision::connect(spec, opts).await
    }

    pub(crate) fn make_transport(spec: &McpServerSpec, opts: &ClientOptions) -> Result<Arc<dyn Transport>, McpError> {
        match (&spec.command, &spec.url) {
            (Some(cmd), None) => {
                if cmd.trim().is_empty() {
                    return Err(McpError::InvalidSpec("command is empty".into()));
                }
                Ok(Arc::new(StdioTransport::spawn(spec, cmd, server_env(spec, &opts.env_allow), &opts.run)?))
            }
            (None, Some(url)) => Ok(Arc::new(HttpTransport::new(&spec.name, url, &spec.headers, opts.sign_ins.clone(), opts.run.signed.clone())?)),
            (Some(_), Some(_)) => Err(McpError::InvalidSpec(format!("server {} sets both command and url", spec.name))),
            (None, None) => Err(McpError::InvalidSpec(format!("server {} sets neither command nor url", spec.name))),
        }
    }

    pub(crate) fn from_transport(server: &str, transport: Arc<dyn Transport>, opts: ClientOptions) -> Self {
        McpClient { server: server.into(), transport, next_id: AtomicU64::new(1), negotiated: OnceLock::new(), opts }
    }

    pub(crate) fn transport(&self) -> &Arc<dyn Transport> {
        &self.transport
    }

    pub(crate) fn options(&self) -> &ClientOptions {
        &self.opts
    }

    pub(crate) fn set_negotiated(&self, n: Negotiated) {
        let _ = self.negotiated.set(n);
    }

    /// Server name from the spec.
    pub fn server(&self) -> &str {
        &self.server
    }

    /// What negotiation settled on.
    pub fn negotiated(&self) -> Option<&Negotiated> {
        self.negotiated.get()
    }

    /// The revision in use, or an empty string before negotiation.
    pub fn protocol_version(&self) -> &str {
        self.negotiated.get().map(|n| n.protocol_version.as_str()).unwrap_or("")
    }

    fn is_stateless(&self) -> bool {
        self.negotiated().is_some_and(|n| n.stateless)
    }

    /// Process ID of a stdio server.
    pub fn pid(&self) -> Option<u32> {
        self.transport.pid()
    }

    /// True once the connection is gone.
    pub fn is_closed(&self) -> bool {
        self.transport.is_closed()
    }

    /// Watch for the connection closing.
    pub fn closed(&self) -> watch::Receiver<Option<CloseReason>> {
        self.transport.closed()
    }

    /// Close the connection (and stop a stdio server).
    pub async fn shutdown(&self) {
        self.transport.shutdown().await;
    }

    /// Send a request without revision decoration. `cancellable` controls whether a
    /// timeout or cancellation sends `notifications/cancelled`.
    pub(crate) async fn raw_request(
        &self,
        method: &str,
        params: Option<Value>,
        opts: &CallOptions,
        cancellable: bool,
    ) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut msg = jsonrpc::request(id, method, params);
        let _listening = opts.progress.clone().filter(|_| method == "tools/call").map(|to| {
            msg["params"]["_meta"]["progressToken"] = json!(id);
            self.transport.told().listen(id, to)
        });
        let timeout = opts.timeout.unwrap_or(self.opts.request_timeout);
        let cancel = opts.cancel.clone().unwrap_or_default();
        let outcome = tokio::select! {
            r = self.transport.request(id, msg) => Ok(r),
            _ = tokio::time::sleep(timeout) => Err((McpError::Timeout, "timed out")),
            _ = cancel.cancelled() => Err((McpError::Cancelled, "cancelled by the user")),
        };
        match outcome {
            Ok(r) => jsonrpc::into_result(r?),
            Err((e, reason)) => {
                if cancellable && self.transport.tells_cancelled() {
                    let params = json!({ "requestId": id, "reason": reason });
                    let note = jsonrpc::notification("notifications/cancelled", revision::decorate(self.negotiated(), &self.opts, Some(params)));
                    let _ = tokio::time::timeout(Duration::from_secs(2), self.transport.notify(note)).await;
                }
                Err(e)
            }
        }
    }

    /// Send a request, adding per-request `_meta` on stateless connections.
    pub async fn request(&self, method: &str, params: Option<Value>, opts: &CallOptions) -> Result<Value, McpError> {
        let params = revision::decorate(self.negotiated(), &self.opts, params);
        let result = self.raw_request(method, params, opts, true).await?;
        if let Some(n) = self.negotiated().filter(|n| n.stateless) {
            revision::check_result(n, method, &result)?;
        }
        Ok(result)
    }

    /// Send a notification.
    pub async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), McpError> {
        let params = revision::decorate(self.negotiated(), &self.opts, params);
        self.transport.notify(jsonrpc::notification(method, params)).await
    }

    /// List every tool, following `nextCursor`. Malformed entries are skipped.
    pub async fn list_tools(&self) -> Result<Vec<RemoteTool>, McpError> {
        let mut out: Vec<RemoteTool> = Vec::new();
        let mut names = HashSet::new();
        let mut cursors = HashSet::new();
        let mut cursor: Option<String> = None;
        let mut room = MAX_ALL_TOOLS_BYTES;
        for _ in 0..MAX_PAGES {
            let params = cursor.take().map(|c| json!({ "cursor": c }));
            let res = self.request("tools/list", params, &CallOptions::default()).await?;
            let tools = res
                .get("tools")
                .and_then(Value::as_array)
                .ok_or_else(|| McpError::Protocol("tools/list result has no tools array".into()))?;
            for t in tools {
                let size = t.to_string().len();
                if size > MAX_TOOL_BYTES.min(room) {
                    tracing::warn!(server = %self.server, size, "left out a tool: its definition is too large");
                    continue;
                }
                room -= size;
                match RemoteTool::parse(t) {
                    Some(rt) if out.len() < MAX_TOOLS => {
                        if self.transport.learn_tool(&rt.name, &rt.input_schema) && names.insert(rt.name.clone()) {
                            out.push(rt);
                        }
                    }
                    Some(_) => {}
                    None => tracing::warn!(server = %self.server, "left out a tool: its definition is malformed"),
                }
            }
            match res.get("nextCursor").and_then(Value::as_str) {
                Some(c) if !c.is_empty() => {
                    if !cursors.insert(c.to_string()) {
                        tracing::warn!(server = %self.server, "tools/list cursor repeated; stopping");
                        return Ok(out);
                    }
                    cursor = Some(c.to_string());
                }
                _ => return Ok(out),
            }
        }
        tracing::warn!(server = %self.server, "tools/list exceeded {MAX_PAGES} pages; stopping");
        Ok(out)
    }

    /// Read a resource and return the raw result object.
    pub async fn read_resource(&self, uri: &str, opts: &CallOptions) -> Result<Value, McpError> {
        self.request("resources/read", Some(json!({ "uri": uri })), opts).await
    }

    /// Call a tool and return the raw result object.
    pub async fn call_tool(&self, name: &str, arguments: Value, opts: &CallOptions) -> Result<Value, McpError> {
        let mut until = tokio::time::Instant::now() + opts.timeout.unwrap_or(self.opts.request_timeout);
        let mut params = json!({ "name": name, "arguments": arguments });
        if let Some(t) = &opts.traceparent {
            params["_meta"] = json!({ "traceparent": t });
        }
        let ask = opts.ask.as_deref().filter(|_| self.is_stateless());
        if ask.is_some() {
            params["_meta"][revision::META_CLIENT_CAPABILITIES] = questions::capability();
        }
        let mut closed = false;
        for round in 0.. {
            let left = until.saturating_duration_since(tokio::time::Instant::now());
            let opts = CallOptions { timeout: Some(left), ..opts.clone() };
            match self.request("tools/call", Some(params.clone()), &opts).await {
                // The tool wants other parameters in headers than when it was listed.
                Err(McpError::Rpc { code: revision::HEADER_MISMATCH, .. }) if round == 0 => {
                    self.list_tools().await?;
                }
                Ok(r) if r["resultType"] == "input_required" && (ask.is_some() || r.get("inputRequests").is_none()) => {
                    if round >= MAX_ROUNDS {
                        return Err(McpError::Question(format!("MCP server {} kept asking, so the call was ended", self.server)));
                    }
                    // Both belong to this round only: an old state must not go with a new answer.
                    let state = r.get("requestState").cloned();
                    if state.as_ref().is_some_and(|s| !s.is_string()) {
                        return Err(McpError::Protocol("requestState is not text".into()));
                    }
                    if let Some(p) = params.as_object_mut() {
                        p.remove("requestState");
                        p.remove("inputResponses");
                    }
                    match (r.get("inputRequests"), ask) {
                        (Some(_), Some(_)) if closed => {
                            return Err(McpError::Question(format!("MCP server {} asked again after its question was closed, so the call was ended", self.server)));
                        }
                        (Some(q), Some(ask)) => {
                            let asked = tokio::time::Instant::now();
                            let (answers, c) = questions::answer(&self.server, q, ask).await?;
                            until += asked.elapsed();
                            (params["inputResponses"], closed) = (answers, c);
                        }
                        // Nothing is asked, only to come back with the server's state as it is.
                        _ if state.is_none() => return Err(McpError::Protocol("input_required without a question or a state".into())),
                        _ => {}
                    }
                    if let Some(s) = state {
                        params["requestState"] = s;
                    }
                }
                other => return other,
            }
        }
        unreachable!("the last round returns")
    }
}

#[async_trait]
impl CallTarget for McpClient {
    async fn call_tool(&self, tool: &str, arguments: Value, opts: CallOptions) -> Result<Value, McpError> {
        McpClient::call_tool(self, tool, arguments, &opts).await
    }

    async fn read_resource(&self, uri: &str, opts: CallOptions) -> Result<Value, McpError> {
        McpClient::read_resource(self, uri, &opts).await
    }

    async fn request(&self, method: &str, params: Value, opts: CallOptions) -> Result<Value, McpError> {
        McpClient::request(self, method, Some(params), &opts).await
    }
}
