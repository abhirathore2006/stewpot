//! Sessions: the common flow on top of [`Client`].

use std::collections::HashSet;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use futures::future::BoxFuture;
use serde_json::Value;
use stewpot_protocol::{
    ApprovalDecision, ApprovalRespond, ApprovalRespondParams, Attachment, AttachmentInput, AttachmentRead, AttachmentReadParams, CapabilityDecl, Event, EventKind, Mode, ModeSet,
    ModeSetParams, SessionClose, SessionCreate, SessionCreateParams, SessionId, SessionInfo, SessionRef,
    SessionResume, SessionResumeParams, ToolKind, ToolRegister, ToolRegisterParams, ToolResult, ToolResultParams,
    ToolSpec, TurnInterrupt, TurnSend, TurnSendParams, TurnSendResult, TurnSteer, TurnSteerParams,
};
use tokio::task::JoinHandle;

use crate::client::{Client, EventStream};
use crate::error::Error;
use crate::fold::DeltaFolder;

/// A client-side tool handler: takes the tool input, returns output text or an
/// error text.
pub type ToolHandler = Arc<dyn Fn(Value) -> BoxFuture<'static, Result<String, String>> + Send + Sync>;

/// A tool implemented by the caller and called back over the protocol (SDK-4):
/// a function plus a schema and a capability declaration.
#[derive(Clone)]
pub struct ClientTool {
    /// Tool name, as the model sees it.
    pub name: String,
    /// Description shown to the model.
    pub description: String,
    /// JSON Schema for the input.
    pub input_schema: Value,
    /// Capability declaration; the core enforces it.
    pub capabilities: CapabilityDecl,
    handler: ToolHandler,
}

impl std::fmt::Debug for ClientTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientTool").field("name", &self.name).finish_non_exhaustive()
    }
}

impl ClientTool {
    /// Define a tool.
    pub fn new<F, Fut>(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
        capabilities: CapabilityDecl,
        handler: F,
    ) -> Self
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<String, String>> + Send + 'static,
    {
        ClientTool {
            name: name.into(),
            description: description.into(),
            input_schema,
            capabilities,
            handler: Arc::new(move |v| Box::pin(handler(v))),
        }
    }

    /// The spec sent with `tool/register`.
    pub fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.clone(),
            description: self.description.clone(),
            input_schema: self.input_schema.clone(),
            output_schema: None,
            capabilities: self.capabilities.clone(),
            role: None,
            kind: ToolKind::Client,
        }
    }
}

/// How a turn run by [`Session::run`] ended.
#[derive(Clone, Debug)]
pub struct TurnOutcome {
    /// Turn ID.
    pub turn_id: String,
    /// Why it ended: `end_turn`, `interrupted`, `budget`, `paused`, `stuck`, `error`.
    pub reason: String,
    /// Final answer text.
    pub result: Option<String>,
    /// Final answer parsed against the output schema (SDK-7).
    pub structured: Option<Value>,
    /// Complete assistant messages, folded from deltas (SDK-6).
    pub messages: Vec<String>,
    /// Every event of the turn, in order.
    pub events: Vec<Event>,
}

/// A session. Background handlers started by [`Session::on_approval`] and
/// [`Session::register_tool`] stop when the session is closed or dropped.
pub struct Session {
    client: Client,
    info: SessionInfo,
    next_seq: Arc<AtomicU64>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session").field("id", &self.info.session_id).finish_non_exhaustive()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
    }
}

impl Client {
    /// Create a session (`session/create`).
    pub async fn create_session(&self, params: SessionCreateParams) -> Result<Session, Error> {
        let info = self.call::<SessionCreate>(params).await?;
        Ok(Session::new(self.clone(), info))
    }

    /// Resume a session (`session/resume`).
    pub async fn resume_session(&self, params: SessionResumeParams) -> Result<Session, Error> {
        let info = self.call::<SessionResume>(params).await?;
        Ok(Session::new(self.clone(), info))
    }
}

/// A picture or a PDF for a message, from its content. Stewpot finds out what it is.
pub fn attachment(name: impl Into<String>, content: &[u8]) -> AttachmentInput {
    AttachmentInput { name: Some(name.into()), data: base64::engine::general_purpose::STANDARD.encode(content) }
}

impl Session {
    /// Wrap a session the core already described.
    pub fn new(client: Client, info: SessionInfo) -> Self {
        let next_seq = Arc::new(AtomicU64::new(info.last_seq + 1));
        Session { client, info, next_seq, tasks: Mutex::new(vec![]) }
    }

    /// The universal session ID.
    pub fn id(&self) -> &SessionId {
        &self.info.session_id
    }

    /// The description returned when the session was created or resumed.
    pub fn info(&self) -> &SessionInfo {
        &self.info
    }

    /// The client this session uses.
    pub fn client(&self) -> &Client {
        &self.client
    }

    fn session_ref(&self) -> SessionRef {
        SessionRef { session_id: self.id().clone() }
    }

    /// Start a turn (`turn/send`). `output_schema` is a JSON Schema the final
    /// answer must match (SDK-7).
    pub async fn send(&self, text: impl Into<String>, output_schema: Option<Value>) -> Result<TurnSendResult, Error> {
        self.send_with(text, vec![], output_schema).await
    }

    /// Start a turn with pictures and PDFs, which [`attachment`] makes (ATT-1).
    pub async fn send_with(&self, text: impl Into<String>, attachments: Vec<AttachmentInput>, output_schema: Option<Value>) -> Result<TurnSendResult, Error> {
        self.client
            .call::<TurnSend>(TurnSendParams {
                session_id: self.id().clone(),
                text: text.into(),
                output_schema,
                idempotency_key: None,
                attachments,
            })
            .await
    }

    /// The content of a file that went with a message (`attachment/read`), and what is known of it.
    pub async fn attachment(&self, id: impl Into<String>) -> Result<(Attachment, Vec<u8>), Error> {
        let r = self.client.call::<AttachmentRead>(AttachmentReadParams { session_id: self.id().clone(), id: id.into() }).await?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(r.data).map_err(|_| Error::Transport("the content is not base64".into()))?;
        Ok((r.info, bytes))
    }

    /// Stream this session's events from `from_seq` (1 replays everything).
    pub async fn events(&self, from_seq: u64) -> Result<EventStream, Error> {
        self.client.subscribe(self.id(), from_seq).await
    }

    /// Interrupt the running turn (`turn/interrupt`).
    pub async fn interrupt(&self) -> Result<(), Error> {
        self.client.call::<TurnInterrupt>(self.session_ref()).await.map(drop)
    }

    /// Queue a message for the next step boundary (`turn/steer`).
    pub async fn steer(&self, text: impl Into<String>) -> Result<(), Error> {
        self.steer_with(text, vec![]).await
    }

    /// The same with pictures and PDFs.
    pub async fn steer_with(&self, text: impl Into<String>, attachments: Vec<AttachmentInput>) -> Result<(), Error> {
        self.client
            .call::<TurnSteer>(TurnSteerParams { session_id: self.id().clone(), text: text.into(), attachments })
            .await
            .map(drop)
    }

    /// Change the mode (`mode/set`). Returns the updated description.
    pub async fn set_mode(&self, mode: Mode) -> Result<SessionInfo, Error> {
        self.client.call::<ModeSet>(ModeSetParams { session_id: self.id().clone(), mode }).await
    }

    /// Stop background handlers and close the session (`session/close`).
    pub async fn close(&self) -> Result<(), Error> {
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        self.client.call::<SessionClose>(self.session_ref()).await.map(drop)
    }

    /// Send a message and wait for the turn to finish, folding streamed deltas
    /// into complete messages.
    pub async fn run(&self, text: impl Into<String>, output_schema: Option<Value>) -> Result<TurnOutcome, Error> {
        self.run_with(text, vec![], output_schema).await
    }

    /// The same with pictures and PDFs, which [`attachment`] makes.
    pub async fn run_with(&self, text: impl Into<String>, attachments: Vec<AttachmentInput>, output_schema: Option<Value>) -> Result<TurnOutcome, Error> {
        // Subscribe before sending so no event of the turn is missed.
        let mut stream = self.events(self.next_seq.load(Ordering::Relaxed)).await?;
        let sent = self.send_with(text, attachments, output_schema).await?;
        let mut folder = DeltaFolder::new();
        let mut events = Vec::new();
        let mut started = false;
        while let Some(ev) = stream.recv().await {
            if !ev.ephemeral {
                self.next_seq.fetch_max(ev.seq + 1, Ordering::Relaxed);
            }
            let mine = match ev.turn_id.as_deref() {
                Some(t) => t == sent.turn_id,
                None => started,
            };
            if !mine {
                continue;
            }
            if matches!(ev.kind, EventKind::TurnStarted { .. }) {
                started = true;
            }
            folder.push(&ev);
            let finished = match &ev.kind {
                EventKind::TurnFinished { reason, result, structured } => {
                    Some((reason.clone(), result.clone(), structured.clone()))
                }
                _ => None,
            };
            events.push(ev);
            if let Some((reason, result, structured)) = finished {
                return Ok(TurnOutcome {
                    turn_id: sent.turn_id,
                    reason,
                    result,
                    structured,
                    messages: folder.into_messages(),
                    events,
                });
            }
        }
        Err(Error::Closed)
    }

    /// Answer `approval.requested` events with `handler`'s decision
    /// (`approval/respond`). The handler sees the whole event. Handlers can only
    /// answer requests the policy raised; they cannot grant anything else (SDK-5).
    pub async fn on_approval<F>(&self, handler: F) -> Result<(), Error>
    where
        F: Fn(&Event) -> ApprovalDecision + Send + Sync + 'static,
    {
        let mut stream = self.events(self.next_seq.load(Ordering::Relaxed)).await?;
        let client = self.client.clone();
        let session_id = self.id().clone();
        let task = tokio::spawn(async move {
            let mut answered = HashSet::new();
            while let Some(ev) = stream.recv().await {
                let EventKind::ApprovalRequested { request_id, .. } = &ev.kind else { continue };
                if !answered.insert(request_id.clone()) {
                    continue;
                }
                let decision = handler(&ev);
                let params =
                    ApprovalRespondParams { session_id: session_id.clone(), request_id: request_id.clone(), decision, seen: None };
                if let Err(e) = client.call::<ApprovalRespond>(params).await {
                    tracing::warn!("approval/respond failed: {e}");
                }
            }
        });
        self.tasks.lock().unwrap().push(task);
        Ok(())
    }

    /// Register a client-side tool (`tool/register`) and answer its
    /// `tool.requested` events with `tool/result` (SDK-4).
    pub async fn register_tool(&self, tool: ClientTool) -> Result<(), Error> {
        // Subscribe first so a call requested right after registration is not missed.
        let mut stream = self.events(self.next_seq.load(Ordering::Relaxed)).await?;
        self.client
            .call::<ToolRegister>(ToolRegisterParams { session_id: self.id().clone(), spec: tool.spec() })
            .await?;
        let client = self.client.clone();
        let session_id = self.id().clone();
        let task = tokio::spawn(async move {
            let mut seen = HashSet::new();
            while let Some(ev) = stream.recv().await {
                let EventKind::ToolRequested { tool: name, input, client_side: true } = &ev.kind else { continue };
                if *name != tool.name {
                    continue;
                }
                let Some(call_id) = ev.call_id.clone() else {
                    tracing::warn!(tool = %name, "tool.requested without a call_id");
                    continue;
                };
                if !seen.insert(call_id.clone()) {
                    continue;
                }
                let handler = tool.handler.clone();
                let input = input.clone();
                let client = client.clone();
                let session_id = session_id.clone();
                tokio::spawn(async move {
                    let (output, is_error) = match handler(input).await {
                        Ok(out) => (out, false),
                        Err(err) => (err, true),
                    };
                    let params = ToolResultParams { session_id, call_id, output, is_error };
                    if let Err(e) = client.call::<ToolResult>(params).await {
                        tracing::warn!("tool/result failed: {e}");
                    }
                });
            }
        });
        self.tasks.lock().unwrap().push(task);
        Ok(())
    }
}
