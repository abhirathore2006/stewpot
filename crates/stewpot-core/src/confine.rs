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
        match (&self.server, &self.hook) {
            (Some(_), Some(_)) | (None, None) => Some("it must name a server or a hook"),
            (Some(_), None) if self.from.is_empty() => Some("it must say where the server comes from"),
            _ => None,
        }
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
            (Some(s), _, _) => a.from == place && a.server.as_deref() == Some(s),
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
    /// Its deny rules.
    pub deny: &'a [policy::Rule],
    /// What one command may use.
    pub limits: ResourceLimits,
}

/// How a server or hook is started inside the sandbox.
#[derive(Clone)]
pub struct Confined {
    backend: Arc<dyn Sandbox>,
    profile: SandboxProfile,
    /// Its home, made when it starts. `None`: that of the user.
    home: Option<PathBuf>,
    cwd: Option<PathBuf>,
    /// What to write in the config to give it more, up to the values.
    setting: String,
    what: &'static str,
}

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
    /// Memory and processes. A server runs for hours, so its time is not limited.
    pub limits: ResourceLimits,
}

impl ServerRun {
    /// Text that differs between two that may do different things, so that they share no process.
    pub fn key(&self) -> String {
        let l = (self.limits.memory_bytes, self.limits.processes);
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
        .filter_map(|r| match &r.matcher {
            policy::Matcher::Path(p) | policy::Matcher::Read(p) | policy::Matcher::Write(p) => match p {
                policy::PathPattern::Under(d) | policy::PathPattern::Exact(d) => {
                    Some((PathBuf::from(d), r.layer == policy::Layer::System && r.id.starts_with("default.") && !own(&r.id)))
                }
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
    p.is_absolute().then(|| crate::paths::normalize(&p))
}

/// The user's home, or a folder that holds it. A program found there must not open all of it.
fn too_wide(p: &Path, home: &Path) -> bool {
    p.parent().is_none() || home.starts_with(p) || p == home.join(".local") || p == home.join(".config")
}

fn on_path(program: &str, path: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.is_absolute() {
        return Some(p.to_path_buf());
    }
    if p.components().count() > 1 {
        return cwd.map(|d| d.join(p));
    }
    std::env::split_paths(path).map(|d| d.join(p)).find(|c| c.is_file())
}

/// Where a program and what belongs to it is installed: `x` of `x/bin/program`, otherwise its folder,
/// also of what links lead to and of the interpreter a script names.
fn installed(program: &str, path: &str, cwd: Option<&Path>, home: &Path) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    let mut todo = vec![program.to_string()];
    let mut seen = 0;
    while let Some(p) = todo.pop() {
        seen += 1;
        let Some(file) = on_path(&p, path, cwd).filter(|_| seen < 8) else { continue };
        // Every link on the way, as a program may be asked for by any of these names.
        let mut hops = vec![file.clone()];
        while let Some(to) = std::fs::read_link(&hops[hops.len() - 1]).ok().filter(|_| hops.len() < 8) {
            let from = hops[hops.len() - 1].parent().unwrap_or(Path::new("/")).to_path_buf();
            hops.push(lexical(&from.join(to)));
        }
        hops.extend(std::fs::canonicalize(&file));
        for f in &hops {
            let Some(dir) = f.parent() else { continue };
            let bin = dir.file_name().is_some_and(|n| n == "bin" || n == "sbin");
            let whole = dir.parent().filter(|_| bin).filter(|p| !too_wide(p, home));
            // What npm installs is a script deep in its package, which needs its neighbours.
            let modules = f.ancestors().filter(|a| a.file_name().is_some_and(|n| n == "node_modules")).last();
            for d in [whole.or(Some(dir)), modules].into_iter().flatten() {
                if !too_wide(d, home) {
                    out.insert(d.to_path_buf());
                } else {
                    out.insert(f.clone());
                }
            }
        }
        // `#!/usr/bin/env -S node --flag`, or `#!/path/to/python`.
        if let Some(line) = first_line(&file) {
            let words: Vec<&str> = line.split_whitespace().collect();
            let env = words.first().is_some_and(|w| w.ends_with("/env"));
            todo.extend(words.iter().skip(usize::from(env)).find(|w| !w.starts_with('-') && !w.contains('=')).map(|w| w.to_string()));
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

fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// What a path among the arguments of the user's own server opens for reading: a folder, or a file
/// with the project around it, as `node ~/x/dist/index.js` needs `~/x/node_modules`.
fn named(arg: &str, home: &Path) -> Option<PathBuf> {
    let p = Path::new(arg.split_once('=').filter(|(k, _)| k.starts_with('-')).map_or(arg, |(_, v)| v));
    if !p.is_absolute() || !p.exists() {
        return None;
    }
    if p.is_dir() {
        return Some(p.to_path_buf());
    }
    let project = |d: &&Path| ["package.json", "pyproject.toml", "go.mod", "Cargo.toml", ".git"].iter().any(|m| d.join(m).exists());
    let around = p.ancestors().skip(1).take_while(|d| !too_wide(d, home)).find(project);
    Some(around.or(p.parent().filter(|d| !too_wide(d, home))).unwrap_or(p).to_path_buf())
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

/// How to start `server`, a program on this computer.
pub fn server(around: &Around, allow: &[AllowToml], server: &Loaded) -> ServerRun {
    let (spec, from) = (&server.spec, &server.from);
    let limits = ResourceLimits { cpu_secs: None, ..around.limits.clone() };
    let grant = granted(allow, from, Some(&spec.name), None, spec.sandbox.as_ref());
    if grant.off || !around.sandbox.is_enforcing() {
        return ServerRun { sandbox: None, limits };
    }
    let user = matches!(from, Whose::User | Whose::Client);
    // Of its own, so that servers cannot change each other's downloads. What it is called and where it
    // is from decide which: the next version finds its files again.
    let id = crate::ids::sha256_hex(format!("{}\0{}\0{}", around.owner, from.written(), spec.name).as_bytes());
    let label: String = spec.name.chars().filter(|c| c.is_ascii_alphanumeric() || "-_".contains(*c)).take(30).collect();
    let own_home = crate::paths::normalize(around.data_dir).join("servers").join(format!("{label}-{}", &id[..12]));

    let path = spec.env.get("PATH").cloned().or_else(|| std::env::var("PATH").ok()).unwrap_or_default();
    let cwd = match (&spec.cwd, from) {
        (Some(d), _) => PathBuf::from(d),
        (None, Whose::Folder(d)) => d.clone(),
        _ => own_home.clone(),
    };
    let mut read: BTreeSet<PathBuf> = std::env::split_paths(&path).filter(|d| d.is_absolute() && !too_wide(d, around.home)).collect();
    if let Some(c) = &spec.command {
        read.extend(installed(c, &path, Some(&cwd), around.home));
    }
    if user {
        read.extend(spec.args.iter().filter_map(|a| named(a, around.home)));
        read.extend(spec.cwd.iter().map(PathBuf::from));
    }
    if let Whose::Folder(d) = from {
        read.insert(d.clone());
    }
    let mut own = server.own.clone();
    own.push((own_home.clone(), true));
    let mut profile = profile(around, &grant, own, read.into_iter().collect());
    if cfg!(target_os = "linux") && profile.network == NetworkAccess::Any {
        // Often a link to a place that is not shown otherwise.
        profile.read_roots.extend(std::fs::canonicalize("/etc/resolv.conf"));
    }
    profile.limits = limits.clone();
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
        }),
        limits,
    }
}

/// How a hook runs, given what a command of the agent may do. `None`: outside the sandbox.
pub(crate) fn hook(around: &Around, allow: &[AllowToml], h: &crate::config::HookDef, command: SandboxProfile) -> Option<Confined> {
    let from = &h.extra.from;
    let grant = granted(allow, from, None, Some(&h.name), h.sandbox.as_ref());
    if grant.off || !around.sandbox.is_enforcing() {
        return None;
    }
    let mut p = profile(around, &grant, h.extra.own.clone(), vec![]);
    p.read_roots.clear();
    p.write_roots.extend(command.write_roots);
    p.network = match (p.network, command.network) {
        (NetworkAccess::Any, _) | (_, NetworkAccess::Any) => NetworkAccess::Any,
        (NetworkAccess::Hosts(a), NetworkAccess::Hosts(b)) => NetworkAccess::Hosts(a.into_iter().chain(b).collect()),
        (NetworkAccess::None, x) | (x, NetworkAccess::None) => x,
    };
    // Starting a proxy for every run of a hook would take longer than most hooks.
    p.refused = None;
    p.limits = around.limits.clone();
    Some(Confined {
        backend: around.sandbox.clone(),
        profile: p,
        home: None,
        cwd: None,
        setting: match from {
            Whose::User => "# with the hook, in [[hooks]]\n".to_string(),
            Whose::Approved(id) => format!("[[sandbox.allow]]\nhook = {}", quoted(&id[..id.len().min(12)])),
            _ => format!("[[sandbox.allow]]\nfrom = {}\nhook = {}", quoted(&from.written()), quoted(&h.name)),
        },
        what: "hook",
    })
}

/// The part that servers and hooks have in common.
fn profile(around: &Around, grant: &SandboxGrant, own: Vec<(PathBuf, bool)>, mut read_roots: Vec<PathBuf>) -> SandboxProfile {
    let deny = denied(around.deny);
    let mut exceptions = own.clone();
    let mut write_roots: Vec<PathBuf> = own.iter().filter(|o| o.1).map(|o| o.0.clone()).collect();
    read_roots.extend(own.iter().map(|o| o.0.clone()));
    for (list, write) in [(&grant.read, false), (&grant.write, true)] {
        for p in list.iter().filter_map(|w| place(w, around.home)) {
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
    SandboxProfile {
        read_roots,
        write_roots,
        deny_paths: deny.into_iter().map(|d| d.0).collect(),
        exceptions,
        network,
        credentials: None,
        refused: Some(Refused::default()),
        limits: ResourceLimits::default(),
    }
}

/// A string in TOML.
fn quoted(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

fn key(name: &str) -> String {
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
    "fetch failed",
    "connection error",
    "connection refused",
    "proxy",
];

impl Confined {
    /// `cmd` as it has to be started, with its folders made.
    pub fn wrap(&self, mut cmd: CommandSpec, own_env: &std::collections::BTreeMap<String, String>) -> Result<CommandSpec, SandboxError> {
        if let Some(home) = &self.home {
            let tmp = home.join("tmp");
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
            if self.profile.network != NetworkAccess::Any {
                // Without it, Node's `fetch` does not know about proxies.
                set("NODE_USE_ENV_PROXY", "1".into());
            }
        }
        if let Some(d) = &self.cwd {
            cmd.cwd = d.clone();
        }
        self.backend.wrap(cmd, &self.profile)
    }

    /// Whether what a program printed looks as if something was refused.
    pub fn looks_refused(&self, text: &str) -> bool {
        let hosts = self.profile.refused.as_ref().is_some_and(|r| !r.hosts().is_empty());
        let low = text.to_ascii_lowercase();
        hosts || SIGNS.iter().any(|s| low.contains(s))
    }

    /// For the user: what may have been refused, given what the program printed, and what to write to
    /// allow it.
    pub fn help(&self, text: &str) -> String {
        let hosts = self.profile.refused.as_ref().map(Refused::hosts).unwrap_or_default();
        let files = self.refused_files(text);
        if !self.looks_refused(text) {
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
            NetworkAccess::Any => "the whole network".to_string(),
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
        for line in text.lines().filter(|l| SIGNS.iter().any(|s| l.to_ascii_lowercase().contains(s))) {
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
fn make_private(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

#[cfg(not(unix))]
fn make_private(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn what_belongs_to_a_program_is_found_without_opening_the_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap();
        let put = |p: &str, text: &str| {
            let p = home.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        put(".nvm/v20/bin/node", "");
        put(".nvm/v20/lib/node_modules/npm/bin/npx.js", "#!/usr/bin/env -S node --x\n");
        std::os::unix::fs::symlink("../lib/node_modules/npm/bin/npx.js", home.join(".nvm/v20/bin/npx")).unwrap();
        put(".local/bin/uvx", "");
        put("bin/mine", "");
        put("tools/venv/bin/py", "");
        put("tools/run", &format!("#!{}\n", home.join("tools/venv/bin/py").display()));
        let path = [".nvm/v20/bin", ".local/bin", "bin"].map(|d| home.join(d).display().to_string()).join(":");
        let of = |p: &str| installed(p, &path, None, &home).into_iter().map(|p| p.strip_prefix(&home).unwrap().display().to_string()).collect::<Vec<_>>();
        assert_eq!(of("npx"), [".nvm/v20", ".nvm/v20/lib/node_modules", ".nvm/v20/lib/node_modules/npm"]);
        assert_eq!(of("uvx"), [".local/bin"]);
        assert_eq!(of("mine"), ["bin"]);
        assert_eq!(of(&home.join("tools/run").display().to_string()), ["tools", "tools/venv"]);
        // One that lies in the home itself opens only itself.
        put("loose", "");
        assert_eq!(of(&home.join("loose").display().to_string()), ["loose"]);
        assert!(of("nowhere").is_empty());
    }

    #[test]
    fn the_sessions_folder_is_filled_in_and_then_nothing_is_shared() {
        let grant = SandboxGrant { read: vec!["${cwd}/docs".into()], ..Default::default() };
        let mut a: McpServerSpec = serde_json::from_value(serde_json::json!({"name": "a", "args": ["--root=${workspace}"]})).unwrap();
        a.sandbox = Some(grant);
        for_session(&mut a, Path::new("/w"));
        assert_eq!((a.args[0].as_str(), a.sandbox.unwrap().read[0].as_str(), a.instance.as_str()), ("--root=/w", "/w/docs", "per_session"));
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
}
