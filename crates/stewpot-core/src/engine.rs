//! The engine: the public API every transport, SDK and the CLI calls (P-1, SDK-2).
//!
//! A transport authenticates a client, builds a [`ClientCtx`] holding its scopes,
//! and passes each request to [`Engine::handle`]. The engine checks the scope the
//! method needs, then dispatches. Events reach the client as `event` notifications
//! on its outbound channel.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use stewpot_policy as policy;
use stewpot_protocol::flags::{is_on, of_method};
use stewpot_protocol::{
    grants, method_info, ClientCapabilities, ErrorCode, InitializeParams, InitializeResult, Notification, RpcError, Scope,
    ServerInfo, SessionId,
};
use tokio::sync::mpsc;

use crate::interfaces::{McpConnector, MemoryStore, TelemetrySink};
use crate::provider::ProviderRegistry;
use crate::reviewer::ActionReviewer;
use crate::sandbox::{NoSandbox, Sandbox};
use crate::secrets::{EnvSecrets, SecretsBroker};
use crate::tool::Tool;

/// Engine configuration.
#[derive(Clone)]
pub struct EngineConfig {
    /// State directory: sessions, tokens, audit (`~/.stewpot`).
    pub data_dir: PathBuf,
    /// Scratchpad root, outside any workspace and outside `data_dir` (SCR-1). New sessions get
    /// a folder here; a session keeps the folder it started with.
    pub scratch_dir: PathBuf,
    /// How long the scratchpad of a closed session is kept (SCR-9).
    pub scratch_retention: std::time::Duration,
    /// How long a session without work is kept; for good without it.
    pub sessions_retention: Option<std::time::Duration>,
    /// New sessions are encrypted, each with a key of its own (CLD-27).
    pub encrypt_sessions: bool,
    /// Folder for those keys. `session-keys` in the data folder when absent.
    pub keys_dir: Option<PathBuf>,
    /// How long after the start old ones go. Whoever starts Stewpot to go on with one does so first.
    pub sessions_retention_wait: std::time::Duration,
    /// The most that scratchpads may hold.
    pub scratch_limits: crate::scratch::Limits,
    /// Where the own copies of projects go that sessions and subagents work in (SUB-5). Outside any
    /// workspace and outside `data_dir`; made when the first copy is.
    pub copies_dir: PathBuf,
    /// Where memory is kept. `None` uses `memory` in `data_dir`.
    pub memory_dir: Option<PathBuf>,
    /// Home directory, for `~/` expansion and default deny rules.
    pub home: PathBuf,
    /// The folders in which Git and `gh` are looked for when they run for the user, outside the sandbox.
    /// `None` takes `PATH`.
    pub path: Option<std::ffi::OsString>,
    /// Model providers.
    pub providers: ProviderRegistry,
    /// Sandbox backend.
    pub sandbox: Arc<dyn Sandbox>,
    /// When the sandbox does not confine anything: refuse to open sessions, saying this.
    /// `None` leaves that to each session, which must acknowledge it for auto mode (SBX-7).
    pub refuse_without_sandbox: Option<String>,
    /// Secrets broker.
    pub secrets: Arc<dyn SecretsBroker>,
    /// The credentials the user stored for commands to use without having them. A session gets only
    /// those it names, and only an administrator's session can name any.
    pub credentials: Option<Arc<dyn crate::credentials::CredentialStore>>,
    /// Reviewer for auto mode. Without one, auto mode escalates to the user.
    pub reviewer: Option<Arc<dyn ActionReviewer>>,
    /// MCP connector.
    pub mcp: Option<Arc<dyn McpConnector>>,
    /// Starts other agents as subagents and team members (ADP-11). `None`: none can be started.
    pub external: Option<Arc<dyn crate::external_agents::ExternalDriver>>,
    /// How many Stewpots and external agents started each other above this one.
    pub depth: usize,
    /// Memory store.
    pub memory: Option<Arc<dyn MemoryStore>>,
    /// Where session logs, schedules, timers and checkpoints are kept. `None` keeps them as
    /// files in `data_dir`.
    pub store: Option<Arc<dyn crate::store::Store>>,
    /// Opens the databases and object storage that `[storage]` in the config can name.
    pub backends: Option<Arc<dyn crate::interfaces::Backends>>,
    /// Sends notifications to the address the user set. `None`: only the web app can show them.
    pub webhooks: Option<Arc<dyn crate::interfaces::WebhookSender>>,
    /// Asks the server that turns speech into text. `None`: only a program on this computer can.
    pub speech: Option<Arc<dyn crate::interfaces::SpeechToText>>,
    /// Reaches browsers while the web app is closed. `None`: nothing does.
    pub push: Option<Arc<dyn crate::interfaces::PushSender>>,
    /// How long an approval request waits before the user gets a notification.
    pub notification_delay: std::time::Duration,
    /// Work that was over sooner than this makes no notification.
    pub notification_worth: std::time::Duration,
    /// Telemetry sinks.
    pub telemetry: Vec<Arc<dyn TelemetrySink>>,
    /// Writes the events of a session as a trace for `session/trace`, without content. `None`: there are none.
    pub trace: Option<fn(&[stewpot_protocol::Event]) -> Value>,
    /// Hooks that are code of this program.
    pub hooks: Vec<Arc<dyn crate::hooks::Hook>>,
    /// Extra tools every session may enable by name.
    pub extra_tools: Vec<Arc<dyn Tool>>,
    /// Where the administrator's file is. It is the same for every program on a system.
    pub admin: crate::admin::Place,
    /// Administrator deny rules; apply to every session, SDK ones included (SDK-19).
    pub admin_deny: Vec<policy::Rule>,
    /// Release channel.
    pub channel: String,
    /// Default timeout for approval requests.
    pub approval_timeout: std::time::Duration,
    /// How long [`Engine::shutdown`] lets running turns finish their current step before it
    /// cancels them.
    pub shutdown_grace: std::time::Duration,
    /// True for the long-lived service process: it runs the scheduler and resumes
    /// sessions with pending timers at start (AON-1, SCH-8, TMR-6).
    pub service: bool,
    /// The one who starts work here cannot answer for the user, as when a program calls. Requests for
    /// permission can then be answered from any other process of the user, and questions of servers
    /// get no answer.
    pub answers_elsewhere: bool,
}

/// Where scratchpads go by default: a place the system does not clean, so they are still there
/// when a session is resumed (SCR-5).
fn default_scratch_dir(home: &std::path::Path, by_convention: bool) -> PathBuf {
    // Not `Application Support` on a Mac: agents forget to quote the space in shell commands.
    // There the variable counts only with the other folders of the convention, or copies made before were lost.
    let set = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|d| d.is_absolute() && by_convention);
    let base = if cfg!(target_os = "macos") { set } else { dirs::data_local_dir() };
    base.unwrap_or_else(|| home.join(".local").join("share")).join("stewpot").join("scratch")
}

/// Where scratchpads went before sessions recorded their folder.
pub(crate) fn old_scratch_dir(home: &std::path::Path) -> PathBuf {
    dirs::cache_dir().unwrap_or_else(|| home.join(".cache")).join("stewpot").join("scratch")
}

impl EngineConfig {
    /// Defaults rooted at the user's home directory.
    pub fn from_home() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let folders = stewpot_protocol::folders::Folders::mine(&home);
        let scratch = default_scratch_dir(&home, folders.data() == folders.state);
        EngineConfig {
            data_dir: folders.data().into(),
            copies_dir: scratch.with_file_name("copies"),
            scratch_dir: scratch,
            scratch_retention: std::time::Duration::from_secs(14 * 24 * 3600),
            sessions_retention: None,
            encrypt_sessions: false,
            keys_dir: None,
            sessions_retention_wait: std::time::Duration::from_secs(60),
            scratch_limits: Default::default(),
            memory_dir: None,
            home,
            path: None,
            providers: ProviderRegistry::new(),
            sandbox: Arc::new(NoSandbox),
            refuse_without_sandbox: None,
            secrets: Arc::new(EnvSecrets::new()),
            credentials: None,
            reviewer: None,
            mcp: None,
            external: None,
            depth: 0,
            memory: None,
            store: None,
            backends: None,
            webhooks: None,
            speech: None,
            push: None,
            notification_delay: std::time::Duration::from_secs(6),
            notification_worth: std::time::Duration::from_secs(60),
            telemetry: vec![],
            trace: None,
            hooks: vec![],
            extra_tools: vec![],
            admin: Default::default(),
            admin_deny: vec![],
            channel: "nightly".into(),
            approval_timeout: std::time::Duration::from_secs(300),
            shutdown_grace: std::time::Duration::ZERO,
            service: false,
            answers_elsewhere: false,
        }
    }
}

impl EngineConfig {
    /// The store: the one given, or files in the data folder. Sessions that are encrypted are read and written as such.
    pub fn open_store(&self) -> Arc<dyn crate::store::Store> {
        Arc::new(crate::store::SealedStore::new(self.plain_store(), &self.session_keys_dir(), self.encrypt_sessions))
    }

    /// The folder with the keys of encrypted sessions.
    pub fn session_keys_dir(&self) -> PathBuf {
        self.keys_dir.clone().unwrap_or_else(|| self.data_dir.join("session-keys"))
    }

    /// The store as it is, without what encrypts.
    pub(crate) fn plain_store(&self) -> Arc<dyn crate::store::Store> {
        self.store.clone().unwrap_or_else(|| Arc::new(crate::store::FileStore::new(&self.data_dir)))
    }

    /// The folder memory is kept in.
    pub fn memory_root(&self) -> PathBuf {
        self.memory_dir.clone().unwrap_or_else(|| self.data_dir.join("memory"))
    }
}

/// An authenticated client connection.
#[derive(Clone, Debug)]
pub struct ClientCtx {
    /// Connection ID, recorded on every event the client causes (CSEC-14).
    pub client_id: String,
    /// Owner the token belongs to. Sessions of other owners are invisible (CSEC-12).
    pub owner: String,
    /// Scopes the token grants.
    pub scopes: Vec<Scope>,
    /// Sessions the token is bound to; `None` means every session of the owner (CSEC-7).
    pub sessions: Option<Vec<SessionId>>,
    /// Named agent the token is bound to. [`Engine::bound`] turns it into `sessions` for each
    /// request, because the agent may start subagents, or be deleted (CSEC-7).
    pub agent: Option<String>,
    /// What the client said it can do.
    pub capabilities: ClientCapabilities,
    /// Where notifications go.
    pub outbound: mpsc::UnboundedSender<Notification>,
}

impl ClientCtx {
    /// True when the client may see this session at all.
    pub fn may_see(&self, owner: &str, id: &SessionId) -> bool {
        // With an agent and no sessions, nobody has looked up yet what it may see: nothing.
        owner == self.owner && (self.agent.is_none() || self.sessions.is_some()) && self.sessions.as_ref().is_none_or(|s| s.contains(id))
    }

    /// True when the client holds `scope`.
    pub fn has(&self, scope: Scope) -> bool {
        grants(&self.scopes, scope)
    }
}

/// The events of a session that `client` may see and of the subagents below it, in the order they happened.
pub(crate) fn with_subagents(rt: &crate::runtime::Runtime, client: &ClientCtx, id: &SessionId) -> Result<Vec<stewpot_protocol::Event>, RpcError> {
    crate::dispatch::check_visible(rt, client, id)?;
    let all = rt.all_meta();
    let mut ids = vec![id.clone()];
    let mut at = 0;
    while let Some(of) = ids.get(at).cloned() {
        at += 1;
        let below = all.iter().filter(|m| m.parent.as_ref().is_some_and(|p| p.kind == stewpot_protocol::ParentKind::Subagent && p.session_id == of));
        let below: Vec<_> = below.map(|m| m.session_id.clone()).filter(|s| !ids.contains(s)).collect();
        ids.extend(below);
    }
    let mut out = vec![];
    for id in &ids {
        out.extend(rt.events(id).map_err(|e| RpcError::internal(e.to_string()))?);
    }
    // Stable, so the events of one session stay in their order.
    out.sort_by(|a, b| a.ts.cmp(&b.ts));
    Ok(out)
}

/// The engine.
#[derive(Clone)]
pub struct Engine {
    pub(crate) inner: Arc<crate::runtime::Runtime>,
}

impl Engine {
    /// Start an engine. Creates the state directories.
    pub fn new(cfg: EngineConfig) -> anyhow::Result<Self> {
        Ok(Engine { inner: crate::runtime::Runtime::start(cfg)? })
    }

    /// The configuration.
    pub fn config(&self) -> &EngineConfig {
        &self.inner.cfg
    }

    /// Answer `initialize` for an already-authenticated client (PROTO-3).
    pub fn initialize(&self, client: &ClientCtx, params: &InitializeParams) -> Result<InitializeResult, RpcError> {
        let version = stewpot_protocol::negotiate_version(&params.protocol_version).ok_or_else(|| {
            RpcError::new(
                ErrorCode::VersionMismatch,
                format!("client speaks {}, core speaks {}", params.protocol_version, stewpot_protocol::PROTOCOL_VERSION),
            )
        })?;
        // As a session gets them that names the user's configuration and no project.
        let mut cfg = self.inner.config_for(None);
        let (flags, _) = cfg.settle_flags(&cfg.flags.clone());
        Ok(InitializeResult {
            protocol_version: version,
            server: ServerInfo {
                name: "stewpot".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                channel: self.inner.cfg.channel.clone(),
            },
            scopes: client.scopes.clone(),
            methods: stewpot_protocol::METHODS
                .iter()
                .filter(|m| m.scope.is_none_or(|s| client.has(s)))
                .filter(|m| of_method(m.name).is_none_or(|f| is_on(&flags, f)))
                .map(|m| m.name.to_string())
                .collect(),
            flags,
            client_id: client.client_id.clone(),
            keyed_methods: stewpot_protocol::KEYED.iter().map(|m| m.to_string()).collect(),
            default_model: self.inner.cfg.providers.default_model().filter(|m| self.inner.cfg.providers.resolve(m).is_some()),
        })
    }

    /// Handle one request. Checks the method's scope, then dispatches.
    pub async fn handle(&self, client: &ClientCtx, method: &str, params: Value) -> Result<Value, RpcError> {
        let text = |k: &str| params.get(k).and_then(Value::as_str).map(String::from);
        let (session, workspace) = (text("session_id").map(SessionId), text("workspace"));
        self.handled(client, method, params).await.map_err(|e| match crate::places::Places::of(&self.inner, &self.bound(client), session.as_ref(), workspace.as_deref()) {
            Some(p) => p.error(e),
            None => e,
        })
    }

    async fn handled(&self, client: &ClientCtx, method: &str, mut params: Value) -> Result<Value, RpcError> {
        let info = method_info(method)
            .ok_or_else(|| RpcError::new(ErrorCode::MethodNotFound, format!("no method {method}")))?;
        if let Some(scope) = info.scope {
            if !client.has(scope) {
                return Err(RpcError::forbidden(format!("{method} needs the {} scope", scope.as_str())));
            }
        }
        // A session can have other flags than the user's settings. Its own are looked at where it is looked up. Schedules
        // belong to none, whatever the parameters say.
        if let Some(flag) = of_method(method).filter(|f| *f == "schedules" || params.get("session_id").is_none()) {
            let mut cfg = self.inner.config_for(None);
            if !is_on(&cfg.settle_flags(&cfg.flags.clone()).0, flag) {
                return Err(RpcError::feature_off(method, flag));
            }
        }
        let client = &*self.bound(client);
        let done = match crate::repeat::key(method, &mut params)? {
            Some(key) => crate::repeat::once(&self.inner, client, method, key, params).await,
            None => crate::dispatch::dispatch(&self.inner, client, method, params).await,
        };
        // Without its storage, Stewpot finds no sessions. That is not the same as having none.
        match self.inner.store.fault() {
            Some(why) if method == "session/list" || done.as_ref().is_err_and(|e| matches!(e.data.code, ErrorCode::NotFound | ErrorCode::Internal)) => {
                Err(RpcError::new(ErrorCode::Unavailable, why))
            }
            _ => done,
        }
    }

    /// Change one setting in the user's own file (CFG-11). It is no method of the protocol, so that
    /// nothing that speaks it can get here: not an agent, a tool, a program with a token or an editor.
    /// The only caller is the web app's address, for a browser in which a person has just typed a code
    /// from this computer. Blocks while it writes.
    pub fn change_setting(&self, client: &ClientCtx, change: &crate::settings::Change) -> Result<(), crate::settings::Refused> {
        crate::settings::change(&self.inner, client, change)
    }

    /// What a commit of some files of a session would hold (REV-6). Like [`Engine::commit`], this is no
    /// method of the protocol. Blocks while it runs Git, on a thread where that is allowed.
    pub fn commit_preview(&self, client: &ClientCtx, p: &crate::CommitParams) -> Result<crate::CommitPreview, RpcError> {
        crate::review::preview(&self.inner, client, p)
    }

    /// Make the commit that a person looked at. Nothing that speaks the protocol gets here: not an
    /// agent, a tool, a program with a token or an editor. The callers are the web app's address, for a
    /// signed-in browser on its own page, and the command line, for somebody at a terminal. Blocks.
    pub fn commit(&self, client: &ClientCtx, p: &crate::CommitParams) -> Result<crate::CommitDone, RpcError> {
        crate::review::commit(&self.inner, client, p)
    }

    /// What a push of the project's branch would send, and where (REV-11). Asks the server with the
    /// user's own sign-in. Like [`Engine::commit`], none of these four is a method of the protocol. Blocks.
    pub fn push_preview(&self, client: &ClientCtx, p: &crate::PushParams) -> Result<crate::PushPreview, RpcError> {
        crate::review::push_preview(&self.inner, client, p)
    }

    /// Push what a person looked at, and open a pull request if they asked for one. Blocks.
    pub fn push(&self, client: &ClientCtx, p: &crate::PushParams) -> Result<crate::PushDone, RpcError> {
        crate::review::push(&self.inner, client, p)
    }

    /// The pull request of the session's branch and its checks (REV-14). Blocks.
    pub fn pull_checks(&self, client: &ClientCtx, id: &stewpot_protocol::SessionId) -> Result<crate::PullState, RpcError> {
        crate::review::checks(&self.inner, client, id)
    }

    /// Give the agent of the session the checks that failed, with the person's words.
    pub async fn send_checks(&self, client: &ClientCtx, p: crate::ChecksSendParams) -> Result<crate::ChecksSent, RpcError> {
        crate::review::send_checks(&self.inner, client, p).await
    }

    /// The events of a session and of the subagents below it, in the order they happened. For whoever
    /// may read them.
    pub fn events_with_subagents(&self, client: &ClientCtx, id: &stewpot_protocol::SessionId) -> Result<Vec<stewpot_protocol::Event>, RpcError> {
        let client = self.bound(client);
        if !client.has(stewpot_protocol::Scope::ReadEvents) {
            return Err(RpcError::forbidden("reading events needs the read_events scope"));
        }
        with_subagents(&self.inner, &client, id)
    }

    /// The client with the sessions of the agent it is bound to: the agent's own, and those of the
    /// subagents below it. Every request goes through here.
    pub fn bound<'a>(&self, client: &'a ClientCtx) -> std::borrow::Cow<'a, ClientCtx> {
        let Some(name) = &client.agent else { return std::borrow::Cow::Borrowed(client) };
        let mut found = crate::agents::sessions_of(&self.inner, &client.owner, name);
        if let Some(only) = &client.sessions {
            found.retain(|s| only.contains(s));
        }
        std::borrow::Cow::Owned(ClientCtx { sessions: Some(found), ..client.clone() })
    }

    /// Say that what this client sends to the session may not be from the user (SEC-5).
    pub async fn not_the_user(&self, client: &ClientCtx, id: &stewpot_protocol::SessionId) -> Result<(), RpcError> {
        let client = self.bound(client);
        let s = crate::dispatch::live_session(&self.inner, &client, id).await?;
        s.mark(stewpot_protocol::UntrustedKind::Input, &client.owner);
        Ok(())
    }

    /// A client sends nothing more, while its last requests may still be at work: whoever waits for an answer of it hears that.
    pub fn answers_no_more(&self, client_id: &str) {
        self.inner.clients.gone(client_id);
    }

    /// Drop a client's subscriptions when it disconnects.
    pub fn disconnect(&self, client_id: &str) {
        self.inner.drop_client(client_id);
    }

    /// True once [`Engine::shutdown`] has begun.
    pub fn is_stopping(&self) -> bool {
        self.inner.stopping.is_cancelled()
    }

    /// Whether the store answers.
    pub async fn store_ok(&self) -> bool {
        let store = self.inner.store.clone();
        tokio::task::spawn_blocking(move || store.get("schedules.json").is_ok()).await.unwrap_or(false)
    }

    /// Take out of the events of a session in `workspace` what masking hides by today's rules, which may be newer
    /// than the log (TEL-9).
    pub fn masked(&self, workspace: &str, mut events: Vec<stewpot_protocol::Event>) -> Vec<stewpot_protocol::Event> {
        let mask = self.inner.mask_in(Some(workspace));
        events.iter_mut().for_each(|e| mask.event(&mut e.kind, stewpot_protocol::MaskPlace::Stored));
        events
    }

    /// Stop every session cleanly: refuse new turns, let running ones finish their current step
    /// for up to [`EngineConfig::shutdown_grace`], cancel the rest, and flush the logs.
    pub async fn shutdown(&self) {
        self.inner.shutdown().await;
    }
}
