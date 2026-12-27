//! Sessions: the common flow on top of [`Client`].

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use futures::future::BoxFuture;
use serde_json::Value;
use stewpot_protocol::{
    ApprovalDecision, ApprovalRespond, ApprovalRespondParams, Attachment, AttachmentInput, AttachmentRead, AttachmentReadParams, CapabilityDecl, Event, EventKind, Mode, ModeSet,
    EventsRead, EventsReadParams, ModeSetParams, SessionClose, SessionCreate, SessionCreateParams, SessionDelete, SessionFork, SessionForkParams, SessionId, SessionInfo, SessionRef, SessionSetModel, SessionSetModelParams,
    SessionResume, SessionResumeParams, ToolKind, ToolRegister, ToolRegisterParams, ToolResult, ToolResultParams,
    ToolSpec, TurnInterrupt, TurnSend, TurnSendParams, TurnSendResult, TurnSteer, TurnSteerParams,
};
use tokio::sync::OnceCell;
use tokio::task::JoinHandle;

use crate::api::Sessions;
use crate::client::{Client, EventStream};
use crate::error::Error;
use crate::fold::DeltaFolder;

/// How long a restarted service has to go on with a turn.
const GOES_ON: Duration = Duration::from_secs(30);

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

/// An answer to an approval request.
#[derive(Clone, Debug)]
pub struct ApprovalAnswer {
    /// Yes or no.
    pub decision: ApprovalDecision,
    /// The `state` that `session.approvals().preview(...)` gave: a yes only counts while the file is still as it
    /// was shown.
    pub seen: Option<String>,
}

impl From<ApprovalDecision> for ApprovalAnswer {
    fn from(decision: ApprovalDecision) -> Self {
        ApprovalAnswer { decision, seen: None }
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
    /// Every event of the turn, in order. When the service restarted meanwhile, also those of the turn that went
    /// on with it, and `turn_id` is that one's.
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
    /// Create a session (`session/create`). The same as `client.sessions().create(...)`.
    pub async fn create_session(&self, params: SessionCreateParams) -> Result<Session, Error> {
        self.sessions().create(params).await
    }

    /// Resume a session (`session/resume`). The same as `client.sessions().resume(...)`.
    pub async fn resume_session(&self, params: SessionResumeParams) -> Result<Session, Error> {
        self.sessions().resume(params).await
    }
}

/// What starts or goes on with a session gives a [`Session`] to work with.
impl Sessions<'_> {
    /// Start a session. Without a `workspace` it is in the current directory.
    pub async fn create(&self, mut params: SessionCreateParams) -> Result<Session, Error> {
        if params.workspace.is_empty() {
            let here = std::env::current_dir().map_err(|e| Error::Transport(format!("the current directory: {e}")))?;
            params.workspace = here.to_string_lossy().into_owned();
        }
        let info = self.client.call::<SessionCreate>(params).await?;
        Ok(Session::new(self.client.clone(), info))
    }

    /// Go on with a session, or attach to it, by ID or name (SID-3, SID-4).
    pub async fn resume(&self, params: SessionResumeParams) -> Result<Session, Error> {
        let info = self.client.call::<SessionResume>(params).await?;
        Ok(Session::new(self.client.clone(), info))
    }

    /// Start a second session with what the first one said, up to a point.
    pub async fn fork(&self, params: SessionForkParams) -> Result<Session, Error> {
        let info = self.client.call::<SessionFork>(params).await?;
        Ok(Session::new(self.client.clone(), info))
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

    /// Use another model from the next request on (`session/set_model`). Returns the updated description.
    pub async fn set_model(&self, model: impl Into<String>) -> Result<SessionInfo, Error> {
        self.client.call::<SessionSetModel>(SessionSetModelParams { session_id: self.id().clone(), model: model.into() }).await
    }

    /// Start a second session with what this one said. `params.session_id` is filled in.
    pub async fn fork(&self, params: SessionForkParams) -> Result<Session, Error> {
        self.client.sessions().fork(SessionForkParams { session_id: self.id().clone(), ..params }).await
    }

    /// Stop background handlers and delete the session with its log and scratchpad (`session/delete`).
    pub async fn delete(&self) -> Result<(), Error> {
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        self.client.call::<SessionDelete>(self.session_ref()).await.map(drop)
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
        let mut turn_id = sent.turn_id;
        let (mut folder, mut messages) = (DeltaFolder::new(), vec![]);
        let mut events = Vec::new();
        let mut started = false;
        // How the turn ended, when a restart of the service cut it short.
        let mut cut: Option<TurnOutcome> = None;
        loop {
            let next = match &cut {
                Some(_) => self.goes_on(&mut stream).await,
                None => Some(stream.recv().await),
            };
            let ev = match (next, &mut cut) {
                (Some(Some(ev)), _) => ev,
                (Some(None), _) => break,
                // Nothing went on with it.
                (None, cut) => return Ok(cut.take().map(|c| TurnOutcome { events, ..c }).expect("only waited for after a cut")),
            };
            if !ev.ephemeral {
                self.next_seq.fetch_max(ev.seq + 1, Ordering::Relaxed);
            }
            if cut.is_some() {
                match (&ev.kind, &ev.turn_id) {
                    (EventKind::TurnStarted { .. }, Some(t)) if ev.cause.as_ref().is_some_and(|c| c.starts_with("restart")) => {
                        (turn_id, cut) = (t.clone(), None);
                        messages.extend(std::mem::take(&mut folder).into_messages());
                    }
                    // The service gave the turn up.
                    (EventKind::Error { .. }, None) => return Ok(cut.take().map(|c| TurnOutcome { events, ..c }).expect("there is one")),
                    _ => {}
                }
            }
            let mine = match ev.turn_id.as_deref() {
                Some(t) => t == turn_id,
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
                let restart = reason == "shutdown" || (reason == "error" && result.as_deref() == Some("The turn was interrupted by a restart."));
                let all = [&messages[..], folder.messages()].concat();
                let out = TurnOutcome { turn_id: turn_id.clone(), reason, result, structured, messages: all, events: vec![] };
                if !restart || !self.client.reconnects() {
                    return Ok(TurnOutcome { events, ..out });
                }
                cut = Some(out);
            }
        }
        Err(Error::Closed)
    }

    /// The next event, or `None` when a service that is back does not go on with the turn.
    async fn goes_on(&self, stream: &mut EventStream) -> Option<Option<Event>> {
        let start = tokio::time::Instant::now();
        loop {
            if let Ok(next) = tokio::time::timeout(Duration::from_millis(500), stream.recv()).await {
                return Some(next);
            }
            if self.client.up_since().is_some_and(|s| s.max(start).elapsed() > GOES_ON) {
                return None;
            }
        }
    }

    /// Answer `approval.requested` events with `handler`'s decision
    /// (`approval/respond`). The handler sees the whole event. Handlers can only
    /// answer requests the policy raised; they cannot grant anything else (SDK-5).
    pub async fn on_approval<F>(&self, handler: F) -> Result<(), Error>
    where
        F: Fn(&Event) -> ApprovalDecision + Send + Sync + 'static,
    {
        self.answer_approvals(move |ev| std::future::ready(handler(&ev).into())).await
    }

    /// The same with a function that takes its time, such as to look at `session.approvals().preview(...)` or to ask
    /// somebody.
    pub async fn answer_approvals<F, Fut>(&self, handler: F) -> Result<(), Error>
    where
        F: Fn(Event) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ApprovalAnswer> + Send + 'static,
    {
        let mut stream = self.events(self.next_seq.load(Ordering::Relaxed)).await?;
        let client = self.client.clone();
        let session_id = self.id().clone();
        let task = tokio::spawn(async move {
            let handler = Arc::new(handler);
            let mut answers: HashMap<String, Arc<OnceCell<ApprovalAnswer>>> = HashMap::new();
            // They end with this task, and so with the session.
            let mut open = tokio::task::JoinSet::new();
            while let Some(ev) = stream.recv().await {
                while open.try_join_next().is_some() {}
                let EventKind::ApprovalRequested { request_id, .. } = &ev.kind else { continue };
                // A restarted service asks again under the same ID, and gets the same answer.
                let again = answers.contains_key(request_id);
                if again && !client.reconnects() {
                    continue;
                }
                let answer = answers.entry(request_id.clone()).or_default().clone();
                let (handler, client, session_id, request_id) = (handler.clone(), client.clone(), session_id.clone(), request_id.clone());
                open.spawn(async move {
                    if settled(&client, &ev, |e| matches!(&e.kind, EventKind::ApprovalResolved { request_id: r, .. } if *r == request_id)).await {
                        return;
                    }
                    let a = answer.get_or_init(|| handler(ev)).await.clone();
                    let params = ApprovalRespondParams { session_id, request_id, decision: a.decision, seen: a.seen };
                    if let Err(e) = client.call::<ApprovalRespond>(params).await {
                        tracing::warn!("approval/respond failed: {e}");
                    }
                });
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
                    // Asked for while nobody was connected, by a service that then died: that call is over.
                    if settled(&client, &ev, |e| e.call_id == ev.call_id && matches!(e.kind, EventKind::ToolFinished { .. })).await {
                        return;
                    }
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

/// Whether something was settled while this client was not connected: a later event says so.
async fn settled(client: &Client, asked: &Event, over: impl Fn(&Event) -> bool) -> bool {
    if !client.reopening() {
        return false;
    }
    let params = EventsReadParams { session_id: asked.session_id.clone(), from_seq: asked.seq + 1, ..Default::default() };
    match client.call::<EventsRead>(params).await {
        Ok(r) => r.events.iter().any(over),
        Err(_) => false,
    }
}
