//! Credentials that a command uses without having them (CLD-7, SEC-1).
//!
//! The user stores a credential for exact hosts. A session gets those that an administrator named
//! when making it. For a shell command of such a session the sandbox backend starts a proxy of its
//! own, and the proxy asks the [`CredentialGate`] before it adds a value to a request. The gate asks
//! the user the first time, records each use, and is gone when the command ends.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use stewpot_protocol::{ApprovalDecision, Effect, EventKind, RpcError, Scope, ToolKind, ToolSpec};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::engine::ClientCtx;
use crate::eventlog::EventMeta;
use crate::questions::Clock;
use crate::runtime::Runtime;
use crate::session::{lock, Session};

/// Most credentials one session can name.
const MAX_NAMES: usize = 16;
/// Marks an answer for the rest of a session, among those for calls.
pub(crate) const APPROVED: &str = "credential:";

/// Where a credential goes. It does not hold the value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CredentialRule {
    /// Made when it was stored, so one stored later under the same name is another.
    pub id: String,
    /// The user's name for it.
    pub name: String,
    /// Exact hosts with their port.
    pub hosts: Vec<(String, u16)>,
    /// Methods it is for; empty means all.
    pub methods: Vec<String>,
    /// The path it is for, with everything below it. `None` means all.
    pub path: Option<String>,
    /// Header that carries it.
    pub header: String,
    /// Variable that holds a placeholder, for programs that do not start without one.
    pub env: Option<String>,
    /// The hosts may be inside the network.
    pub allow_internal: bool,
    /// Certificate authorities to trust for these hosts, in PEM form.
    pub ca_pem: Option<String>,
    /// Ask the user the first time a session uses it.
    pub ask: bool,
}

impl CredentialRule {
    /// What the variable [`env`](Self::env) holds.
    pub fn placeholder(&self) -> String {
        format!("stewpot-adds-{}", self.name)
    }
}

/// What the header holds, and every form in which a server could send it back. No `Debug`.
#[derive(Clone)]
pub struct CredentialValue {
    /// The whole value of the header.
    pub header: String,
    /// Texts to take out of answers.
    pub hide: Vec<String>,
}

/// The credentials the user stored. Read each time, so removing one ends its use at once.
pub trait CredentialStore: Send + Sync {
    /// All of them, without their values. An error means that they cannot be read.
    fn rules(&self) -> Result<Vec<CredentialRule>, String>;
    /// The value of the one with this ID.
    fn value(&self, id: &str) -> Option<CredentialValue>;
}

/// One request that a credential fits.
#[derive(Clone, Debug)]
pub struct CredentialUse {
    /// Method.
    pub method: String,
    /// Host.
    pub host: String,
    /// Path, without the query.
    pub path: String,
}

/// Decides for one command. The error is for the command, and says nothing about the value.
#[async_trait]
pub trait CredentialGate: Send + Sync {
    /// The credentials the command may use.
    fn rules(&self) -> &[CredentialRule];
    /// The value for this request, once the user agrees. The use is recorded.
    async fn open(&self, id: &str, request: CredentialUse) -> Result<CredentialValue, String>;
    /// How long the user was waited for. That time is not the command's.
    fn waited(&self) -> Duration;
}

/// A gate, and what lives as long as the command it is for: the proxy.
#[derive(Clone)]
pub struct CredentialAccess {
    /// The gate.
    pub gate: Arc<dyn CredentialGate>,
    kept: Arc<std::sync::Mutex<Vec<Box<dyn std::any::Any + Send>>>>,
}

impl CredentialAccess {
    /// For one command.
    pub fn new(gate: Arc<dyn CredentialGate>) -> Self {
        CredentialAccess { gate, kept: Default::default() }
    }

    /// Drop `x` when the command has ended.
    pub fn keep(&self, x: impl std::any::Any + Send) {
        lock(&self.kept).push(Box::new(x));
    }
}

impl std::fmt::Debug for CredentialAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.gate.rules().iter().map(|r| &r.name)).finish()
    }
}

impl PartialEq for CredentialAccess {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.kept, &other.kept)
    }
}

impl Eq for CredentialAccess {}

/// Whether the client may make a session that uses these.
pub(crate) fn check(rt: &Runtime, client: &ClientCtx, names: &[String]) -> Result<(), RpcError> {
    if names.is_empty() {
        return Ok(());
    }
    if !client.has(Scope::Administer) {
        return Err(RpcError::forbidden("letting a session use credentials needs the administer scope; start it on the computer that runs Stewpot"));
    }
    if names.len() > MAX_NAMES {
        return Err(RpcError::invalid_params(format!("a session can use at most {MAX_NAMES} credentials")));
    }
    if !rt.cfg.sandbox.is_enforcing() {
        return Err(RpcError::conflict("credentials need a sandbox: without one a command could do anything with them"));
    }
    let known = match &rt.cfg.credentials {
        Some(c) => c.rules().map_err(RpcError::internal)?,
        None => vec![],
    };
    match names.iter().find(|n| !known.iter().any(|r| r.name == **n)) {
        Some(n) => Err(RpcError::invalid_params(format!("there is no credential named {n:?}; add it with: stewpot credentials add"))),
        None => Ok(()),
    }
}

fn rules_of(rt: &Runtime, names: &[String]) -> Vec<CredentialRule> {
    let Some(store) = rt.cfg.credentials.as_ref().filter(|_| !names.is_empty()) else { return vec![] };
    let mut all = store.rules().unwrap_or_else(|e| {
        tracing::warn!("credentials are not available: {e}");
        vec![]
    });
    all.retain(|r| names.contains(&r.name));
    all
}

/// What the model is told about them.
pub(crate) fn notice(rt: &Runtime, names: &[String]) -> String {
    let rules = rules_of(rt, names);
    if rules.is_empty() {
        return String::new();
    }
    let mut s = String::from(
        "\n\nCommands you run with core.shell can use these credentials without seeing them. Send the request as usual, over \
         https and without a key: Stewpot adds it on the way. Do not look for the value or ask the user for it.",
    );
    for r in &rules {
        let methods = if r.methods.is_empty() { "all methods".into() } else { r.methods.join(", ") };
        for (host, port) in &r.hosts {
            let port = if *port == 443 { String::new() } else { format!(":{port}") };
            s.push_str(&format!("\n- {}: https://{host}{port}{} ({methods})", r.name, r.path.as_deref().unwrap_or("/")));
        }
        if let Some(e) = &r.env {
            s.push_str(&format!("; ${e} holds a placeholder"));
        }
    }
    s
}

/// The gate for a call, if it is one that may use credentials: only the built-in shell. Tools of
/// plugins and configuration files, hooks and MCP servers do not get them.
pub(crate) fn for_call(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, spec: &ToolSpec, clock: &Arc<Clock>) -> Option<CredentialAccess> {
    if spec.kind != ToolKind::Builtin || spec.name != "core.shell" || !rt.cfg.sandbox.is_enforcing() {
        return None;
    }
    let names = lock(&s.meta).params.credentials.clone();
    let rules = rules_of(rt, &names);
    if rules.is_empty() {
        return None;
    }
    // Without the call's ID: a request that follows a call which already runs must not look, after
    // a crash, like one that the call still waits for before it runs.
    let ask = EventMeta { call_id: None, ..meta.clone() };
    let end = CancellationToken::new();
    Some(CredentialAccess::new(Arc::new(Gate {
        asker: Asker { rt: rt.clone(), s: s.clone(), ask, spec: spec.clone(), clock: clock.clone(), end: end.clone() },
        meta: meta.clone(),
        rules,
        answers: Default::default(),
        runtime: tokio::runtime::Handle::current(),
        _end: end.drop_guard(),
    })))
}

struct Gate {
    asker: Asker,
    meta: EventMeta,
    rules: Vec<CredentialRule>,
    /// What the user said during this command. Held while they are asked, so they are asked once.
    answers: Arc<tokio::sync::Mutex<HashMap<String, bool>>>,
    /// The proxy has a runtime of its own, which ends with the command.
    runtime: tokio::runtime::Handle,
    _end: DropGuard,
}

#[derive(Clone)]
struct Asker {
    rt: Arc<Runtime>,
    s: Arc<Session>,
    ask: EventMeta,
    spec: ToolSpec,
    clock: Arc<Clock>,
    end: CancellationToken,
}

impl Asker {
    async fn ask(&self, rule: &CredentialRule, u: &CredentialUse) -> bool {
        let spec = ToolSpec { name: "credential".into(), ..self.spec.clone() };
        let input = json!({"credential": rule.name, "method": u.method, "host": u.host, "path": u.path});
        let action = stewpot_policy::Action {
            call_id: String::new(),
            tool: spec.name.clone(),
            pipelines: vec![],
            reads: vec![],
            writes: vec![],
            hosts: vec![u.host.clone()],
            mcp: None,
            effect: stewpot_policy::Effect::Destructive,
        };
        let summary = format!("Use your credential {} for {} https://{}{}", rule.name, u.method, u.host, u.path);
        let hosts: Vec<String> = rule.hosts.iter().map(|(h, p)| if *p == 443 { h.clone() } else { format!("{h}:{p}") }).collect();
        let methods = if rule.methods.is_empty() { "any request".into() } else { rule.methods.join(" and ") };
        let reason = format!(
            "a command wants to use this credential, and does not see it. Once allows this command, and the session every later one, for {methods} to {}{}",
            hosts.join(", "),
            rule.path.as_deref().map(|p| format!(" below {p}")).unwrap_or_default()
        );
        self.clock.start();
        // As for a hook that asks: this is for the user, not for an agent that leads this one.
        let said = crate::agent::ask_user(&self.rt, &self.s, &self.ask, &spec, (&action, Effect::Destructive), &summary, &input, (&reason, true, Some("it uses a credential".into())), &self.end, false).await;
        self.clock.stop();
        match said {
            Ok(Some(ApprovalDecision::AllowSession)) => {
                lock(&self.s.live).session_approved.insert(format!("{APPROVED}{}", rule.id));
                self.s.save_meta();
                true
            }
            Ok(Some(ApprovalDecision::AllowOnce)) => true,
            _ => false,
        }
    }
}

#[async_trait]
impl CredentialGate for Gate {
    fn rules(&self) -> &[CredentialRule] {
        &self.rules
    }

    async fn open(&self, id: &str, request: CredentialUse) -> Result<CredentialValue, String> {
        let rule = self.rules.iter().find(|r| r.id == id).ok_or("there is no such credential")?;
        let known = self.asker.rt.cfg.secrets.known_values();
        let request = CredentialUse { path: crate::secrets::redact(&request.path, &known).chars().take(500).collect(), ..request };
        let approved = || lock(&self.asker.s.live).session_approved.contains(&format!("{APPROVED}{id}"));
        if rule.ask && !approved() {
            // On its own, so that a client which gives up does not leave a question half asked.
            let (asker, rule, answers, u) = (self.asker.clone(), rule.clone(), self.answers.clone(), request.clone());
            let asked = self.runtime.spawn(async move {
                let mut answers = answers.lock().await;
                if let Some(said) = answers.get(&rule.id) {
                    return *said;
                }
                let said = asker.ask(&rule, &u).await;
                answers.insert(rule.id.clone(), said);
                said
            });
            if !asked.await.unwrap_or(false) {
                return Err(format!("the user did not allow the credential {}", self.rules.iter().find(|r| r.id == id).map_or("", |r| &r.name)));
            }
        }
        // Read now: the user may have removed it meanwhile.
        let value = self.asker.rt.cfg.credentials.as_ref().and_then(|c| c.value(id)).ok_or_else(|| format!("the credential {} was removed", rule.name))?;
        let CredentialUse { method, host, path } = request;
        // What cannot be recorded must not happen.
        let used = EventKind::CredentialUsed { name: rule.name.clone(), method, host, path };
        self.asker.s.emit(used, self.meta.clone()).ok_or("the use could not be recorded")?;
        Ok(value)
    }

    fn waited(&self) -> Duration {
        self.asker.clock.waited()
    }
}
