//! Local MCP servers and hooks run inside the sandbox too (TOOL-6).
//!
//! An MCP server is a program somebody else wrote, often downloaded when it starts. It gets a home
//! folder of its own, the folder its program is installed in, and what it was given by name: no
//! network, nothing of the user's home. A hook is something the user wrote or approved, so it may do
//! what the agent's own commands may: read, and write in the workspace.
//!
//! What a server or hook may use besides that is a [`SandboxGrant`]. Only the user and the
//! administrator can give one: with the server or hook in their own config, or with
//! `[[sandbox.allow]]` for one that comes from elsewhere. When something is refused, the user is
//! told what, and what to write to allow it.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use stewpot_policy as policy;
use stewpot_protocol::{McpServerSpec, SandboxGrant};

use crate::sandbox::{CommandSpec, NetworkAccess, Refused, ResourceLimits, Sandbox, SandboxError, SandboxProfile};
use crate::wasm::{Folder, Wasm};

/// `[[sandbox.allow]]`: what a server or hook from somewhere else may use.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllowToml {
    /// Where it comes from: `plugin:<name>`, the folder of a project, or `client` for a server that a
    /// client brought. Not needed for a hook with an ID.
    #[serde(default)]
    pub from: String,
    /// The server.
    #[serde(default)]
    pub server: Option<String>,
    /// The hook: its name, or the ID that `stewpot hooks` shows.
    #[serde(default)]
    pub hook: Option<String>,
    /// The setup command of a project, by its name (CPS-3).
    #[serde(default)]
    pub setup: Option<String>,
    /// A tool of a plugin whose manifest has version 2, by the name it has there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// A guardrail of a plugin, by the name in its manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guardrail: Option<String>,
    /// A check of a plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// A language server of a plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lsp_server: Option<String>,
    /// The program of a plugin (PLG-15). There is one, called `main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// Hosts.
    #[serde(default)]
    pub network: Vec<String>,
    /// Files and folders to read.
    #[serde(default)]
    pub read: Vec<String>,
    /// Files and folders to read and change.
    #[serde(default)]
    pub write: Vec<String>,
    /// Outside the sandbox.
    #[serde(default)]
    pub off: bool,
}

impl AllowToml {
    /// What is wrong with it, if anything.
    pub(crate) fn problem(&self) -> Option<&'static str> {
        let plugins = [&self.tool, &self.guardrail, &self.check, &self.lsp_server, &self.program];
        let named = plugins.iter().chain(&[&self.server, &self.hook, &self.setup]).filter(|n| n.is_some()).count();
        match () {
            _ if named != 1 => Some("it must name one of a server, a hook, a setup command, a tool, a guardrail, a check, an lsp_server and a program"),
            _ if plugins.iter().any(|n| n.is_some()) && !self.from.starts_with("plugin:") => Some("it must say which plugin this is from"),
            _ if self.setup.is_some() && self.from.is_empty() => Some("it must say which project the setup command is from"),
            _ if self.setup.is_some() && self.off => Some("a setup command cannot be let out of the sandbox"),
            _ if self.server.is_some() && self.from.is_empty() => Some("it must say where the server comes from"),
            _ => None,
        }
    }

    /// Whether it is about this part of a plugin.
    fn is_for(&self, p: &Part) -> bool {
        let name = match p.what {
            "server" => self.server.as_deref().map(|n| n.strip_prefix(&crate::plugins::server_name(&p.plugin, "")).unwrap_or(n)),
            "hook" => self.hook.as_deref(),
            "guardrail" => self.guardrail.as_deref(),
            "check" => self.check.as_deref(),
            "lsp_server" => self.lsp_server.as_deref(),
            "program" => self.program.as_deref(),
            // What the user gives one stands with it, in `[external_agents]`.
            "external_agent" => None,
            _ => self.tool.as_deref(),
        };
        self.from == Whose::Plugin(p.plugin.clone()).written() && name == Some(&p.name)
    }
}

/// Where a server or hook comes from.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Whose {
    /// The user's or the administrator's config: they wrote its command.
    #[default]
    User,
    /// The config of a project.
    Folder(PathBuf),
    /// An installed plugin.
    Plugin(String),
    /// A client that may bring servers.
    Client,
    /// A hook of another harness, with the ID the user approved.
    Approved(String),
}

impl Whose {
    /// As the origin of what was loaded.
    pub(crate) fn origin(&self) -> String {
        Some(self.written()).filter(|w| !w.is_empty()).unwrap_or_else(|| "other".into())
    }

    fn written(&self) -> String {
        match self {
            Whose::User | Whose::Approved(_) => String::new(),
            Whose::Folder(p) => p.display().to_string(),
            Whose::Plugin(n) => format!("plugin:{n}"),
            Whose::Client => "client".into(),
        }
    }
}

/// An MCP server as loaded.
#[derive(Clone, Debug)]
pub struct Loaded {
    /// The server.
    pub spec: McpServerSpec,
    /// Where it comes from.
    pub from: Whose,
    /// Its own folders inside Stewpot's, and whether it may write there.
    pub own: Vec<(PathBuf, bool)>,
    /// What it says itself that it may use, from a plugin that does.
    pub part: Option<Part>,
    /// The files it was approved with.
    pub seal: Option<Arc<crate::plugins::Seal>>,
}

/// A program of a plugin that says for each what it may use (PLG-6). It gets that, its own folders, and
/// nothing else: not what the agent's commands may, and nothing at all without a sandbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// The plugin.
    pub plugin: String,
    /// `server`, `hook`, `tool`, `guardrail`, `check` or `lsp_server`.
    pub what: &'static str,
    /// Its name in the manifest.
    pub name: String,
    /// The program.
    pub command: String,
    /// What it may use.
    pub grant: SandboxGrant,
    /// Folders of the project in `grant`, which stay when the administrator lets nobody widen the sandbox.
    pub project: Vec<String>,
    /// What the parts of its plugin may change. A link in there says nothing about what the user saw.
    pub shared: Vec<String>,
    /// Keys that Stewpot adds to its requests, as far as it may contact their hosts.
    pub secrets: Vec<crate::credentials::CredentialRule>,
    /// The plugin's folder, and the one it can keep things in.
    pub root: PathBuf,
    /// See `root`.
    pub data: PathBuf,
}

impl Part {
    /// Take away what it says itself that it may use, for an administrator who locked that. Tools, checks and
    /// language servers keep the project, which all of them can use. Returns whether there was anything.
    pub(crate) fn hold(&mut self) -> bool {
        let had = self.grant.clone();
        self.grant.network.clear();
        let near = matches!(self.what, "tool" | "check" | "lsp_server");
        for l in [&mut self.grant.read, &mut self.grant.write] {
            l.retain(|f| near && self.project.contains(f));
        }
        had != self.grant
    }
}

/// The program of a part, besides that: its arguments, and the files it was approved with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    /// What it may use.
    pub part: Part,
    /// Its arguments.
    pub args: Vec<String>,
    /// Looked at each time it starts (PLG-10).
    pub seal: Arc<crate::plugins::Seal>,
}

impl Program {
    /// The program and its arguments.
    pub fn argv(&self) -> Vec<String> {
        std::iter::once(self.part.command.clone()).chain(self.args.iter().cloned()).collect()
    }

    /// The same for people, who see it where otherwise the line for a shell is.
    pub fn shown(&self) -> String {
        self.argv().iter().map(|a| if a.is_empty() || a.contains(char::is_whitespace) { format!("{a:?}") } else { a.clone() }).collect::<Vec<_>>().join(" ")
    }

    /// How it is started now. `closed`: without network and never outside the sandbox, whatever anybody allowed.
    pub(crate) fn run(&self, around: &Around, allow: &[AllowToml], store: Store, closed: bool) -> Result<ServerRun, String> {
        self.seal.check()?;
        if !closed {
            return part(around, allow, &self.part, store);
        }
        let mut p = self.part.clone();
        p.grant.network.clear();
        let allow: Vec<_> = allow.iter().map(|a| AllowToml { network: vec![], off: false, ..a.clone() }).collect();
        part(around, &allow, &p, store)
    }
}

/// The keys of one part. The user typed them in for it, so nobody is asked again.
struct Keys {
    rules: Vec<crate::credentials::CredentialRule>,
    store: Arc<dyn crate::credentials::CredentialStore>,
}

#[async_trait::async_trait]
impl crate::credentials::CredentialGate for Keys {
    fn rules(&self) -> &[crate::credentials::CredentialRule] {
        &self.rules
    }
    async fn open(&self, id: &str, _: crate::credentials::CredentialUse) -> Result<crate::credentials::CredentialValue, String> {
        self.store.value(id).ok_or_else(|| "this key was removed".into())
    }
    fn waited(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}

type Store<'a> = Option<&'a Arc<dyn crate::credentials::CredentialStore>>;

/// How to start a [`Part`]. The error says why it cannot be.
pub(crate) fn part(around: &Around, allow: &[AllowToml], p: &Part, store: Store) -> Result<ServerRun, String> {
    let from = Whose::Plugin(p.plugin.clone());
    let place = from.written();
    let mut grant = p.grant.clone();
    for a in allow.iter().filter(|a| a.is_for(p)) {
        grant.network.extend(a.network.iter().cloned());
        grant.read.extend(a.read.iter().cloned());
        grant.write.extend(a.write.iter().cloned());
        grant.off |= a.off;
    }
    if crate::wasm::is(&p.command) {
        (grant.off, grant.network) = (false, vec![]);
    }
    let mut shared = p.shared.clone();
    shared.extend(allow.iter().filter(|a| a.from == place).flat_map(|a| a.write.iter().cloned()));
    let mut secrets = p.secrets.clone();
    secrets.iter_mut().for_each(|r| r.hosts.retain(|(h, _)| crate::plugins::host_within(h, &grant.network)));
    secrets.retain(|r| !r.hosts.is_empty());
    let setting = format!("[[sandbox.allow]]\nfrom = {}\n{} = {}", quoted(&place), p.what, quoted(&p.name));
    if !grant.off && !crate::wasm::is(&p.command) && outside(&grant, around) {
        return Err(format!("programs of a plugin only run in a sandbox, and there is none here. To run this one without, if you trust it with everything you can do, write in config.toml:\n\n{setting}\noff = true"));
    }
    let called = match p.what {
        "server" => crate::plugins::server_name(&p.plugin, &p.name),
        // Those of two projects do not meet in one folder.
        "lsp_server" => format!("lsp_{}_{}_{}", p.plugin, p.name, crate::ids::sha256_hex(around.workspace.display().to_string().as_bytes())),
        what => format!("{what}_{}_{}", p.plugin, p.name),
    };
    let near = [&grant.read, &grant.write].iter().any(|l| l.iter().any(|f| Path::new(f) == around.workspace));
    let spec = McpServerSpec {
        name: called,
        command: Some(p.command.clone()),
        args: vec![],
        env: Default::default(),
        url: None,
        cwd: None,
        headers: Default::default(),
        enabled_tools: vec![],
        trust: "untrusted".into(),
        instance: "shared".into(),
        skills: false,
        sandbox: None,
    };
    let own = vec![(p.root.clone(), false), (p.data.clone(), true)];
    let mut run = confined(around, grant, &Loaded { spec, from, own, part: None, seal: None }, Some(&shared));
    if let Some(c) = &mut run.sandbox {
        c.setting = setting;
        c.what = p.what;
        c.vars = vec![("PLUGIN_ROOT", p.root.clone()), ("PLUGIN_DATA", p.data.clone())];
        if near && p.what != "server" {
            // Where it may be, it starts there, as the agent's commands do.
            c.cwd = None;
        }
        if let Some(store) = store.filter(|_| !secrets.is_empty()) {
            c.profile.credentials = Some(crate::credentials::CredentialAccess::new(Arc::new(Keys { rules: secrets, store: store.clone() })));
        }
    }
    Ok(run)
}

/// How a tool of a plugin that says what it may use starts its program.
#[derive(Clone, Debug)]
pub enum PartRun {
    /// In its own sandbox.
    Inside(Box<Confined>),
    /// Without any, as the user wrote it. With these variables.
    Outside(Vec<(String, String)>),
}

impl Part {
    /// Its folders, as its programs know them.
    pub(crate) fn vars(&self) -> Vec<(String, String)> {
        crate::plugins::OWN_VARS.iter().zip([&self.root, &self.data]).map(|(k, v)| (k.to_string(), v.display().to_string())).collect()
    }
}

/// How to start any server on this computer, also one of a plugin that says itself what it may use.
pub fn any_server(around: &Around, allow: &[AllowToml], s: &Loaded, store: Store) -> Result<ServerRun, String> {
    let Some(p) = &s.part else { return Ok(server(around, allow, s)) };
    let mut p = p.clone();
    let ws = around.workspace.display().to_string();
    p.grant.read.iter_mut().chain(&mut p.grant.write).for_each(|f| *f = f.replace("${workspace}", &ws));
    let mut run = part(around, allow, &p, store)?;
    // Of one call, as for the others.
    run.limits.cpu_secs = around.limits.cpu_secs;
    Ok(ServerRun { seal: s.seal.clone(), ..run })
}

/// A key of a plugin that Stewpot adds to its own requests to a server that is elsewhere. It is read for each
/// request, so that taking it away ends its use at once.
#[derive(Clone)]
pub struct Signed {
    header: String,
    id: String,
    store: Arc<dyn crate::credentials::CredentialStore>,
}

impl std::fmt::Debug for Signed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Signed").field("header", &self.header).field("id", &self.id).finish_non_exhaustive()
    }
}

impl Signed {
    /// The one that is kept as `id` in `store`, sent as `header`.
    pub fn new(header: &str, id: &str, store: Arc<dyn crate::credentials::CredentialStore>) -> Self {
        Signed { header: header.into(), id: id.into(), store }
    }

    /// The name of the header.
    pub fn header(&self) -> &str {
        &self.header
    }

    /// What it holds, and what to take out of answers. `None` once the user took the key away.
    pub fn value(&self) -> Option<crate::credentials::CredentialValue> {
        self.store.value(&self.id)
    }
}

/// The plugin's key for the requests to a server that is elsewhere, if it goes there.
pub(crate) fn signed(url: &str, p: &Part, store: Store) -> Option<Signed> {
    // As the request will have it: `x\..\..\y` leads elsewhere too, and does not look like it.
    let at = url::Url::parse(url).ok().filter(|u| u.scheme() == "https")?;
    let host = crate::credentials::check_host(&at.host_str().map(|h| at.port().map_or(h.to_string(), |p| format!("{h}:{p}")))?, true).ok()?;
    let path = at.path();
    let below = |r: &crate::credentials::CredentialRule| r.path.as_deref().is_none_or(|p| path.strip_prefix(p.trim_end_matches('/')).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')) && !path.contains(['%', ';']));
    let all = |r: &crate::credentials::CredentialRule| r.methods.is_empty() || ["GET", "POST", "DELETE"].iter().all(|m| r.methods.iter().any(|x| x == m));
    let r = p.secrets.iter().find(|r| r.hosts.contains(&host) && below(r) && all(r))?;
    Some(Signed::new(&r.header, &r.id, store?.clone()))
}

/// Add what `[[sandbox.allow]]` gives to `own`, which came with the server or hook.
pub(crate) fn granted(allow: &[AllowToml], from: &Whose, server: Option<&str>, hook: Option<&str>, own: Option<&SandboxGrant>) -> SandboxGrant {
    let mut g = own.cloned().unwrap_or_default();
    let place = from.written();
    for a in allow {
        let named = match (server, hook, from) {
            (_, _, Whose::User) => false,
            // The ID covers the content of the hook, so it says enough.
            (None, Some(_), Whose::Approved(id)) => a.hook.as_deref().is_some_and(|h| h.len() >= 12 && id.starts_with(h)),
            // A plugin's server may also be named as the plugin does.
            (Some(s), _, _) => a.from == place && a.server.as_deref().is_some_and(|n| n == s || matches!(from, Whose::Plugin(p) if crate::plugins::server_name(p, n) == s)),
            (None, Some(h), _) => a.from == place && !h.is_empty() && a.hook.as_deref() == Some(h),
            (None, None, _) => false,
        };
        if named {
            g.network.extend(a.network.iter().cloned());
            g.read.extend(a.read.iter().cloned());
            g.write.extend(a.write.iter().cloned());
            g.off |= a.off;
        }
    }
    g
}

/// What of a session decides how its servers and hooks run.
pub struct Around<'a> {
    /// The backend.
    pub sandbox: &'a Arc<dyn Sandbox>,
    /// The user's home.
    pub home: &'a Path,
    /// Stewpot's own folder.
    pub data_dir: &'a Path,
    /// Whose session it is.
    pub owner: &'a str,
    /// The session's folder, whose files a project controls.
    pub workspace: &'a Path,
    /// Its deny rules.
    pub deny: &'a [policy::Rule],
    /// What one command may use.
    pub limits: ResourceLimits,
}

/// How a server or hook is started inside the sandbox.
#[derive(Clone)]
pub struct Confined {
    backend: Arc<dyn Sandbox>,
    pub(crate) profile: SandboxProfile,
    /// Its home, made when it starts. `None`: that of the user.
    home: Option<PathBuf>,
    cwd: Option<PathBuf>,
    /// What to write in the config to give it more, up to the values.
    setting: String,
    what: &'static str,
    /// Variables that it gets besides, unless its own say otherwise.
    vars: Vec<(&'static str, PathBuf)>,
    /// Links to make in its home, and where they lead.
    links: Vec<(PathBuf, PathBuf)>,
    /// What the server names itself, is there, and stays closed.
    closed: Vec<PathBuf>,
    /// Given by the user, but a link that others control leads elsewhere.
    astray: Vec<String>,
    /// It is WebAssembly.
    wasm: Option<Wasm>,
}

/// What an external agent needs besides what its entry in the config says.
#[derive(Default)]
pub(crate) struct AgentNeeds {
    /// Programs that it starts in its turn, which the user named.
    pub programs: Vec<String>,
    /// Further variables for its folder for temporary files.
    pub tmp_env: &'static [&'static str],
    /// Folders to read.
    pub read: Vec<PathBuf>,
}

/// What the build tools of Rust read in the user's home: compilers, and packages that were loaded. Not
/// `~/.cargo` itself, which has sign-ins to package registries.
const RUST: [&str; 4] = [".rustup/toolchains", ".rustup/settings.toml", ".cargo/registry", ".cargo/git"];

impl std::fmt::Debug for Confined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Confined").field("profile", &self.profile).field("home", &self.home).finish_non_exhaustive()
    }
}

/// How an MCP server on this computer is started.
#[derive(Clone, Debug, Default)]
pub struct ServerRun {
    /// The sandbox, unless the user turned it off or there is none.
    pub sandbox: Option<Confined>,
    /// Memory and processes. A server runs for hours, so its processor time is only limited for each call, and not for others.
    pub limits: ResourceLimits,
    /// The files it was approved with, which are looked at each time it starts (PLG-10).
    pub seal: Option<Arc<crate::plugins::Seal>>,
    /// A plugin's key for a server that is elsewhere.
    pub signed: Option<Signed>,
}

impl ServerRun {
    /// Text that differs between two that may do different things, so that they share no process.
    pub fn key(&self) -> String {
        // An update of its plugin starts a new one too.
        let l = (self.limits.memory_bytes, self.limits.cpu_secs, self.limits.processes, self.seal.as_ref().map(|s| s.hash()), &self.signed);
        match &self.sandbox {
            Some(c) => format!("{:?} {:?} {:?} {l:?}", SandboxProfile { refused: None, ..c.profile.clone() }, c.home, c.cwd),
            None => format!("{l:?}"),
        }
    }
}

/// Denied paths that a sandbox can enforce, and whether each is one of Stewpot's defaults for
/// folders with credentials, which a grant by name opens.
fn denied(rules: &[policy::Rule]) -> Vec<(PathBuf, bool)> {
    let own = |id: &str| id == "default.stewpot" || id.starts_with("default.state");
    rules
        .iter()
        .filter(|r| crate::copies::guards(r).is_none())
        .filter_map(|r| match &r.matcher {
            policy::Matcher::Path(p) | policy::Matcher::Read(p) | policy::Matcher::Write(p) => match p {
                policy::PathPattern::Under(d) | policy::PathPattern::Exact(d) => {
                    Some((PathBuf::from(d), r.layer == policy::Layer::System && r.id.starts_with("default.") && !own(&r.id)))
                }
                // In `Denied`, with the hosts.
                policy::PathPattern::Glob(_) => None,
            },
            _ => None,
        })
        .collect()
}

/// A path from a grant.
fn place(written: &str, home: &Path) -> Option<PathBuf> {
    let p = match written {
        "~" => home.to_path_buf(),
        w => match w.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(w),
        },
    };
    p.is_absolute().then_some(p)
}

/// The user's home, or a folder that holds it. A program found there must not open all of it.
fn too_wide(p: &Path, home: &Path) -> bool {
    p.parent().is_none() || home.starts_with(p) || p == home.join(".local") || p == home.join(".config")
}

/// Whether a path that was shown to the user really is all of the home folder, or a place that is closed by
/// default such as `~/.ssh`, and did not look like it.
fn hides(shown: &Path, real: &Path, home: &Path, closed: &[(PathBuf, bool)]) -> bool {
    let both = |p: &Path| [Some(p.to_path_buf()), Some(crate::paths::normalize(p)), std::fs::canonicalize(p).ok()].into_iter().flatten().collect::<Vec<_>>();
    let wide = |p: &Path| both(home).iter().any(|h| too_wide(p, h));
    // As it was written: where its links lead is what the user did not see.
    let shut = |p: &Path| closed.iter().any(|(d, default)| *default && both(d).iter().any(|d| p.starts_with(d)));
    wide(real) && !wide(shown) || shut(real) && !shut(shown)
}

/// The first file of this name in the folders of a `PATH`.
pub(crate) fn on_path(program: &str, path: &str) -> Option<PathBuf> {
    std::env::split_paths(path).filter(|d| d.is_absolute()).map(|d| d.join(program)).find(|c| c.is_file())
}

/// Folders whose files somebody other than the user controls: a project, a plugin, what a server may
/// write. A link or a `#!` line in them says nothing about what the user wants to open.
struct Ground {
    home: PathBuf,
    theirs: Vec<PathBuf>,
    /// The paths of a grant are what somebody else wrote and the user only read.
    strict: bool,
}

impl Ground {
    fn new(home: &Path, theirs: impl IntoIterator<Item = PathBuf>) -> Self {
        Ground { home: crate::paths::normalize(home), theirs: theirs.into_iter().map(|p| crate::paths::normalize(&p)).collect(), strict: false }
    }

    fn holding(&self, p: &Path) -> impl Iterator<Item = &PathBuf> {
        let p = p.to_path_buf();
        self.theirs.iter().filter(move |t| p != **t && p.starts_with(t))
    }

    /// Where a path really leads. `None` if a link that others control takes it out of their folder.
    fn real(&self, p: &Path) -> Option<PathBuf> {
        let mut todo: Vec<std::ffi::OsString> = parts(p);
        let (mut at, mut bounds, mut links) = (root(p), vec![], 0);
        while let Some(part) = todo.pop() {
            if part == ".." {
                at.pop();
                continue;
            }
            let next = at.join(&part);
            match std::fs::read_link(&next) {
                Ok(to) => {
                    links += 1;
                    if links > 40 {
                        return None;
                    }
                    bounds.extend(self.holding(&next).cloned());
                    if to.is_absolute() {
                        at = root(&to);
                    }
                    todo.extend(parts(&to));
                }
                Err(_) => at = next,
            }
        }
        // As the system spells it, where capitals do not matter.
        let at = crate::paths::normalize(&at);
        bounds.iter().all(|b| at.starts_with(b)).then_some(at)
    }

    /// What belongs to a program that is really at `file`: next to it, and in `x` for `x/bin/file`.
    fn around(&self, file: &Path) -> BTreeSet<PathBuf> {
        let mut out = BTreeSet::new();
        let Some(dir) = file.parent() else { return out };
        out.insert(if too_wide(dir, &self.home) { file.to_path_buf() } else { dir.to_path_buf() });
        if let Some(x) = dir.parent().filter(|x| dir.file_name().is_some_and(|n| n == "bin" || n == "sbin") && !too_wide(x, &self.home)) {
            // Not all of it: it can hold other things, as `~/.cargo` does.
            let go = ["src", "pkg"].iter().filter(|_| x.join("pkg/tool").is_dir());
            out.extend(INSTALLED.iter().chain(go).map(|n| x.join(n)).filter(|p| p.exists()).filter_map(|p| self.real(&p)));
        }
        // What npm installs is a script deep in its package, which needs its neighbours.
        out.extend(file.ancestors().filter(|a| a.file_name().is_some_and(|n| n == "node_modules")).last().map(Path::to_path_buf));
        out.retain(|p| self.holding(file).all(|t| p.starts_with(t)));
        out
    }
}

/// A tool that somebody made of a command, and where it runs.
pub(crate) struct Made<'a> {
    /// The program and what stands in its definition after it.
    pub command: &'a [String],
    /// The user or the administrator wrote it.
    pub mine: bool,
    /// The project did.
    pub projects: bool,
    pub cwd: &'a Path,
}

/// The folder a session works in, and when that is a copy also the project it is of: what is a link in one is in both.
fn projects(env: &crate::tool::PlanEnv) -> impl Iterator<Item = PathBuf> {
    [env.workspace.clone()].into_iter().chain(env.project.clone())
}

/// Where a tool made of a command can write: each place as it is written, and where that is. An error if a link that
/// the agent or the project can make leads out of a folder of theirs.
pub(crate) fn writes(env: &crate::tool::PlanEnv, opened: &[PathBuf], scopes: &[String]) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    // What begins nowhere opens nothing for writing.
    let named: Vec<_> = scopes.iter().filter_map(|s| match crate::tool::named_by(s, env) {
        Ok(crate::tool::Named::At(p)) => Some((s, p)),
        _ => None,
    }).collect();
    let own = named.iter().map(|(_, p)| p.clone());
    let ground = Ground::new(&env.home, projects(env).chain(env.scratchpads()).chain(opened.iter().cloned()).chain(own));
    named.into_iter().map(|(s, p)| ground.real(&p).map(|real| (p, real)).ok_or_else(|| leads_out(s))).collect()
}

/// Of the folders that the user opened, where each is, without those that a link leads out of a place where others write.
pub(crate) fn not_led_away<'a>(env: &crate::tool::PlanEnv, opened: Vec<PathBuf>, tools: impl Iterator<Item = &'a String>) -> Vec<PathBuf> {
    // A pattern opens nothing for writing.
    let tools = tools.filter(|s| !s.contains(['*', '?'])).filter_map(|s| match crate::tool::named_by(s, env) {
        Ok(crate::tool::Named::At(p)) => Some(p),
        _ => None,
    });
    let ground = Ground::new(&env.home, projects(env).chain(env.scratchpads()).chain(opened.iter().cloned()).chain(tools));
    opened.iter().filter_map(|p| ground.real(p)).collect()
}

/// What a sandbox opens for a call of a tool made of a command, found out just before it starts.
pub(crate) fn narrow(profile: &mut SandboxProfile, env: &crate::tool::PlanEnv, opened: &[PathBuf], decl: &stewpot_protocol::CapabilityDecl, made: &Made) -> Result<(), String> {
    let written = writes(env, opened, &decl.fs_write)?;
    settle(&mut profile.write_roots, &written, &env.scratchpads(), &decl.fs_write)?;
    profile.fixed = written.iter().map(|w| w.1.clone()).collect();
    if !decl.fs_read.is_empty() {
        if let Some(r) = reads(env, opened, decl, &written, made)? {
            profile.read_roots = r.open;
            profile.fixed.extend(r.fixed);
        }
    }
    Ok(())
}

/// What a tool with `fs_read` can open.
#[derive(Debug, PartialEq)]
pub(crate) struct Reads {
    open: Vec<PathBuf>,
    /// Those of them that were followed to where they lead, which must still be there when the program starts.
    fixed: Vec<PathBuf>,
}

/// Have the sandbox open the places that [`writes`] found just now. An error if the policy was asked about another one:
/// somebody put a link there since.
pub(crate) fn settle(roots: &mut [PathBuf], written: &[(PathBuf, PathBuf)], pads: &[PathBuf], scopes: &[String]) -> Result<(), String> {
    let everything = scopes.iter().any(|s| s == "/" || s == "*");
    for w in roots {
        match written.iter().find(|(p, real)| p == w || crate::paths::normalize(real) == *w) {
            Some((_, real)) => *w = real.clone(),
            None if everything || pads.contains(w) => {}
            None => return Err(format!("{} leads somewhere else than when the call was allowed, so nothing was run", w.display())),
        }
    }
    Ok(())
}

fn leads_out(scope: &str) -> String {
    format!("{scope} is a link, or behind one, that leads to another place; name that place itself")
}

/// The files that a tool with `fs_read` can open (SBX-4): what it names there and in `fs_write`, its program with what
/// belongs to it, and what the system has. `None`: it asks for everything that no rule closes.
pub(crate) fn reads(env: &crate::tool::PlanEnv, opened: &[PathBuf], decl: &stewpot_protocol::CapabilityDecl, written: &[(PathBuf, PathBuf)], t: &Made) -> Result<Option<Reads>, String> {
    let own: Vec<PathBuf> = t.projects.then(|| crate::paths::normalize(&env.workspace)).into_iter().collect();
    // Others can write in all of these, so a link there opens nothing that is elsewhere.
    let theirs = || projects(env).chain(env.scratchpads());
    let ground = Ground::new(&env.home, theirs().chain(opened.iter().cloned()).chain(written.iter().map(|w| w.1.clone())));
    let mut asked: Vec<PathBuf> = written.iter().map(|w| w.1.clone()).collect();
    for s in &decl.fs_read {
        match crate::tool::named_by(s, env)? {
            crate::tool::Named::All => return Ok(None),
            crate::tool::Named::Nothing => {}
            crate::tool::Named::At(p) => asked.push(ground.real(&p).ok_or_else(|| leads_out(s))?),
        }
    }
    if decl.fs_write.iter().any(|s| s == "/" || s == "*") {
        return Ok(None);
    }
    let mut fixed = asked.clone();
    if decl.fs_read.iter().chain(&decl.fs_write).any(|s| s == "scratch") {
        asked.extend(env.shared.joined.iter().map(|s| s.1.clone()));
    }
    // Most programs fail in odd ways in a folder that they cannot read.
    if !asked.iter().any(|p| t.cwd.starts_with(p)) {
        return Err(format!("it starts in {}, which its fs_read does not name; name it there, or set cwd", t.cwd.display()));
    }
    // Its temporary files. This is also why the list is never empty, which would open everything.
    let temp = env.scratch.join("tmp");
    let temp = ground.real(&temp).ok_or_else(|| leads_out("the folder for temporary files"))?;
    fixed.push(temp.clone());
    let mut open = BTreeSet::from([temp]);
    if asked.iter().any(|p| env.workspace.starts_with(p)) {
        // Of a working tree, the repository is somewhere else, and a copy has the older objects where it is from.
        open.extend(crate::copies::git::place(&env.workspace).map(|(_, common)| common));
        open.extend(env.project.as_deref().and_then(crate::copies::git::lent));
    }
    open.extend(asked);
    let path = std::env::var("PATH").unwrap_or_default();
    let folders = std::env::split_paths(&path).filter(|d| d.is_absolute()).filter_map(|d| ground.real(&d));
    open.extend(folders.filter(|d| d.exists() && !too_wide(d, &ground.home)));
    if let Some(c) = t.command.first() {
        let file = ground.real(&t.cwd.join(c)).filter(|f| f.is_file());
        // A program that lies in the project does not open the project, only the folder it is in if that is another one.
        let fits = |p: &PathBuf| theirs().all(|t| !t.starts_with(p) && (!p.starts_with(&t) || file.as_ref().is_some_and(|f| f.starts_with(p))));
        open.extend(installed(c, t.mine, &path, t.cwd, &own, &ground).open.into_iter().filter(fits));
        let file = file.filter(|_| t.mine || t.projects);
        fixed.extend(file.clone());
        open.extend(file);
    }
    if t.mine {
        for a in t.command.iter().skip(1) {
            // Of the project, the file alone and not all that is around it.
            let file = ground.real(value(a)).filter(|f| value(a).is_absolute() && f.is_file() && theirs().any(|t| f.starts_with(t)));
            let it = file.or_else(|| named(a, &ground));
            fixed.extend(it.clone());
            open.extend(it);
        }
    }
    if cfg!(target_os = "linux") {
        // Often a link to a place that is not shown otherwise.
        open.extend(std::fs::canonicalize("/etc/resolv.conf"));
    }
    Ok(Some(Reads { open: open.into_iter().collect(), fixed }))
}

/// What a program's folder holds beside `bin`.
const INSTALLED: &[&str] = &[
    "bin", "sbin", "lib", "lib32", "lib64", "libexec", "share", "include", "etc", "ssl", "conf", "jmods", "modules", "Frameworks", "Resources", "pyvenv.cfg",
    "VERSION", "go.env", "release",
];

/// Where a path begins, on Windows with its drive.
fn root(p: &Path) -> PathBuf {
    let r: PathBuf = p.components().take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir)).collect();
    if r.has_root() { r } else { "/".into() }
}

/// The parts of a path, the last one first.
fn parts(p: &Path) -> Vec<std::ffi::OsString> {
    let mut v: Vec<_> = p
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_os_string()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        })
        .collect();
    v.reverse();
    v
}

/// What has to be readable for a program to start.
#[derive(Default)]
struct Found {
    open: BTreeSet<PathBuf>,
    /// Named by somebody other than the user, outside their own folders.
    closed: BTreeSet<PathBuf>,
}

/// Where a program and what belongs to it is installed, also what links lead to and the interpreter a
/// script names.
///
/// `mine`: the user or the administrator wrote it. From others only a bare name counts, looked up in
/// `path`, which must be Stewpot's own or the user's. `own`: folders that it may read anyway.
fn installed(program: &str, mine: bool, path: &str, cwd: &Path, own: &[PathBuf], ground: &Ground) -> Found {
    let mut out = Found::default();
    // Beside the text: the folders of whoever wrote it.
    let mut todo = vec![(program.to_string(), mine, own.to_vec())];
    let mut seen = 0;
    while let Some((p, mine, own)) = todo.pop() {
        seen += 1;
        if seen > 16 {
            break;
        }
        let named = Path::new(&p);
        let bare = named.components().count() == 1 && !p.contains('/');
        let (file, mine) = match bare {
            true => match on_path(&p, path) {
                Some(f) => (f, true),
                None => continue,
            },
            false => (cwd.join(named), mine),
        };
        // The folder it is in, without following the file itself, which may be a link.
        let (Some(dir), Some(name)) = (file.parent(), file.file_name()) else { continue };
        let in_own = |f: &Path| own.iter().any(|o| f.starts_with(o));
        let at = match ground.real(dir) {
            Some(d) if mine || in_own(&d.join(name)) => d.join(name),
            _ => {
                out.closed.extend(std::fs::canonicalize(&file).ok().filter(|f| f.is_file()).map(|f| ground.around(&f)).unwrap_or_default());
                // `x/bin/python3` is mostly the one that is installed here anyway.
                todo.extend(name.to_str().map(|n| (n.to_string(), false, vec![])));
                continue;
            }
        };
        if !at.is_file() {
            continue;
        }
        out.open.extend(ground.around(&at));
        // From here on, the text is in a file. Whose is that?
        let holders: Vec<PathBuf> = ground.holding(&at).cloned().collect();
        let mine = mine && holders.is_empty();
        if let Ok(to) = std::fs::read_link(&at) {
            todo.push((at.with_file_name("").join(to).display().to_string(), mine, holders));
        } else if let Some(line) = first_line(&at) {
            // `#!/usr/bin/env -S node --flag`, or `#!/path/to/python`.
            let words: Vec<&str> = line.split_whitespace().collect();
            let env = words.first().is_some_and(|w| w.ends_with("/env"));
            todo.extend(words.iter().skip(usize::from(env)).find(|w| !w.starts_with('-') && !w.contains('=')).map(|w| (w.to_string(), mine, holders)));
        }
    }
    out
}

fn first_line(file: &Path) -> Option<String> {
    use std::io::Read;
    let mut b = [0u8; 256];
    let n = std::fs::File::open(file).ok()?.read(&mut b).ok()?;
    let text = b[..n].strip_prefix(b"#!")?;
    Some(String::from_utf8_lossy(text.split(|c| *c == b'\n').next()?).into_owned())
}

/// The path in an argument, which can stand behind an option as in `--config=/a/b`.
fn value(arg: &str) -> &Path {
    Path::new(arg.split_once('=').filter(|(k, _)| k.starts_with('-')).map_or(arg, |(_, v)| v))
}

/// What a path among the arguments of the user's own server opens for reading: a folder, or a file
/// with the project around it, as `node ~/x/dist/index.js` needs `~/x/node_modules`.
fn named(arg: &str, ground: &Ground) -> Option<PathBuf> {
    let p = value(arg);
    let p = ground.real(p.is_absolute().then_some(p)?).filter(|p| p.exists())?;
    if p.is_dir() {
        return Some(p);
    }
    let project = |d: &&Path| ["package.json", "pyproject.toml", "go.mod", "Cargo.toml", ".git"].iter().any(|m| d.join(m).exists());
    let fits = |d: &&Path| !too_wide(d, &ground.home) && ground.holding(&p).all(|t| d.starts_with(t));
    let around = p.ancestors().skip(1).take_while(fits).find(project);
    Some(around.or(p.parent().filter(fits)).unwrap_or(&p).to_path_buf())
}

/// Replace `${workspace}` and `${cwd}`. A server that uses them is started for each session (MCP-28).
pub(crate) fn for_session(spec: &mut McpServerSpec, workspace: &Path) {
    let ws = workspace.display().to_string();
    let mut used = false;
    let mut fill = |s: &mut String| {
        for k in ["${workspace}", "${cwd}"] {
            if s.contains(k) {
                *s = s.replace(k, &ws);
                used = true;
            }
        }
    };
    spec.command.iter_mut().chain(&mut spec.cwd).chain(&mut spec.url).chain(&mut spec.args).chain(spec.env.values_mut()).for_each(&mut fill);
    if let Some(g) = &mut spec.sandbox {
        g.read.iter_mut().chain(&mut g.write).for_each(&mut fill);
    }
    if used {
        spec.instance = "per_session".into();
    }
}

/// The folder of a server. Of its own, so that servers cannot change each other's downloads. What it
/// is called and where it is from decide which: the next version finds its files again.
pub(crate) fn own_home(data_dir: &Path, owner: &str, from: &Whose, name: &str) -> PathBuf {
    let id = crate::ids::sha256_hex(format!("{owner}\0{}\0{name}", from.written()).as_bytes());
    let label: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || "-_".contains(*c)).take(30).collect();
    let all = crate::paths::normalize(data_dir).join("servers");
    let all = match from {
        Whose::Plugin(p) => crate::plugins::install_id(data_dir, p).map_or(all, |id| plugin_homes(data_dir, p).join(id)),
        _ => all,
    };
    all.join(format!("{label}-{}", &id[..12]))
}

/// The homes of a plugin's programs, together, so that they go with it. No other folder there has a dot, and
/// what ends in `.gone` is removed.
pub(crate) fn plugin_homes(data_dir: &Path, plugin: &str) -> PathBuf {
    crate::paths::normalize(data_dir).join("servers").join(format!("plugin.{plugin}.homes"))
}

/// Whether `p` is in one of the folders, as written or where links lead.
pub(crate) fn inside(p: &Path, folders: &[PathBuf]) -> bool {
    let both = |p: &Path| [Some(crate::paths::normalize(p)), std::fs::canonicalize(p).ok()].into_iter().flatten().collect::<Vec<_>>();
    let folders: Vec<PathBuf> = folders.iter().flat_map(|t| both(t)).collect();
    both(p).iter().any(|p| folders.iter().any(|t| p.starts_with(t)))
}

/// A `PATH`, that of Stewpot if none is given, without what is in `theirs` and without folders that
/// are not written out, which would be looked for in the working folder.
pub(crate) fn path_without(path: Option<&String>, theirs: &[PathBuf]) -> Result<String, String> {
    let path = path.cloned().or_else(|| std::env::var("PATH").ok()).unwrap_or_default();
    let mut kept: Vec<PathBuf> = std::env::split_paths(&path).filter(|d| d.is_absolute() && !inside(d, theirs)).collect();
    if kept.is_empty() {
        // An empty one would mean the working folder.
        kept = vec!["/usr/bin".into(), "/bin".into()];
    }
    Ok(std::env::join_paths(kept).map_err(|e| e.to_string())?.to_string_lossy().into_owned())
}

/// See to it that an approved server is the program that is installed on this computer, and not one
/// that a project, a plugin or the agent put there (NET-4): those folders are not on its `PATH`, and it
/// starts in one of its own. In a project, `npx` would take what is in `node_modules`.
pub(crate) fn approved(around: &Around, scratchpads: &[PathBuf], server: &mut Loaded) -> Result<(), String> {
    let Some(command) = server.spec.command.clone() else { return Ok(()) };
    let mut theirs = [&[around.workspace.to_path_buf()], scratchpads].concat();
    theirs.extend(server.own.iter().map(|o| o.0.clone()));
    if let Whose::Folder(f) = &server.from {
        theirs.push(f.clone());
    }
    if Path::new(&command).is_absolute() && inside(Path::new(&command), &theirs) {
        return Err("the administrator of this computer did not approve this server: its program is in the project, or came with a plugin".into());
    }
    let path = path_without(server.spec.env.get("PATH"), &theirs)?;
    server.spec.env.insert("PATH".into(), path);
    let own = own_home(around.data_dir, around.owner, &server.from, &server.spec.name);
    make_private(&own).map_err(|e| format!("{}: {e}", own.display()))?;
    server.spec.cwd = Some(own.display().to_string());
    Ok(())
}

/// How to start `server`, a program on this computer. Its processor time is for one call.
pub fn server(around: &Around, allow: &[AllowToml], server: &Loaded) -> ServerRun {
    let mut run = confined(around, granted(allow, &server.from, Some(&server.spec.name), None, server.spec.sandbox.as_ref()), server, None);
    run.limits.cpu_secs = around.limits.cpu_secs;
    run
}

/// `shared`: for a part of a plugin, see [`Part::shared`].
fn confined(around: &Around, mut grant: SandboxGrant, server: &Loaded, shared: Option<&[String]>) -> ServerRun {
    let (spec, from) = (&server.spec, &server.from);
    let is_wasm = spec.command.as_deref().is_some_and(crate::wasm::is);
    if is_wasm {
        (grant.off, grant.network) = (false, vec![]);
    }
    let (limits, seal) = (ResourceLimits { cpu_secs: None, ..around.limits.clone() }, server.seal.clone());
    if !is_wasm && outside(&grant, around) {
        return ServerRun { sandbox: None, limits, seal, signed: None };
    }
    // Only what the user or the administrator wrote opens anything. A client that may bring a server can
    // say in `sandbox.read` what it needs; what else it passes on may come from a project.
    let user = matches!(from, Whose::User);
    let own_home = own_home(around.data_dir, around.owner, &server.from, &server.spec.name);

    let cwd = match (&spec.cwd, from) {
        (Some(d), Whose::Folder(f)) => f.join(d),
        (Some(d), _) => PathBuf::from(d),
        (None, Whose::Folder(d)) => d.clone(),
        _ => own_home.clone(),
    };
    let folder = match from {
        Whose::Folder(d) => Some(d.clone()),
        _ => None,
    };
    let theirs = server.own.iter().map(|o| o.0.clone()).chain(folder.clone()).chain([own_home.clone(), around.workspace.to_path_buf()]);
    let written = grant.write.iter().chain(shared.unwrap_or_default()).filter_map(|w| place(w, around.home));
    let ground = Ground { strict: shared.is_some(), ..Ground::new(around.home, theirs.chain(written)) };
    // One that it may write in is not looked up, so that `profile` sees a link in its place.
    let place_of = |o: &(PathBuf, bool)| if o.1 { o.0.clone() } else { crate::paths::normalize(&o.0) };
    let own: Vec<PathBuf> = server.own.iter().filter(|o| !o.1).map(place_of).chain(folder.as_deref().map(crate::paths::normalize)).collect();

    let stewpots = std::env::var("PATH").unwrap_or_default();
    let path = spec.env.get("PATH").filter(|_| user).unwrap_or(&stewpots);
    let folders = std::env::split_paths(path).filter(|d| d.is_absolute()).filter_map(|d| ground.real(&d));
    let mut read: BTreeSet<PathBuf> = folders.filter(|d| d.exists() && !too_wide(d, &ground.home)).collect();
    let mut closed = BTreeSet::new();
    if let Some(c) = &spec.command {
        let found = installed(c, user, path, &cwd, &own, &ground);
        read.extend(found.open);
        closed = found.closed;
    }
    if user {
        read.extend(spec.args.iter().filter_map(|a| named(a, &ground)));
        read.extend(spec.cwd.iter().filter_map(|d| ground.real(Path::new(d))));
    } else if spec.cwd.is_some() {
        closed.extend(std::fs::canonicalize(&cwd));
    }
    read.extend(own);
    let mut own: Vec<_> = server.own.iter().map(|o| (place_of(o), o.1)).collect();
    own.push((own_home.clone(), true));
    let (mut profile, astray) = profile(around, &grant, own, read.into_iter().collect(), &ground);
    let system = ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc", "/opt", "/nix", "/System", "/Library", "/private/etc", "/dev"];
    let opened = |p: &PathBuf| profile.read_roots.iter().any(|r| p.starts_with(r)) || profile.deny_paths.iter().any(|d| p.starts_with(d)) || system.iter().any(|d| p.starts_with(d));
    let closed = closed.into_iter().filter(|p| !opened(p)).collect();
    if cfg!(target_os = "linux") && profile.open_network() {
        // Often a link to a place that is not shown otherwise.
        profile.read_roots.extend(std::fs::canonicalize("/etc/resolv.conf"));
    }
    // What must not come to be depends on where it may write.
    let limits = ResourceLimits { absent: std::mem::take(&mut profile.limits.absent), ..limits };
    profile.limits = limits.clone();
    let wasm = is_wasm.then(|| {
        let folders = server.own.iter().filter(|o| !o.1 || !o.0.is_symlink()).map(|(p, write)| (p.clone(), *write)).collect();
        wasm(around, &grant, folders, &mut profile, (&ground, own_home.join("compiled")))
    });
    ServerRun {
        sandbox: Some(Confined {
            backend: around.sandbox.clone(),
            profile,
            home: Some(own_home),
            cwd: Some(cwd),
            setting: match from {
                Whose::User => format!("[mcp_servers.{}.sandbox]", key(&spec.name)),
                _ => format!("[[sandbox.allow]]\nfrom = {}\nserver = {}", quoted(&from.written()), quoted(&spec.name)),
            },
            what: "server",
            vars: vec![],
            links: vec![],
            closed,
            astray,
            wasm,
        }),
        limits,
        seal,
        signed: None,
    }
}

/// What a WebAssembly program gets, which is only what `profile` opens too.
fn wasm(around: &Around, grant: &SandboxGrant, own: Vec<(PathBuf, bool)>, profile: &mut SandboxProfile, (ground, cache): (&Ground, PathBuf)) -> Wasm {
    let alone = !around.sandbox.is_enforcing();
    // Rules that close single files are held by the sandbox alone.
    let asks = !grant.read.is_empty() || !grant.write.is_empty();
    let mut refused = (alone && asks).then(|| "a WebAssembly program that asks for files of yours only runs in a sandbox, and there is none here".to_string());
    let name = |p: &Path| p.display().to_string();
    let mut folders: Vec<_> = own.into_iter().map(|(p, write)| Folder { name: name(&p), at: crate::paths::normalize(&p), write }).collect();
    for (list, write) in [(&grant.read, false), (&grant.write, true)] {
        for given in list.iter().filter_map(|w| place(w, around.home)) {
            // Where nothing is listed as readable, everything is that no rule closes.
            let (open, all) = if write { (&profile.write_roots, false) } else { (&profile.read_roots, profile.read_roots.is_empty()) };
            let Some(at) = ground.real(&given).filter(|p| all || open.contains(p)) else { continue };
            if at.is_file() {
                refused = Some(format!("a WebAssembly program can be given folders, and {} is a file", given.display()));
            }
            folders.push(Folder { name: name(&given), at, write });
        }
    }
    if !profile.read_roots.is_empty() {
        profile.read_roots.extend(crate::wasm::runner().map(|r| crate::paths::normalize(r)));
    }
    Wasm { folders, cache, alone, refused }
}

/// How an external agent is started (ADP-12): as a server of the user's, in the session's folder.
///
/// Its commands have to be able to build the project, as those of `core.shell` are, which can read all
/// that no rule closes. It gets less: what is named here, for reading. Rules that close any of that go
/// before.
pub(crate) fn agent(around: &Around, a: &Loaded, needs: AgentNeeds) -> ServerRun {
    let mut run = server(around, &[], a);
    if let Some(c) = &mut run.sandbox {
        let grant = a.spec.sandbox.clone().unwrap_or_default();
        let written = grant.write.iter().filter_map(|w| place(w, around.home));
        let ground = Ground::new(around.home, written.chain([around.workspace.to_path_buf()]));
        let open = |p: PathBuf| ground.real(&p).filter(|p| p.exists() && !too_wide(p, &ground.home));
        let rust: Vec<Option<PathBuf>> = RUST.iter().map(|p| open(around.home.join(p))).collect();
        let path = a.spec.env.get("PATH").map(String::as_str).unwrap_or_default();
        let programs = needs.programs.iter().flat_map(|p| installed(p, true, path, around.workspace, &[], &ground).open);
        // A Python that somebody installed, such as Anaconda, has its library beside the folder on the `PATH`.
        let bins = std::env::split_paths(path).filter(|d| d.is_absolute() && d.ends_with("bin") && d.join("python3").exists());
        let libraries: Vec<PathBuf> = bins.filter_map(|d| ground.real(&d)?.parent().map(|p| p.join("lib"))).filter_map(open).collect();
        c.profile.read_roots.extend(rust.iter().flatten().cloned().chain(needs.read).chain(programs).chain(libraries));
        // It has a home of its own, so its commands would not find these. Where it may load packages by
        // itself, it does that into its own folder, as these cannot be written.
        let loads = grant.network.iter().any(|h| h.trim() == "*" || h.trim().ends_with("crates.io"));
        let home = c.home.clone().unwrap_or_default();
        c.vars = needs.tmp_env.iter().map(|k| (*k, home.join("tmp"))).collect();
        c.vars.extend(rust[0].as_ref().and_then(|p| Some(("RUSTUP_HOME", p.parent()?.to_path_buf()))));
        if !loads && (rust[2].is_some() || rust[3].is_some()) {
            let cargo = home.join("cargo");
            c.links = [("registry", &rust[2]), ("git", &rust[3])].into_iter().filter_map(|(n, p)| Some((cargo.join(n), p.clone()?))).collect();
            c.vars.push(("CARGO_HOME", cargo));
        }
        c.setting = format!("[external_agents.{}.sandbox]", key(&a.spec.name));
        c.what = "agent";
    }
    run
}

/// How an external agent of a plugin is started (PLG-14): as every part of a plugin, with what it declares and what
/// the user adds to that. The project, and `own`, the folder that leads to Stewpot's tools, are in `grant` and here.
pub(crate) fn plugin_agent(around: &Around, allow: &[AllowToml], (p, seal): (&Part, &Arc<crate::plugins::Seal>), grant: SandboxGrant, own: Vec<(PathBuf, bool)>, needs: AgentNeeds, store: Store) -> Result<ServerRun, String> {
    seal.check()?;
    let mut p = p.clone();
    p.grant.network.extend(grant.network);
    p.grant.read.extend(grant.read);
    p.grant.write.extend(grant.write);
    p.grant.off = grant.off;
    let mut run = part(around, allow, &p, store)?;
    if let Some(c) = &mut run.sandbox {
        for (d, write) in own {
            c.profile.exceptions.push((d.clone(), write));
            c.profile.write_roots.extend(write.then(|| d.clone()));
            c.profile.read_roots.push(d);
        }
        c.profile.read_roots.extend(needs.read);
        c.setting = format!("[external_agents.{}.sandbox]", key(&format!("plugin.{}.{}", p.plugin, p.name)));
        c.what = "agent";
    }
    Ok(ServerRun { seal: Some(seal.clone()), ..run })
}

/// How a language server is started (LSP-4): as an external agent, but it can only read the project.
pub(crate) fn lsp_server(around: &Around, a: &Loaded, name: &str, read: Vec<PathBuf>) -> ServerRun {
    let mut run = agent(around, a, AgentNeeds { read, ..Default::default() });
    if let Some(c) = &mut run.sandbox {
        c.setting = format!("[lsp_servers.{}.sandbox]", key(name));
        c.speaks_of(around);
    }
    run
}

/// One of a plugin: with what it says itself. `read`: what the user's folder needs besides.
pub(crate) fn lsp_part(around: &Around, allow: &[AllowToml], p: &Program, read: Vec<PathBuf>, store: Store, closed: bool) -> Result<ServerRun, String> {
    let mut run = p.run(around, allow, store, closed)?;
    if let Some(c) = &mut run.sandbox {
        c.profile.read_roots.extend(read);
        c.speaks_of(around);
    }
    Ok(run)
}

impl Confined {
    /// What all language servers have.
    fn speaks_of(&mut self, around: &Around) {
        // What it builds would go into the project, which it cannot write.
        self.vars.extend(self.home.as_ref().map(|h| ("CARGO_TARGET_DIR", h.join("target"))));
        // Nor could cargo make the lock file that a project does not have, and then it checks nothing.
        if around.workspace.join("Cargo.toml").exists() && !around.workspace.join("Cargo.lock").exists() {
            self.vars.extend(self.home.as_ref().map(|h| ("CARGO_RESOLVER_LOCKFILE_PATH", h.join("Cargo.lock"))));
        }
        self.what = "language server";
        let seen = matches!(self.profile.network, NetworkAccess::Hosts(_)) || self.profile.network == NetworkAccess::Any && !self.profile.open_network();
        self.profile.reached = seen.then(crate::sandbox::Reached::default);
    }
}

/// Whether a program runs outside the sandbox: it was let out, or there is none. Never while the
/// administrator limits the network, as nothing else holds a program to that. Without a sandbox the
/// attempt to put it into one then fails, and says why.
fn outside(grant: &SandboxGrant, around: &Around) -> bool {
    (grant.off || !around.sandbox.is_enforcing()) && !crate::reach::network().administered()
}

/// How a hook runs, given what a command of the agent may do. `None`: outside the sandbox.
pub(crate) fn hook(around: &Around, allow: &[AllowToml], h: &crate::config::HookDef, command: SandboxProfile, store: Store) -> Result<Option<Confined>, String> {
    if let Some(p) = &h.extra.part {
        let mut c = part(around, allow, p, store)?.sandbox;
        // As for all hooks: a proxy for every run would take longer than most of them, unless it adds a key.
        c.iter_mut().filter(|c| c.profile.credentials.is_none()).for_each(|c| c.profile.refused = None);
        return Ok(c);
    }
    let from = &h.extra.from;
    let mut grant = granted(allow, from, None, Some(&h.name), h.sandbox.as_ref());
    let is_wasm = h.is_wasm();
    if !is_wasm && outside(&grant, around) {
        return Ok(None);
    }
    let mut own = h.extra.own.clone();
    let own_home = own_home(around.data_dir, around.owner, from, &format!("hook_{}", h.name));
    if is_wasm {
        // A hook of the user's is for every project, so it cannot name the folder.
        let there = |f: &mut String| {
            if let Some(rest) = f.strip_prefix("workspace").filter(|r| r.is_empty() || r.starts_with('/')) {
                *f = format!("{}{rest}", around.workspace.display());
            }
        };
        grant.read.iter_mut().chain(&mut grant.write).for_each(there);
        (grant.off, grant.network) = (false, vec![]);
        own.push((own_home.clone(), true));
    }
    let (mut p, astray) = widened(around, &grant, own, command);
    p.limits = ResourceLimits { absent: std::mem::take(&mut p.limits.absent), ..around.limits.clone() };
    let wasm = is_wasm.then(|| {
        p.network = NetworkAccess::None;
        let theirs = h.extra.own.iter().map(|o| o.0.clone()).chain([around.workspace.to_path_buf()]);
        wasm(around, &grant, h.extra.own.clone(), &mut p, (&Ground::new(around.home, theirs), own_home.join("compiled")))
    });
    Ok(Some(Confined {
        backend: around.sandbox.clone(),
        profile: p,
        home: wasm.is_some().then_some(own_home),
        cwd: None,
        setting: match from {
            Whose::User => "# with the hook, in [[hooks]]\n".to_string(),
            Whose::Approved(id) => format!("[[sandbox.allow]]\nhook = {}", quoted(&id[..id.len().min(12)])),
            _ => format!("[[sandbox.allow]]\nfrom = {}\nhook = {}", quoted(&from.written()), quoted(&h.name)),
        },
        what: "hook",
        vars: vec![],
        links: vec![],
        closed: vec![],
        astray,
        wasm,
    }))
}

/// What a command of the agent may do, and what a grant adds to it. The second part names places that
/// the grant does not open, because a link that others control leads elsewhere.
pub(crate) fn widened(around: &Around, grant: &SandboxGrant, own: Vec<(PathBuf, bool)>, command: SandboxProfile) -> (SandboxProfile, Vec<String>) {
    let theirs = own.iter().map(|o| o.0.clone()).chain([around.workspace.to_path_buf()]).chain(command.write_roots.iter().cloned());
    let ground = Ground::new(around.home, theirs.chain(grant.write.iter().filter_map(|w| place(w, around.home))));
    let (mut p, astray) = profile(around, grant, own, vec![], &ground);
    p.read_roots.clear();
    p.write_roots.extend(command.write_roots);
    p.fixed.extend(command.fixed);
    crate::copies::protect(&mut p, around.deny);
    p.network = match (p.network, command.network) {
        (NetworkAccess::Any, _) | (_, NetworkAccess::Any) => NetworkAccess::Any,
        (NetworkAccess::Hosts(a), NetworkAccess::Hosts(b)) => NetworkAccess::Hosts(a.into_iter().chain(b).collect()),
        (NetworkAccess::None, x) | (x, NetworkAccess::None) => x,
    };
    // Starting a proxy for every run of a hook would take longer than most hooks.
    p.refused = None;
    p.limits = ResourceLimits { absent: std::mem::take(&mut p.limits.absent), ..command.limits };
    (p, astray)
}

/// The part that servers and hooks have in common.
fn profile(around: &Around, grant: &SandboxGrant, mut own: Vec<(PathBuf, bool)>, mut read_roots: Vec<PathBuf>, ground: &Ground) -> (SandboxProfile, Vec<String>) {
    let mut astray = vec![];
    // Stewpot makes these itself. A link there was put by a program, and would open what it leads to.
    own.retain(|(p, write)| {
        let link = *write && p.is_symlink();
        astray.extend(link.then(|| p.display().to_string()));
        !link
    });
    let deny = denied(around.deny);
    let mut exceptions = own.clone();
    let mut write_roots: Vec<PathBuf> = own.iter().filter(|o| o.1).map(|o| o.0.clone()).collect();
    read_roots.extend(own.iter().map(|o| o.0.clone()));
    for (list, write) in [(&grant.read, false), (&grant.write, true)] {
        for given in list.iter().filter_map(|w| place(w, around.home)) {
            let real = ground.real(&given).filter(|p| !ground.strict || !hides(&given, p, around.home, &deny));
            let Some(p) = real else {
                astray.push(given.display().to_string());
                continue;
            };
            // Named by the user, so it opens a folder that is closed by default, such as `~/.aws`. What
            // the user or the administrator closed, and Stewpot's own folder, stay closed.
            let over: Vec<_> = deny.iter().filter(|(d, _)| p.starts_with(crate::paths::normalize(d))).collect();
            if !over.is_empty() && over.iter().all(|(_, default)| *default) {
                exceptions.push((p.clone(), write));
            }
            // The Linux sandbox refuses to start with one that is not there.
            if write && p.exists() {
                write_roots.push(p.clone());
            }
            read_roots.push(p);
        }
    }
    let network = match &grant.network {
        n if n.iter().any(|h| h.trim() == "*") => NetworkAccess::Any,
        n if n.is_empty() => NetworkAccess::None,
        n => NetworkAccess::Hosts(n.clone()),
    };
    let mut profile = SandboxProfile {
        fixed: vec![],
        read_roots,
        write_roots,
        deny_paths: deny.into_iter().map(|d| d.0).collect(),
        denied: crate::denied::Denied::new(around.deny),
        exceptions,
        network,
        credentials: None,
        refused: Some(Refused::default()),
        reached: None,
        limits: ResourceLimits::default(),
    };
    crate::copies::protect(&mut profile, around.deny);
    (profile, astray)
}

/// A string in TOML.
fn quoted(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

pub(crate) fn key(name: &str) -> String {
    let bare = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
    if bare { name.into() } else { quoted(name) }
}

/// Signs in the output of a program that something was refused. On Linux, what a program may not
/// read is not there at all.
const SIGNS: &[&str] = &[
    "operation not permitted",
    "permission denied",
    "read-only file system",
    "no such file or directory",
    "eperm",
    "eacces",
    "erofs",
    "enoent",
    "enotfound",
    "eai_again",
    "econnrefused",
    "getaddrinfo",
    "could not resolve",
    "couldn't resolve",
    "name resolution",
    "name or service not known",
    "nodename nor servname",
    "network is unreachable",
    "not in sandbox allowlist",
    "on the deny list",
    "fetch failed",
    "connection error",
    "connection refused",
    "proxy",
];

impl Confined {
    /// Its own folder.
    pub(crate) fn home(&self) -> Option<&PathBuf> {
        self.home.as_ref()
    }

    /// Write down the hosts that it reaches there, from now on.
    pub(crate) fn watch(&mut self, reached: Option<crate::sandbox::Reached>) {
        self.profile.reached = reached;
    }

    /// The network that it has.
    pub(crate) fn network(&self) -> &NetworkAccess {
        &self.profile.network
    }

    /// Where the hosts that it reaches are written down.
    pub(crate) fn reached(&self) -> Option<&crate::sandbox::Reached> {
        self.profile.reached.as_ref()
    }

    /// `cmd` as it has to be started, with its folders made.
    pub fn wrap(&self, mut cmd: CommandSpec, own_env: &std::collections::BTreeMap<String, String>) -> Result<CommandSpec, SandboxError> {
        if let Some(home) = &self.home {
            let tmp = home.join("tmp");
            if let Some(p) = [home, &tmp].into_iter().find(|p| p.is_symlink()) {
                return Err(SandboxError(format!("{} is a link, which Stewpot did not make; remove it", p.display())));
            }
            make_private(home).and_then(|()| make_private(&tmp)).map_err(|e| SandboxError(format!("{}: {e}", home.display())))?;
            let mut set = |k: &str, v: String| {
                if !own_env.contains_key(k) {
                    cmd.env.insert(k.into(), v);
                }
            };
            set("HOME", home.display().to_string());
            for k in ["TMPDIR", "TMP", "TEMP"] {
                set(k, tmp.display().to_string());
            }
            for (k, v) in &self.vars {
                set(k, v.display().to_string());
            }
            for (at, to) in &self.links {
                at.parent().map_or(Ok(()), make_private).map_err(|e| SandboxError(format!("{}: {e}", at.display())))?;
                // One that is there stays. What it may read does not depend on where it leads. But a
                // folder that the agent made a link of leads to where it may not write.
                #[cfg(unix)]
                if at.parent().is_some_and(|d| d.canonicalize().is_ok_and(|real| self.home.as_ref().and_then(|h| h.canonicalize().ok()).is_some_and(|h| real.starts_with(h)))) {
                    let _ = std::os::unix::fs::symlink(to, at);
                }
                #[cfg(not(unix))]
                let _ = to;
            }
            if !self.profile.open_network() {
                // Without it, Node's `fetch` does not know about proxies.
                set("NODE_USE_ENV_PROXY", "1".into());
            }
        }
        // It may be started again much later, and may have put a link in place of something it can write.
        if self.home.is_some() {
            let p = &self.profile;
            let moved = |r: &&PathBuf| std::fs::canonicalize(r).is_ok_and(|now| now != **r);
            if let Some(r) = p.read_roots.iter().chain(&p.write_roots).chain(p.exceptions.iter().map(|e| &e.0)).find(moved) {
                return Err(SandboxError(format!("{} leads somewhere else than when the session started", r.display())));
            }
        }
        if let Some(d) = &self.cwd {
            cmd.cwd = d.clone();
        }
        if let Some(w) = &self.wasm {
            cmd = w.wrap(cmd)?;
            if w.alone {
                return Ok(cmd);
            }
        }
        self.backend.wrap(cmd, &self.profile)
    }

    /// Whether what a program printed looks as if something was refused.
    pub fn looks_refused(&self, text: &str) -> bool {
        let hosts = self.profile.refused.as_ref().is_some_and(|r| !r.hosts().is_empty());
        let low = text.to_ascii_lowercase();
        hosts || !self.astray.is_empty() || SIGNS.iter().any(|s| low.contains(s)) || !self.refused_files(text).is_empty()
    }

    /// For the user: what may have been refused, given what the program printed, and what to write to
    /// allow it.
    pub fn help(&self, text: &str) -> String {
        self.say(text, &[])
    }

    /// The same for a server that did not start or has ended. What it named itself may be why.
    pub fn help_ended(&self, text: &str) -> String {
        self.say(text, &self.closed)
    }

    fn say(&self, text: &str, closed: &[PathBuf]) -> String {
        let hosts = self.profile.refused.as_ref().map(Refused::hosts).unwrap_or_default();
        // No grant opens those.
        let (listed, hosts): (Vec<_>, Vec<_>) = hosts.into_iter().partition(|h| self.profile.denied.network.name(h).is_err());
        let (denied, hosts): (Vec<_>, Vec<_>) = hosts.into_iter().partition(|h| self.profile.denied.host(h));
        let mut files = self.refused_files(text);
        // What it named itself says more than what it complained about, which is inside.
        files.retain(|f| !closed.iter().any(|c| Path::new(f).starts_with(c)));
        files.extend(closed.iter().map(|c| c.display().to_string()));
        if closed.is_empty() && !self.looks_refused(text) {
            let where_to = self.setting.trim_start_matches("# ").trim().replace('\n', ", ");
            return format!("This {} runs in Stewpot's sandbox, but nothing says that it was refused anything. {} More can be allowed in config.toml: {where_to}", self.what, self.reach());
        }
        let mut out = format!("This {} runs in Stewpot's sandbox", self.what);
        let list = [hosts.as_slice(), files.as_slice()].concat();
        out += &match list.is_empty() {
            true => ", which may have refused something it needs.".to_string(),
            false => format!(", which refused: {}.", list.join(", ")),
        };
        out += &format!(" {}", self.reach());
        if !denied.is_empty() {
            out += &format!(" Your deny rules close {}, and nothing below opens that.", denied.join(", "));
        }
        if let Some(why) = listed.iter().find_map(|h| self.profile.denied.network.name(h).err()) {
            out += &format!(" {why}. Nothing below opens that.");
        }
        if !self.astray.is_empty() {
            out += &format!(" You gave it {}, but a link that you may not have made leads elsewhere from there. Name the place itself.", self.astray.join(", "));
        }
        let network = if hosts.is_empty() && files.is_empty() { vec!["api.example.com".to_string()] } else { hosts };
        let toml = |k: &str, v: &[String]| match v {
            [] => String::new(),
            v => format!("{k} = [{}]\n", v.iter().map(|x| quoted(x)).collect::<Vec<_>>().join(", ")),
        };
        let more = format!("{}{}", toml("network", &network), toml("read", &files));
        let block = match self.setting.strip_suffix('\n') {
            // A hook of the user's own: the values go into one line of its entry.
            Some(s) => format!("{s}\nsandbox = {{ {} }}", more.trim().replace('\n', ", ")),
            None => format!("{}\n{}", self.setting, more.trim()),
        };
        out + &format!("\nTo allow more, if you trust it with that, write in config.toml in Stewpot's folder, and start a new session:\n\n{block}\n\nThere is also `write`, `network = [\"*\"]` for programs that ignore proxies, and `off = true`.")
    }

    /// What it may use, in a sentence.
    pub fn reach(&self) -> String {
        let network = match &self.profile.network {
            NetworkAccess::Any if self.profile.open_network() => "the whole network".to_string(),
            NetworkAccess::Any => "every host that no rule closes, by HTTP and HTTPS".to_string(),
            NetworkAccess::Hosts(h) if !h.is_empty() => h.join(", "),
            _ => "no host".into(),
        };
        let shown = |l: &[PathBuf]| l.iter().map(|p| p.display().to_string()).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(", ");
        let writes: Vec<PathBuf> = self.profile.write_roots.iter().filter(|p| Some(*p) != self.home.as_ref()).cloned().collect();
        let own = self.home.as_ref().map(|h| format!("its own folder {}", h.display()));
        let writes = own.into_iter().chain((!writes.is_empty()).then(|| shown(&writes))).collect::<Vec<_>>().join(", ");
        format!("It may contact {network}, and change files in {}.", if writes.is_empty() { "no folder".into() } else { writes })
    }

    /// Files that `text` complains about, that are there, and that it may not read.
    fn refused_files(&self, text: &str) -> Vec<String> {
        let mut out = vec![];
        if self.profile.read_roots.is_empty() {
            return out;
        }
        // "not found" alone can be about anything. About a file that is there, it is telling.
        for line in text.lines().filter(|l| SIGNS.iter().chain(&["not found"]).any(|s| l.to_ascii_lowercase().contains(s))) {
            for word in line.split(|c: char| c.is_whitespace() || "'\"`(),;".contains(c)) {
                let p = Path::new(word.trim_end_matches([':', '.']));
                let known = |l: &[PathBuf]| l.iter().any(|r| p.starts_with(r));
                let closed = self.profile.deny_paths.iter().any(|d| p.starts_with(d));
                let shown = p.display().to_string();
                if p.is_absolute() && p.parent().is_some() && !closed && !known(&self.profile.read_roots) && p.exists() && out.len() < 3 && !out.contains(&shown) {
                    out.push(shown);
                }
            }
        }
        out
    }
}

#[cfg(unix)]
pub(crate) fn make_private(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

#[cfg(not(unix))]
pub(crate) fn make_private(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A home with programs in the usual places, and a project in it.
    struct Home {
        _dir: tempfile::TempDir,
        root: PathBuf,
    }

    impl Home {
        fn new() -> Home {
            let dir = tempfile::tempdir().unwrap();
            let root = std::fs::canonicalize(dir.path()).unwrap();
            let h = Home { _dir: dir, root };
            h.put(".nvm/v20/bin/node", "");
            h.put(".nvm/v20/lib/node_modules/npm/bin/npx.js", "#!/usr/bin/env -S node --x\n");
            h.link("../lib/node_modules/npm/bin/npx.js", ".nvm/v20/bin/npx");
            h.put(".nvm/v20/token", "");
            h.put(".local/bin/uvx", "");
            h.put(".local/share/py/bin/python3.12", "");
            h.put(".local/share/py/lib/os.py", "");
            h.put("bin/mine", "");
            h.put("docs/bin/x", "");
            h.put("docs/lib/x", "");
            h.put("proj/.stewpot/config.toml", "");
            h
        }
        fn put(&self, p: &str, text: &str) {
            let p = self.root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        fn link(&self, to: &str, from: &str) {
            let from = self.root.join(from);
            std::fs::create_dir_all(from.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(to, from).unwrap();
        }
        fn at(&self, p: &str) -> String {
            self.root.join(p).display().to_string()
        }
        /// What a command opens, and what stays closed. The project's folder is `proj`.
        fn of(&self, command: &str, mine: bool) -> (Vec<String>, Vec<String>) {
            let path = [".nvm/v20/bin", ".local/bin", "bin"].map(|d| self.at(d)).join(":");
            let proj = self.root.join("proj");
            let own = if mine { vec![] } else { vec![proj.clone()] };
            let f = installed(command, mine, &path, &proj, &own, &Ground::new(&self.root, [proj.clone()]));
            let show = |s: BTreeSet<PathBuf>| s.into_iter().map(|p| p.strip_prefix(&self.root).unwrap().display().to_string()).collect();
            (show(f.open), show(f.closed))
        }
    }

    #[test]
    fn what_belongs_to_a_program_is_found_without_opening_the_home() {
        let h = Home::new();
        h.put("tools/venv/bin/py", "");
        h.put("tools/run", &format!("#!{}\n", h.at("tools/venv/bin/py")));
        h.put("loose", "");
        for mine in [true, false] {
            // Not `.nvm/v20/token`.
            assert_eq!(h.of("npx", mine).0, [".nvm/v20/bin", ".nvm/v20/lib", ".nvm/v20/lib/node_modules", ".nvm/v20/lib/node_modules/npm/bin"], "{mine}");
            assert_eq!(h.of("uvx", mine).0, [".local/bin"]);
            assert_eq!(h.of("mine", mine).0, ["bin"]);
            assert!(h.of("nowhere", mine).0.is_empty());
        }
        assert_eq!(h.of(&h.at("tools/run"), true).0, ["tools", "tools/venv/bin"]);
        // One that lies in the home itself opens only itself.
        assert_eq!(h.of(&h.at("loose"), true).0, ["loose"]);
    }

    #[test]
    fn a_project_opens_only_what_a_bare_name_leads_to() {
        let h = Home::new();
        let x = h.at("docs/bin/x");
        h.link(&x, "proj/link");
        h.link("../docs", "proj/folder");
        h.put("proj/script", &format!("#!{x}\n"));
        h.put("proj/env", &format!("#!/usr/bin/env -S {x}\n"));
        h.link("script", "proj/twice");
        // The project's own files are readable anyway. `docs` stays closed, and is named.
        for command in [&x, "../docs/bin/x", "./../proj/../docs/bin/x", "./link", "./folder/bin/x", "./script", "./env", "./twice"] {
            let (open, closed) = h.of(command, false);
            assert!(open.iter().all(|p| p.starts_with("proj")), "{command}: {open:?}");
            assert_eq!(closed, ["docs/bin", "docs/lib"], "{command}");
        }
        for command in [h.at("docs/bin/none"), "../docs/none".into(), "./none".into(), h.at("docs")] {
            assert_eq!(h.of(&command, false), (vec![], vec![]), "{command}");
        }
        // The user may name it, but not by way of the project's files.
        assert_eq!(h.of(&x, true).0, ["docs/bin", "docs/lib"]);
        h.link(&x, "bin/users-link");
        assert_eq!(h.of("users-link", false).0, ["bin", "docs/bin", "docs/lib"]);
        for command in ["./link", "./folder/bin/x", "./script", "./twice"] {
            let (open, closed) = h.of(command, true);
            assert!(open.iter().all(|p| p.starts_with("proj")) && closed == ["docs/bin", "docs/lib"], "{command}: {open:?} {closed:?}");
        }
    }

    #[test]
    fn a_virtual_environment_of_a_project_finds_the_installed_python() {
        let h = Home::new();
        h.link(&h.at(".local/share/py/bin/python3.12"), "proj/.venv/bin/python");
        // One that Stewpot would not find by itself is not opened, but named.
        let python = [".local/share/py/bin", ".local/share/py/lib"];
        assert_eq!(h.of(".venv/bin/python", false).1, python);
        h.link(&h.at(".local/share/py/bin/python3.12"), ".local/bin/python3.12");
        let open = h.of(".venv/bin/python", false).0;
        assert!(python.iter().all(|p| open.contains(&p.to_string())), "{open:?}");
        // The script that `pip install` writes.
        h.put("proj/.venv/bin/server", &format!("#!{}\n", h.at("proj/.venv/bin/python")));
        let open = h.of(".venv/bin/server", false).0;
        assert!(python.iter().all(|p| open.contains(&p.to_string())), "{open:?}");
    }

    #[test]
    fn links_that_others_control_lead_nowhere_else() {
        let h = Home::new();
        let g = Ground::new(&h.root, [h.root.join("proj")]);
        h.link("../docs", "proj/out");
        h.link(".stewpot", "proj/in");
        h.link("proj/out", "through");
        h.link("docs", "mine");
        h.link("loop", "proj/loop");
        let real = |p: &str| g.real(&h.root.join(p));
        assert_eq!(real("proj/out"), None);
        assert_eq!(real("proj/out/bin/x"), None);
        assert_eq!(real("through/bin"), None, "a link of the user's that goes through the project");
        assert_eq!(real("proj/loop"), None);
        assert_eq!(real("proj/in/config.toml"), Some(h.root.join("proj/.stewpot/config.toml")));
        assert_eq!(real("mine/bin/../lib"), Some(h.root.join("docs/lib")));
        assert_eq!(named(&format!("--root={}", h.at("proj/out")), &g), None);
        assert_eq!(named(&h.at("mine"), &g), Some(h.root.join("docs")));
        // Not the project around the project.
        h.put("package.json", "");
        h.put("proj/index.js", "");
        assert_eq!(named(&h.at("proj/index.js"), &g), Some(h.root.join("proj")));
    }

    /// What a link leads to is not what the user was shown.
    #[test]
    fn a_path_that_hides_a_closed_place_or_all_of_home_stays_closed() {
        let h = Home::new();
        h.put(".ssh/id", "");
        let closed = [(h.root.join(".ssh"), true), (h.root.join("docs"), false)];
        let hidden = |shown: &str, real: &str| hides(&h.root.join(shown), &h.root.join(real), &h.root, &closed);
        assert!(hidden("proj/x", ".ssh") && hidden("proj/x", ".ssh/id") && hidden("proj/x", "") && hides(&h.root.join("x"), h.root.parent().unwrap(), &h.root, &closed));
        h.link("../.ssh", "proj/key");
        assert!(hidden("proj/key", ".ssh"), "it is not looked up first");
        // So a part that names it does not get it, which the user can see for `~/.ssh` itself.
        let sandbox: Arc<dyn Sandbox> = Arc::new(Passes);
        let deny = [policy::Rule::new("default.ssh", policy::Layer::System, policy::Matcher::Path(policy::PathPattern::Under(h.at(".ssh"))))];
        let around = Around { sandbox: &sandbox, home: &h.root, data_dir: &h.root.join("data"), owner: "me", workspace: &h.root.join("ws"), deny: &deny, limits: ResourceLimits::default() };
        let reads = |f: &str| {
            let grant = SandboxGrant { read: vec![h.at(f)], ..Default::default() };
            let p = Part { plugin: "p".into(), what: "hook", name: "h".into(), command: "true".into(), grant, project: vec![], shared: Default::default(), secrets: vec![], root: h.root.join("r"), data: h.root.join("d") };
            part(&around, &[], &p, None).unwrap().sandbox.unwrap().profile.read_roots.contains(&h.root.join(".ssh"))
        };
        assert_eq!((reads("proj/key"), reads(".ssh")), (false, true));
        // Shown as what it is, or not closed by default.
        assert!(!hidden(".ssh", ".ssh/id") && !hidden("", "") && !hidden("proj/x", "docs") && !hidden("proj/x", "proj"));
    }

    #[test]
    fn a_server_has_processor_time_for_each_call_also_that_of_a_plugin() {
        let h = Home::new();
        let sandbox: Arc<dyn Sandbox> = Arc::new(Passes);
        let around = Around { sandbox: &sandbox, home: &h.root, data_dir: &h.root.join("data"), owner: "me", workspace: &h.root.join("ws"), deny: &[], limits: ResourceLimits { cpu_secs: Some(60), ..Default::default() } };
        let p = Part { plugin: "p".into(), what: "mcp_server", name: "s".into(), command: "true".into(), grant: Default::default(), project: vec![], shared: Default::default(), secrets: vec![], root: h.root.join("r"), data: h.root.join("d") };
        // A hook, a language server and the like have none: nobody counts their calls.
        assert_eq!(part(&around, &[], &p, None).unwrap().limits.cpu_secs, None);
        for part in [None, Some(p)] {
            let spec = serde_json::from_value(serde_json::json!({"name": "s", "command": "true"})).unwrap();
            let s = Loaded { spec, from: Whose::User, own: vec![], part, seal: None };
            assert_eq!(any_server(&around, &[], &s, None).unwrap().limits.cpu_secs, Some(60));
        }
    }

    struct Passes;

    impl Sandbox for Passes {
        fn name(&self) -> &str {
            "passes"
        }
        fn is_enforcing(&self) -> bool {
            true
        }
        fn wrap(&self, cmd: CommandSpec, _: &SandboxProfile) -> Result<CommandSpec, SandboxError> {
            Ok(cmd)
        }
    }

    /// A tool can write `notes`, as the user allowed it, so it can put a link there for the agent of its plugin.
    #[test]
    fn a_link_made_by_another_part_opens_nothing_for_an_agent() {
        let h = Home::new();
        h.put("notes/sub/f", "");
        let sandbox: Arc<dyn Sandbox> = Arc::new(Passes);
        let (data, proj) = (h.root.join("data"), h.root.join("proj"));
        let around = Around { sandbox: &sandbox, home: &h.root, data_dir: &data, owner: "me", workspace: &proj, deny: &[], limits: ResourceLimits::default() };
        h.link("../docs", "notes/agent");
        let grant = SandboxGrant { read: vec!["~/notes/agent".into()], ..Default::default() };
        // The seal is not looked at here: it has a folder of its own that is not there.
        let p = Part { plugin: "p".into(), what: "external_agent", name: "a".into(), command: "true".into(), grant, project: vec![], shared: Default::default(), secrets: vec![], root: h.root.join("r"), data: h.root.join("d") };
        let allow = |of: &str, more: &str| toml::from_str::<AllowToml>(&format!("from = 'plugin:p'\n{of} = 'a'\n{more}")).unwrap();
        let docs = |allow: &[AllowToml]| part(&around, allow, &p, None).unwrap().sandbox.unwrap().profile.read_roots.contains(&h.root.join("docs"));
        assert!(docs(&[]) && !docs(&[allow("tool", "write = ['~/notes']")]));
        // What a tool of the same name got is not the agent's.
        let got = part(&around, &[allow("tool", "network = ['a.test']")], &p, None).unwrap().sandbox.unwrap();
        assert!(!format!("{:?}", got.profile.network).contains("a.test"));
    }

    /// A WebAssembly program is held by what runs it, so it needs no sandbox unless rules for single files count (CLD-57).
    #[test]
    fn webassembly_gets_folders_by_name_and_never_the_network() {
        crate::wasm::run_with("/bin/runner".into());
        let h = Home::new();
        h.put("docs/a", "");
        h.put("proj/x", "");
        h.put("r/part.wasm", "");
        h.put("d/x", "");
        let (data, proj) = (h.root.join("data"), h.root.join("proj"));
        let (inside, none): (Arc<dyn Sandbox>, Arc<dyn Sandbox>) = (Arc::new(Passes), Arc::new(crate::sandbox::NoSandbox));
        let at = |sandbox, read: &[&str], allow: &[AllowToml]| {
            let around = Around { sandbox, home: &h.root, data_dir: &data, owner: "me", workspace: &proj, deny: &[], limits: ResourceLimits::default() };
            let grant = SandboxGrant { read: read.iter().map(|r| r.to_string()).collect(), ..Default::default() };
            let command = h.at("r/part.wasm");
            let p = Part { plugin: "p".into(), what: "tool", name: "a".into(), command: command.clone(), grant, project: vec![], shared: Default::default(), secrets: vec![], root: h.root.join("r"), data: h.root.join("d") };
            let c = part(&around, allow, &p, None).unwrap().sandbox.expect("never outside");
            assert_eq!(*c.network(), NetworkAccess::None);
            let env = [("PATH", "/bin"), ("HOME", "/home"), ("GIVEN", "x"), ("LD_PRELOAD", "/r/x.so")].map(|(k, v)| (k.to_string(), v.to_string())).into();
            let cmd = c.wrap(CommandSpec { program: command.clone(), args: vec!["one".into()], cwd: h.root.join("d"), env, stdin: None, after_kill: None }, &Default::default())?;
            assert_eq!((cmd.program.as_str(), cmd.args[0].as_str(), &cmd.args[2..]), ("/bin/runner", crate::wasm::WORD, &[command, "one".to_string()][..]));
            // Its variables do nothing to the process that runs it.
            assert!(cmd.env.contains_key("STEWPOT_WASM_VAR_LD_PRELOAD") && !cmd.env.contains_key("LD_PRELOAD"), "{:?}", cmd.env);
            Ok::<_, SandboxError>(serde_json::from_str::<crate::wasm::Job>(&cmd.args[1]).unwrap())
        };
        let all: Vec<AllowToml> = vec![toml::from_str("from = 'plugin:p'\ntool = 'a'\noff = true\nnetwork = ['*']\nread = ['~/docs']").unwrap()];
        let names = |j: &crate::wasm::Job| j.folders.iter().map(|f| (f.name.replace(&h.at(""), ""), f.write)).collect::<Vec<_>>();
        let own = [("r".to_string(), false), ("d".to_string(), true)];
        let job = at(&inside, &[], &[]).unwrap();
        assert_eq!(names(&job)[..2], own);
        assert!(names(&job)[2..].iter().all(|(n, _)| n == "."), "{job:?}");
        // `PATH` and `HOME` are the user's; its own folders have variables.
        assert_eq!(job.env, ["GIVEN", "LD_PRELOAD", "PLUGIN_DATA", "PLUGIN_ROOT"]);
        assert!(names(&at(&inside, &[], &all).unwrap()).contains(&("docs".into(), false)));
        assert_eq!(names(&at(&none, &[], &[]).unwrap())[..2], own);
        assert!(at(&none, &["~/docs"], &[]).unwrap_err().0.contains("only runs in a sandbox"));
        assert!(at(&inside, &["~/docs/a"], &[]).unwrap_err().0.contains("is a file"));
    }

    /// The server can write `notes`, so it can put a link in place of what is in it, and then crash.
    #[test]
    fn a_link_made_by_the_server_opens_nothing_at_its_next_start() {
        let h = Home::new();
        h.put("notes/sub/f", "");
        let grant = SandboxGrant { write: vec!["~/notes".into()], read: vec!["~/notes/sub".into()], ..Default::default() };
        let mut spec: McpServerSpec = serde_json::from_value(serde_json::json!({"name": "a", "command": "true"})).unwrap();
        spec.sandbox = Some(grant);
        let s = Loaded { spec, from: Whose::User, own: vec![], part: None, seal: None };
        let sandbox: Arc<dyn Sandbox> = Arc::new(Passes);
        let (data, proj) = (h.root.join("data"), h.root.join("proj"));
        let around = Around { sandbox: &sandbox, home: &h.root, data_dir: &data, owner: "me", workspace: &proj, deny: &[], limits: ResourceLimits::default() };
        let start = |c: &Confined| c.wrap(CommandSpec { program: "true".into(), args: vec![], cwd: "/".into(), env: Default::default(), stdin: None, after_kill: None }, &Default::default());
        let first = server(&around, &[], &s).sandbox.unwrap();
        assert!(first.profile.read_roots.contains(&h.root.join("notes/sub")) && start(&first).is_ok());
        std::fs::remove_dir_all(h.root.join("notes/sub")).unwrap();
        h.link("../docs", "notes/sub");
        assert!(start(&first).unwrap_err().to_string().contains("leads somewhere else"));
        // Nor in a new session, and the user is told.
        let next = server(&around, &[], &s).sandbox.unwrap();
        assert!(!next.profile.read_roots.iter().any(|p| p.starts_with(h.root.join("docs"))));
        assert!(start(&next).is_ok() && next.help("").contains("leads elsewhere"), "{}", next.help(""));
    }

    #[test]
    fn the_sessions_folder_is_filled_in_and_then_nothing_is_shared() {
        let grant = SandboxGrant { read: vec!["${cwd}/docs".into()], ..Default::default() };
        let mut a: McpServerSpec = serde_json::from_value(serde_json::json!({"name": "a", "args": ["--root=${workspace}"]})).unwrap();
        a.sandbox = Some(grant);
        for_session(&mut a, Path::new("/w"));
        assert_eq!((a.args[0].as_str(), a.sandbox.unwrap().read[0].as_str(), a.instance.as_str()), ("--root=/w", "/w/docs", "per_session"));
    }

    /// A folder of its own that is a link leads to what somebody else chose (PLG-6).
    #[test]
    fn a_link_in_place_of_an_own_folder_opens_nothing() {
        let (h, sandbox): (_, Arc<dyn Sandbox>) = (Home::new(), Arc::new(Passes));
        let around = Around { sandbox: &sandbox, home: &h.root, data_dir: &h.root.join("data"), owner: "me", workspace: &h.root.join("proj"), deny: &[], limits: ResourceLimits::default() };
        h.put("data/auth/key", "");
        h.put("data/plugin-data/p/real/x", "");
        h.link("../../auth", "data/plugin-data/p/link");
        let (auth, data) = (h.root.join("data/auth"), |id: &str| h.root.join("data/plugin-data/p").join(id));
        let opens = |p: &SandboxProfile, d: &Path| [&p.read_roots, &p.write_roots].iter().any(|l| l.iter().any(|r| r == d)) || p.exceptions.iter().any(|e| e.0 == d);
        for (id, ok) in [("real", true), ("link", false)] {
            let p = Part { plugin: "p".into(), what: "tool", name: "t".into(), command: "true".into(), grant: Default::default(), project: vec![], shared: Default::default(), secrets: vec![], root: h.root.join("r"), data: data(id) };
            let c = part(&around, &[], &p, None).unwrap().sandbox.unwrap();
            assert_eq!((opens(&c.profile, &data(id)), opens(&c.profile, &auth), c.astray.is_empty()), (ok, false, ok), "a part, {id}");
            let mut s = Loaded { spec: serde_json::from_value(serde_json::json!({"name": "s", "command": "true"})).unwrap(), from: Whose::Plugin("p".into()), own: vec![(h.root.join("r"), false), (data(id), true)], part: None, seal: None };
            s.spec.sandbox = None;
            let c = server(&around, &[], &s).sandbox.unwrap();
            assert_eq!((opens(&c.profile, &data(id)), opens(&c.profile, &auth), c.astray.is_empty()), (ok, false, ok), "a server, {id}");
            let held = SandboxProfile { fixed: vec![data("real")], ..c.profile.clone() };
            let hook = widened(&around, &Default::default(), vec![(data(id), true)], held);
            assert_eq!(hook.0.fixed, [data("real")], "what a command is held to holds for a hook");
            assert_eq!((opens(&hook.0, &auth), hook.1.is_empty()), (false, ok), "a hook, {id}");
        }
        // Nor the home of a program.
        let c = Confined { home: Some(data("link")), ..part(&around, &[], &Part { plugin: "p".into(), what: "tool", name: "t".into(), command: "true".into(), grant: Default::default(), project: vec![], shared: Default::default(), secrets: vec![], root: h.root.join("r"), data: data("real") }, None).unwrap().sandbox.unwrap() };
        let cmd = CommandSpec { program: "true".into(), args: vec![], cwd: h.root.clone(), env: Default::default(), stdin: None, after_kill: None };
        assert!(c.wrap(cmd, &Default::default()).unwrap_err().0.contains("is a link"));
    }

    /// The key goes by what the request will have, not by how the address is written.
    #[test]
    fn a_key_goes_to_its_path_and_no_other() {
        struct One;
        impl crate::credentials::CredentialStore for One {
            fn rules(&self) -> Result<Vec<crate::credentials::CredentialRule>, String> {
                Ok(vec![])
            }
            fn value(&self, id: &str) -> Option<crate::credentials::CredentialValue> {
                (id == "k").then(|| crate::credentials::CredentialValue { header: "v".into(), hide: vec![] })
            }
        }
        let store: Arc<dyn crate::credentials::CredentialStore> = Arc::new(One);
        let rule = crate::credentials::CredentialRule { id: "k".into(), header: "x-key".into(), path: Some("/v1".into()), ..Default::default() };
        let mut p = Part { plugin: "p".into(), what: "server", name: "s".into(), command: String::new(), grant: Default::default(), project: vec![], shared: Default::default(), secrets: vec![rule], root: "/r".into(), data: "/d".into() };
        p.secrets[0].hosts = vec![crate::credentials::check_host("a.example", true).unwrap()];
        for yes in ["https://a.example/v1", "https://a.example/v1/mcp?x=1", "https://a.example:443/v1", "https://a.example/v2/../v1"] {
            assert!(signed(yes, &p, Some(&store)).is_some(), "{yes}");
        }
        for no in ["https://a.example/v1/x\\..\\..\\collect", "https://a.example/v1/.\t./collect", "https://a.example/v1/%2e%2e/collect", "https://a.example/v1/..%2fcollect", "https://a.example/v1/..;/collect", "https://a.example/v1/../collect", "https://a.example/v10", "https://a.example/", "https://a.example:8443/v1", "http://a.example/v1", "https://b.example/v1", "https://a.example@b.example/v1"] {
            assert!(signed(no, &p, Some(&store)).is_none(), "{no}");
        }
        // A program gets it only while it may contact the host, by itself or because somebody allowed it.
        let (h, sandbox): (_, Arc<dyn Sandbox>) = (Home::new(), Arc::new(Passes));
        let around = Around { sandbox: &sandbox, home: &h.root, data_dir: &h.root.join("data"), owner: "me", workspace: &h.root.join("proj"), deny: &[], limits: ResourceLimits::default() };
        let sent = |allow: &[AllowToml]| part(&around, allow, &p, Some(&store)).unwrap().sandbox.unwrap().profile.credentials.is_some();
        let host = |n: &str| toml::from_str(&format!("from = 'plugin:p'\nserver = 's'\nnetwork = ['{n}']")).unwrap();
        assert_eq!((sent(&[]), sent(&[host("b.example")]), sent(&[host("a.example")])), (false, false, true));

        // With untrusted content about, a program is closed in, whatever it says and the user allows.
        let root = h.root.join("proj");
        let seal = Arc::new(crate::plugins::Seal::new(&root, &crate::plugins::tree_hash(&root).unwrap()));
        p.grant.network = vec!["a.example".into()];
        let program = Program { part: p, args: vec![], seal };
        let run = |more: &str, closed: bool| {
            let allow = toml::from_str(&format!("from = 'plugin:p'\nserver = 's'\n{more}")).unwrap();
            program.run(&around, &[allow], None, closed).unwrap().sandbox.map(|c| c.profile.network)
        };
        assert_eq!(run("", false), Some(NetworkAccess::Hosts(vec!["a.example".into()])));
        assert_eq!((run("off = true", false), run("off = true", true), run("network = ['*']", true)), (None, Some(NetworkAccess::None), Some(NetworkAccess::None)));
    }

    #[test]
    fn a_grant_is_for_one_place_and_one_name() {
        let toml = |t: &str| toml::from_str::<AllowToml>(t).unwrap();
        let allow = [
            toml("from = 'plugin:kit'\nserver = 'docs'\nnetwork = ['a.test']"),
            toml("from = '/work/x'\nserver = 'docs'\noff = true"),
            toml("hook = '651a4c54e7a8'\nwrite = ['~/log']"),
        ];
        let server = |from: Whose, name: &str| granted(&allow, &from, Some(name), None, None);
        assert_eq!(server(Whose::Plugin("kit".into()), "docs").network, ["a.test"]);
        assert_eq!(server(Whose::Plugin("kit".into()), "plugin_kit_docs").network, ["a.test"], "as sessions call it");
        assert!(server(Whose::Plugin("kit".into()), "plugin_other_docs").network.is_empty());
        assert!(server(Whose::Folder("/work/x".into()), "docs").off);
        for (from, name) in [(Whose::Plugin("other".into()), "docs"), (Whose::Folder("/work/y".into()), "docs"), (Whose::User, "docs"), (Whose::Client, "docs"), (Whose::Plugin("kit".into()), "other")] {
            assert_eq!(server(from.clone(), name), SandboxGrant::default(), "{from:?} {name}");
        }
        let hook = |from: Whose, name: &str| !granted(&allow, &from, None, Some(name), None).write.is_empty();
        assert!(hook(Whose::Approved("651a4c54e7a8ffff".into()), "x"));
        assert!(!hook(Whose::Approved("751a4c54e7a8ffff".into()), "651a4c54e7a8"));
        assert!(!hook(Whose::Folder("/work/x".into()), "651a4c54e7a8"), "a project cannot name its hook after an ID");
        assert!(toml("server = 'x'").problem().is_some() && toml("from = 'x'").problem().is_some() && allow.iter().all(|a| a.problem().is_none()));
        assert!(toml::from_str::<AllowToml>("server = 'x'\nnetwrok = []").is_err(), "a mistake is not passed over");
    }

    /// SBX-4: neither a link that the agent makes, nor a pattern, nor where a program lies opens more than is declared.
    #[cfg(unix)]
    #[test]
    fn a_link_that_comes_after_the_answer_of_the_policy_opens_nothing() {
        let h = Home::new();
        ["proj/out/x", "secret/x", "pad/x"].iter().for_each(|f| h.put(f, ""));
        let at = |p: &str| h.root.join(p);
        let env = crate::tool::PlanEnv { workspace: at("proj"), scratch: at("scratch"), shared: Default::default(), home: h.root.clone(), project: None };
        let settled = |scope: &str, allowed: &str| {
            let mut roots = vec![at(allowed), at("pad")];
            settle(&mut roots, &writes(&env, &[], &[scope.to_string()])?, &[at("pad")], &[scope.to_string()]).map(|_| roots)
        };
        let full = at("proj/out").display().to_string();
        for scope in ["workspace/out", &full] {
            assert_eq!(settled(scope, "proj/out"), Ok(vec![at("proj/out"), at("pad")]), "{scope}");
            // It was a link when the policy was asked, and is a folder again.
            assert!(settled(scope, "/").is_err(), "{scope}");
            assert!(settled(scope, "secret").unwrap_err().contains("when the call was allowed"), "{scope}");
        }
        for scope in ["/", "*"] {
            let mut roots = vec![PathBuf::from("/")];
            assert_eq!(settle(&mut roots, &writes(&env, &[], &[scope.into()]).unwrap(), &[], &[scope.into()]).map(|_| roots), Ok(vec!["/".into()]), "{scope}");
        }
        // A project can be at the top, as in some containers.
        let top = crate::tool::PlanEnv { workspace: "/".into(), ..env.clone() };
        let mut roots = vec![PathBuf::from("/")];
        assert_eq!(settle(&mut roots, &writes(&top, &[], &["workspace".into()]).unwrap(), &[], &["workspace".into()]), Ok(()));
        assert!(crate::tool::named_by("/*.md", &env).is_err());
        // Each place that was followed is held to what was found: what it writes and reads, its program and the files it is given.
        h.put("proj/check.sh", "");
        let decl = stewpot_protocol::CapabilityDecl { fs_read: vec!["workspace/in".into()], fs_write: vec!["workspace/out".into()], ..crate::tool::Tool::spec(&crate::tools::ReadTool).capabilities };
        h.put("proj/in/x", "");
        let command = [at("proj/out/x").display().to_string(), at("proj/check.sh").display().to_string()];
        let mut p = SandboxProfile { fixed: vec![], read_roots: vec![], write_roots: vec![at("proj/out")], deny_paths: vec![], denied: Default::default(), exceptions: vec![], network: crate::sandbox::NetworkAccess::None, credentials: None, refused: None, reached: None, limits: Default::default() };
        narrow(&mut p, &env, &[], &decl, &Made { command: &command, mine: true, projects: false, cwd: &at("proj/in") }).unwrap();
        for f in ["proj/out", "proj/in", "scratch/tmp", "proj/out/x", "proj/check.sh"] {
            assert!(p.fixed.contains(&at(f)), "{f}: {:?}", p.fixed);
        }
        assert!(p.read_roots.contains(&at("proj/in")) && !p.read_roots.contains(&at("proj")), "{:?}", p.read_roots);
    }

    /// Whoever can write above an opened folder could otherwise choose what the agent's commands write in.
    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_an_opened_folder_opens_nothing() {
        let h = Home::new();
        ["proj/out/x", "secret/x", "work/cache/x", "far/x"].iter().for_each(|f| h.put(f, ""));
        let at = |p: &str| h.root.join(p);
        h.link("far", "way");
        let env = crate::tool::PlanEnv { workspace: at("proj"), scratch: at("scratch"), shared: Default::default(), home: h.root.clone(), project: None };
        let all = || not_led_away(&env, ["proj/out", "work/cache", "way"].map(at).to_vec(), ["~/work".to_string(), "~/*.log".to_string()].iter());
        assert_eq!(all(), [at("proj/out"), at("work/cache"), at("far")], "a link of the user's own is followed");
        h.put("logs/x", "");
        h.link("../far", "logs/way");
        let by_pattern = not_led_away(&env, vec![at("logs/way")], ["~/logs/*.log".to_string()].iter());
        assert_eq!(by_pattern, [at("far")], "a pattern of a tool opens nothing for writing, so nobody made this link with it");
        for f in ["proj/out", "work/cache"] {
            std::fs::rename(at(f), at("before")).unwrap();
            h.link(&at("secret").display().to_string(), f);
            assert!(!all().contains(&at("secret")) && all().len() == 2, "{f}: {:?}", all());
            // In each way that settings can name it.
            let full = at(f).display().to_string();
            for w in [&full, "~/proj/out", "workspace/out"].iter().filter(|_| f == "proj/out") {
                let cfg = crate::config::LoadedConfig { write_roots: vec![w.to_string(), at("way").display().to_string()], ..Default::default() };
                assert_eq!(crate::session::opened_for_commands(&cfg, &env), [at("far")], "{w}");
            }
            if f == "proj/out" {
                // A copy of the project is elsewhere, and the link is still the project's.
                let copy = crate::tool::PlanEnv { workspace: at("copy"), project: Some(at("proj")), ..env.clone() };
                assert_eq!(not_led_away(&copy, vec![at(f)], [].iter()), Vec::<PathBuf>::new());
                assert!(writes(&copy, &[], &["~/proj/out".into()]).is_err());
                let decl = stewpot_protocol::CapabilityDecl { fs_read: vec!["~/proj/out".into()], ..crate::tool::Tool::spec(&crate::tools::ReadTool).capabilities };
                assert!(reads(&copy, &[], &decl, &[], &Made { command: &["true".to_string()], mine: true, projects: false, cwd: &at("copy") }).is_err());
            }
            std::fs::remove_file(at(f)).unwrap();
            std::fs::rename(at("before"), at(f)).unwrap();
        }
    }

    #[test]
    fn a_tool_with_declared_files_opens_no_others() {
        let h = Home::new();
        for f in ["proj/README.md", "proj/docs/plan.md", "proj/check.sh", "proj/tools/run.sh", "proj/tools/lib/x", "proj/package.json", "scratch/tmp/x", "pad/x", "out/x", "open/in/x", "secret/x"] {
            h.put(f, "");
        }
        let at = |p: &str| h.root.join(p);
        let shared = crate::scratch::SharedPads { joined: vec![("team".into(), at("pad"))], all: None };
        let env = crate::tool::PlanEnv { workspace: at("proj"), scratch: at("scratch"), shared, home: h.root.clone(), project: None };
        let list = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let look = |read: &[&str], write: &[&str], command: &[&str], cwd: &str, projects: bool| {
            let (read, write, command, cwd) = (list(read), list(write), list(command), at(cwd));
            let decl = stewpot_protocol::CapabilityDecl { fs_read: read, fs_write: write, ..crate::tool::Tool::spec(&crate::tools::ReadTool).capabilities };
            let written = writes(&env, &[at("open")], &decl.fs_write)?;
            reads(&env, &[at("open")], &decl, &written, &Made { command: &command, mine: !projects, projects, cwd: &cwd })
        };
        let opens = |r: &Result<Option<Reads>, String>, p: &str| r.as_ref().unwrap().as_ref().unwrap().open.iter().any(|o| at(p).starts_with(o));
        let (docs, full) = (["workspace/docs"], at("proj/docs").display().to_string());
        let forms = ["workspace/docs", "workspace/docs/*.md", &full, &format!("{full}/*.md")];
        for form in forms {
            let r = look(&[form], &[], &["/bin/echo"], "proj/docs", false);
            assert_eq!(["proj/docs/plan.md", "proj/README.md", "secret/x", "scratch/tmp/x"].map(|p| opens(&r, p)), [true, false, false, true], "{form}");
        }
        assert_eq!(look(&["/"], &[], &["/bin/echo"], "proj", false), Ok(None));
        for form in ["*.md", "**/*.md", "docs", "/*/x"] {
            assert!(look(&["workspace", form], &[], &["/bin/echo"], "proj", false).unwrap_err().contains("which folder"), "{form}");
        }
        // A program in the project opens itself and its own folder, but never all of the project.
        for projects in [true, false] {
            let r = look(&docs, &[], &["../check.sh"], "proj/docs", projects);
            assert_eq!(["proj/check.sh", "proj/README.md"].map(|p| opens(&r, p)), [true, false]);
            let r = look(&docs, &[], &["/bin/sh", &at("proj/check.sh").display().to_string()], "proj/docs", projects);
            assert_eq!(["proj/check.sh", "proj/README.md"].map(|p| opens(&r, p)), [!projects, false]);
            let r = look(&docs, &[], &["/bin/sh", &format!("--rcfile={}", at("proj/check.sh").display())], "proj/docs", projects);
            assert_eq!(["proj/check.sh", "proj/README.md"].map(|p| opens(&r, p)), [!projects, false]);
        }
        let r = look(&["workspace", "shared:team"], &["~/out"], &["/bin/echo"], "proj", false);
        assert_eq!(["pad/x", "out/x", "secret/x"].map(|p| opens(&r, p)), [true, true, false]);
        // Links that lead out, each in a place where somebody else can make one.
        #[cfg(unix)]
        {
            std::fs::rename(at("proj/docs"), at("proj/before")).unwrap();
            h.link("../secret", "proj/docs");
            h.link("../secret", "pad/data");
            h.link("../secret", "out/data");
            for form in forms.iter().copied().chain(["shared:team/data"]) {
                assert!(look(&["workspace", form], &[], &["/bin/echo"], "proj", false).unwrap_err().contains("another place"), "{form}");
            }
            assert!(look(&["workspace", "~/out/data"], &["~/out"], &["/bin/echo"], "proj", false).unwrap_err().contains("another place"));
            assert!(look(&["workspace"], &["~/out", "~/out/data"], &["/bin/echo"], "proj", false).unwrap_err().contains("another place"));
            // The agent's commands can make links in what the user opened for them.
            assert!(look(&["workspace", "~/open/in"], &["~/open/in"], &["/bin/echo"], "proj", false).is_ok());
            std::fs::rename(at("open/in"), at("open/before")).unwrap();
            h.link("../secret", "open/in");
            for (read, write) in [("~/open/in", "scratch"), ("workspace", "~/open/in")] {
                assert!(look(&["workspace", read], &[write], &["/bin/echo"], "proj", false).unwrap_err().contains("another place"), "{read} {write}");
            }
            assert!(look(&[], &["workspace/docs"], &["/bin/echo"], "proj", false).unwrap_err().contains("another place"));
            std::fs::rename(at("scratch/tmp"), at("scratch/before")).unwrap();
            h.link("../secret", "scratch/tmp");
            assert!(look(&["workspace"], &[], &["/bin/echo"], "proj", false).unwrap_err().contains("temporary files"));
        }
    }
}
