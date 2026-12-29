//! Agent Client Protocol, agent side (ADP-3).
//!
//! An editor (Zed and others) spawns `stewpot acp` and speaks newline-delimited
//! JSON-RPC 2.0 on its stdin/stdout. This module maps ACP to the Stewpot client
//! protocol:
//!
//! | ACP                                | Stewpot                                         |
//! |------------------------------------|-------------------------------------------------|
//! | `initialize`                       | (answered locally; pins [`ACP_PROTOCOL_VERSION`]) |
//! | `session/new`                      | `session/create` + `events/subscribe`           |
//! | `session/load`                     | `session/resume`, history replayed as updates   |
//! | `session/resume`                   | `session/resume`, nothing replayed              |
//! | `session/list`                     | `session/list`, without subagent sessions       |
//! | `session/close`                    | `session/close`, for a session open on this connection |
//! | `session/delete`                   | `session/delete`; needs the `manage_config` scope |
//! | `session/prompt`                   | `turn/send`, events streamed as `session/update` until `turn.finished` |
//! | `session/cancel` (notification)    | `turn/interrupt`                                |
//! | `session/set_mode`                 | `mode/set` (never `dangerous`)                  |
//! | `session/set_config_option`        | `mode/set` or `session/set_model`               |
//! | `session/request_permission` (to the client) | `approval.requested` → `approval/respond` |
//!
//! Event mapping ([`AcpMapper`]): `model.delta` → `agent_message_chunk` /
//! `agent_thought_chunk`; `tool.requested` → `tool_call` (pending);
//! `tool.started` → `tool_call_update` (in_progress); `file.changed` → a `diff`
//! content item on the call; `tool.finished` → `tool_call_update`
//! (completed/failed) with the output text.
//!
//! The stdio peer is the process that spawned us, so it is trusted as the current
//! OS user, with only the scopes the operator passes in [`AcpConfig::scopes`]. An
//! approval is only forwarded to the editor when those scopes include
//! `answer_approvals`; otherwise it times out and the engine rejects the call.
//!
//! Field names follow the ACP schema as published at agentclientprotocol.com
//! (protocol version 1). They are kept as named constants in this module so a
//! schema change is a one-line edit.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use stewpot_core::attachments::{of_event, told};
use stewpot_core::{paths::normalize, ClientCtx, Engine};
use stewpot_protocol::limits::{json_depth, Limits};
use stewpot_protocol::{
    ApprovalDecision, AttachmentInput, CommandInfo, CommandListResult, ErrorCode, Event, EventKind, McpServerSpec, Mode, ParentKind, RpcError, Scope, SessionId, SessionInfo,
    SessionListResult, ToolOutcome, TurnSendResult,
};
use stewpot_server::{FrameReader, Inbound, LineReader};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use crate::common::{
    self, create_session, decision_str, diff_texts, input_hint, input_path, new_ctx, OpenSpec, SessionDefaults, FLAG_ACP,
};

/// ACP protocol version implemented (ADP-10). ACP versions are integers.
pub const ACP_PROTOCOL_VERSION: u64 = 1;
/// [`ACP_PROTOCOL_VERSION`] as a string.
pub const ACP_PROTOCOL_VERSION_STR: &str = "1";

/// ACP method names.
pub mod method {
    /// Client → agent: handshake.
    pub const INITIALIZE: &str = "initialize";
    /// Client → agent: authenticate with one of the advertised methods.
    pub const AUTHENTICATE: &str = "authenticate";
    /// Client → agent: new session.
    pub const SESSION_NEW: &str = "session/new";
    /// Client → agent: load an existing session.
    pub const SESSION_LOAD: &str = "session/load";
    /// Client → agent: continue an existing session without replaying it.
    pub const SESSION_RESUME: &str = "session/resume";
    /// Client → agent: existing sessions, in pages.
    pub const SESSION_LIST: &str = "session/list";
    /// Client → agent: stop a session's work and let go of it.
    pub const SESSION_CLOSE: &str = "session/close";
    /// Client → agent: remove a session from the history.
    pub const SESSION_DELETE: &str = "session/delete";
    /// Client → agent: change a configuration option.
    pub const SESSION_SET_CONFIG_OPTION: &str = "session/set_config_option";
    /// Client → agent: user prompt; answered when the turn ends.
    pub const SESSION_PROMPT: &str = "session/prompt";
    /// Client → agent notification: cancel the running prompt.
    pub const SESSION_CANCEL: &str = "session/cancel";
    /// Client → agent: switch session mode.
    pub const SESSION_SET_MODE: &str = "session/set_mode";
    /// Agent → client notification: streamed session update.
    pub const SESSION_UPDATE: &str = "session/update";
    /// Agent → client request: ask the user to allow a tool call.
    pub const REQUEST_PERMISSION: &str = "session/request_permission";
}

/// Values of `update.sessionUpdate`.
pub mod update {
    /// Assistant text.
    pub const AGENT_MESSAGE_CHUNK: &str = "agent_message_chunk";
    /// Assistant reasoning.
    pub const AGENT_THOUGHT_CHUNK: &str = "agent_thought_chunk";
    /// User text (history replay).
    pub const USER_MESSAGE_CHUNK: &str = "user_message_chunk";
    /// A new tool call.
    pub const TOOL_CALL: &str = "tool_call";
    /// A change to a tool call.
    pub const TOOL_CALL_UPDATE: &str = "tool_call_update";
    /// The session mode changed.
    pub const CURRENT_MODE_UPDATE: &str = "current_mode_update";
    /// A configuration option changed.
    pub const CONFIG_OPTION_UPDATE: &str = "config_option_update";
    /// The commands that a prompt can start with, as `/name`.
    pub const AVAILABLE_COMMANDS_UPDATE: &str = "available_commands_update";
}

/// Field names used on the wire.
pub mod field {
    /// Discriminator of a session update.
    pub const SESSION_UPDATE: &str = "sessionUpdate";
    /// Session ID.
    pub const SESSION_ID: &str = "sessionId";
    /// Tool call ID.
    pub const TOOL_CALL_ID: &str = "toolCallId";
    /// Tool call input as the agent saw it.
    pub const RAW_INPUT: &str = "rawInput";
    /// Tool call output.
    pub const RAW_OUTPUT: &str = "rawOutput";
    /// Prompt stop reason.
    pub const STOP_REASON: &str = "stopReason";
    /// Permission option ID.
    pub const OPTION_ID: &str = "optionId";
    /// Old text of a diff.
    pub const OLD_TEXT: &str = "oldText";
    /// New text of a diff.
    pub const NEW_TEXT: &str = "newText";
    /// Current mode ID.
    pub const CURRENT_MODE_ID: &str = "currentModeId";
}

/// Prompt stop reasons.
pub mod stop {
    /// The turn ended normally.
    pub const END_TURN: &str = "end_turn";
    /// A token limit was reached.
    pub const MAX_TOKENS: &str = "max_tokens";
    /// A step or turn budget was reached.
    pub const MAX_TURN_REQUESTS: &str = "max_turn_requests";
    /// The model refused.
    pub const REFUSAL: &str = "refusal";
    /// The client cancelled.
    pub const CANCELLED: &str = "cancelled";
}

/// Tool call status values.
pub mod status {
    /// Not started; possibly waiting for permission.
    pub const PENDING: &str = "pending";
    /// Running.
    pub const IN_PROGRESS: &str = "in_progress";
    /// Finished.
    pub const COMPLETED: &str = "completed";
    /// Failed or rejected.
    pub const FAILED: &str = "failed";
}

/// Permission option kinds and the option IDs Stewpot offers.
pub mod permission {
    /// Kind: allow this once.
    pub const KIND_ALLOW_ONCE: &str = "allow_once";
    /// Kind: allow from now on.
    pub const KIND_ALLOW_ALWAYS: &str = "allow_always";
    /// Kind: reject this once.
    pub const KIND_REJECT_ONCE: &str = "reject_once";
    /// Option ID mapped to `allow_once`.
    pub const OPT_ALLOW_ONCE: &str = "allow_once";
    /// Option ID mapped to `allow_session`.
    pub const OPT_ALLOW_SESSION: &str = "allow_session";
    /// Option ID mapped to `reject`.
    pub const OPT_REJECT: &str = "reject";
    /// Outcome: the user picked an option.
    pub const OUTCOME_SELECTED: &str = "selected";
    /// Outcome: the prompt was cancelled.
    pub const OUTCOME_CANCELLED: &str = "cancelled";
}

/// Configuration of an ACP connection.
#[derive(Clone, Debug)]
pub struct AcpConfig {
    /// Owner of the sessions; the current OS user when absent.
    pub owner: Option<String>,
    /// Scopes of the connection. Defaults to the interactive preset.
    pub scopes: Vec<Scope>,
    /// The operator enabled the adapter explicitly (for example `stewpot acp`
    /// was started with the flag on). Without it the `adapters.acp` flag must be
    /// on in the session's resolved flags.
    pub operator_enabled: bool,
    /// Session settings. The workspace is the editor's `cwd`.
    pub session: SessionDefaults,
    /// Models the user may switch to, besides the one a session has. Without any there is no
    /// model option.
    pub models: Vec<String>,
    /// Start the MCP servers the editor passes in `session/new`. Off by default:
    /// the operator decides which servers run.
    pub allow_client_mcp_servers: bool,
    /// How long to wait for the editor to answer a permission request.
    pub permission_timeout: Duration,
    /// Message size and nesting limits.
    pub limits: Limits,
}

impl Default for AcpConfig {
    fn default() -> Self {
        AcpConfig {
            owner: None,
            scopes: stewpot_auth::presets::interactive(),
            operator_enabled: false,
            session: SessionDefaults::default(),
            models: vec![],
            allow_client_mcp_servers: false,
            permission_timeout: Duration::from_secs(600),
            limits: Limits::default(),
        }
    }
}

/// Serve ACP on stdin/stdout until stdin closes. Logs must go to stderr.
pub async fn serve_acp_stdio(engine: Engine, cfg: AcpConfig) {
    serve_acp(engine, tokio::io::stdin(), tokio::io::stdout(), cfg).await
}

/// Serve ACP on any byte stream pair until the reader closes.
pub async fn serve_acp<R, W>(engine: Engine, reader: R, writer: W, cfg: AcpConfig)
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let owner = cfg.owner.clone().unwrap_or_else(stewpot_server::current_user);
    let (ctx, mut notif_rx) = new_ctx(owner, cfg.scopes.clone(), None, None);
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let mut writer = writer;
    let writer_task = tokio::spawn(async move {
        while let Some(mut line) = out_rx.recv().await {
            line.push('\n');
            if writer.write_all(line.as_bytes()).await.is_err() || writer.flush().await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });
    let conn = Arc::new(Conn {
        engine: engine.clone(),
        ctx,
        cfg,
        out: out_tx,
        pending: Mutex::new(HashMap::new()),
        next_id: AtomicI64::new(1),
        routes: Mutex::new(HashMap::new()),
        sessions: Mutex::new(HashMap::new()),
        initialized: AtomicBool::new(false),
    });
    let router_conn = conn.clone();
    let router = tokio::spawn(async move {
        while let Some(n) = notif_rx.recv().await {
            if let Some(ev) = common::decode_notification(&n) {
                let tx = lock(&router_conn.routes).get(&ev.session_id.0).cloned();
                if let Some(tx) = tx {
                    let _ = tx.send(ev);
                }
            }
        }
    });

    let mut reader = LineReader::new(reader, conn.cfg.limits.max_bytes);
    let mut tasks: JoinSet<()> = JoinSet::new();
    while let Some(frame) = reader.next_frame().await {
        while tasks.try_join_next().is_some() {}
        match frame {
            Inbound::Text(t) => conn.clone().on_message(t, &mut tasks).await,
            Inbound::TooLarge => conn.send_error(Value::Null, -32600, "message too large"),
            Inbound::NotUtf8 => conn.send_error(Value::Null, -32700, "message is not UTF-8"),
        }
    }
    // The editor went away: fail its unanswered permission requests (they become
    // rejections), stop running turns, then tear down.
    lock(&conn.pending).clear();
    let ids: Vec<SessionId> = lock(&conn.sessions).values().map(|s| s.id.clone()).collect();
    for id in ids {
        let _ = engine.handle(&conn.ctx, "turn/interrupt", json!({"session_id": id})).await;
    }
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    engine.disconnect(&conn.ctx.client_id);
    router.abort();
    drop(conn);
    let _ = tokio::time::timeout(Duration::from_secs(5), writer_task).await;
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Sessions in one page of `session/list`.
const PAGE: usize = 25;
/// Longest title made from a first message (characters).
const MAX_TITLE: usize = 80;

struct AcpSession {
    id: SessionId,
    workspace: String,
    /// The model it had when it was opened here, so that the user can go back to it.
    model: String,
    events: tokio::sync::Mutex<mpsc::UnboundedReceiver<Event>>,
    cancelled: AtomicBool,
}

struct Conn {
    engine: Engine,
    ctx: ClientCtx,
    cfg: AcpConfig,
    out: mpsc::UnboundedSender<String>,
    pending: Mutex<HashMap<i64, oneshot::Sender<Result<Value, Value>>>>,
    next_id: AtomicI64,
    routes: Mutex<HashMap<String, mpsc::UnboundedSender<Event>>>,
    sessions: Mutex<HashMap<String, Arc<AcpSession>>>,
    initialized: AtomicBool,
}

/// A JSON-RPC error to send back.
struct AcpError {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl AcpError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        AcpError { code, message: message.into(), data: None }
    }
    fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(-32602, message)
    }
    fn unknown_session(id: &str) -> Self {
        AcpError { data: Some(json!({field::SESSION_ID: id})), ..Self::new(-32002, "no such session on this connection") }
    }
    /// For a request that names a session: a missing one gets the error ACP has for it.
    fn of_session(e: RpcError, id: &SessionId) -> Self {
        if e.kind() == ErrorCode::NotFound { Self::unknown_session(&id.0) } else { e.into() }
    }
}

impl From<RpcError> for AcpError {
    fn from(e: RpcError) -> Self {
        let code = match e.kind() {
            ErrorCode::InvalidParams => -32602,
            ErrorCode::MethodNotFound => -32601,
            ErrorCode::InvalidRequest => -32600,
            ErrorCode::ParseError => -32700,
            ErrorCode::Internal => -32603,
            _ => e.code,
        };
        AcpError { code, message: e.message.clone(), data: serde_json::to_value(&e.data).ok() }
    }
}

impl Conn {
    fn send(&self, v: Value) {
        let _ = self.out.send(v.to_string());
    }

    fn send_error(&self, id: Value, code: i64, message: &str) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}));
    }

    fn notify_update(&self, session: &SessionId, update: Value) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": method::SESSION_UPDATE,
            "params": {field::SESSION_ID: session, "update": update},
        }));
    }

    async fn on_message(self: Arc<Self>, text: String, tasks: &mut JoinSet<()>) {
        if json_depth(&text) > self.cfg.limits.max_depth {
            return self.send_error(Value::Null, -32600, "message nested too deeply");
        }
        let msg: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => return self.send_error(Value::Null, -32700, "parse error"),
        };
        let id = msg.get("id").cloned().filter(|v| !v.is_null());
        match (msg.get("method").and_then(|m| m.as_str()), id) {
            (Some(m), Some(id)) => {
                let m = m.to_string();
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                let conn = self.clone();
                tasks.spawn(async move {
                    let opened = params.get(field::SESSION_ID).and_then(Value::as_str).map(String::from);
                    let mut commands = None;
                    let reply = match conn.clone().handle_request(&m, params).await {
                        Ok(result) => {
                            if [method::SESSION_NEW, method::SESSION_LOAD, method::SESSION_RESUME].contains(&m.as_str()) {
                                commands = result.get(field::SESSION_ID).and_then(Value::as_str).map(String::from).or(opened);
                            }
                            json!({"jsonrpc": "2.0", "id": id, "result": result})
                        }
                        Err(e) => {
                            let mut err = json!({"code": e.code, "message": e.message});
                            if let Some(d) = e.data {
                                err["data"] = d;
                            }
                            json!({"jsonrpc": "2.0", "id": id, "error": err})
                        }
                    };
                    conn.send(reply);
                    // Only now does the editor know the session.
                    if let Some(id) = commands {
                        conn.tell_commands(&SessionId(id)).await;
                    }
                });
            }
            (Some(m), None) => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                if m == method::SESSION_CANCEL {
                    self.cancel(&params).await;
                }
                // Other notifications are ignored, as JSON-RPC allows.
            }
            (None, Some(id)) => {
                let Some(n) = id.as_i64() else { return };
                let tx = lock(&self.pending).remove(&n);
                if let Some(tx) = tx {
                    let r = match msg.get("error") {
                        Some(e) => Err(e.clone()),
                        None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                    };
                    let _ = tx.send(r);
                }
            }
            (None, None) => self.send_error(Value::Null, -32600, "invalid request"),
        }
    }

    async fn handle_request(self: Arc<Self>, m: &str, params: Value) -> Result<Value, AcpError> {
        if m != method::INITIALIZE && !self.initialized.load(Ordering::SeqCst) {
            return Err(AcpError::new(-32600, "call initialize first"));
        }
        match m {
            method::INITIALIZE => Ok(self.initialize(&params)),
            method::AUTHENTICATE => Ok(json!({})),
            method::SESSION_NEW => self.session_new(&params).await,
            method::SESSION_LOAD => self.session_load(&params).await,
            method::SESSION_RESUME => self.session_resume(&params).await,
            method::SESSION_LIST => self.session_list(&params).await,
            method::SESSION_CLOSE => self.session_close(&params).await,
            method::SESSION_DELETE if self.may_delete() => self.session_delete(&params).await,
            method::SESSION_SET_CONFIG_OPTION => self.set_config_option(&params).await,
            method::SESSION_PROMPT => self.prompt(&params).await,
            method::SESSION_SET_MODE => self.set_mode(&params).await,
            _ => Err(AcpError::new(-32601, format!("method not found: {m}"))),
        }
    }

    fn initialize(&self, _params: &Value) -> Value {
        self.initialized.store(true, Ordering::SeqCst);
        let mut session = json!({"list": {}, "resume": {}, "close": {}});
        if self.may_delete() {
            session["delete"] = json!({});
        }
        // Version negotiation: answer with the version we speak; the client
        // disconnects if it cannot speak it.
        json!({
            "protocolVersion": ACP_PROTOCOL_VERSION,
            "agentCapabilities": {
                "loadSession": true,
                "promptCapabilities": {"image": true, "audio": false, "embeddedContext": true},
                "mcpCapabilities": {"http": self.cfg.allow_client_mcp_servers, "sse": false},
                "sessionCapabilities": session,
            },
            "authMethods": [],
            "agentInfo": {"name": "stewpot", "version": env!("CARGO_PKG_VERSION")},
        })
    }

    fn mcp_servers(&self, params: &Value) -> Vec<McpServerSpec> {
        let list = params.get("mcpServers").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        if list.is_empty() {
            return vec![];
        }
        if !self.cfg.allow_client_mcp_servers {
            tracing::warn!(count = list.len(), "ignoring MCP servers sent by the ACP client (not allowed by the operator)");
            return vec![];
        }
        list.iter()
            .filter_map(|s| {
                let name = s.get("name")?.as_str()?.to_string();
                let env = s
                    .get("env")
                    .and_then(|e| e.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|kv| Some((kv.get("name")?.as_str()?.to_string(), kv.get("value")?.as_str()?.to_string())))
                            .collect()
                    })
                    .unwrap_or_default();
                Some(McpServerSpec {
                    name,
                    command: s.get("command").and_then(|c| c.as_str()).map(String::from),
                    args: s
                        .get("args")
                        .and_then(|a| a.as_array())
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                        .unwrap_or_default(),
                    env,
                    cwd: None,
                    headers: Default::default(),
                    url: s.get("url").and_then(|c| c.as_str()).map(String::from),
                    enabled_tools: vec![],
                    trust: "untrusted".into(),
                    instance: "per_session".into(),
                    skills: false,
                    sandbox: None,
                })
            })
            .collect()
    }

    /// Register a route for a session's events and subscribe from `from_seq`.
    async fn attach(&self, info: &SessionInfo, from_seq: u64) -> Result<(), AcpError> {
        let id = &info.session_id;
        let (tx, rx) = mpsc::unbounded_channel();
        lock(&self.routes).insert(id.0.clone(), tx);
        lock(&self.sessions).insert(
            id.0.clone(),
            Arc::new(AcpSession {
                id: id.clone(),
                workspace: info.workspace.clone(),
                model: info.model.clone(),
                events: tokio::sync::Mutex::new(rx),
                cancelled: AtomicBool::new(false),
            }),
        );
        common::subscribe(&self.engine, &self.ctx, id, from_seq).await?;
        Ok(())
    }

    fn modes(current: Mode) -> Value {
        json!({
            field::CURRENT_MODE_ID: mode_id(current),
            "availableModes": [
                {"id": "plan", "name": "Plan", "description": "Read-only: the agent plans, nothing is changed"},
                {"id": "manual", "name": "Manual", "description": "Ask before every action that is not explicitly allowed"},
                {"id": "auto", "name": "Auto", "description": "A reviewer model approves safe actions; risky ones still ask"},
            ],
        })
    }

    async fn session_new(&self, params: &Value) -> Result<Value, AcpError> {
        let cwd = params
            .get("cwd")
            .and_then(|c| c.as_str())
            .ok_or_else(|| AcpError::invalid_params("cwd is required"))?;
        if !Path::new(cwd).is_absolute() {
            return Err(AcpError::invalid_params("cwd must be an absolute path"));
        }
        let spec = OpenSpec {
            workspace: cwd.to_string(),
            defaults: &self.cfg.session,
            flag: FLAG_ACP,
            operator_enabled: self.cfg.operator_enabled,
            mcp_servers: self.mcp_servers(params),
            name: None,
            depth: 0,
        };
        // The operator allowed the editor's MCP servers, which takes more than the editor's own scopes.
        let mut ctx = self.ctx.clone();
        if !spec.mcp_servers.is_empty() {
            ctx.scopes.push(Scope::Administer);
        }
        let info = create_session(&self.engine, &ctx, spec).await?;
        self.attach(&info, info.last_seq + 1).await?;
        Ok(json!({field::SESSION_ID: info.session_id, "modes": Self::modes(info.mode), "configOptions": self.config_options(&info)}))
    }

    /// The `sessionId` parameter, and whether it could be a session here at all.
    fn session_id(params: &Value) -> Result<(SessionId, bool), AcpError> {
        let id = params.get(field::SESSION_ID).and_then(|c| c.as_str()).ok_or_else(|| AcpError::invalid_params("sessionId is required"))?;
        let id = SessionId(id.to_string());
        let ok = id.is_well_formed();
        Ok((id, ok))
    }

    /// Open the stored session a `session/load` or `session/resume` names, in the folder it has.
    async fn reopen(&self, params: &Value) -> Result<SessionInfo, AcpError> {
        let (id, ok) = Self::session_id(params)?;
        if !ok {
            return Err(AcpError::unknown_session(&id.0));
        }
        let info: SessionInfo = common::call(&self.engine, &self.ctx, "session/get", json!({"session_id": id}))
            .await
            .map_err(|e| AcpError::of_session(e, &id))?;
        let cwd = params.get("cwd").and_then(|c| c.as_str()).ok_or_else(|| AcpError::invalid_params("cwd is required"))?;
        if normalize(Path::new(cwd)).display().to_string() != info.workspace {
            return Err(AcpError::invalid_params(format!("this session works in {}, not in {cwd}", info.workspace)));
        }
        if params.get("mcpServers").and_then(|v| v.as_array()).is_some_and(|a| !a.is_empty()) {
            tracing::info!("a reopened session keeps the MCP servers it was created with");
        }
        common::resume_session(&self.engine, &self.ctx, &id, FLAG_ACP, self.cfg.operator_enabled)
            .await
            .map_err(|e| AcpError::of_session(e, &id))
    }

    async fn session_resume(&self, params: &Value) -> Result<Value, AcpError> {
        let info = self.reopen(params).await?;
        if !lock(&self.sessions).contains_key(&info.session_id.0) {
            self.attach(&info, info.last_seq + 1).await?;
        }
        Ok(json!({"modes": Self::modes(info.mode), "configOptions": self.config_options(&info)}))
    }

    async fn session_list(&self, params: &Value) -> Result<Value, AcpError> {
        let mut filter = json!({});
        if let Some(cwd) = params.get("cwd").and_then(|c| c.as_str()) {
            if !Path::new(cwd).is_absolute() {
                return Err(AcpError::invalid_params("cwd must be an absolute path"));
            }
            filter["workspace"] = json!(cwd);
        }
        let mut found: SessionListResult = common::call(&self.engine, &self.ctx, "session/list", filter).await?;
        found.sessions.retain(|s| s.parent.as_ref().is_none_or(|p| p.kind != ParentKind::Subagent));
        // The cursor is the last session of the page before.
        let start = match params.get("cursor").and_then(|c| c.as_str()) {
            None => 0,
            Some(c) => 1 + found.sessions.iter().position(|s| s.session_id.0 == c).ok_or_else(|| AcpError::invalid_params("this cursor is not valid (any more); list from the start"))?,
        };
        let more = found.sessions.len() > start + PAGE;
        let page: Vec<SessionInfo> = found.sessions.into_iter().skip(start).take(PAGE).collect();
        let mut out = vec![];
        for s in &page {
            // A damaged log is listed too, so that it can be deleted.
            let events = common::read_events(&self.engine, &self.ctx, &s.session_id, 1).await.unwrap_or_default();
            let first = events.iter().find_map(|e| match &e.kind {
                EventKind::TurnStarted { text, .. } => Some(title(text)),
                _ => None,
            });
            let mut item = json!({
                field::SESSION_ID: s.session_id,
                "cwd": s.workspace,
                "updatedAt": events.last().map_or(&s.created_at, |e| &e.ts),
            });
            if let Some(t) = s.name.clone().or(first).filter(|t| !t.is_empty()) {
                item["title"] = json!(t);
            }
            out.push(item);
        }
        let mut result = json!({"sessions": out});
        if let Some(last) = page.last().filter(|_| more) {
            result["nextCursor"] = json!(last.session_id);
        }
        Ok(result)
    }

    /// Stop the session's work and let go of it. One that is not open here is left alone: closing
    /// is idempotent, and an editor has no say over what others have open.
    async fn session_close(&self, params: &Value) -> Result<Value, AcpError> {
        let (id, _) = Self::session_id(params)?;
        let open = lock(&self.sessions).get(&id.0).cloned();
        if let Some(s) = open {
            s.cancelled.store(true, Ordering::SeqCst);
            // First the running prompt, so that it is answered as cancelled.
            let _ = self.engine.handle(&self.ctx, "turn/interrupt", json!({"session_id": id})).await;
            let _ = tokio::time::timeout(CLOSE_WAIT, s.events.lock()).await;
            self.engine.handle(&self.ctx, "session/close", json!({"session_id": id})).await?;
            self.forget(&id);
        }
        Ok(json!({}))
    }

    fn forget(&self, id: &SessionId) {
        lock(&self.sessions).remove(&id.0);
        lock(&self.routes).remove(&id.0);
    }

    fn may_delete(&self) -> bool {
        self.ctx.has(Scope::ManageConfig)
    }

    async fn session_delete(&self, params: &Value) -> Result<Value, AcpError> {
        let (id, ok) = Self::session_id(params)?;
        if ok {
            match self.engine.handle(&self.ctx, "session/delete", json!({"session_id": id})).await {
                Err(e) if e.kind() != ErrorCode::NotFound => return Err(e.into()),
                _ => self.forget(&id),
            }
        }
        // Deleting what is not there succeeds.
        Ok(json!({}))
    }

    /// The options of a session: its mode and, if there is a choice, its model.
    fn config_options(&self, info: &SessionInfo) -> Value {
        let modes = Self::modes(info.mode);
        let mut values: Vec<Value> = modes["availableModes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|m| json!({"value": m["id"], "name": m["name"], "description": m["description"]}))
            .collect();
        if info.mode == Mode::Dangerous {
            // Set elsewhere. It is shown, but cannot be chosen here.
            values.push(json!({"value": "dangerous", "name": "Dangerous", "description": "Nothing is asked. Cannot be chosen here"}));
        }
        let mut options = vec![json!({
            "type": "select", "id": OPTION_MODE, "name": "Mode", "category": "mode",
            "currentValue": mode_id(info.mode), "options": values,
        })];
        let mut models = vec![info.model.clone()];
        models.extend(lock(&self.sessions).get(&info.session_id.0).map(|s| s.model.clone()));
        models.extend(self.cfg.models.iter().cloned());
        let mut seen = std::collections::HashSet::new();
        models.retain(|m| seen.insert(m.clone()));
        models.sort();
        if models.len() > 1 {
            let values: Vec<Value> = models.iter().map(|m| json!({"value": m, "name": m})).collect();
            options.push(json!({
                "type": "select", "id": OPTION_MODEL, "name": "Model", "category": "model",
                "currentValue": info.model, "options": values,
            }));
        }
        json!(options)
    }

    async fn set_config_option(&self, params: &Value) -> Result<Value, AcpError> {
        let s = self.session(params)?;
        let value = params.get("value").and_then(|v| v.as_str()).ok_or_else(|| AcpError::invalid_params("value must be a string"))?;
        let now: SessionInfo = common::call(&self.engine, &self.ctx, "session/get", json!({"session_id": s.id})).await?;
        let info: SessionInfo = match params.get("configId").and_then(|c| c.as_str()) {
            Some(OPTION_MODE) => {
                let mode = pick_mode(value)?;
                let info = common::call(&self.engine, &self.ctx, "mode/set", json!({"session_id": s.id, "mode": mode})).await?;
                if now.mode != mode {
                    // For what the client shows of the older session modes.
                    self.notify_update(&s.id, json!({field::SESSION_UPDATE: update::CURRENT_MODE_UPDATE, field::CURRENT_MODE_ID: mode_id(mode)}));
                }
                info
            }
            Some(OPTION_MODEL) if value == now.model => now,
            Some(OPTION_MODEL) if value == s.model || self.cfg.models.iter().any(|m| m == value) => {
                common::call(&self.engine, &self.ctx, "session/set_model", json!({"session_id": s.id, "model": value})).await?
            }
            Some(OPTION_MODEL) => return Err(AcpError::invalid_params("this model is not offered")),
            _ => return Err(AcpError::invalid_params("unknown configuration option")),
        };
        Ok(json!({"configOptions": self.config_options(&info)}))
    }

    /// Tell the client the options as they are now.
    async fn notify_options(&self, id: &SessionId) {
        let info: Result<SessionInfo, _> = common::call(&self.engine, &self.ctx, "session/get", json!({"session_id": id})).await;
        if let Ok(info) = info {
            self.notify_update(id, json!({field::SESSION_UPDATE: update::CONFIG_OPTION_UPDATE, "configOptions": self.config_options(&info)}));
        }
    }

    async fn session_load(&self, params: &Value) -> Result<Value, AcpError> {
        let info = self.reopen(params).await?;
        let id = info.session_id.clone();
        // Replay the conversation, then follow live events.
        let history = common::read_events(&self.engine, &self.ctx, &id, 1).await?;
        let mut mapper = AcpMapper::new(&info.workspace);
        let mut last = 0;
        for ev in &history {
            last = last.max(ev.seq);
            for u in mapper.map_history(ev) {
                self.notify_update(&id, u);
            }
        }
        let attached = lock(&self.sessions).contains_key(&id.0);
        if !attached {
            self.attach(&info, last + 1).await?;
        }
        Ok(json!({"modes": Self::modes(info.mode), "configOptions": self.config_options(&info)}))
    }

    fn session(&self, params: &Value) -> Result<Arc<AcpSession>, AcpError> {
        let id = params
            .get(field::SESSION_ID)
            .and_then(|c| c.as_str())
            .ok_or_else(|| AcpError::invalid_params("sessionId is required"))?;
        lock(&self.sessions)
            .get(id)
            .cloned()
            .ok_or_else(|| AcpError::unknown_session(id))
    }

    async fn set_mode(&self, params: &Value) -> Result<Value, AcpError> {
        let s = self.session(params)?;
        let mode = pick_mode(params.get("modeId").and_then(|m| m.as_str()).unwrap_or(""))?;
        self.engine.handle(&self.ctx, "mode/set", json!({"session_id": s.id, "mode": mode})).await?;
        self.notify_options(&s.id).await;
        Ok(json!({}))
    }

    async fn cancel(&self, params: &Value) {
        let Ok(s) = self.session(params) else { return };
        s.cancelled.store(true, Ordering::SeqCst);
        if let Err(e) = self.engine.handle(&self.ctx, "turn/interrupt", json!({"session_id": s.id})).await {
            tracing::debug!(error = %e, "turn/interrupt failed");
        }
    }

    async fn prompt(self: Arc<Self>, params: &Value) -> Result<Value, AcpError> {
        let s = self.session(params)?;
        let text = prompt_text(params.get("prompt").unwrap_or(&Value::Null));
        let files = prompt_files(params.get("prompt").unwrap_or(&Value::Null));
        if text.trim().is_empty() && files.is_empty() {
            return Err(AcpError::invalid_params("prompt has no text"));
        }
        // One prompt at a time per session: the receiver is the turn's event stream.
        let mut rx = s.events.lock().await;
        while rx.try_recv().is_ok() {}
        s.cancelled.store(false, Ordering::SeqCst);
        let mut p = json!({"session_id": s.id, "text": text, "attachments": files});
        if let Some((name, rest)) = text.strip_prefix('/').map(|c| c.split_once(char::is_whitespace).unwrap_or((c, ""))) {
            if self.commands(&s.id).await.iter().any(|c| c.name == name) {
                (p["command"], p["text"]) = (json!(name), json!(rest.trim()));
            }
        }
        let turn: TurnSendResult = common::call(&self.engine, &self.ctx, "turn/send", p).await?;
        let mut mapper = AcpMapper::new(&s.workspace);
        let mut last_error: Option<String> = None;
        loop {
            let Some(ev) = rx.recv().await else {
                return Err(AcpError::new(-32603, "session closed during the turn"));
            };
            if ev.turn_id.as_deref() != Some(turn.turn_id.as_str()) {
                continue;
            }
            match &ev.kind {
                EventKind::ApprovalRequested { .. } => {
                    let conn = self.clone();
                    let (sid, ws, ev2) = (s.id.clone(), s.workspace.clone(), ev.clone());
                    tokio::spawn(async move { conn.ask_permission(sid, ws, ev2).await });
                }
                EventKind::QuestionRequested { .. } => {
                    let conn = self.clone();
                    let (sid, ev2) = (s.id.clone(), ev.clone());
                    tokio::spawn(async move { conn.close_question(sid, ev2).await });
                }
                EventKind::Error { message, .. } => last_error = Some(message.clone()),
                EventKind::TurnFinished { reason, .. } => {
                    for u in mapper.map(&ev) {
                        self.notify_update(&s.id, u);
                    }
                    if s.cancelled.load(Ordering::SeqCst) || reason == "interrupted" {
                        return Ok(json!({field::STOP_REASON: stop::CANCELLED}));
                    }
                    let stop = match reason.as_str() {
                        "end_turn" => stop::END_TURN,
                        "budget" => stop::MAX_TURN_REQUESTS,
                        "error" => {
                            return Err(AcpError::new(-32603, last_error.unwrap_or_else(|| "the turn failed".into())));
                        }
                        other => {
                            // paused, stuck: tell the user why, then end normally.
                            self.notify_update(
                                &s.id,
                                json!({
                                    field::SESSION_UPDATE: update::AGENT_MESSAGE_CHUNK,
                                    "content": {"type": "text", "text": format!("\n[stewpot: turn ended: {other}]\n")},
                                }),
                            );
                            stop::END_TURN
                        }
                    };
                    return Ok(json!({field::STOP_REASON: stop}));
                }
                _ => {}
            }
            for u in mapper.map(&ev) {
                self.notify_update(&s.id, u);
            }
        }
    }

    /// The session's commands that are made of a prompt.
    async fn commands(&self, id: &SessionId) -> Vec<CommandInfo> {
        let r: Result<CommandListResult, _> = common::call(&self.engine, &self.ctx, "command/list", json!({"session_id": id})).await;
        r.map(|r| r.commands).unwrap_or_default()
    }

    async fn tell_commands(&self, id: &SessionId) {
        let one = |c: &CommandInfo| {
            let mut v = json!({"name": c.name, "description": c.description});
            if !c.hint.is_empty() {
                v["input"] = json!({"hint": c.hint});
            }
            v
        };
        let all: Vec<Value> = self.commands(id).await.iter().map(one).collect();
        if !all.is_empty() {
            self.notify_update(id, json!({field::SESSION_UPDATE: update::AVAILABLE_COMMANDS_UPDATE, "availableCommands": all}));
        }
    }

    /// Send a request to the client and wait for its answer.
    async fn request(&self, m: &str, params: Value) -> Result<Value, Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(id, tx);
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": m, "params": params}));
        match tokio::time::timeout(self.cfg.permission_timeout, rx).await {
            Ok(Ok(r)) => r,
            _ => {
                lock(&self.pending).remove(&id);
                Err(json!({"message": "no answer"}))
            }
        }
    }

    /// Approval round trip: `approval.requested` → `session/request_permission` →
    /// `approval/respond`. Anything but an explicit allow is a rejection.
    async fn ask_permission(self: Arc<Self>, sid: SessionId, workspace: String, ev: Event) {
        let EventKind::ApprovalRequested { request_id, tool, summary, input, reason, .. } = &ev.kind else { return };
        if !self.ctx.has(Scope::AnswerApprovals) {
            tracing::warn!(tool, "approval needed but the ACP connection lacks the answer_approvals scope; it will time out");
            return;
        }
        let call_id = ev.call_id.clone().unwrap_or_else(|| request_id.clone());
        let mut tool_call = json!({
            field::TOOL_CALL_ID: call_id,
            "title": if summary.is_empty() { tool.clone() } else { summary.clone() },
            "kind": tool_kind(tool),
            "status": status::PENDING,
            field::RAW_INPUT: input,
            "content": [{"type": "content", "content": {"type": "text", "text": reason}}],
        });
        if let Some(loc) = location(&workspace, input) {
            tool_call["locations"] = json!([loc]);
        }
        let params = json!({
            field::SESSION_ID: sid,
            "toolCall": tool_call,
            "options": [
                {field::OPTION_ID: permission::OPT_ALLOW_ONCE, "name": "Allow once", "kind": permission::KIND_ALLOW_ONCE},
                {field::OPTION_ID: permission::OPT_ALLOW_SESSION, "name": "Allow for this session", "kind": permission::KIND_ALLOW_ALWAYS},
                {field::OPTION_ID: permission::OPT_REJECT, "name": "Reject", "kind": permission::KIND_REJECT_ONCE},
            ],
        });
        let decision = match self.request(method::REQUEST_PERMISSION, params).await {
            Ok(v) => permission_decision(&v),
            Err(e) => {
                tracing::debug!(error = %e, "permission request failed; rejecting");
                None
            }
        };
        let r = self
            .engine
            .handle(
                &self.ctx,
                "approval/respond",
                json!({"session_id": sid, "request_id": request_id, "decision": decision_str(decision.unwrap_or(ApprovalDecision::Reject)), "unanswered": decision.is_none()}),
            )
            .await;
        if let Err(e) = r {
            tracing::debug!(error = %e, "approval/respond failed (request may have timed out)");
        }
    }

    /// ACP cannot show forms, and an editor may answer its permission dialog by itself. So a
    /// question is closed at once, and the user is told.
    async fn close_question(self: Arc<Self>, sid: SessionId, ev: Event) {
        let EventKind::QuestionRequested { request_id, server, .. } = &ev.kind else { return };
        let from = server.as_deref().unwrap_or("A tool");
        self.notify_update(
            &sid,
            json!({
                field::SESSION_UPDATE: update::AGENT_MESSAGE_CHUNK,
                "content": {"type": "text", "text": format!("\n[{from} asked you something that this editor cannot show, so the question was closed. Use `stewpot resume {sid}` in a terminal to answer such questions.]\n")},
            }),
        );
        let _ = self.engine.handle(&self.ctx, "question/respond", json!({"session_id": sid, "request_id": request_id, "action": "cancel"})).await;
    }
}

/// IDs of the configuration options.
const OPTION_MODE: &str = "mode";
const OPTION_MODEL: &str = "model";
/// How long closing a session waits for its running prompt to be answered.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// A mode the client may choose. Never dangerous.
fn pick_mode(id: &str) -> Result<Mode, AcpError> {
    match id {
        "plan" => Ok(Mode::Plan),
        "manual" => Ok(Mode::Manual),
        "auto" => Ok(Mode::Auto),
        _ => Err(AcpError::invalid_params("unknown mode")),
    }
}

/// A title from the first line of a message.
fn title(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let mut t: String = line.chars().filter(|c| !c.is_control()).take(MAX_TITLE).collect();
    if line.chars().count() > MAX_TITLE {
        t.push('…');
    }
    t
}

fn mode_id(m: Mode) -> &'static str {
    match m {
        Mode::Plan => "plan",
        Mode::Manual => "manual",
        Mode::Auto => "auto",
        Mode::Dangerous => "dangerous",
    }
}

/// Map a `session/request_permission` result to a decision. `None` when nobody made one.
fn permission_decision(v: &Value) -> Option<ApprovalDecision> {
    let outcome = v.get("outcome").unwrap_or(&Value::Null);
    if outcome.get("outcome").and_then(|o| o.as_str()) != Some(permission::OUTCOME_SELECTED) {
        return None;
    }
    Some(match outcome.get(field::OPTION_ID).and_then(|o| o.as_str()) {
        Some(permission::OPT_ALLOW_ONCE) => ApprovalDecision::AllowOnce,
        Some(permission::OPT_ALLOW_SESSION) => ApprovalDecision::AllowSession,
        _ => ApprovalDecision::Reject,
    })
}

/// The text of an ACP prompt: text blocks verbatim, embedded resources wrapped
/// with their URI, resource links as references. For pictures see
/// [`prompt_files`]. Audio is not advertised and is skipped.
pub fn prompt_text(prompt: &Value) -> String {
    let mut out = String::new();
    for b in prompt.as_array().into_iter().flatten() {
        let piece = match b.get("type").and_then(|t| t.as_str()) {
            Some("text") => b.get("text").and_then(|t| t.as_str()).map(String::from),
            Some("resource") => {
                let r = b.get("resource").unwrap_or(&Value::Null);
                let uri = r.get("uri").and_then(|u| u.as_str()).unwrap_or("");
                r.get("text").and_then(|t| t.as_str()).map(|t| format!("<resource uri=\"{uri}\">\n{t}\n</resource>"))
            }
            Some("resource_link") => {
                let uri = b.get("uri").and_then(|u| u.as_str()).unwrap_or("");
                let name = b.get("name").and_then(|u| u.as_str()).unwrap_or(uri);
                Some(format!("[{name}]({uri})"))
            }
            _ => None,
        };
        if let Some(p) = piece {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&p);
        }
    }
    out
}

/// The pictures of an ACP prompt, and embedded files that are not text. What they are is for the engine
/// to find out, and to refuse.
pub fn prompt_files(prompt: &Value) -> Vec<AttachmentInput> {
    let name = |v: &Value| v["uri"].as_str().and_then(|u| u.rsplit('/').next()).filter(|n| !n.is_empty()).map(String::from);
    let one = |b: &Value| {
        let (of, data) = match b["type"].as_str()? {
            "image" => (b, &b["data"]),
            "resource" => (&b["resource"], &b["resource"]["blob"]),
            _ => return None,
        };
        Some(AttachmentInput { name: name(of), data: data.as_str()?.into() })
    };
    prompt.as_array().into_iter().flatten().filter_map(one).collect()
}

/// ACP tool kind for a Stewpot tool name.
pub fn tool_kind(tool: &str) -> &'static str {
    let t = tool.rsplit(['.', '_']).next().unwrap_or(tool).to_ascii_lowercase();
    match t.as_str() {
        "read" | "cat" | "view" | "ls" | "list" => "read",
        "edit" | "write" | "patch" | "create" => "edit",
        "delete" | "remove" | "rm" => "delete",
        "move" | "rename" | "mv" => "move",
        "search" | "grep" | "glob" | "find" => "search",
        "shell" | "bash" | "exec" | "run" | "command" => "execute",
        "fetch" | "web" | "http" | "browse" => "fetch",
        "think" | "plan" => "think",
        _ => "other",
    }
}

fn location(workspace: &str, input: &Value) -> Option<Value> {
    let p = input_path(input)?;
    let abs = if Path::new(p).is_absolute() { p.to_string() } else { Path::new(workspace).join(p).display().to_string() };
    Some(json!({"path": abs}))
}

/// Translates Stewpot events to ACP `session/update` payloads.
#[derive(Debug, Default)]
pub struct AcpMapper {
    workspace: String,
    content: HashMap<String, Vec<Value>>,
    streamed: bool,
}

impl AcpMapper {
    /// A mapper for a session in `workspace` (used to make paths absolute).
    pub fn new(workspace: &str) -> Self {
        AcpMapper { workspace: workspace.to_string(), ..Default::default() }
    }

    fn text_update(kind: &str, text: &str) -> Value {
        json!({field::SESSION_UPDATE: kind, "content": {"type": "text", "text": text}})
    }

    /// Updates for a stored event when replaying a session (`session/load`).
    pub fn map_history(&mut self, ev: &Event) -> Vec<Value> {
        match &ev.kind {
            EventKind::TurnStarted { text, .. } | EventKind::InputAdded { text, .. } => {
                vec![Self::text_update(update::USER_MESSAGE_CHUNK, &told(text, of_event(ev)))]
            }
            EventKind::ModeChanged { .. } | EventKind::Error { .. } => vec![],
            _ => self.map(ev),
        }
    }

    /// Updates for a live event. Approval and question requests are not updates:
    /// the connection turns them into permission requests.
    pub fn map(&mut self, ev: &Event) -> Vec<Value> {
        let call_id = ev.call_id.clone().unwrap_or_default();
        match &ev.kind {
            EventKind::ModelDelta { text, thinking } => {
                if text.is_empty() {
                    return vec![];
                }
                self.streamed = true;
                let kind = if *thinking { update::AGENT_THOUGHT_CHUNK } else { update::AGENT_MESSAGE_CHUNK };
                vec![Self::text_update(kind, text)]
            }
            EventKind::ModelMessage { message, .. } => {
                let streamed = std::mem::take(&mut self.streamed);
                let text = message.text();
                if streamed || text.is_empty() {
                    vec![]
                } else {
                    vec![Self::text_update(update::AGENT_MESSAGE_CHUNK, &text)]
                }
            }
            EventKind::ToolRequested { tool, input, .. } => {
                let title = match input_hint(input) {
                    Some(h) => format!("{tool}: {h}"),
                    None => tool.clone(),
                };
                let mut u = json!({
                    field::SESSION_UPDATE: update::TOOL_CALL,
                    field::TOOL_CALL_ID: call_id,
                    "title": title,
                    "kind": tool_kind(tool),
                    "status": status::PENDING,
                    field::RAW_INPUT: input,
                });
                if let Some(loc) = location(&self.workspace, input) {
                    u["locations"] = json!([loc]);
                }
                vec![u]
            }
            EventKind::ToolStarted { .. } => vec![json!({
                field::SESSION_UPDATE: update::TOOL_CALL_UPDATE,
                field::TOOL_CALL_ID: call_id,
                "status": status::IN_PROGRESS,
            })],
            EventKind::ChecksFinished { .. } => match stewpot_protocol::checks_shown(&ev.kind) {
                Some((line, _)) => vec![Self::text_update(update::AGENT_MESSAGE_CHUNK, &format!("\n\n[{line}]\n\n"))],
                None => vec![],
            },
            EventKind::SetupFinished { .. } => match stewpot_protocol::setup_shown(&ev.kind) {
                Some((line, _)) => vec![Self::text_update(update::AGENT_MESSAGE_CHUNK, &format!("[{line}]\n\n"))],
                None => vec![],
            },
            EventKind::FileChanged { change } => {
                let (old, new) = diff_texts(&change.diff);
                let item = json!({
                    "type": "diff",
                    "path": change.path,
                    field::OLD_TEXT: if change.hash_before.is_some() { Value::String(old) } else { Value::Null },
                    field::NEW_TEXT: new,
                });
                if call_id.is_empty() {
                    return vec![json!({
                        field::SESSION_UPDATE: update::TOOL_CALL,
                        field::TOOL_CALL_ID: format!("file_{}", ev.seq),
                        "title": format!("Edited {}", change.path),
                        "kind": "edit",
                        "status": status::COMPLETED,
                        "content": [item],
                        "locations": [{"path": change.path}],
                    })];
                }
                let content = self.content.entry(call_id.clone()).or_default();
                content.push(item);
                vec![json!({
                    field::SESSION_UPDATE: update::TOOL_CALL_UPDATE,
                    field::TOOL_CALL_ID: call_id,
                    "content": content.clone(),
                    "locations": [{"path": change.path}],
                })]
            }
            EventKind::ToolFinished { outcome, output, .. } => {
                let st = match outcome {
                    ToolOutcome::Ok | ToolOutcome::Task => status::COMPLETED,
                    _ => status::FAILED,
                };
                let mut content = self.content.remove(&call_id).unwrap_or_default();
                if !output.is_empty() {
                    content.push(json!({"type": "content", "content": {"type": "text", "text": output}}));
                }
                vec![json!({
                    field::SESSION_UPDATE: update::TOOL_CALL_UPDATE,
                    field::TOOL_CALL_ID: call_id,
                    "status": st,
                    "content": content,
                    field::RAW_OUTPUT: {"outcome": outcome, "output": output},
                })]
            }
            EventKind::ModeChanged { to, .. } => vec![json!({
                field::SESSION_UPDATE: update::CURRENT_MODE_UPDATE,
                field::CURRENT_MODE_ID: mode_id(*to),
            })],
            EventKind::Error { message, .. } => {
                vec![Self::text_update(update::AGENT_MESSAGE_CHUNK, &format!("\n[stewpot error: {message}]\n"))]
            }
            // Named, or it would look like words of the agent.
            EventKind::UiBlock { tool, fallback_text, .. } if !fallback_text.is_empty() => {
                vec![Self::text_update(update::AGENT_MESSAGE_CHUNK, &format!("\n[from {tool}]\n{fallback_text}\n"))]
            }
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stewpot_protocol::{FileChange, Provenance};

    fn ev(kind: EventKind, call: Option<&str>) -> Event {
        Event {
            epoch: 1,
            cause: None,
            session_id: SessionId("s".into()),
            seq: 7,
            ts: "t".into(),
            turn_id: Some("t1".into()),
            call_id: call.map(String::from),
            provenance: Provenance::System,
            client_id: None,
            trace_id: None,
            span_id: None,
            ephemeral: false,
            hash: None,
            kind,
        }
    }

    #[test]
    fn how_a_setup_ended_comes_as_text() {
        use stewpot_protocol::{SetupOutcome, SetupResult};
        let u = AcpMapper::new("/ws").map(&ev(EventKind::SetupFinished { results: vec![SetupResult { name: "npm".into(), command: "npm ci".into(), outcome: SetupOutcome::Failed, duration_ms: 1000, exit_code: Some(1), output: "no such package".into(), note: None }], changed: vec![], changed_more: 0 }, None));
        assert!(u[0]["sessionUpdate"] == "agent_message_chunk" && u[0]["content"]["text"].as_str().unwrap().contains("npm failed (1 s)"), "{u:?}");
    }

    #[test]
    fn tool_lifecycle_maps_to_tool_call_updates() {
        let mut m = AcpMapper::new("/ws");
        let u = m.map(&ev(EventKind::ToolRequested { tool: "core.edit".into(), input: json!({"path": "a.txt"}), client_side: false }, Some("c1")));
        assert_eq!(u[0]["sessionUpdate"], "tool_call");
        assert_eq!(u[0]["kind"], "edit");
        // Paths are native: `/ws\a.txt` on Windows.
        let expected = std::path::Path::new("/ws").join("a.txt").display().to_string();
        assert_eq!(u[0]["locations"][0]["path"], expected.as_str());
        let change = FileChange { path: "/ws/a.txt".into(), hash_before: Some("h".into()), hash_after: Some("h2".into()), diff: "@@ -1 +1 @@\n-a\n+b\n".into() };
        let u = m.map(&ev(EventKind::FileChanged { change }, Some("c1")));
        assert_eq!(u[0]["content"][0]["type"], "diff");
        assert_eq!(u[0]["content"][0]["oldText"], "a\n");
        assert_eq!(u[0]["content"][0]["newText"], "b\n");
        let u = m.map(&ev(
            EventKind::ToolFinished { tool: "core.edit".into(), outcome: ToolOutcome::Ok, output: "ok".into(), output_ref: None, task_id: None, duration_ms: 1, page: false },
            Some("c1"),
        ));
        assert_eq!(u[0]["status"], "completed");
        assert_eq!(u[0]["content"].as_array().unwrap().len(), 2);
        // What a tool shows is not taken for words of the agent.
        let u = m.map(&ev(EventKind::UiBlock { tool: "plugin.acme.page".into(), format: "x".into(), payload: Value::Null, fallback_text: "All is well".into() }, Some("c1")));
        assert_eq!(u[0]["content"]["text"], "\n[from plugin.acme.page]\nAll is well\n");
    }

    #[test]
    fn prompt_blocks() {
        let p = json!([
            {"type": "text", "text": "fix it"},
            {"type": "resource", "resource": {"uri": "file:///a.rs", "text": "fn a() {}"}},
            {"type": "resource_link", "uri": "file:///b.rs", "name": "b.rs"},
            {"type": "image", "mimeType": "image/png", "data": "QUJD", "uri": "file:///x/shot.png"},
            {"type": "resource", "resource": {"uri": "file:///x/plan.pdf", "blob": "REVG"}},
            {"type": "audio", "data": "no"}
        ]);
        let files: Vec<_> = prompt_files(&p).into_iter().map(|f| (f.name.unwrap(), f.data)).collect();
        assert_eq!(files, [("shot.png".to_string(), "QUJD".to_string()), ("plan.pdf".into(), "REVG".into())]);
        let t = prompt_text(&p);
        assert!(t.starts_with("fix it\n<resource uri=\"file:///a.rs\">"));
        assert!(t.ends_with("[b.rs](file:///b.rs)"));
    }

    #[test]
    fn permission_outcomes() {
        assert_eq!(permission_decision(&json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}})), Some(ApprovalDecision::AllowOnce));
        assert_eq!(permission_decision(&json!({"outcome": {"outcome": "selected", "optionId": "allow_session"}})), Some(ApprovalDecision::AllowSession));
        assert_eq!(permission_decision(&json!({"outcome": {"outcome": "selected", "optionId": "reject"}})), Some(ApprovalDecision::Reject));
        assert_eq!(permission_decision(&json!({"outcome": {"outcome": "cancelled"}})), None);
        assert_eq!(permission_decision(&json!({})), None);
    }

    #[test]
    fn kinds() {
        assert_eq!(tool_kind("core.shell"), "execute");
        assert_eq!(tool_kind("core__read"), "read");
        assert_eq!(tool_kind("mcp.github.create_issue"), "other");
    }
}
