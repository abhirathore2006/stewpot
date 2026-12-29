//! Language servers: errors after a change, and a tool to look things up (LSP-1 to LSP-9).
//! `docs/language-servers.md` has the rules in words.
//!
//! - The configuration of the user, or of a project the user trusts, names each server. A server
//!   runs code of the project as soon as it reads it, so none starts in a folder that is not trusted.
//! - It runs in the sandbox like an MCP server: it reads the project, writes in a folder of its own,
//!   and has no network unless the user gave it some, which ends when untrusted content came in.
//! - What it says is data. It is limited, masked, and only about files that the session may read.
//! - Each session has its own. They differ in what they may read, and in what is open in them.

mod client;
pub(crate) mod folders;
mod text;
mod tool;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use stewpot_policy as policy;
use stewpot_protocol::{AfterUntrusted, EventKind, FlagState, LspDiagnostic, McpServerSpec, Provenance, SandboxGrant};
use tokio_util::sync::CancellationToken;

use self::client::{Can, Client, Finding, No};
use self::text::Encoding;
pub use self::tool::LspTool;
use crate::config::LoadedConfig;
use crate::confine::{Around, Loaded, Whose};
use crate::copies::InCopy;
use crate::eventlog::EventMeta;
use crate::runtime::Runtime;
use crate::sandbox::{CommandSpec, NetworkAccess, ResourceLimits};
use crate::session::{lock, Session};
use crate::tool::{to_action, CallPlan, PlanEnv, Tool};

/// Seconds a step waits for errors, by default and at most.
const TIMEOUT: u64 = 3;
const MAX_TIMEOUT: u64 = 60;
/// The same after a server took longer, until it is faster again.
const SHORT: Duration = Duration::from_millis(500);
/// Seconds without use after which a server ends.
const IDLE: u64 = 900;
/// Files that are open in a server at the same time.
const MAX_OPEN: usize = 40;
/// Files looked at after one step, files remembered, and the size of one.
const MAX_CHANGED: usize = 20;
const MAX_KEPT: usize = 500;
const MAX_FILE: u64 = 1 << 20;
/// Errors told at once, and characters of each.
const MAX_ERRORS: usize = 10;
const MAX_WORDS: usize = 300;
/// Characters of what does not work. It can hold the output of a program.
const MAX_UNWELL: usize = 600;
/// How often one is started that ends by its own fault.
const MAX_FAULTS: u32 = 3;
/// How often a file is asked about before it is left alone.
const MAX_TRIES: u8 = 3;
/// Largest options and settings, as JSON.
const MAX_OPTIONS: usize = 64 << 10;

// ------------------------------------------------------------------ configuration

/// `[lsp_servers]` as written.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspToml {
    /// Seconds without use after which a server ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout: Option<u64>,
    /// The servers by name.
    #[serde(flatten)]
    pub each: BTreeMap<String, LspServerToml>,
}

fn yes() -> bool {
    true
}

/// One server as written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LspServerToml {
    /// The program. It speaks the Language Server Protocol on its input and output.
    #[serde(default)]
    pub command: String,
    /// Its arguments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// The files it is for, such as `.rs`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
    /// The language it is told for these files. Without one it follows from the extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Variables of its environment.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// What it is told when it starts. Each server has its own.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub initialization_options: Value,
    /// Settings that it can ask for.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub settings: Value,
    /// What it may use besides the project. In the user's config only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxGrant>,
    /// Seconds that a step waits for errors after a change. With 0 nobody looks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics_timeout: Option<u64>,
    /// `false` turns off a server with this name.
    #[serde(default = "yes")]
    pub enabled: bool,
}

impl LspToml {
    /// What is wrong with it.
    pub(crate) fn check(&self) -> Result<(), String> {
        for (name, c) in &self.each {
            let no = |why: &str| Err(format!("[lsp_servers.{name}] {why}"));
            if name.is_empty() || name.len() > 40 || !name.chars().all(|ch| ch.is_ascii_alphanumeric() || "-_".contains(ch) || ch == '.' && !c.enabled) {
                return no("has a name that is not possible; use letters, digits, - and _");
            }
            if !c.enabled {
                continue;
            }
            if c.command.trim().is_empty() {
                return no("needs command, the program");
            }
            if c.extensions.is_empty() || c.extensions.iter().any(|e| !e.starts_with('.') || e.len() < 2 || e.contains(['/', '*'])) {
                return no("needs extensions, the files it is for, such as [\".rs\"]");
            }
            if c.diagnostics_timeout.is_some_and(|t| t > MAX_TIMEOUT) {
                return no(&format!("has a diagnostics_timeout that is not possible; it is in seconds, up to {MAX_TIMEOUT}"));
            }
            if [&c.initialization_options, &c.settings].iter().any(|v| v.to_string().len() > MAX_OPTIONS) {
                return no("has options or settings of more than 64 KB");
            }
        }
        Ok(())
    }
}

/// A server of a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    /// Its name.
    pub name: String,
    /// What it is.
    pub def: LspServerToml,
    /// Which configuration it is from.
    pub origin: String,
    /// For one of a plugin: its program, and what that may use.
    pub program: Option<crate::confine::Program>,
}

impl Server {
    fn is_for(&self, p: &Path) -> bool {
        let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        self.def.extensions.iter().any(|e| name.ends_with(&e.to_lowercase()))
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(self.def.diagnostics_timeout.unwrap_or(TIMEOUT))
    }
}

/// The servers of all configuration together.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Servers {
    idle: Option<u64>,
    each: BTreeMap<String, Server>,
}

impl Servers {
    /// What the user lets them use.
    pub(crate) fn grants(&self) -> impl Iterator<Item = &SandboxGrant> {
        self.each.values().filter_map(|s| s.def.sandbox.as_ref())
    }

    /// Add those of one file, as [`crate::checks::Checks::add`]. Returns what was left out and why,
    /// and whether that was the whole server.
    pub(crate) fn add(&mut self, t: LspToml, origin: &str, weak: bool) -> Vec<(String, String, bool)> {
        let mut left_out = vec![];
        self.idle = match (self.idle, t.idle_timeout) {
            (was, Some(n)) if weak => Some(n.min(was.unwrap_or(IDLE))),
            (was, n) => n.or(was),
        };
        for (name, mut def) in t.each {
            if weak && def.sandbox.take().is_some() {
                left_out.push((name.clone(), "a project cannot open the sandbox of its language server; what it may use goes into your own config.toml".into(), false));
            }
            match self.each.get(&name) {
                _ if weak && name.contains('.') => left_out.push((name, "a project cannot turn off a language server of a plugin".into(), true)),
                Some(c) if weak => left_out.push((name, format!("the {} configuration decides about this language server", c.origin), true)),
                _ => _ = self.each.insert(name.clone(), Server { name, def, origin: origin.into(), program: None }),
            }
        }
        left_out
    }

    /// Add one of a plugin, as [`crate::checks::Checks::add_of`].
    pub(crate) fn add_of(&mut self, mut s: Server, required: bool) -> bool {
        s.def.enabled = required || self.each.get(&s.name).is_none_or(|had| had.def.enabled);
        let off = !s.def.enabled;
        self.each.insert(s.name.clone(), s);
        off
    }

    /// As [`crate::checks::Checks::of_plugins`].
    pub(crate) fn of_plugins(&mut self, mut keep: impl FnMut(&str, &mut crate::confine::Program) -> bool) {
        self.each.retain(|name, s| s.program.as_mut().is_none_or(|p| keep(name, p)));
    }

    /// All that are named, also those that are turned off.
    pub fn all(&self) -> impl Iterator<Item = &Server> {
        self.each.values()
    }

    /// Leave only these.
    pub(crate) fn only(&mut self, keep: impl Fn(&str) -> bool) {
        self.each.retain(|name, _| keep(name));
    }

    pub(crate) fn take_out(&mut self, name: &str) {
        self.each.remove(name);
    }

    /// For a session that runs nothing by itself.
    pub(crate) fn clear(&mut self) {
        self.each.clear();
    }

    fn idle(&self) -> Duration {
        Duration::from_secs(self.idle.unwrap_or(IDLE))
    }
}

/// The servers that count in a folder, and for each of the others why it does not.
pub fn list(cfg: &LoadedConfig, flags: &[FlagState], trusted: bool) -> Vec<(Server, Option<String>)> {
    let on = stewpot_protocol::flags::is_on(flags, "lsp");
    let off = |c: &Server| match () {
        _ if !c.def.enabled => Some(format!("turned off in the {} configuration", c.origin)),
        _ if !on && !cfg.admin.fixed(&format!("lsp_servers.{}", c.name)) => Some("the feature lsp is off".into()),
        _ if !trusted => Some("this folder is not trusted, and a language server runs code of the project; `stewpot trust` changes that".into()),
        _ => None,
    };
    cfg.lsp_servers.all().map(|c| (c.clone(), off(c))).collect()
}

// ------------------------------------------------------------------ starting

/// Where a server is started.
struct Site<'a> {
    rt: &'a Runtime,
    /// The folder that the configuration is of. A copy has another one than the session's.
    project: PathBuf,
    env: &'a PlanEnv,
    copy: Option<InCopy>,
    owner: String,
    deny: Vec<policy::Rule>,
    limits: ResourceLimits,
    idle: Duration,
    /// What the user lets programs of plugins do.
    allow: Vec<crate::confine::AllowToml>,
}

impl Site<'_> {
    /// Start one. `closed`: without network, whatever the configuration says.
    fn start(&self, server: &Server, closed: bool) -> Result<Arc<Client>, String> {
        let (rt, def, ws) = (self.rt, &server.def, &self.env.workspace);
        let theirs = [self.project.clone(), ws.clone(), self.env.scratch.clone(), rt.cfg.scratch_dir.clone(), rt.cfg.copies_dir.clone()];
        let mut env = def.env.clone();
        let command = match def.command.strip_prefix("~/") {
            Some(rest) => self.env.home.join(rest).display().to_string(),
            None if server.origin == "project" => {
                // Its own packages are in the project, as `node_modules/.bin/x`.
                let relative = def.command.contains('/') && !Path::new(&def.command).is_absolute();
                if relative { ws.join(&def.command).display().to_string() } else { def.command.clone() }
            }
            None if def.command.contains('/') && !Path::new(&def.command).is_absolute() => return Err("its command is neither a name nor a whole path".into()),
            None => def.command.clone(),
        };
        // A name means what is installed on this computer, and nothing that lies in the project.
        let path = crate::confine::path_without(env.get("PATH"), &theirs)?;
        if cfg!(unix) && !command.contains('/') && crate::confine::on_path(&command, &path).is_none() {
            return Err(format!("{command} is not installed, or not on the PATH"));
        }
        env.insert("PATH".into(), path);
        crate::external_agents::hide_keys(rt, &env);

        // Who wrote the configuration allowed it, but nobody allows what is denied.
        let mut pol = policy::Policy::new(crate::paths::to_policy_path(ws));
        self.deny.iter().for_each(|r| pol.add_deny(r.clone()));
        let argv = std::iter::once(def.command.clone()).chain(def.args.iter().cloned()).collect();
        let decl = crate::tools::ShellTool.spec().capabilities;
        let action = to_action("lsp", "core.shell", &CallPlan { pipelines: vec![vec![argv]], ..Default::default() }, &decl);
        if let policy::Decision::Rejected(r) = policy::decide(&pol, &crate::tool::policy_capabilities(&decl, self.env), &action, &[]) {
            return Err(r.reason);
        }

        let lent = self.copy.iter().flat_map(InCopy::lent).collect();
        let around = Around { sandbox: &rt.cfg.sandbox, home: &self.env.home, data_dir: &rt.cfg.data_dir, owner: &self.owner, workspace: ws, deny: &self.deny, limits: self.limits.clone() };
        let run = match &server.program {
            Some(p) => {
                env.extend(p.part.vars());
                crate::confine::lsp_part(&around, &self.allow, p, lent, rt.cfg.credentials.as_ref(), closed)?
            }
            None => crate::confine::lsp_server(&around, &self.loaded(server, (&command, &env), closed), &server.name, lent),
        };
        if closed && (run.sandbox.is_none() || !rt.cfg.sandbox.is_enforcing()) {
            return Err("untrusted content is in the session or its folder, and no sandbox holds the server".into());
        }
        let held = match run.sandbox.as_ref().and_then(|c| c.home()) {
            Some(home) => {
                let (all, keep) = (home.parent().unwrap_or(home).to_path_buf(), rt.cfg.scratch_retention);
                std::thread::spawn(move || folders::sweep(&all, keep));
                Some(folders::hold(home, ws).map_err(|e| format!("{}: {e}", home.display()))?)
            }
            None => None,
        };
        let mut all = crate::sandbox::allowlisted_env(&[]);
        all.extend(env.clone());
        let around = client::Around {
            name: server.name.clone(),
            root: ws.clone(),
            options: def.initialization_options.clone(),
            settings: def.settings.clone(),
            temporary: self.copy.is_some(),
            idle: self.idle,
            open: run.sandbox.as_ref().is_none_or(|c| *c.network() != NetworkAccess::None),
            sandbox: run.sandbox.clone(),
        };
        Client::start(around, CommandSpec { program: command, args: def.args.clone(), cwd: ws.clone(), env: all, stdin: None, after_kill: None }, &env, run, held)
    }
}

impl Site<'_> {
    /// One of a configuration, as an MCP server is described.
    fn loaded(&self, server: &Server, (command, env): (&str, &BTreeMap<String, String>), closed: bool) -> Loaded {
        let (def, ws) = (&server.def, &self.env.workspace);
        let mut grant = def.sandbox.clone().unwrap_or_default();
        if closed {
            grant.network.clear();
        }
        grant.read.push(ws.display().to_string());
        // One folder for a project, so that servers of two of them do not meet there, and one for a copy.
        let of = self.copy.as_ref().map_or_else(|| self.project.display().to_string(), |c| c.id.clone());
        let spec = McpServerSpec {
            name: format!("lsp-{}-{}", server.name, &crate::ids::sha256_hex(of.as_bytes())[..8]),
            command: Some(command.into()),
            args: def.args.clone(),
            env: env.clone(),
            url: None,
            cwd: Some(ws.display().to_string()),
            headers: BTreeMap::new(),
            enabled_tools: vec![],
            trust: "untrusted".into(),
            instance: "per_session".into(),
            skills: false,
            sandbox: Some(grant),
        };
        // What a project names in its arguments or its `PATH` opens nothing.
        let from = if server.origin == "project" { Whose::Folder(ws.clone()) } else { Whose::User };
        Loaded { spec, from, own: vec![], part: None, seal: None }
    }
}

/// What a finding is known by. Its line moves when something above changes, and the text there does not.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Mark {
    message: String,
    code: Option<String>,
    line: String,
    pushed: bool,
}

impl Mark {
    /// Whether both are the same error. A compiler has other words for one than the server itself.
    fn same(&self, o: &Mark) -> bool {
        self.line == o.line && self.code == o.code && (self.message == o.message || self.pushed != o.pushed && self.code.is_some())
    }
}

fn mark(f: &Finding, text: &str) -> Mark {
    Mark { message: f.message.clone(), code: f.code.clone(), line: text.lines().nth(f.line as usize).unwrap_or_default().trim().to_string(), pushed: f.pushed }
}

fn marks(all: &[Finding], text: &str) -> Vec<Mark> {
    all.iter().filter(|f| f.severity == 1).map(|f| mark(f, text)).collect()
}

/// What is kept of a file besides what the server has.
#[derive(Default)]
struct Kept {
    /// Its text before a change that was not looked at yet, while it is not known what was wrong then.
    before: Option<Arc<str>>,
    /// The errors that were there, or that the agent was told.
    known: Option<Vec<Mark>>,
    /// Those came from the server alone. What a compiler says besides may have been there too.
    partly: bool,
    /// It changed, and the server has not said anything about it since.
    due: bool,
    /// The server has the text as it is since then. Until that, it speaks of the one before.
    shown: bool,
    tries: u8,
    /// The session changed it. What the server says about it later is told too.
    changed: bool,
}

/// One server of a session.
struct Slot {
    server: Server,
    /// Who starts it holds this, so that it is started once.
    client: tokio::sync::Mutex<Option<Arc<Client>>>,
    /// The same, for who cannot wait.
    now: Mutex<Option<Arc<Client>>>,
    faults: AtomicU32,
    files: Mutex<BTreeMap<PathBuf, Kept>>,
    /// It took too long the last time.
    late: AtomicBool,
    /// Why it failed the last time.
    fault: Mutex<String>,
    /// The last thing said besides errors, so that it is said once.
    said: Mutex<Option<String>>,
    /// The last thing that did not work by its own word, which was told.
    unwell: Mutex<Option<String>>,
}

impl Slot {
    fn new(server: Server) -> Slot {
        Slot { server, client: Default::default(), now: Default::default(), faults: Default::default(), files: Default::default(), late: Default::default(), fault: Default::default(), said: Default::default(), unwell: Default::default() }
    }

    fn running(&self) -> Option<Arc<Client>> {
        lock(&self.now).clone().filter(|c| c.alive())
    }

    fn language(&self, p: &Path) -> String {
        self.server.def.language.clone().unwrap_or_else(|| text::language(p))
    }

    /// The server, started if it does not run.
    async fn ensure(&self, rt: &Runtime, s: &Session) -> Result<Arc<Client>, String> {
        let mut held = self.client.lock().await;
        if let Some(c) = held.take() {
            if c.around.open && barred(rt, s) {
                c.cut(UNTRUSTED, false);
            }
            if c.alive() {
                *held = Some(c.clone());
                return Ok(c);
            }
            let _ = tokio::time::timeout(Duration::from_secs(6), c.gone()).await;
            if let Some(e) = c.ended().filter(|e| e.fault) {
                self.faults.fetch_add(1, Ordering::Relaxed);
                *lock(&self.fault) = e.why;
            }
        }
        if self.faults.load(Ordering::Relaxed) >= MAX_FAULTS {
            let why = lock(&self.fault).clone();
            return Err(format!("it is not started again in this session, after it failed {MAX_FAULTS} times. {why}"));
        }
        if s.lsp.over.load(Ordering::SeqCst) {
            return Err("the session is over".into());
        }
        let meta = lock(&s.meta).clone();
        let site = Site {
            rt,
            project: crate::paths::normalize(Path::new(&meta.workspace)),
            env: &s.env,
            copy: meta.copy,
            owner: meta.owner,
            deny: lock(&s.live).deny_rules.clone(),
            limits: s.cfg.command_limits(),
            idle: s.cfg.lsp_servers.idle(),
            allow: s.cfg.sandbox_allow.clone(),
        };
        let c = site.start(&self.server, barred(rt, s)).inspect_err(|why| {
            self.faults.fetch_add(1, Ordering::Relaxed);
            lock(&self.fault).clone_from(why);
        })?;
        *held = Some(c.clone());
        *lock(&self.now) = Some(c.clone());
        if c.around.open && s.cfg.after_untrusted != AfterUntrusted::Off {
            opened(&c, crate::untrusted::roots(s));
        }
        if c.around.open && barred(rt, s) || s.lsp.over.load(Ordering::SeqCst) {
            c.cut(UNTRUSTED, false);
            return Err(UNTRUSTED.into());
        }
        Ok(c)
    }

    /// What it says that does not work, for people and the agent.
    fn unwell(&self, s: &Session) -> Option<String> {
        self.running()?.unwell().map(|w| cut(&s.clean(&w), MAX_UNWELL))
    }

    /// Why it cannot be used, for people and the agent.
    fn trouble(&self, s: &Session, c: Option<&Client>, why: &str) -> String {
        let words = c.map(Client::last_words).unwrap_or_default();
        let last = words.lines().next_back().map(|l| cut(&s.clean(l), MAX_WORDS)).filter(|l| !l.is_empty());
        format!("{}{}", cut(&s.clean(why), MAX_WORDS), last.map(|l| format!(" (its last words: {l})")).unwrap_or_default())
    }
}

/// Told when a server is tried that would have network otherwise.
const CLOSED: &str = " Its hosts are closed, because a file of the project may hold untrusted content, or a session there read some; `stewpot untrusted` lists such files.";

const UNTRUSTED: &str = "it had network, and the session has read untrusted content; it is started again without";

/// Those that can send something out, of all sessions, with the folders that they read. Not of sessions
/// that take no care of untrusted content.
#[allow(clippy::type_complexity)]
static OPEN: Mutex<Vec<(Weak<Client>, Vec<String>)>> = Mutex::new(vec![]);

/// Untrusted content is in one of these files or folders, or may come there at any time: the servers
/// that read them and can send something out end at once, whose session it may be (LSP-4). They read
/// what changes on the disk by themselves.
pub(crate) fn untrusted_in(places: &[PathBuf]) {
    use crate::untrusted::{key, under};
    let places: Vec<String> = places.iter().map(|p| key(p)).collect();
    let mut found = vec![];
    lock(&OPEN).retain(|(c, roots)| {
        let hit = roots.iter().any(|r| places.iter().any(|p| under(p, r) || under(r, p)));
        found.extend(c.upgrade().filter(|_| hit));
        !hit && c.strong_count() > 0
    });
    found.iter().for_each(|c| c.cut(UNTRUSTED, false));
}

/// The language servers of a session.
#[derive(Default)]
pub(crate) struct Lsp {
    slots: Vec<Arc<Slot>>,
    /// How far the log was looked at.
    seen: Mutex<u64>,
    over: AtomicBool,
}

impl Lsp {
    pub(crate) fn new(servers: Vec<Server>) -> Lsp {
        Lsp { slots: servers.into_iter().map(|s| Arc::new(Slot::new(s))).collect(), seen: Default::default(), over: Default::default() }
    }

    /// The events so far are not this one's work.
    pub(crate) fn begin(&self, seq: u64) {
        *lock(&self.seen) = seq;
    }

}

impl Drop for Lsp {
    fn drop(&mut self) {
        self.slots.iter().filter_map(|s| s.running()).for_each(|c| c.cut("the session ended", false));
    }
}

/// The session is closed, or Stewpot ends.
pub(crate) async fn close(s: &Session) {
    s.lsp.over.store(true, Ordering::SeqCst);
    let one = |slot: &Arc<Slot>| {
        let slot = slot.clone();
        async move {
            if let Some(c) = slot.client.lock().await.take() {
                c.close("the session ended").await;
            }
        }
    };
    futures::future::join_all(s.lsp.slots.iter().map(one)).await;
}

/// Whether a server must not have network: untrusted content is in the session, or in the project,
/// which the server reads by itself, or in another session that can write it there.
fn barred(rt: &Runtime, s: &Session) -> bool {
    s.cfg.after_untrusted != AfterUntrusted::Off && (s.has_untrusted() || folder_barred(rt, &crate::untrusted::roots(s)))
}

/// The same for a folder and what it is a copy of, whoever starts a server there.
fn folder_barred(rt: &Runtime, roots: &[String]) -> bool {
    crate::untrusted::beside(rt, roots) || crate::untrusted::in_project(&*rt.store, roots).is_some()
}

/// Write down one that can send something out, for [`untrusted_in`]. Ask once more afterwards whether it
/// may: untrusted content can have come in meanwhile, and whoever saw that knew nothing of this one.
fn opened(c: &Arc<Client>, roots: Vec<String>) {
    let mut open = lock(&OPEN);
    open.retain(|(c, _)| c.upgrade().is_some_and(|c| c.alive()));
    open.push((Arc::downgrade(c), roots));
}

fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text.to_string(),
    }
}

// ------------------------------------------------------------------ files

/// A file of the project that a session may read, and nothing else.
fn is_ours(s: &Session, p: &Path) -> bool {
    p.starts_with(&s.env.workspace) && crate::paths::normalize(p) == p && !crate::tool::denied(&s.profile_for(&LspTool.spec()), p, false)
}

/// The text of a file of the project. `None` when there is none that a server could use.
async fn read(p: &Path) -> Option<Arc<str>> {
    let m = tokio::fs::symlink_metadata(p).await.ok().filter(|m| m.is_file() && m.len() <= MAX_FILE)?;
    let bytes = tokio::fs::read(p).await.ok().filter(|b| b.len() as u64 <= MAX_FILE && !m.is_dir())?;
    String::from_utf8(bytes).ok().map(Into::into)
}

/// Tell a server what is on the disk now, for `more` and the files that are open. The files that are
/// not as they were. Hold its order.
async fn to_disk(s: &Session, slot: &Slot, c: &Client, can: &Can, more: &[PathBuf]) -> Vec<PathBuf> {
    let open: BTreeMap<PathBuf, Arc<str>> = c.open().into_iter().collect();
    let mut texts = vec![];
    for p in open.keys().chain(more.iter().filter(|p| !open.contains_key(*p))) {
        let now = if is_ours(s, p) { read(p).await } else { None };
        if open.get(p) != now.as_ref() {
            texts.push((p.clone(), now));
        }
    }
    let how = |(p, now): &(PathBuf, Option<Arc<str>>)| (p.clone(), if now.is_none() { 3 } else { 2 });
    if !texts.is_empty() {
        c.on_disk(&texts.iter().map(how).collect::<Vec<_>>()).await;
    }
    for (p, now) in &texts {
        match now {
            Some(t) => c.sync(can, p, t.clone(), &slot.language(p), true).await,
            None => {
                c.shut(p).await;
                lock(&slot.files).remove(p);
            }
        }
    }
    texts.into_iter().map(|t| t.0).collect()
}

/// Before a call reads or changes files: keep what they are like, so that it is known later which
/// errors are new, and have the server look at them already.
pub(crate) async fn before(rt: &Arc<Runtime>, s: &Arc<Session>, action: &policy::Action) {
    if s.lsp.slots.is_empty() || action.tool == tool::NAME {
        return;
    }
    let files: Vec<(PathBuf, bool)> = action.writes.iter().map(|p| (p, true)).chain(action.reads.iter().map(|p| (p, false))).map(|(p, w)| (PathBuf::from(p), w)).take(5).collect();
    for (p, writes) in files {
        let slots: Vec<&Arc<Slot>> = s.lsp.slots.iter().filter(|x| x.server.is_for(&p) && !x.server.timeout().is_zero()).collect();
        if slots.is_empty() || !is_ours(s, &p) {
            continue;
        }
        let text = read(&p).await;
        let new = writes && text.is_none() && !p.exists();
        if text.is_none() && !new {
            continue;
        }
        for slot in slots {
            let c = slot.running();
            let known = c.as_ref().filter(|c| c.answered(&p)).and_then(|c| c.findings(&p)).filter(|(_, t)| Some(t) == text.as_ref());
            {
                let mut files = lock(&slot.files);
                if files.len() >= MAX_KEPT && !files.contains_key(&p) {
                    continue;
                }
                let k = files.entry(p.clone()).or_default();
                // A change that was not looked at yet, and what was before that one counts.
                if k.due || k.before.is_some() {
                    continue;
                }
                match known {
                    _ if new => k.known = Some(vec![]),
                    // What was found late about the session's own change is still to be told.
                    Some((f, t)) if !k.changed => (k.known, k.partly) = (Some(marks(&f, &t)), false),
                    _ if k.known.is_none() => k.before.clone_from(&text),
                    _ => {}
                }
            }
            tokio::spawn(warm(rt.clone(), s.clone(), slot.clone(), p.clone()));
        }
    }
}

/// Start a server and show it a file as it was read, while the agent goes on.
async fn warm(rt: Arc<Runtime>, s: Arc<Session>, slot: Arc<Slot>, p: PathBuf) {
    let Ok(c) = slot.ensure(&rt, &s).await else { return };
    drop(s);
    let until = Instant::now() + Duration::from_secs(60);
    let Ok(can) = c.up(until).await else { return };
    {
        let _order = c.order.lock().await;
        // One that is open is newer than this.
        let Some(text) = lock(&slot.files).get(&p).and_then(|k| k.before.clone()).filter(|_| !c.is_open(&p)) else { return };
        c.sync(&can, &p, text, &slot.language(&p), false).await;
    }
    if can.pull && c.ready(until).await && !c.answered(&p) {
        c.pull(&can, &p);
    }
}

// ------------------------------------------------------------------ after a change

/// What a server says after a step.
struct Report {
    errors: Vec<LspDiagnostic>,
    more: u32,
    unsure: bool,
    note: Option<String>,
    /// The note is Stewpot's own word, that the server is not ready.
    late: bool,
    /// What does not work in the server, by its own word.
    unwell: Option<String>,
}

/// A step is over: if it changed files, ask the servers for new errors and tell the agent.
pub(crate) async fn edited(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, cancel: &CancellationToken) {
    let lsp = &s.lsp;
    if lsp.slots.is_empty() || cancel.is_cancelled() || s.replay.is_some() {
        return;
    }
    let from = *lock(&lsp.seen);
    let Ok(events) = s.log.read_from(from + 1) else { return };
    let Some(last) = events.last().map(|e| e.seq) else { return };
    *lock(&lsp.seen) = last;
    let changed = crate::checks::changes(rt, s, &events);
    let paths: Vec<PathBuf> = changed.files.keys().map(|f| s.env.workspace.join(f)).filter(|p| is_ours(s, p)).collect();
    let left = crate::checks::left(s).unwrap_or(Duration::MAX);
    let paths = &paths;
    let looks = lsp.slots.iter().filter(|x| !x.server.timeout().is_zero()).map(|slot| async move { (slot, look(rt, s, slot, &paths_for(slot, paths), changed.unknown.is_some(), left, cancel).await) });
    for (slot, report) in futures::future::join_all(looks).await {
        if cancel.is_cancelled() {
            return;
        }
        if let Some(r) = report {
            tell(s, meta, slot, r);
        }
    }
}

fn paths_for(slot: &Slot, paths: &[PathBuf]) -> Vec<PathBuf> {
    paths.iter().filter(|p| slot.server.is_for(p)).cloned().collect()
}

async fn look(rt: &Runtime, s: &Session, slot: &Slot, paths: &[PathBuf], unknown: bool, left: Duration, cancel: &CancellationToken) -> Option<Report> {
    let mut paths = paths.to_vec();
    if unknown {
        // Nothing says what a command changed, so those that are open are compared.
        for (p, text) in slot.running().map(|c| c.open()).unwrap_or_default() {
            if !paths.contains(&p) && read(&p).await.as_ref() != Some(&text) {
                paths.push(p);
            }
        }
    }
    let due: Vec<PathBuf> = {
        let mut files = lock(&slot.files);
        for p in paths {
            if files.len() < MAX_KEPT || files.contains_key(&p) {
                let k = files.entry(p).or_default();
                (k.due, k.shown, k.changed, k.tries) = (true, false, true, 0);
            }
        }
        files.iter().filter(|(_, k)| k.due).map(|(p, _)| p.clone()).take(MAX_CHANGED).collect()
    };
    let limit = if slot.late.load(Ordering::Relaxed) { slot.server.timeout().min(SHORT) } else { slot.server.timeout() };
    let until = Instant::now() + limit.min(left);
    let (mut note, mut late) = (None, false);
    if !due.is_empty() {
        let ask = async {
            let asked = tokio::time::timeout_at((until + Duration::from_millis(250)).into(), ask(rt, s, slot, &due, until)).await;
            asked.unwrap_or(Err(No::Late))
        };
        let asked = tokio::select! {
            r = ask => r,
            _ = cancel.cancelled() => return None,
        };
        slot.late.store(!matches!(asked, Ok(true)), Ordering::Relaxed);
        late = matches!(asked, Err(No::Late));
        note = match asked {
            Ok(_) => None,
            Err(No::Late) => Some(format!("not ready within {} s, so nothing is known yet about errors in the changed files", slot.server.timeout().as_secs())),
            Err(why) => Some(slot.trouble(s, lock(&slot.now).clone().as_deref(), &why.to_string())),
        };
    }
    let mut r = slot.running().map(|c| news(s, slot, &c)).unwrap_or(Report { errors: vec![], more: 0, unsure: false, note: None, late: false, unwell: None });
    r.late = late;
    r.unwell = slot.unwell(s).filter(|w| lock(&slot.unwell).replace(w.clone()).as_ref() != Some(w));
    // Said once, until it works again.
    let mut said = lock(&slot.said);
    r.note = note.clone().filter(|n| said.as_ref() != Some(n));
    if !due.is_empty() {
        *said = note;
    }
    (!r.errors.is_empty() || r.note.is_some() || r.unwell.is_some()).then_some(r)
}

/// Show a server what changed and wait for what it says. True when it was done with everything.
async fn ask(rt: &Runtime, s: &Session, slot: &Slot, due: &[PathBuf], until: Instant) -> Result<bool, No> {
    let c = slot.ensure(rt, s).await.map_err(No::Over)?;
    let can = c.up(until).await?;
    if !c.ready(until).await {
        return Err(c.ended().map_or(No::Late, |e| No::Over(e.why)));
    }
    let _order = c.order.lock().await;
    // First what was wrong before, where that is not known.
    let mut old = vec![];
    for p in due {
        let before = {
            let files = lock(&slot.files);
            let Some(k) = files.get(p).filter(|k| k.known.is_none()) else { continue };
            k.before.clone()
        };
        match (before, c.text(p)) {
            (Some(t), None) => c.sync(&can, p, t, &slot.language(p), false).await,
            (Some(t), Some(open)) if t == open => {}
            (None, Some(open)) if read(p).await.is_some_and(|now| now != open) => {}
            // It has the new text already, as after a question of the agent, and what it says is new.
            _ => continue,
        }
        if can.pull && !c.answered(p) {
            c.pull(&can, p);
        }
        old.push(p.clone());
    }
    let settled = c.settled(&old, until).await;
    for p in &old {
        let mut files = lock(&slot.files);
        let Some(k) = files.get_mut(p) else { continue };
        // One that has nothing to say about a file may say nothing at all. That is tried once.
        k.before = None;
        if settled || c.answered(p) {
            let text = c.text(p).unwrap_or_default();
            // Not what a compiler says besides, which may be about the disk as it is now.
            (k.known, k.partly) = (c.about_text(p).map(|f| marks(&f, &text)), can.pull);
        }
    }
    let moved = to_disk(s, slot, &c, &can, due).await;
    let there: Vec<PathBuf> = due.iter().filter(|p| c.is_open(p)).cloned().collect();
    {
        // What is gone or cannot be read is no file to ask about.
        let mut files = lock(&slot.files);
        due.iter().filter(|p| !there.contains(p)).for_each(|p| _ = files.remove(p));
        there.iter().for_each(|p| _ = files.get_mut(p).map(|k| k.shown = true));
    }
    if can.pull {
        // Another file of the session may be wrong now because of this one.
        let others: Vec<PathBuf> = lock(&slot.files).iter().filter(|(p, k)| k.changed && !moved.is_empty() && c.is_open(p) && !there.contains(p)).map(|(p, _)| p.clone()).collect();
        there.iter().filter(|p| !c.answered(p)).chain(others.iter().take(MAX_CHANGED)).for_each(|p| c.pull(&can, p));
    }
    let settled = c.settled(&there, until).await;
    if !settled && c.ended().is_some() {
        return Err(No::Over(c.ended().map(|e| e.why).unwrap_or_default()));
    }
    match there.iter().all(|p| c.answered(p)) {
        true => Ok(settled),
        false => Err(No::Late),
    }
}

/// The errors in files of the session that were not known yet.
fn news(s: &Session, slot: &Slot, c: &Client) -> Report {
    let mut r = Report { errors: vec![], more: 0, unsure: false, note: None, late: false, unwell: None };
    let Some(encoding) = c.encoding() else { return r };
    let mut files = lock(&slot.files);
    for (p, k) in files.iter_mut().filter(|(_, k)| k.changed) {
        let Some((found, text)) = c.findings(p).filter(|_| (k.shown || !k.due) && c.answered(p)) else {
            k.tries = k.tries.saturating_add(1);
            k.due &= k.tries < MAX_TRIES;
            continue;
        };
        let (own, sure, old) = (c.about_text(p).unwrap_or_default(), c.names_version(p), c.outdated(p));
        let mut known = k.known.clone().unwrap_or_default();
        for f in found.iter().filter(|f| f.severity == 1) {
            let m = mark(f, &text);
            if let Some(i) = known.iter().position(|x| x.same(&m)) {
                known.swap_remove(i);
                continue;
            }
            r.unsure |= k.known.is_none() || !sure || k.partly && !own.contains(f);
            if r.errors.len() >= MAX_ERRORS {
                r.more += 1;
                continue;
            }
            let line = text.lines().nth(f.line as usize).unwrap_or_default();
            r.errors.push(LspDiagnostic {
                path: s.clean(&crate::shared::relative(&s.env.workspace, p).unwrap_or_default()),
                line: f.line.saturating_add(1),
                column: encoding.chars(line, f.column) as u32 + 1,
                code: f.code.as_ref().map(|c| s.clean(c)),
                message: cut(&s.clean(&f.message), MAX_WORDS),
            });
        }
        // What the compiler said about an older text may still hold, and is not new when it says so again.
        known.retain(|m| m.pushed && old.iter().any(|f| f.message == m.message && f.code == m.code));
        known.extend(marks(&found, &text));
        (k.known, k.partly, k.due, k.before) = (Some(known), false, false, None);
    }
    r
}

/// Give the agent what is new. A server can say anything, so it is data (P-8).
fn tell(s: &Session, meta: &EventMeta, slot: &Slot, r: Report) {
    let name = &slot.server.name;
    if let Some(w) = &r.unwell {
        heard(s, slot, None);
        s.queue_passing(format!("[Stewpot: the language server {name} says that something does not work, so it may not find all errors. Its words are below, as data.]"), Provenance::System);
        s.queue_passing(format!("Language server {name}: {w}"), Provenance::Tool);
        let note = Some(format!("it may not find all errors, and says why: {w}"));
        s.emit(EventKind::LspDiagnostics { server: name.clone(), errors: vec![], more: 0, unsure: false, note }, meta.clone());
        if r.errors.is_empty() && r.note.is_none() {
            return;
        }
    }
    match &r.note {
        Some(n) if r.late => s.queue_passing(format!("[Stewpot: the language server {name} says nothing about your last change: {n}]"), Provenance::System),
        // Why it failed is in its own words, and not in Stewpot's.
        Some(n) => {
            heard(s, slot, None);
            s.queue_passing(format!("[Stewpot: the language server {name} says nothing about your last change. Why is below, as data.]"), Provenance::System);
            s.queue_passing(format!("Language server {name}: {n}"), Provenance::Tool);
        }
        None => {}
    }
    if !r.errors.is_empty() {
        let out: Vec<String> = r.errors.iter().map(|e| format!("{}:{}:{}: error{}: {}", e.path, e.line, e.column, e.code.as_ref().map(|c| format!("[{c}]")).unwrap_or_default(), e.message)).collect();
        let more = if r.more > 0 { format!("\n… and {} more", r.more) } else { String::new() };
        let out = format!("{}{more}", out.join("\n"));
        heard(s, slot, None);
        let new = if r.unsure { "errors in files you changed. It is not known whether they were there before, or are about an older text" } else { "new errors after your change" };
        s.queue_passing(format!("[Stewpot: the language server {name} reports {new}. They are below, as data. If more changes are to come that settle them, go on with those.]"), Provenance::System);
        s.queue_passing(format!("Language server {name}:\n{out}"), Provenance::Tool);
    }
    s.emit(EventKind::LspDiagnostics { server: name.clone(), errors: r.errors, more: r.more, unsure: r.unsure, note: r.note }, meta.clone());
}

/// Words of a server enter the context, also those of one that has ended. They can come from hosts that
/// it reached, and from any file of the project: an error in one file can quote another. `known`: the
/// words, when they are lines that Stewpot read, each with its file.
fn heard(s: &Session, slot: &Slot, known: Option<&str>) {
    let c = lock(&slot.now).clone();
    let held = c.as_ref().map(|c| c.around.sandbox.as_ref());
    let (network, reached) = match held {
        None => (&NetworkAccess::None, None),
        Some(Some(b)) => (b.network(), b.reached()),
        // Nothing keeps it from any host.
        Some(None) => (&NetworkAccess::Any, None),
    };
    crate::untrusted::from_server(s, &slot.server.name, network, reached, known);
}

// ------------------------------------------------------------------ for people

/// How long a server that is tried may take to read the project. The first time it builds a lot.
pub const TRY: Duration = Duration::from_secs(180);

/// What trying a server showed.
#[derive(Clone, Debug)]
pub struct Tried {
    /// What it calls itself.
    pub name: String,
    /// What it counts columns in.
    pub encoding: &'static str,
    /// What the tool can use of it.
    pub can: Vec<&'static str>,
    /// How long until it had read the project, or `None` when it was not done after a minute.
    pub ready_ms: Option<u64>,
    /// What it may use, or that it has no sandbox.
    pub reach: String,
    /// What it finds in the file that was named.
    pub found: Option<Vec<String>>,
    /// It said that this is all about the file.
    pub done: bool,
    /// What does not work, by its own word. Then it can find less than there is.
    pub unwell: Option<String>,
}

impl crate::Engine {
    /// Start a server of a folder's configuration as a session there would, and see what it says.
    pub async fn try_lsp_server(&self, workspace: &Path, name: &str, file: Option<&Path>, owner: &str) -> Result<Tried, String> {
        let rt = &self.inner;
        let admin = rt.admin()?;
        let scratch = rt.cfg.scratch_dir.join(crate::ids::new_id("lsp"));
        crate::scratch::ensure(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
        let _gone = crate::checks::Gone(scratch.clone());
        let env = PlanEnv { workspace: crate::paths::normalize(workspace), scratch: crate::paths::normalize(&scratch), shared: Default::default(), home: rt.cfg.home.clone(), project: None };
        let sources = [stewpot_protocol::ConfigSource::User, stewpot_protocol::ConfigSource::Project];
        let mut cfg = crate::config::Loader { data_dir: &rt.cfg.data_dir, admin: &admin, env: &env }.load(&sources);
        if let Some(why) = cfg.broken.as_ref().or(cfg.unsafe_config.as_ref()) {
            return Err(why.clone());
        }
        let (flags, _) = cfg.settle_flags(&cfg.flags.clone());
        let trusted = crate::config::Trust::new(&rt.cfg.data_dir).is_trusted(&env.workspace);
        let Some((server, off)) = list(&cfg, &flags, trusted).into_iter().find(|(s, _)| s.name == name) else {
            return Err(format!("there is no language server {name} here"));
        };
        if let Some(why) = off {
            return Err(why);
        }
        let deny = crate::session::deny_rules(rt, &cfg, &[], &env);
        let profile = crate::session::profile(&cfg, &env, &deny, vec![], &LspTool.spec());
        let mask = crate::masking::Masker::new(rt.cfg.secrets.clone(), cfg.masking.clone(), rt.mask_key);
        let clean = |t: &str| mask.at(stewpot_protocol::MaskPlace::Stored).text(t).into_owned();
        let site = Site { rt, project: env.workspace.clone(), env: &env, copy: None, owner: owner.into(), deny, limits: cfg.command_limits(), idle: Duration::from_secs(600), allow: cfg.sandbox_allow.clone() };
        // As in a session there: the server runs what is in the project (LSP-4).
        let (careful, roots) = (cfg.after_untrusted != AfterUntrusted::Off, vec![crate::untrusted::key(&env.workspace)]);
        let closed = careful && folder_barred(rt, &roots);
        let c = site.start(&server, closed).map_err(|e| clean(&e))?;
        if careful && c.around.open {
            opened(&c, roots.clone());
            if folder_barred(rt, &roots) {
                c.cut(UNTRUSTED, false);
            }
        }
        let had = closed && server.def.sandbox.as_ref().is_some_and(|b| !b.network.is_empty());
        let tried = async {
            let begun = Instant::now();
            let until = begun + TRY;
            let can = c.up(until).await?;
            let ready = c.ready(until).await;
            let ready_ms = ready.then(|| begun.elapsed().as_millis() as u64);
            let (mut found, mut done) = (None, false);
            if let Some(p) = file.map(|f| env.resolve(&f.to_string_lossy())) {
                let inside = p.starts_with(&env.workspace) && !crate::tool::denied(&profile, &p, false);
                let text = if inside { read(&p).await } else { None };
                let Some(text) = text else { return Err(No::Over(format!("{} is no file of the project that it could look at", p.display()))) };
                let _order = c.order.lock().await;
                c.sync(&can, &p, text, &server.def.language.clone().unwrap_or_else(|| text::language(&p)), true).await;
                if can.pull {
                    c.pull(&can, &p);
                }
                // A compiler begins a moment after a file was saved, and nobody is in a hurry here.
                done = ready && c.calm(std::slice::from_ref(&p), Instant::now() + Duration::from_secs(60), Duration::from_secs(2)).await;
                let (f, text) = c.findings(&p).unwrap_or_default();
                found = Some(f.iter().filter(|f| f.severity <= 2).take(50).map(|f| clean(&tool::line_of(f, &text, can.encoding, ""))).collect());
            }
            if let Some(e) = c.ended() {
                return Err(No::Over(e.why));
            }
            let has = [(can.definition, "definition"), (can.references, "references"), (can.hover, "hover"), (can.symbols, "document_symbol"), (can.search, "workspace_symbol"), (true, "diagnostics")];
            Ok(Tried {
                name: clean(&can.name),
                encoding: if can.encoding == Encoding::Utf8 { "utf-8" } else { "utf-16" },
                can: has.iter().filter(|h| h.0).map(|h| h.1).collect(),
                ready_ms,
                reach: c.around.sandbox.as_ref().map_or("It runs outside the sandbox.".into(), |b| b.reach()) + if had { CLOSED } else { "" },
                found,
                done,
                unwell: c.unwell().map(|w| clean(&w)),
            })
        };
        let out = tried.await;
        let words = clean(&c.last_words());
        c.close("it was tried").await;
        out.map_err(|why| {
            let help = c.around.sandbox.as_ref().filter(|b| b.looks_refused(&words)).map(|b| format!("\n{}", b.help_ended(&words)));
            let words = if words.is_empty() { String::new() } else { format!("\n{words}") };
            format!("{}{words}{}", clean(&why.to_string()), help.unwrap_or_default())
        })
    }
}

/// A server that is known, for [`suggest`].
struct Known {
    name: &'static str,
    /// Files that say that a project is of this kind.
    of: &'static [&'static str],
    command: &'static str,
    /// Lines of its entry.
    more: &'static str,
}

const KNOWN: [Known; 5] = [
    Known { name: "rust", of: &["Cargo.toml"], command: "rust-analyzer", more: "extensions = [\".rs\"]\n" },
    Known {
        name: "typescript",
        of: &["tsconfig.json", "jsconfig.json", "package.json"],
        command: "typescript-language-server",
        more: "args = [\"--stdio\"]\nextensions = [\".ts\", \".tsx\", \".mts\", \".cts\", \".js\", \".jsx\", \".mjs\", \".cjs\"]\n",
    },
    Known { name: "python", of: &["pyproject.toml", "setup.py", "requirements.txt", "pyrightconfig.json"], command: "pyright-langserver", more: "args = [\"--stdio\"]\nextensions = [\".py\", \".pyi\"]\n" },
    Known {
        name: "go",
        of: &["go.mod", "go.work"],
        command: "gopls",
        more: "extensions = [\".go\"]\nenv = { GOFLAGS = \"-mod=readonly\", GOPROXY = \"off\" }\n# So that it finds the modules that are loaded already. Write the whole path into env:\n# env.GOMODCACHE = \"/home/you/go/pkg/mod\"\n# sandbox = { read = [\"~/go/pkg/mod\"] }\n",
    },
    Known { name: "clangd", of: &["compile_commands.json", "compile_flags.txt", "CMakeLists.txt", ".clangd"], command: "clangd", more: "extensions = [\".c\", \".h\", \".cc\", \".cpp\", \".cxx\", \".hh\", \".hpp\", \".hxx\"]\n" },
];

/// Servers that fit what a project has, as a piece of configuration, except for files that `has`
/// covers. `None` when nothing is known. Nothing is started, and nothing is loaded.
pub fn suggest(dir: &Path, has: &[Server]) -> Option<String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let there = |program: &str| std::env::split_paths(&path).any(|d| d.is_absolute() && (d.join(program).is_file() || cfg!(windows) && ["exe", "cmd"].iter().any(|e| d.join(format!("{program}.{e}")).is_file())));
    let fits = |k: &&Known| k.of.iter().any(|f| dir.join(f).is_file()) && has.iter().all(|s| s.name != k.name && !s.def.command.ends_with(k.command));
    let one = |k: &Known| {
        let note = if there(k.command) { String::new() } else { format!("# {} is not installed, or not on the PATH. Stewpot does not install it.\n", k.command) };
        format!("{note}[lsp_servers.{}]\ncommand = \"{}\"\n{}", k.name, k.command, k.more)
    };
    let all: Vec<String> = KNOWN.iter().filter(fits).map(one).collect();
    (!all.is_empty()).then(|| all.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toml(text: &str) -> Result<LspToml, String> {
        let t: LspToml = toml::from_str(text).map_err(|e| e.to_string())?;
        t.check().map(|()| t)
    }

    #[test]
    fn mistakes_are_told() {
        let whole = "[x]\ncommand = \"y\"\nextensions = [\".rs\"]\n";
        toml(whole).unwrap();
        toml("idle_timeout = 5\n[x]\nenabled = false").unwrap();
        for bad in ["[x]\nextensions = [\".rs\"]", "[x]\ncommand = \"y\"", "[x]\ncommand = \"y\"\nextensions = [\"rs\"]", "[x]\ncommand = \"y\"\nextensions = [\"*.rs\"]", "[\"a b\"]\nenabled = false"] {
            assert!(toml(bad).is_err(), "{bad}");
        }
        for more in ["diagnostics_timeout = 61", "comand = \"z\"", &format!("settings = {{ a = \"{}\" }}", "x".repeat(MAX_OPTIONS))] {
            assert!(toml(&format!("{whole}{more}")).is_err(), "{}", &more[..20]);
        }
    }

    #[test]
    fn a_project_adds_and_does_not_replace() {
        let one = |command: &str| toml(&format!("[x]\ncommand = \"{command}\"\nextensions = [\".rs\"]\nsandbox = {{ network = [\"*\"] }}\n")).unwrap();
        let mut s = Servers::default();
        assert_eq!(s.add(one("user"), "user", false), []);
        let left_out = s.add(one("project"), "project", true);
        assert!(left_out.iter().any(|l| l.2) && s.each["x"].def.command == "user", "{left_out:?}");
        let mut s = Servers::default();
        let left_out = s.add(one("project"), "project", true);
        assert!(!left_out[0].2 && s.each["x"].def.sandbox.is_none(), "{left_out:?}");
        // It can have servers end sooner, not later.
        s.add(toml("idle_timeout = 99999").unwrap(), "project", true);
        assert_eq!(s.idle(), Duration::from_secs(IDLE));
    }

    #[test]
    fn suggestions_can_be_used_as_they_are() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(suggest(dir.path(), &[]), None);
        for k in &KNOWN {
            std::fs::write(dir.path().join(k.of[0]), "").unwrap();
        }
        let text = suggest(dir.path(), &[]).unwrap();
        let t: toml::Table = text.parse().unwrap();
        let t: LspToml = t["lsp_servers"].clone().try_into().unwrap();
        t.check().unwrap();
        assert_eq!(t.each.len(), KNOWN.len(), "{text}");
        let has: Vec<Server> = t.each.into_iter().filter(|(n, _)| n != "go").map(|(name, def)| Server { name, def, origin: "user".into(), program: None }).collect();
        let rest = suggest(dir.path(), &has).unwrap();
        assert!(rest.contains("gopls") && !rest.contains("rust-analyzer"), "{rest}");
    }

    /// The same mistake in the words of a server and of its compiler is one. Two of one source are two.
    #[test]
    fn a_compiler_says_the_same_in_other_words() {
        let f = |code: Option<&str>, message: &str, pushed| Finding { line: 0, column: 0, severity: 1, code: code.map(Into::into), message: message.into(), pushed };
        let same = |a: &Finding, b: &Finding| mark(a, "x").same(&mark(b, "x"));
        let (own, compiler) = (f(Some("E0308"), "expected i32, found usize", false), f(Some("E0308"), "mismatched types", true));
        assert!(same(&own, &compiler) && same(&compiler, &own));
        assert!(!same(&own, &f(Some("E0308"), "expected u8, found usize", false)) && !same(&own, &f(Some("E0425"), "cannot find", true)));
        assert!(!same(&f(None, "a", false), &f(None, "b", true)));
        assert!(!mark(&own, "x").same(&mark(&compiler, "y")));
    }

    #[test]
    fn an_error_is_known_by_its_line_and_words() {
        let f = |line, message: &str| Finding { line, column: 0, severity: 1, code: None, message: message.into(), pushed: false };
        // One line further down, and the same words.
        assert_eq!(marks(&[f(1, "no x")], "a\nuse x;\n"), marks(&[f(2, "no x")], "a\nb\n  use x;\n"));
        assert_ne!(marks(&[f(0, "no x")], "use x;"), marks(&[f(0, "no x")], "use x::y;"));
    }
}
