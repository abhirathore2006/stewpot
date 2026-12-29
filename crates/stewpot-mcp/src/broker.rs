//! The broker for shared server instances (MCP-21 to MCP-30, MCP-33).
//!
//! Instances are keyed by owner and a hash of the process-affecting parts of the
//! spec (name, command, args, env, url), so any configuration difference starts a
//! separate instance (MCP-26, MCP-30). `instance: "per_session"`, or a spec that
//! mentions `${workspace}` or `${cwd}`, always gets an instance of its own (MCP-28).
//!
//! A shared instance starts on first use, counts references per session, shuts
//! down after an idle period with no sessions, and is restarted with exponential
//! backoff after a crash (MCP-23). One connection serves every session: the client
//! allocates a fresh JSON-RPC ID for every request on the connection, so IDs from
//! concurrent sessions never collide, and each response is delivered only to the
//! caller waiting on that ID (MCP-24). A queue per instance, which goes round the sessions, caps
//! concurrent calls and queues the rest fairly (MCP-29). The session's own policy
//! pipeline and tool filter still apply, because every session gets its own
//! wrapped tools (MCP-27).

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::future::BoxFuture;
use serde_json::Value;
use sha2::{Digest, Sha256};
use stewpot_core::confine::ServerRun;
use stewpot_core::interfaces::{McpConnector, ServerNotice, ServerWatch, SkillServer};
use stewpot_core::questions::{Answer, AskUser, Question};
use stewpot_core::tool::Tool;
use stewpot_protocol::{McpServerInfo, McpServerSpec, SessionId};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::client::{CallOptions, ClientOptions, McpClient};
use crate::error::McpError;
use crate::fair::{Place, Places};
use crate::tools::{wrap_tools, CallTarget, RemoteTool, WrapOptions};

/// Placeholders whose presence forces a per-session instance (MCP-28).
pub const SESSION_PLACEHOLDERS: &[&str] = &["${workspace}", "${cwd}"];

/// Broker settings.
#[derive(Clone, Debug)]
pub struct BrokerConfig {
    /// How long a shared instance with no sessions keeps running.
    pub idle_timeout: Duration,
    /// Concurrent calls per instance; further calls queue in arrival order.
    pub max_concurrency: usize,
    /// First restart delay after a crash.
    pub restart_initial_backoff: Duration,
    /// Longest restart delay.
    pub restart_max_backoff: Duration,
    /// Consecutive failed restarts before giving up until the next use.
    pub max_restart_attempts: u32,
    /// An instance that ran this long before crashing starts its backoff afresh.
    pub stable_after: Duration,
    /// How often a server on this computer that has nothing to do is asked whether it still answers.
    pub check_every: Duration,
    /// How long it has for that answer.
    pub answer_within: Duration,
    /// How long it may say nothing after a call that nobody waits for any more: it can still be at work on that.
    pub finish_within: Duration,
    /// Whose sign-ins those in `client` are. Sessions of others go without. `None`: everyone's.
    pub sign_ins_of: Option<String>,
    /// Client settings.
    pub client: ClientOptions,
}

/// More than it takes to end a server that does not end by itself.
const ENDS_WITHIN: Duration = Duration::from_secs(10);

impl Default for BrokerConfig {
    fn default() -> Self {
        BrokerConfig {
            idle_timeout: Duration::from_secs(600),
            max_concurrency: 8,
            restart_initial_backoff: Duration::from_secs(1),
            restart_max_backoff: Duration::from_secs(60),
            max_restart_attempts: 5,
            stable_after: Duration::from_secs(60),
            check_every: Duration::from_secs(60),
            answer_within: Duration::from_secs(30),
            finish_within: Duration::from_secs(180),
            sign_ins_of: None,
            client: ClientOptions::default(),
        }
    }
}

/// State of a server instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerState {
    /// Connected.
    Running,
    /// Not started yet, or shut down after the idle period.
    Stopped,
    /// Crashed or failed to start.
    Failed,
}

impl ServerState {
    /// `running`, `stopped` or `failed`.
    pub fn as_str(self) -> &'static str {
        match self {
            ServerState::Running => "running",
            ServerState::Stopped => "stopped",
            ServerState::Failed => "failed",
        }
    }
}

/// Lifecycle events, for surfacing in the sessions that use a server (MCP-30).
#[derive(Clone, Debug, PartialEq)]
pub enum BrokerEvent {
    /// An instance started.
    Started {
        /// Owner.
        owner: String,
        /// Server name.
        server: String,
        /// Negotiated revision.
        protocol_version: String,
    },
    /// An instance crashed.
    Crashed {
        /// Owner.
        owner: String,
        /// Server name.
        server: String,
        /// Sessions that were using it.
        sessions: Vec<SessionId>,
        /// What happened.
        reason: String,
    },
    /// A crashed instance was restarted.
    Restarted {
        /// Owner.
        owner: String,
        /// Server name.
        server: String,
        /// Sessions using it.
        sessions: Vec<SessionId>,
    },
    /// A restart attempt failed.
    RestartFailed {
        /// Owner.
        owner: String,
        /// Server name.
        server: String,
        /// Why.
        reason: String,
        /// True when the broker stopped retrying until the next use.
        gave_up: bool,
    },
    /// An instance was shut down.
    Stopped {
        /// Owner.
        owner: String,
        /// Server name.
        server: String,
        /// `idle`, `detached` or `shutdown`.
        reason: String,
    },
}

/// Extra inputs to [`McpBroker::connect_with`].
#[derive(Clone, Debug, Default)]
pub struct ConnectOptions {
    /// Values for `${name}` placeholders, such as `workspace` and `cwd`.
    pub vars: BTreeMap<String, String>,
    /// Scope the server was defined at, for listing. Defaults to `user` for shared
    /// instances and `session` for per-session ones.
    pub scope: Option<String>,
    /// How a server on this computer is started.
    pub run: ServerRun,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct InstanceKey {
    owner: String,
    hash: String,
    session: Option<SessionId>,
}

struct InstState {
    client: Option<Arc<McpClient>>,
    state: ServerState,
    sessions: BTreeMap<SessionId, u32>,
    tools: Vec<RemoteTool>,
    generation: u64,
    attach_epoch: u64,
    crashes: u32,
    started_at: Option<Instant>,
    next_restart_at: Option<Instant>,
    last_error: Option<String>,
}

struct Instance {
    owner: String,
    name: String,
    scope: String,
    spec: McpServerSpec,
    per_session: bool,
    config: BrokerConfig,
    events: broadcast::Sender<BrokerEvent>,
    watch: Arc<OnceLock<ServerWatch>>,
    /// Calls it works on, those that wait for the user too.
    calls: AtomicUsize,
    /// Its lock is the last one taken.
    heard: Mutex<Heard>,
    places: Arc<Places>,
    start_lock: tokio::sync::Mutex<()>,
    st: Mutex<InstState>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Instance {
    /// Never with the state locked: it is read here, and by who is told.
    fn emit(&self, e: BrokerEvent) {
        if let Some(watch) = self.watch.get() {
            let ended = |reason: &String, restarting| ServerNotice::Ended { reason: reason.clone(), restarting };
            let notice = match &e {
                BrokerEvent::Crashed { reason, .. } => Some(ended(reason, true)),
                BrokerEvent::RestartFailed { reason, gave_up: true, .. } => Some(ended(reason, false)),
                // After a crash, and also when somebody uses it after the last try.
                BrokerEvent::Started { .. } => Some(ServerNotice::Runs),
                _ => None,
            };
            if let Some(n) = notice {
                watch(&self.sessions(), &self.name, &n);
            }
        }
        let _ = self.events.send(e);
    }

    fn live_client(&self) -> Option<Arc<McpClient>> {
        lock(&self.st).client.clone().filter(|c| !c.is_closed())
    }

    fn attach(&self, session: &SessionId) {
        let mut st = lock(&self.st);
        *st.sessions.entry(session.clone()).or_insert(0) += 1;
        st.attach_epoch += 1;
    }

    /// Drop one reference; true when no session remains.
    fn release_one(&self, session: &SessionId) -> bool {
        let mut st = lock(&self.st);
        if let Some(n) = st.sessions.get_mut(session) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                st.sessions.remove(session);
            }
        }
        st.sessions.is_empty()
    }

    /// Drop every reference of a session. `Some(empty)` if it was attached.
    fn detach(&self, session: &SessionId) -> Option<bool> {
        let mut st = lock(&self.st);
        st.sessions.remove(session).map(|_| st.sessions.is_empty())
    }

    fn has_session(&self, session: &SessionId) -> bool {
        lock(&self.st).sessions.contains_key(session)
    }

    fn sessions(&self) -> Vec<SessionId> {
        lock(&self.st).sessions.keys().cloned().collect()
    }

    fn backoff(&self, attempt: u32) -> Duration {
        let factor = 1u32 << attempt.saturating_sub(1).min(16);
        self.config.restart_initial_backoff.saturating_mul(factor).min(self.config.restart_max_backoff)
    }

    fn fail(&self, reason: String) {
        let mut st = lock(&self.st);
        st.state = ServerState::Failed;
        st.client = None;
        st.last_error = Some(reason);
    }

    /// Start the server if it is not running. Starts are serialised.
    async fn ensure_running(self: &Arc<Self>) -> Result<Arc<McpClient>, McpError> {
        let _guard = self.start_lock.lock().await;
        if let Some(c) = self.live_client() {
            return Ok(c);
        }
        let client = match McpClient::connect(&self.spec, self.config.client.clone()).await {
            Ok(c) => Arc::new(c),
            Err(e) => {
                self.fail(e.to_string());
                return Err(e);
            }
        };
        let tools = match client.list_tools().await {
            Ok(t) => t,
            Err(e) => {
                client.shutdown().await;
                self.fail(e.to_string());
                return Err(e);
            }
        };
        if !self.per_session && !client.negotiated().is_some_and(|n| n.stateless) {
            tracing::warn!(
                server = %self.name,
                revision = client.protocol_version(),
                "shared MCP server speaks a legacy stateful revision; state it keeps is visible to every session sharing it"
            );
        }
        // Whether it answers such a question, while nothing else keeps it from that. Most do at once.
        let ask = client.pid().is_some() && !lock(&self.heard).answers;
        let soon = CallOptions { timeout: Some(self.config.answer_within.min(Duration::from_millis(500))), ..Default::default() };
        let answers = ask && !matches!(client.request("ping", None, &soon).await, Err(McpError::Timeout | McpError::Closed(_) | McpError::Transport(_)));
        let generation = {
            let mut st = lock(&self.st);
            st.generation += 1;
            st.client = Some(client.clone());
            st.state = ServerState::Running;
            st.tools = tools;
            st.started_at = Some(Instant::now());
            st.next_restart_at = None;
            st.last_error = None;
            // The same program as before, so it answers if that did.
            let mut heard = lock(&self.heard);
            *heard = Heard { generation: st.generation, answers: heard.answers || answers, ..Default::default() };
            st.generation
        };
        tokio::spawn(monitor(self.clone(), client.clone(), generation));
        if ask && !answers {
            // It may be slow.
            tokio::spawn(self.clone().check(client.clone(), generation));
        }
        self.emit(BrokerEvent::Started {
            owner: self.owner.clone(),
            server: self.name.clone(),
            protocol_version: client.protocol_version().to_string(),
        });
        Ok(client)
    }

    async fn restart_loop(self: Arc<Self>, generation: u64) {
        loop {
            let delay = {
                let mut st = lock(&self.st);
                if st.generation != generation || st.sessions.is_empty() || st.state != ServerState::Failed {
                    st.next_restart_at = None;
                    return;
                }
                if st.started_at.is_some_and(|t| t.elapsed() >= self.config.stable_after) {
                    st.crashes = 0;
                }
                st.started_at = None;
                st.crashes += 1;
                if st.crashes > self.config.max_restart_attempts {
                    st.next_restart_at = None;
                    let reason = st.last_error.clone().unwrap_or_default();
                    drop(st);
                    self.emit(BrokerEvent::RestartFailed {
                        owner: self.owner.clone(),
                        server: self.name.clone(),
                        reason,
                        gave_up: true,
                    });
                    return;
                }
                let d = self.backoff(st.crashes);
                st.next_restart_at = Some(Instant::now() + d);
                d
            };
            tokio::time::sleep(delay).await;
            {
                let mut st = lock(&self.st);
                if st.generation != generation || st.sessions.is_empty() || st.state != ServerState::Failed {
                    st.next_restart_at = None;
                    return;
                }
                st.next_restart_at = None;
            }
            match self.ensure_running().await {
                Ok(_) => {
                    self.emit(BrokerEvent::Restarted {
                        owner: self.owner.clone(),
                        server: self.name.clone(),
                        sessions: self.sessions(),
                    });
                    return;
                }
                Err(e) => self.emit(BrokerEvent::RestartFailed {
                    owner: self.owner.clone(),
                    server: self.name.clone(),
                    reason: e.to_string(),
                    gave_up: false,
                }),
            }
        }
    }

    /// Mark the connection as gone, tell the sessions and start the server again.
    async fn crashed(self: Arc<Self>, client: Arc<McpClient>, generation: u64, reason: String) {
        let sessions = {
            let mut st = lock(&self.st);
            // It was stopped, or somebody else saw it first.
            if st.generation != generation || st.client.is_none() {
                return;
            }
            st.client = None;
            st.state = ServerState::Failed;
            st.last_error = Some(reason.clone());
            // Its end can take a while. No call starts another one meanwhile.
            st.next_restart_at = Some(Instant::now() + ENDS_WITHIN);
            st.sessions.keys().cloned().collect::<Vec<_>>()
        };
        tracing::warn!(server = %self.name, "MCP server crashed: {reason}");
        self.emit(BrokerEvent::Crashed { owner: self.owner.clone(), server: self.name.clone(), sessions, reason });
        client.shutdown().await;
        drop(client);
        self.restart_loop(generation).await;
    }

    /// Ask a server that has nothing to do whether it still answers. One that works on a call may be
    /// too busy for that, and the end of that call asks again. Boxed because a start asks, too.
    fn check(self: Arc<Self>, client: Arc<McpClient>, generation: u64) -> BoxFuture<'static, ()> {
        Box::pin(self.check_inner(client, generation))
    }

    async fn check_inner(self: Arc<Self>, client: Arc<McpClient>, generation: u64) {
        let here = client.pid().is_some();
        let heard = || Some(lock(&self.heard)).filter(|h| h.generation == generation);
        loop {
            let Some(before) = heard().map(|h| *h) else { return };
            // Whether it answers at all is asked in any case.
            let known = before.left.is_none() && (before.answers || !here);
            if client.is_closed() || (self.calls.load(Ordering::SeqCst) > 0 && known) {
                return;
            }
            // It comes to this question when it is done with what it was asked before.
            let finishes = before.left.filter(|_| here).map(|t| self.config.finish_within.saturating_sub(t.elapsed()));
            let timeout = self.config.answer_within.max(finishes.unwrap_or_default());
            // Any answer will do, also that it does not know the question.
            let (why, sure) = match client.request("ping", None, &CallOptions { timeout: Some(timeout), ..Default::default() }).await {
                Err(McpError::Timeout) => ("it stopped answering".to_string(), false),
                Err(McpError::Transport(e)) => (format!("it cannot be reached: {e}"), false),
                Err(McpError::Closed(_)) if client.is_closed() => return,
                Err(McpError::Closed(_)) => ("it takes no more requests".to_string(), true),
                _ => {
                    if let Some(mut h) = heard() {
                        *h = Heard { answers: true, left: None, alive: Some(Instant::now()), ..*h };
                    }
                    return;
                }
            };
            let Some(now) = heard().map(|h| *h) else { return };
            if here {
                // Some never answer this, and work.
                if !sure && !now.answers {
                    return;
                }
                match now.left {
                    _ if sure => {}
                    Some(since) if since.elapsed() < self.config.finish_within => continue,
                    None if self.calls.load(Ordering::SeqCst) > 0 => return,
                    _ => {}
                }
                // It ran well until it was last heard, not until somebody noticed.
                let mut st = lock(&self.st);
                st.started_at = st.started_at.map(|t| now.alive.map_or_else(Instant::now, |a| t + a.elapsed()));
            } else if self.calls.load(Ordering::SeqCst) > 0 {
                return;
            }
            return self.crashed(client, generation, why).await;
        }
    }

    /// Shut down if still unused since `epoch`.
    async fn idle_stop(&self, epoch: u64) {
        let client = {
            let mut st = lock(&self.st);
            if !st.sessions.is_empty() || st.attach_epoch != epoch {
                return;
            }
            st.generation += 1;
            st.state = ServerState::Stopped;
            st.next_restart_at = None;
            st.client.take()
        };
        if let Some(c) = client {
            c.shutdown().await;
        }
        self.emit(BrokerEvent::Stopped { owner: self.owner.clone(), server: self.name.clone(), reason: "idle".into() });
    }

    async fn stop_now(&self, reason: &str) {
        let client = {
            let mut st = lock(&self.st);
            st.generation += 1;
            st.state = ServerState::Stopped;
            st.next_restart_at = None;
            st.client.take()
        };
        if let Some(c) = client {
            c.shutdown().await;
            self.emit(BrokerEvent::Stopped { owner: self.owner.clone(), server: self.name.clone(), reason: reason.into() });
        }
    }

    /// An error of a server in the sandbox, with what the user can do if that was the reason.
    fn explained(&self, e: McpError) -> McpError {
        let Some(sandbox) = &self.config.client.run.sandbox else { return e };
        match e {
            McpError::Spawn(_) | McpError::Closed(_) | McpError::Unavailable { .. } | McpError::Timeout | McpError::Rpc { .. }
                if !matches!(e, McpError::Timeout | McpError::Rpc { .. }) || sandbox.looks_refused(&e.to_string()) =>
            {
                let why = e.to_string();
                McpError::Confined { help: sandbox.help_ended(&why), why }
            }
            e => e,
        }
    }

    fn info(&self) -> McpServerInfo {
        let st = lock(&self.st);
        McpServerInfo {
            name: self.name.clone(),
            scope: self.scope.clone(),
            instance: if self.per_session { "per_session" } else { "shared" }.into(),
            state: st.state.as_str().into(),
            sessions: u32::try_from(st.sessions.len()).unwrap_or(u32::MAX),
        }
    }

    fn is_unused_and_down(&self) -> bool {
        let st = lock(&self.st);
        st.sessions.is_empty() && st.state != ServerState::Running
    }
}

/// Wait for the connection to close; on a crash, mark the instance and restart it.
/// Boxed because it (through restarts) recurses into `ensure_running`.
fn monitor(inst: Arc<Instance>, client: Arc<McpClient>, generation: u64) -> BoxFuture<'static, ()> {
    Box::pin(monitor_inner(inst, client, generation))
}

async fn monitor_inner(inst: Arc<Instance>, client: Arc<McpClient>, generation: u64) {
    let mut rx = client.closed();
    let reason = loop {
        if let Some(r) = rx.borrow_and_update().clone() {
            break r;
        }
        tokio::select! {
            changed = rx.changed() => if changed.is_err() {
                return;
            },
            // One elsewhere is asked only after a call that failed: each question would be a request.
            _ = tokio::time::sleep(inst.config.check_every), if client.pid().is_some() => {
                let check = inst.clone().check(client.clone(), generation);
                tokio::spawn(check);
            }
        }
    };
    if reason.intentional {
        return;
    }
    inst.crashed(client, generation, reason.message).await;
}

/// One session's handle on an instance; what that session's tools call through.
struct SessionHandle {
    inst: Arc<Instance>,
    session: SessionId,
}

#[async_trait]
impl CallTarget for SessionHandle {
    async fn call_tool(&self, tool: &str, arguments: Value, opts: CallOptions) -> Result<Value, McpError> {
        let mut result = self.call(What::Tool(tool, arguments), opts).await.map_err(|e| self.inst.explained(e))?;
        if let (Some(sandbox), Some(true)) = (&self.inst.config.client.run.sandbox, result.get("isError").and_then(Value::as_bool)) {
            let text = result["content"].to_string().replace("\\n", "\n");
            if let Some(parts) = result["content"].as_array_mut().filter(|_| sandbox.looks_refused(&text)) {
                parts.push(serde_json::json!({"type": "text", "text": format!("[Stewpot: {}]", sandbox.help(&text))}));
            }
        }
        Ok(result)
    }

    async fn read_resource(&self, uri: &str, opts: CallOptions) -> Result<Value, McpError> {
        self.call(What::Resource(uri), opts).await.map_err(|e| self.inst.explained(e))
    }

    async fn request(&self, method: &str, params: Value, opts: CallOptions) -> Result<Value, McpError> {
        self.call(What::Request(method, params), opts).await.map_err(|e| self.inst.explained(e))
    }
}

/// What a server is asked for.
enum What<'a> {
    Tool(&'a str, Value),
    Resource(&'a str),
    /// Anything else, for an extension.
    Request(&'a str, Value),
}

impl SessionHandle {
    async fn call(&self, what: What<'_>, opts: CallOptions) -> Result<Value, McpError> {
        let inst = &self.inst;
        if !inst.has_session(&self.session) {
            return Err(McpError::Detached(inst.name.clone()));
        }
        let timeout = opts.timeout.unwrap_or(inst.config.client.request_timeout);
        let deadline = tokio::time::Instant::now() + timeout;
        let cancel = opts.cancel.clone().unwrap_or_default();
        let permit = tokio::select! {
            p = inst.places.get(&self.session) => p,
            _ = tokio::time::sleep_until(deadline) => return Err(McpError::Timeout),
            _ = cancel.cancelled() => return Err(McpError::Cancelled),
        };
        let client = match inst.live_client() {
            Some(c) => c,
            None => {
                let (pending, last) = {
                    let st = lock(&inst.st);
                    (st.next_restart_at, st.last_error.clone())
                };
                if let Some(at) = pending.filter(|at| *at > Instant::now()) {
                    return Err(McpError::Unavailable {
                        server: inst.name.clone(),
                        reason: format!(
                            "{}; restarting in {} ms",
                            last.unwrap_or_else(|| "crashed".into()),
                            at.saturating_duration_since(Instant::now()).as_millis()
                        ),
                    });
                }
                inst.ensure_running().await?
            }
        };
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(McpError::Timeout);
        }
        // Held until the call ends, but not while the user thinks.
        let place = Arc::new(Mutex::new(Some(permit)));
        let ask = opts.ask.map(|ask| Arc::new(Yielding { ask, place: place.clone(), places: inst.places.clone(), session: self.session.clone(), cancel: cancel.clone() }) as Arc<dyn AskUser>);
        let mut busy = Busy::new(inst);
        let opts = CallOptions { timeout: Some(remaining), cancel: Some(cancel), traceparent: opts.traceparent, ask, progress: opts.progress };
        let r = match what {
            What::Tool(tool, arguments) => client.call_tool(tool, arguments, &opts).await,
            What::Resource(uri) => client.read_resource(uri, &opts).await,
            What::Request(method, params) => client.request(method, Some(params), &opts).await,
        };
        busy.answered = !matches!(r, Err(McpError::Timeout | McpError::Transport(_) | McpError::Cancelled | McpError::Closed(_)));
        drop(busy);
        lock(&place).take();
        // The call was too slow, or the server is gone. The caller does not wait for the difference.
        let stopped = matches!(r, Err(McpError::Cancelled)) && client.pid().is_some();
        if stopped || matches!(r, Err(McpError::Timeout | McpError::Transport(_) | McpError::Closed(_))) {
            let generation = lock(&inst.st).generation;
            if inst.live_client().is_some_and(|c| Arc::ptr_eq(&c, &client)) {
                tokio::spawn(inst.clone().check(client, generation));
            }
        }
        r
    }
}

/// What was heard from a server since it was started.
#[derive(Clone, Copy, Default)]
struct Heard {
    generation: u64,
    /// It answered the question whether it still answers.
    answers: bool,
    /// When somebody stopped waiting for a call. It can be at work on that until it answers a later question.
    left: Option<Instant>,
    /// When it last answered anything.
    alive: Option<Instant>,
}

/// Counts a call while it is made.
struct Busy {
    inst: Arc<Instance>,
    generation: u64,
    /// It ended by an answer, and not because nobody waits any more.
    answered: bool,
}

impl Busy {
    fn new(inst: &Arc<Instance>) -> Self {
        inst.calls.fetch_add(1, Ordering::SeqCst);
        Busy { inst: inst.clone(), generation: lock(&inst.st).generation, answered: false }
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.inst.calls.fetch_sub(1, Ordering::SeqCst);
        let mut h = lock(&self.inst.heard);
        if h.generation == self.generation {
            match self.answered {
                true => h.alive = Some(Instant::now()),
                false => h.left = Some(h.left.unwrap_or_else(Instant::now)),
            }
        }
    }
}

/// Gives the call's place at the server to others while the user is asked.
struct Yielding {
    ask: Arc<dyn AskUser>,
    place: Arc<Mutex<Option<Place>>>,
    places: Arc<Places>,
    session: SessionId,
    cancel: CancellationToken,
}

#[async_trait]
impl AskUser for Yielding {
    async fn ask(&self, q: Question) -> Answer {
        lock(&self.place).take();
        let answer = self.ask.ask(q).await;
        let again = tokio::select! {
            p = self.places.get(&self.session) => Some(p),
            _ = self.cancel.cancelled() => return Answer::Stopped,
        };
        *lock(&self.place) = again;
        answer
    }
}

struct BrokerInner {
    config: BrokerConfig,
    instances: Mutex<HashMap<InstanceKey, Arc<Instance>>>,
    events: broadcast::Sender<BrokerEvent>,
    watch: Arc<OnceLock<ServerWatch>>,
}

/// Owns MCP server instances and hands each session its wrapped tools.
#[derive(Clone)]
pub struct McpBroker {
    inner: Arc<BrokerInner>,
}

impl Default for McpBroker {
    fn default() -> Self {
        Self::new(BrokerConfig::default())
    }
}

/// True when the spec mentions a session-specific placeholder (MCP-28).
pub fn references_session_values(spec: &McpServerSpec) -> bool {
    let mentions = |s: &str| SESSION_PLACEHOLDERS.iter().any(|p| s.contains(p));
    spec.command.as_deref().is_some_and(mentions)
        || spec.url.as_deref().is_some_and(mentions)
        || spec.args.iter().any(|a| mentions(a))
        || spec.env.values().any(|v| mentions(v))
}

/// Replace `${name}` placeholders with `vars`. Unknown placeholders stay.
pub fn expand_spec(spec: &McpServerSpec, vars: &BTreeMap<String, String>) -> McpServerSpec {
    let expand = |s: &str| {
        let mut out = s.to_string();
        for (k, v) in vars {
            out = out.replace(&format!("${{{k}}}"), v);
        }
        out
    };
    McpServerSpec {
        command: spec.command.as_deref().map(expand),
        args: spec.args.iter().map(|a| expand(a)).collect(),
        env: spec.env.iter().map(|(k, v)| (k.clone(), expand(v))).collect(),
        url: spec.url.as_deref().map(expand),
        ..spec.clone()
    }
}

fn key_of(spec: &McpServerSpec, expanded: &McpServerSpec, run: &ServerRun, session: &SessionId, owner: &str) -> InstanceKey {
    let per_session = spec.instance == "per_session" || references_session_values(spec);
    InstanceKey { owner: owner.to_string(), hash: spec_hash(expanded) + &hex::encode(Sha256::digest(run.key())), session: per_session.then(|| session.clone()) }
}

/// Hash of everything that affects the running process: name, command, args,
/// env (which is where credentials go for stdio servers), cwd, url and headers.
pub fn spec_hash(spec: &McpServerSpec) -> String {
    let canonical = serde_json::json!({
        "name": spec.name,
        "command": spec.command,
        "args": spec.args,
        "env": spec.env,
        "cwd": spec.cwd,
        "url": spec.url,
        "headers": spec.headers,
    });
    hex::encode(Sha256::digest(canonical.to_string().as_bytes()))
}

fn validate(spec: &McpServerSpec) -> Result<(), McpError> {
    if spec.name.trim().is_empty() {
        return Err(McpError::InvalidSpec("server name is empty".into()));
    }
    if !matches!(spec.instance.as_str(), "shared" | "per_session") {
        return Err(McpError::InvalidSpec(format!("instance must be shared or per_session, not {}", spec.instance)));
    }
    if spec.command.is_some() == spec.url.is_some() {
        return Err(McpError::InvalidSpec(format!("server {} must set exactly one of command and url", spec.name)));
    }
    Ok(())
}

impl McpBroker {
    /// A broker with `config`.
    pub fn new(config: BrokerConfig) -> Self {
        let (events, _) = broadcast::channel(256);
        McpBroker { inner: Arc::new(BrokerInner { config, instances: Mutex::new(HashMap::new()), events, watch: Default::default() }) }
    }

    /// Receive lifecycle events.
    pub fn subscribe(&self) -> broadcast::Receiver<BrokerEvent> {
        self.inner.events.subscribe()
    }

    /// Connect `spec` for `session` on behalf of `owner` and return its wrapped tools.
    pub async fn connect_with(
        &self,
        spec: &McpServerSpec,
        session: &SessionId,
        owner: &str,
        opts: &ConnectOptions,
    ) -> Result<Vec<Arc<dyn Tool>>, McpError> {
        validate(spec)?;
        let expanded = expand_spec(spec, &opts.vars);
        let key = key_of(spec, &expanded, &opts.run, session, owner);
        let per_session = key.session.is_some();
        let mut config = self.inner.config.clone();
        if config.sign_ins_of.as_deref().is_some_and(|o| o != owner) {
            config.client.sign_ins = None;
        }
        config.client.run = opts.run.clone();
        let inst = {
            let mut map = lock(&self.inner.instances);
            // A changed configuration leaves the old instance behind; once it is
            // unused and down, forget it so listings show the current one.
            map.retain(|k, i| !(k != &key && k.owner == owner && i.name == spec.name && i.is_unused_and_down()));
            map.entry(key.clone())
                .or_insert_with(|| {
                    Arc::new(Instance {
                        owner: owner.to_string(),
                        name: spec.name.clone(),
                        scope: opts.scope.clone().unwrap_or_else(|| if per_session { "session" } else { "user" }.into()),
                        spec: expanded.clone(),
                        per_session,
                        config,
                        events: self.inner.events.clone(),
                        watch: self.inner.watch.clone(),
                        calls: AtomicUsize::new(0),
                        heard: Default::default(),
                        places: Places::new(self.inner.config.max_concurrency.max(1)),
                        start_lock: tokio::sync::Mutex::new(()),
                        st: Mutex::new(InstState {
                            client: None,
                            state: ServerState::Stopped,
                            sessions: BTreeMap::new(),
                            tools: Vec::new(),
                            generation: 0,
                            attach_epoch: 0,
                            crashes: 0,
                            started_at: None,
                            next_restart_at: None,
                            last_error: None,
                        }),
                    })
                })
                .clone()
        };
        inst.attach(session);
        if let Err(e) = inst.ensure_running().await {
            if inst.release_one(session) {
                self.on_unused(&key, &inst);
            }
            return Err(inst.explained(e));
        }
        let tools = lock(&inst.st).tools.clone();
        let target: Arc<dyn CallTarget> = Arc::new(SessionHandle { inst, session: session.clone() });
        Ok(wrap_tools(&expanded, &tools, target, &WrapOptions { timeout: self.inner.config.client.request_timeout }))
    }

    /// Detach a session from every server it uses.
    pub async fn detach_session(&self, session: &SessionId) {
        let affected: Vec<(InstanceKey, Arc<Instance>)> =
            lock(&self.inner.instances).iter().map(|(k, i)| (k.clone(), i.clone())).collect();
        for (key, inst) in affected {
            if inst.detach(session) == Some(true) {
                self.on_unused(&key, &inst);
            }
        }
    }

    fn on_unused(&self, key: &InstanceKey, inst: &Arc<Instance>) {
        if inst.per_session {
            lock(&self.inner.instances).remove(key);
            let inst = inst.clone();
            tokio::spawn(async move { inst.stop_now("detached").await });
        } else {
            let epoch = lock(&inst.st).attach_epoch;
            let inst = inst.clone();
            let idle = self.inner.config.idle_timeout;
            tokio::spawn(async move {
                tokio::time::sleep(idle).await;
                inst.idle_stop(epoch).await;
            });
        }
    }

    /// Servers visible to `owner` (MCP-33).
    pub fn list(&self, owner: &str) -> Vec<McpServerInfo> {
        self.list_of(owner, None)
    }

    /// The same for some sessions only: neither the servers of others nor how many others use one.
    pub fn list_of(&self, owner: &str, only: Option<&[SessionId]>) -> Vec<McpServerInfo> {
        let shown = |i: &Arc<Instance>| {
            let Some(only) = only else { return Some(i.info()) };
            let theirs = lock(&i.st).sessions.keys().filter(|s| only.contains(s)).count() as u32;
            (theirs > 0).then(|| McpServerInfo { sessions: theirs, ..i.info() })
        };
        let mut out: Vec<McpServerInfo> = lock(&self.inner.instances).values().filter(|i| i.owner == owner).filter_map(shown).collect();
        out.sort_by(|a, b| a.name.cmp(&b.name).then(a.instance.cmp(&b.instance)));
        out
    }

    /// Stop every instance.
    pub async fn shutdown(&self) {
        let all: Vec<Arc<Instance>> = lock(&self.inner.instances).drain().map(|(_, i)| i).collect();
        futures::future::join_all(all.iter().map(|inst| inst.stop_now("shutdown"))).await;
    }
}

#[async_trait]
impl McpConnector for McpBroker {
    async fn connect(&self, spec: &McpServerSpec, run: &ServerRun, session: &SessionId, owner: &str) -> anyhow::Result<Vec<Arc<dyn Tool>>> {
        Ok(self.connect_with(spec, session, owner, &ConnectOptions { run: run.clone(), ..Default::default() }).await?)
    }

    fn skills(&self, spec: &McpServerSpec, run: &ServerRun, session: &SessionId, owner: &str) -> Option<Arc<dyn SkillServer>> {
        let key = key_of(spec, &expand_spec(spec, &BTreeMap::new()), run, session, owner);
        let inst = lock(&self.inner.instances).get(&key).filter(|i| i.has_session(session)).cloned()?;
        inst.live_client()?.negotiated()?.has(&crate::skills::SKILLS)?;
        Some(Arc::new(crate::skills::OfServer { target: Arc::new(SessionHandle { inst, session: session.clone() }) }))
    }

    async fn detach(&self, session: &SessionId) {
        self.detach_session(session).await;
    }

    async fn shutdown(&self) {
        McpBroker::shutdown(self).await;
    }

    fn list(&self, owner: &str, only: Option<&[SessionId]>) -> Vec<McpServerInfo> {
        self.list_of(owner, only)
    }

    fn watch(&self, watch: ServerWatch) {
        let _ = self.inner.watch.set(watch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> McpServerSpec {
        McpServerSpec {
            name: "s".into(),
            command: Some("srv".into()),
            args: vec!["--x".into()],
            env: BTreeMap::new(),
            url: None,
            cwd: None,
            headers: BTreeMap::new(),
            enabled_tools: vec![],
            trust: "untrusted".into(),
            instance: "shared".into(),
            skills: false,
            sandbox: None,
        }
    }

    #[test]
    fn hash_covers_process_config_only() {
        let a = spec();
        let mut b = spec();
        b.enabled_tools = vec!["x".into()];
        b.trust = "trusted".into();
        assert_eq!(spec_hash(&a), spec_hash(&b));
        b.env.insert("TOKEN".into(), "secret".into());
        assert_ne!(spec_hash(&a), spec_hash(&b));
        let mut c = spec();
        c.args.push("y".into());
        assert_ne!(spec_hash(&a), spec_hash(&c));
    }

    #[test]
    fn session_placeholders() {
        assert!(!references_session_values(&spec()));
        let mut s = spec();
        s.args.push("--root=${workspace}".into());
        assert!(references_session_values(&s));
        let mut s = spec();
        s.env.insert("DIR".into(), "${cwd}".into());
        assert!(references_session_values(&s));
        let vars = BTreeMap::from([("cwd".to_string(), "/w".to_string())]);
        assert_eq!(expand_spec(&s, &vars).env["DIR"], "/w");
    }

    #[test]
    fn validates_specs() {
        assert!(validate(&spec()).is_ok());
        let mut s = spec();
        s.url = Some("http://x".into());
        assert!(validate(&s).is_err());
        let mut s = spec();
        s.instance = "sometimes".into();
        assert!(validate(&s).is_err());
        let mut s = spec();
        s.name = " ".into();
        assert!(validate(&s).is_err());
    }
}
