//! The client: transports, request/response matching and event routing.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::task::{Context, Poll};

use futures::Stream;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use stewpot_core::{ClientCtx, Engine};
use stewpot_protocol::{
    decode_event, ClientCapabilities, ClientInfo, Event, EventsSubscribe, EventsSubscribeParams, InitializeParams,
    InitializeResult, Method, Notification, RpcError, Scope, SessionId,
};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::error::{decode_rpc_error, Error};
use crate::link::{Link, WsOptions};

/// Most events kept for a subscription the client has not registered yet.
const EARLY_BUFFER_LIMIT: usize = 4096;

/// Options for [`Client::spawn`].
#[derive(Clone, Debug, Default)]
pub struct SpawnOptions {
    /// Path of the `stewpot` binary; `stewpot` on `PATH` when absent.
    pub binary: Option<PathBuf>,
    /// Extra arguments appended after `serve --stdio`.
    pub args: Vec<String>,
    /// Environment variables for the core. Only these, `PATH` and `HOME` are
    /// passed: the core starts from a clean environment (CSEC-15).
    pub env: Vec<(String, String)>,
    /// Fake-model script, passed as `--fake-model` (SDK-9).
    pub fake_model: Option<PathBuf>,
    /// State directory, passed as `--data-dir`.
    pub data_dir: Option<PathBuf>,
    /// A program that confines the commands of agents, passed as `--sandbox-program`. See [`crate::sandbox_request`].
    pub sandbox_program: Option<PathBuf>,
    /// A container image that each command of an agent runs in, passed as `--sandbox-container`.
    pub sandbox_container: Option<String>,
}

type Pending = HashMap<i64, oneshot::Sender<Result<Value, RpcError>>>;

enum Backend {
    /// A newline-delimited or message-framed JSON-RPC peer; lines go to the writer task.
    Wire(mpsc::UnboundedSender<String>),
    /// A WebSocket, which is made anew when it is lost.
    Link(Arc<Link>),
    /// A linked engine.
    InProcess { engine: Engine, ctx: ClientCtx },
}

#[derive(Default)]
pub(crate) struct Router {
    closed: bool,
    subs: HashMap<String, mpsc::UnboundedSender<Event>>,
    /// Events for subscriptions whose `events/subscribe` answer has not been
    /// processed yet.
    early: HashMap<String, VecDeque<Event>>,
    /// Subscriptions whose stream was dropped; their events are discarded.
    dead: HashSet<String>,
    /// What this program serves, and what it has offered and has no answer about yet.
    parts: Option<crate::Parts>,
    pub(crate) offered: Option<crate::Parts>,
}

impl Router {
    pub(crate) fn deliver(&mut self, subscription: &str, event: Event) {
        if let Some(tx) = self.subs.get(subscription) {
            if tx.send(event).is_err() {
                self.subs.remove(subscription);
                self.dead.insert(subscription.to_string());
            }
        } else if !self.dead.contains(subscription) && !self.closed {
            let q = self.early.entry(subscription.to_string()).or_default();
            if q.len() >= EARLY_BUFFER_LIMIT {
                tracing::warn!(subscription, "dropping buffered event for unregistered subscription");
                q.pop_front();
            }
            q.push_back(event);
        }
    }

    fn register(&mut self, subscription: &str) -> mpsc::UnboundedReceiver<Event> {
        let (tx, rx) = mpsc::unbounded_channel();
        for e in self.early.remove(subscription).unwrap_or_default() {
            let _ = tx.send(e);
        }
        if !self.closed {
            self.dead.remove(subscription);
            self.subs.insert(subscription.to_string(), tx);
        }
        rx
    }

    pub(crate) fn unregister(&mut self, subscription: &str) {
        self.subs.remove(subscription);
        self.dead.insert(subscription.to_string());
    }

    pub(crate) fn parts(&self) -> Option<crate::Parts> {
        self.parts.clone()
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed
    }

    /// Nobody waits for any answer any more.
    pub(crate) fn stop_parts(&self) {
        self.parts.iter().chain(&self.offered).for_each(|p| p.stop());
    }

    /// Something for what this program serves.
    pub(crate) fn ask_parts(&self, m: Value) {
        let asked = m["method"] == "program.asked";
        let new = self.offered.as_ref().filter(|p| !asked || p.has(&m["params"]));
        match (new, &self.parts) {
            (Some(p), _) if asked => p.told(m),
            (Some(p), None) => p.told(m),
            (Some(p), Some(old)) => {
                p.told(m.clone());
                old.told(m);
            }
            (None, Some(old)) => old.told(m),
            _ => {}
        }
    }

    pub(crate) fn close(&mut self) {
        self.closed = true;
        self.stop_parts();
        self.subs.clear();
        self.early.clear();
    }
}

pub(crate) struct Inner {
    backend: Backend,
    next_id: AtomicI64,
    pending: Mutex<(bool, Pending)>,
    router: Arc<Mutex<Router>>,
    init: OnceLock<InitializeResult>,
    /// One `serve` after the other.
    pub(crate) serving: tokio::sync::Mutex<()>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    _child: Mutex<Option<tokio::process::Child>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        self.router.lock().unwrap().stop_parts();
        if let Backend::InProcess { engine, ctx } = &self.backend {
            engine.disconnect(&ctx.client_id);
        }
    }
}

impl Inner {
    fn new(backend: Backend, child: Option<tokio::process::Child>) -> Arc<Self> {
        Self::with_router(backend, child, Arc::default())
    }

    fn with_router(backend: Backend, child: Option<tokio::process::Child>, router: Arc<Mutex<Router>>) -> Arc<Self> {
        Arc::new(Inner {
            backend,
            next_id: AtomicI64::new(1),
            pending: Mutex::new((false, HashMap::new())),
            router,
            init: OnceLock::new(),
            serving: Default::default(),
            tasks: Mutex::new(vec![]),
            _child: Mutex::new(child),
        })
    }

    /// A task that ends with this client.
    pub(crate) fn keep(&self, task: JoinHandle<()>) {
        self.tasks.lock().unwrap().push(task);
    }

    /// What it serves from now on.
    pub(crate) fn now_serves(&self, parts: crate::Parts) {
        self.router.lock().unwrap().parts = Some(parts);
    }

    pub(crate) fn serves(&self, parts: &crate::Parts) -> bool {
        self.router.lock().unwrap().parts.as_ref().is_some_and(|p| p.is(parts))
    }

    /// What it would like to serve, until Stewpot has answered.
    pub(crate) fn offers(&self, parts: Option<crate::Parts>) {
        self.router.lock().unwrap().offered = parts;
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.router.lock().unwrap().is_closed()
    }

    fn ask_parts(&self, m: Value) {
        self.router.lock().unwrap().ask_parts(m);
    }

    /// The peer is gone: fail every pending call and end every event stream.
    fn shutdown(&self) {
        let pending = {
            let mut p = self.pending.lock().unwrap();
            p.0 = true;
            std::mem::take(&mut p.1)
        };
        drop(pending); // dropping the senders wakes callers with `Closed`
        self.router.lock().unwrap().close();
    }

    /// Route one `event` notification's parameters.
    fn route_event(&self, params: Value) {
        let Some(subscription) = params.get("subscription").and_then(|s| s.as_str()).map(str::to_string) else {
            tracing::warn!("event notification without a subscription");
            return;
        };
        let raw = params.get("event").cloned().unwrap_or(Value::Null);
        match decode_event(raw) {
            Ok(Some(event)) => self.router.lock().unwrap().deliver(&subscription, event),
            Ok(None) => tracing::debug!("skipping event of unknown type"),
            Err(e) => tracing::warn!("skipping malformed event: {e}"),
        }
    }

    /// Handle one inbound wire message.
    fn handle_incoming(&self, text: &str) {
        let v: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("ignoring unparseable message from core: {e}");
                return;
            }
        };
        if let Some(method) = v.get("method").and_then(|m| m.as_str()) {
            if method == "event" {
                self.route_event(v.get("params").cloned().unwrap_or(Value::Null));
            } else if method.starts_with("program.") {
                self.ask_parts(v);
            } else if let (Some(id), Backend::Wire(tx)) = (v.get("id"), &self.backend) {
                // The protocol sends no requests to clients; answer any so the peer is not left waiting.
                let err = RpcError::new(stewpot_protocol::ErrorCode::MethodNotFound, format!("client has no method {method}"));
                let _ = tx.send(json!({"jsonrpc": "2.0", "id": id, "error": err}).to_string());
            }
            return;
        }
        let Some(id) = v.get("id").and_then(|i| i.as_i64()) else {
            tracing::warn!("ignoring response without a numeric id");
            return;
        };
        let result = match v.get("error") {
            Some(err) if !err.is_null() => Err(decode_rpc_error(err)),
            _ => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
        };
        let waiter = self.pending.lock().unwrap().1.remove(&id);
        match waiter {
            Some(tx) => {
                let _ = tx.send(result);
            }
            None => tracing::warn!(id, "response to an unknown request"),
        }
    }
}

/// A connection to a Stewpot core. Cheap to clone; clones share the connection.
#[derive(Clone)]
pub struct Client {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self.inner.backend {
            Backend::Wire(_) => "wire",
            Backend::Link(_) => "websocket",
            Backend::InProcess { .. } => "in_process",
        };
        f.debug_struct("Client").field("transport", &kind).finish_non_exhaustive()
    }
}

impl Client {
    /// Start the core as `stewpot serve --stdio` and connect over its stdio.
    ///
    /// The core gets a clean environment: only `PATH`, `HOME`, where the
    /// user keeps Stewpot's folders (`XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_DATA_HOME`) and the variables in
    /// [`SpawnOptions::env`] (CSEC-15). Its stderr is inherited for logs. The
    /// process is killed when the last clone of the client is dropped.
    pub async fn spawn(opts: SpawnOptions) -> Result<Client, Error> {
        let program = opts.binary.clone().unwrap_or_else(|| PathBuf::from("stewpot"));
        let mut cmd = tokio::process::Command::new(program);
        cmd.arg("serve").arg("--stdio");
        if let Some(p) = &opts.fake_model {
            cmd.arg("--fake-model").arg(p);
        }
        if let Some(d) = &opts.data_dir {
            cmd.arg("--data-dir").arg(d);
        }
        if let Some(p) = &opts.sandbox_program {
            cmd.arg("--sandbox-program").arg(p);
        }
        if let Some(i) = &opts.sandbox_container {
            cmd.arg("--sandbox-container").arg(i);
        }
        cmd.args(&opts.args);
        cmd.env_clear();
        let keep: &[&str] = if cfg!(windows) { &["PATH", "HOME", "SYSTEMROOT", "USERPROFILE"] } else { &["PATH", "HOME"] };
        // Without these the core would not know the folders of Stewpot's own to close, nor the user's deny rules.
        for k in keep.iter().chain(&["XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME"]) {
            if let Some(v) = std::env::var_os(k) {
                cmd.env(k, v);
            }
        }
        for (k, v) in &opts.env {
            cmd.env(k, v);
        }
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(Error::Spawn)?;
        let stdin = child.stdin.take().ok_or_else(|| Error::Transport("no stdin pipe".into()))?;
        let stdout = child.stdout.take().ok_or_else(|| Error::Transport("no stdout pipe".into()))?;
        let client = Self::wire(stdout, stdin, Some(child));
        client.handshake(None).await
    }

    /// Connect over any byte stream speaking newline-delimited JSON-RPC, such as
    /// a socket or an in-memory pipe, and run `initialize`.
    pub async fn connect_stream<R, W>(reader: R, writer: W) -> Result<Client, Error>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::wire(reader, writer, None).handshake(None).await
    }

    /// Connect to a running server over WebSocket. The token is sent as an `Authorization: Bearer` header and in
    /// `initialize`, and only to this computer or over an encrypted connection (`wss://`). A lost connection is
    /// made again, and events go on where they stopped.
    pub async fn connect_ws(url: &str, token: &str) -> Result<Client, Error> {
        Self::connect_ws_with(url, token, WsOptions::default()).await
    }

    /// The same with options, such as the certificate of a server with its own.
    pub async fn connect_ws_with(url: &str, token: &str, opts: WsOptions) -> Result<Client, Error> {
        let router = Arc::<Mutex<Router>>::default();
        let hello = serde_json::to_value(hello(Some(token.into())))?;
        let (link, info, keep) = Link::open(url, token, hello, opts, router.clone()).await?;
        let inner = Inner::with_router(Backend::Link(link), None, router);
        inner.tasks.lock().unwrap().push(tokio::spawn(keep));
        let _ = inner.init.set(info);
        Ok(Client { inner })
    }

    /// Whether the server can be reached now. A lost WebSocket connection is made again by itself.
    pub fn connected(&self) -> bool {
        match &self.inner.backend {
            Backend::Link(l) => l.connected(),
            Backend::Wire(_) => !self.inner.pending.lock().unwrap().0,
            Backend::InProcess { .. } => true,
        }
    }

    /// Whether a lost connection is made again.
    pub(crate) fn reconnects(&self) -> bool {
        matches!(self.inner.backend, Backend::Link(_))
    }

    /// Since when the server can be reached, if it can.
    pub(crate) fn up_since(&self) -> Option<tokio::time::Instant> {
        match &self.inner.backend {
            Backend::Link(l) => l.since(),
            _ => None,
        }
    }

    /// Whether events may be about things that were settled while nobody was connected.
    pub(crate) fn reopening(&self) -> bool {
        matches!(&self.inner.backend, Backend::Link(l) if l.reopening())
    }

    /// Link an engine in-process with every scope. Calls go straight to
    /// [`Engine::handle`] with the same protocol types (PROTO-2).
    pub async fn in_process(engine: Engine) -> Result<Client, Error> {
        Self::in_process_with_scopes(engine, Scope::ALL.to_vec()).await
    }

    /// Link an engine in-process holding only `scopes`.
    pub async fn in_process_with_scopes(engine: Engine, scopes: Vec<Scope>) -> Result<Client, Error> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let (otx, mut orx) = mpsc::unbounded_channel::<Notification>();
        let ctx = ClientCtx {
            client_id: format!("in-process-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)),
            owner: "local".into(),
            scopes,
            sessions: None, agent: None,
            capabilities: capabilities(),
            outbound: otx,
        };
        let inner = Inner::new(Backend::InProcess { engine, ctx }, None);
        let weak = Arc::downgrade(&inner);
        let pump = tokio::spawn(async move {
            while let Some(n) = orx.recv().await {
                let Some(inner) = weak.upgrade() else { return };
                if n.method == "event" {
                    inner.route_event(n.params);
                } else if n.method.starts_with("program.") {
                    inner.ask_parts(json!(n));
                }
            }
        });
        inner.tasks.lock().unwrap().push(pump);
        Client { inner }.handshake(None).await
    }

    fn wire<R, W>(reader: R, mut writer: W, child: Option<tokio::process::Child>) -> Client
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let inner = Inner::new(Backend::Wire(tx), child);
        let write_task = tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                let ok = writer.write_all(line.as_bytes()).await.is_ok()
                    && writer.write_all(b"\n").await.is_ok()
                    && writer.flush().await.is_ok();
                if !ok {
                    break;
                }
            }
            let _ = writer.shutdown().await;
        });
        let weak = Arc::downgrade(&inner);
        let read_task = tokio::spawn(async move {
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Some(inner) = weak.upgrade() else { return };
                if !line.trim().is_empty() {
                    inner.handle_incoming(&line);
                }
            }
            if let Some(inner) = weak.upgrade() {
                inner.shutdown();
            }
        });
        inner.tasks.lock().unwrap().extend([write_task, read_task]);
        Client { inner }
    }

    async fn handshake(self, token: Option<String>) -> Result<Client, Error> {
        let result = self.call::<stewpot_protocol::Initialize>(hello(token)).await?;
        let _ = self.inner.init.set(result);
        Ok(self)
    }

    /// The `initialize` result: negotiated version, server identity, scopes and
    /// available methods.
    pub fn initialize_result(&self) -> &InitializeResult {
        self.inner.init.get().expect("a Client is only handed out after initialize")
    }

    /// Call a method by name with raw JSON parameters.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, Error> {
        match &self.inner.backend {
            Backend::InProcess { engine, ctx } => {
                if method == stewpot_protocol::Initialize::NAME {
                    let p: InitializeParams =
                        serde_json::from_value(params).map_err(|e| Error::Rpc(RpcError::invalid_params(e.to_string())))?;
                    let r = engine.initialize(ctx, &p).map_err(Error::Rpc)?;
                    return Ok(serde_json::to_value(r)?);
                }
                engine.handle(ctx, method, params).await.map_err(Error::Rpc)
            }
            Backend::Link(l) => l.request(method, params).await,
            Backend::Wire(tx) => {
                let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
                let (otx, orx) = oneshot::channel();
                {
                    let mut p = self.inner.pending.lock().unwrap();
                    if p.0 {
                        return Err(Error::Closed);
                    }
                    p.1.insert(id, otx);
                }
                let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
                if tx.send(msg.to_string()).is_err() {
                    self.inner.pending.lock().unwrap().1.remove(&id);
                    return Err(Error::Closed);
                }
                orx.await.map_err(|_| Error::Closed)?.map_err(Error::Rpc)
            }
        }
    }

    /// Call a method with typed parameters and result.
    ///
    /// ```no_run
    /// # async fn demo(client: stewpot::Client) -> Result<(), stewpot::Error> {
    /// use stewpot::protocol::{Empty, FlagsList};
    /// let flags = client.call::<FlagsList>(Empty {}).await?;
    /// # Ok(()) }
    /// ```
    pub async fn call<M: Method>(&self, params: M::Params) -> Result<M::Result, Error> {
        let v = self.request(M::NAME, serde_json::to_value(params)?).await?;
        decode_result(v)
    }

    /// The same with a key: a second call with it does nothing again, and gives the answer of the first. Over a
    /// WebSocket the calls that need one have a key without this.
    pub async fn call_once<M: Method>(&self, params: M::Params, key: &str) -> Result<M::Result, Error> {
        let mut v = serde_json::to_value(params)?;
        v["idempotency_key"] = json!(key);
        decode_result(self.request(M::NAME, v).await?)
    }

    /// What the generated functions call.
    pub(crate) async fn ask<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, Error> {
        decode_result(self.request(method, params).await?)
    }

    /// Subscribe to a session's events from `from_seq` (1 replays everything).
    pub async fn subscribe(&self, session_id: &SessionId, from_seq: u64) -> Result<EventStream, Error> {
        let r = self
            .call::<EventsSubscribe>(EventsSubscribeParams { session_id: session_id.clone(), from_seq })
            .await?;
        let rx = self.inner.router.lock().unwrap().register(&r.subscription);
        Ok(EventStream { subscription: r.subscription, rx, inner: Arc::downgrade(&self.inner) })
    }
}

fn hello(token: Option<String>) -> InitializeParams {
    InitializeParams {
        protocol_version: crate::PROTOCOL_VERSION.into(),
        client: ClientInfo { name: crate::CLIENT_NAME.into(), version: env!("CARGO_PKG_VERSION").into() },
        capabilities: capabilities(),
        token,
    }
}

fn capabilities() -> ClientCapabilities {
    ClientCapabilities { ui_formats: vec![], approvals: true, client_tools: true }
}

/// Decode a result; a `null` result decodes as `{}` so empty results work
/// whichever way the peer writes them.
fn decode_result<T: DeserializeOwned>(v: Value) -> Result<T, Error> {
    match serde_json::from_value::<T>(v.clone()) {
        Ok(t) => Ok(t),
        Err(e) if v.is_null() => serde_json::from_value(json!({})).map_err(|_| Error::Decode(e)),
        Err(e) => Err(Error::Decode(e)),
    }
}

/// A typed stream of one subscription's events (SDK-6). Unknown event types are
/// skipped (PROTO-4). Ends when the connection closes.
pub struct EventStream {
    subscription: String,
    rx: mpsc::UnboundedReceiver<Event>,
    inner: Weak<Inner>,
}

impl std::fmt::Debug for EventStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventStream").field("subscription", &self.subscription).finish_non_exhaustive()
    }
}

impl EventStream {
    /// The subscription ID.
    pub fn subscription(&self) -> &str {
        &self.subscription
    }

    /// The next event, or `None` once the connection is closed.
    pub async fn recv(&mut self) -> Option<Event> {
        self.rx.recv().await
    }
}

impl Stream for EventStream {
    type Item = Event;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Event>> {
        self.rx.poll_recv(cx)
    }
}

impl Drop for EventStream {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade() {
            if let Backend::Link(l) = &inner.backend {
                l.forget(&self.subscription);
            }
            inner.router.lock().unwrap().unregister(&self.subscription);
        }
    }
}
