//! The `Tool` interface, the context tools reach the world through, and the
//! conversion from capability declarations to policy capabilities.
//!
//! Every tool, built-in or not, is a spec, a planner and an executor. The planner
//! resolves what a call will touch so the policy pipeline can decide it before it
//! runs. The executor gets a [`ToolContext`], which checks each file access against
//! the approved action and runs every subprocess through the sandbox (TOOL-5).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use stewpot_policy as policy;
use stewpot_protocol::{CapabilityDecl, Effect, FileChange, ToolSpec};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::confine::PartRun;
use crate::paths::{normalize, to_policy_path};
use crate::sandbox::{run_command_waiting, CommandSpec, ExecOutput, Sandbox, SandboxProfile};
use crate::secrets::SecretsBroker;

/// The environment a planner resolves paths against.
#[derive(Clone, Debug)]
pub struct PlanEnv {
    /// Workspace root, canonical.
    pub workspace: PathBuf,
    /// Scratch root, canonical.
    pub scratch: PathBuf,
    /// Scratchpads it shares with other sessions (SCR-8).
    pub shared: crate::scratch::SharedPads,
    /// Home directory.
    pub home: PathBuf,
    /// The project, when the workspace is a copy of it.
    pub project: Option<PathBuf>,
}

impl PlanEnv {
    /// Its own scratchpad, and those it shares.
    pub(crate) fn scratchpads(&self) -> Vec<PathBuf> {
        [&self.scratch].into_iter().chain(self.shared.joined.iter().map(|s| &s.1)).cloned().collect()
    }

    /// `shared:NAME/PATH`, when it shares that one.
    fn in_shared(&self, p: &str) -> Option<(&Path, String)> {
        let (name, rest) = p.strip_prefix("shared:").map(|r| r.split_once('/').unwrap_or((r, "")))?;
        let (_, at) = self.shared.joined.iter().find(|s| s.0 == name)?;
        Some((at, rest.trim_start_matches('/').to_string()))
    }

    /// Where the project and the agent have their files: the workspace, the project it is a copy of, the repositories
    /// around them and the scratchpad. A home folder that is a repository is not one of them.
    pub(crate) fn project_folders(&self) -> Vec<PathBuf> {
        let mut out = self.scratchpads();
        for p in [Some(&self.workspace), self.project.as_ref()].into_iter().flatten() {
            out.push(p.clone());
            out.extend(p.ancestors().skip(1).filter(|a| !self.home.starts_with(a) && a.join(".git").exists()).map(PathBuf::from));
        }
        out
    }

    /// Resolve a path from tool input: relative paths are relative to the workspace,
    /// `scratch:` goes to the scratch root, `shared:NAME/` to a shared one, `~/` to home.
    /// Symlinks in existing ancestors are resolved, so `..` and links cannot escape a check.
    pub fn resolve(&self, p: &str) -> PathBuf {
        let raw = if let Some(rest) = p.strip_prefix("scratch:") {
            self.scratch.join(rest.trim_start_matches('/'))
        } else if let Some((at, rest)) = self.in_shared(p) {
            at.join(rest)
        } else if let Some(rest) = p.strip_prefix("~/") {
            self.home.join(rest)
        } else {
            let pb = PathBuf::from(p);
            if pb.is_absolute() {
                pb
            } else {
                self.workspace.join(pb)
            }
        };
        normalize(&raw)
    }
}

/// What a call will touch, resolved before it runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CallPlan {
    /// Paths read.
    pub reads: Vec<PathBuf>,
    /// Paths written.
    pub writes: Vec<PathBuf>,
    /// Hosts contacted.
    pub hosts: Vec<String>,
    /// Shell pipelines, each a list of argv stages, nested shells included.
    pub pipelines: Vec<Vec<Vec<String>>>,
    /// Effect of this particular call.
    pub effect: Option<Effect>,
    /// One-line summary for approval prompts.
    pub summary: String,
    /// MCP server and tool, for MCP calls.
    pub mcp: Option<(String, String)>,
    /// Why a person has to answer for this call: no rule, reviewer or lead agent does. Dangerous mode asks nobody.
    pub person: Option<String>,
}

/// A tool error.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ToolError {
    /// The input did not match the schema.
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// Access outside the approved action.
    #[error("access denied: {0}")]
    Denied(String),
    /// The tool failed.
    #[error("{0}")]
    Failed(String),
    /// Timed out.
    #[error("timed out")]
    Timeout,
    /// Cancelled.
    #[error("cancelled")]
    Cancelled,
}

/// What a tool returns.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolResult {
    /// Text for the model.
    pub output: String,
    /// True when the call failed in a way the model should see as an error.
    pub is_error: bool,
    /// Files changed (TOOL-4).
    pub changes: Vec<FileChange>,
    /// Task ID, for long-running tools.
    pub task_id: Option<String>,
    /// Where the output came from, when that is not the tool itself.
    pub provenance: Option<stewpot_protocol::Provenance>,
    /// The result as data, for a page. The model gets `output`.
    pub data: Option<Value>,
    /// What people see with it (ADP-7). The model gets `output`.
    pub ui: Vec<stewpot_protocol::UiContent>,
}

/// What an MCP server says about a tool of its own (MCP Apps).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OfServer {
    /// Name of the server.
    pub server: String,
    /// The server's name for the tool.
    pub name: String,
    /// What to call it.
    pub title: String,
    /// The address of the page for its results: `ui://…`.
    pub page: Option<String>,
    /// The model may call it.
    pub for_model: bool,
    /// Pages of this server may call it.
    pub for_pages: bool,
}

impl ToolResult {
    /// A plain successful result.
    pub fn ok(output: impl Into<String>) -> Self {
        ToolResult { output: output.into(), ..Default::default() }
    }

    /// An error result the model should see.
    pub fn error(output: impl Into<String>) -> Self {
        ToolResult { output: output.into(), is_error: true, ..Default::default() }
    }
}

/// A tool.
#[async_trait]
pub trait Tool: Send + Sync {
    /// Its spec.
    fn spec(&self) -> ToolSpec;

    /// Resolve what a call will touch.
    fn plan(&self, input: &Value, env: &PlanEnv) -> Result<CallPlan, ToolError>;

    /// For a tool whose call writes one file, and nothing but that: what would be in the file, given
    /// what is in it now, or why the call would fail. Whoever is asked about the call is shown it, so
    /// `run` has to do the same. `None` for any other tool.
    fn would_write(&self, _input: &Value, _before: Option<&str>, _mask: Option<&crate::masking::Masker>) -> Option<Result<String, String>> {
        None
    }

    /// Which MCP server it is from. `None` for any other tool.
    fn of_server(&self) -> Option<&OfServer> {
        None
    }

    /// The page for its results, read from the server.
    async fn page(&self) -> Result<String, String> {
        Err("this tool has no page".into())
    }

    /// A task that a call of this tool started at its server, by the server's ID.
    fn server_task(&self, _id: &str) -> Option<Arc<dyn crate::tasks::ServerTask>> {
        None
    }

    /// Run an approved call.
    async fn run(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError>;
}

/// The only way a running tool reaches files, processes and secrets (TOOL-5).
#[derive(Clone)]
pub struct ToolContext {
    /// Call ID.
    pub call_id: String,
    /// Planning environment.
    pub env: PlanEnv,
    /// The action the pipeline approved.
    pub approved: policy::Action,
    /// Sandbox backend.
    pub sandbox: Arc<dyn Sandbox>,
    /// Profile narrowed to the tool's declaration (SBX-4).
    pub profile: SandboxProfile,
    /// Cancellation for interrupts.
    pub cancel: CancellationToken,
    /// Streamed output.
    pub output: Option<mpsc::UnboundedSender<String>>,
    /// Secrets broker.
    pub secrets: Arc<dyn SecretsBroker>,
    /// Secret names the tool declared.
    pub declared_secrets: Vec<String>,
    /// Environment variables subprocesses may inherit.
    pub env_allow: Vec<String>,
    /// W3C `traceparent` to hand on, when telemetry is on (TEL-6).
    pub traceparent: Option<String>,
    /// Asks the user something the tool needs. The time they take is not the tool's.
    pub ask: Option<Arc<dyn crate::questions::AskUser>>,
    /// What the session hides, for a tool that writes back what the model saw (MSK-4).
    pub mask: Option<Arc<crate::masking::Masker>>,
    /// Which file, and what in it, the user saw when they allowed the call ([`crate::masking::Masker::state`]).
    /// It comes with the input of the call.
    pub shown: Option<(String, Value)>,
    /// How its programs start, for a part of a plugin that says what it may use, or why they cannot.
    pub confined: Option<Result<crate::confine::PartRun, String>>,
    /// The folders that the user opened for the agent's commands, which can therefore make links there.
    pub opened: Vec<PathBuf>,
}

/// Whether a call may read or write `p` at all, whatever was approved.
pub(crate) fn denied(profile: &SandboxProfile, p: &Path, write: bool) -> bool {
    let s = to_policy_path(p);
    // A closed path that is open again for reading, as the project is for a session in a copy.
    let open = |d: &PathBuf| profile.exceptions.iter().any(|(e, w)| e == d && (*w || !write));
    profile.deny_paths.iter().any(|d| policy::is_under(&to_policy_path(d), &s) && !open(d)) || profile.denied.path(&s, write)
}

/// Check that a call that does `action` may read `p`.
pub(crate) fn may_read(profile: &SandboxProfile, action: &policy::Action, p: &Path) -> Result<(), ToolError> {
    if denied(profile, p, false) {
        return Err(ToolError::Denied(format!("{} is on the deny list", p.display())));
    }
    if ToolContext::approved_contains(&action.reads, p) || ToolContext::approved_contains(&action.writes, p) {
        Ok(())
    } else {
        Err(ToolError::Denied(format!("read of {} was not approved", p.display())))
    }
}

impl ToolContext {
    fn approved_contains(list: &[String], p: &Path) -> bool {
        let s = to_policy_path(p);
        list.iter().any(|x| x == &s || policy::is_under(x, &s))
    }

    /// Check that `p` was approved for reading and is not on the deny list.
    pub fn check_read(&self, p: &Path) -> Result<(), ToolError> {
        may_read(&self.profile, &self.approved, p)
    }

    /// Check that `p` was approved for writing.
    pub fn check_write(&self, p: &Path) -> Result<(), ToolError> {
        if denied(&self.profile, p, true) {
            return Err(ToolError::Denied(format!("{} is on the deny list", p.display())));
        }
        if Self::approved_contains(&self.approved.writes, p) {
            Ok(())
        } else {
            Err(ToolError::Denied(format!("write to {} was not approved", p.display())))
        }
    }

    /// Read a file the call was approved to read.
    pub async fn read_file(&self, p: &Path) -> Result<Vec<u8>, ToolError> {
        // A link may have come after the call was allowed.
        let p = &crate::paths::normalize(p);
        self.check_read(p)?;
        tokio::fs::read(p).await.map_err(|e| ToolError::Failed(format!("{}: {e}", p.display())))
    }

    /// What is in a file now, for a call that writes it anew. An error when the user allowed the
    /// change of a file that had something else in it.
    pub async fn read_before(&self, p: &Path) -> Result<Option<String>, ToolError> {
        let bytes = match tokio::fs::try_exists(p).await {
            Ok(true) => Some(self.read_file(p).await?),
            _ => None,
        };
        if let (Some((shown, input)), Some(mask)) = (&self.shown, &self.mask) {
            if *shown != mask.state(p, bytes.as_deref(), input) {
                return Err(ToolError::Failed(format!(
                    "Not written: {} changed after the user was shown this change and allowed it. Read it again, and ask again.",
                    p.display()
                )));
            }
        }
        Ok(bytes.map(|b| String::from_utf8_lossy(&b).into_owned()))
    }

    /// Write a file the call was approved to write.
    pub async fn write_file(&self, p: &Path, data: &[u8]) -> Result<(), ToolError> {
        // A link may have come after the call was allowed.
        let p = &crate::paths::normalize(p);
        self.check_write(p)?;
        if let Some(pad) = self.profile.limits.scratch.iter().find(|s| s.holds(p)).cloned() {
            let old = std::fs::symlink_metadata(p).ok().map(|m| m.len());
            let more = (data.len() as u64).saturating_sub(old.unwrap_or(0));
            let fits = tokio::task::spawn_blocking(move || pad.take(more, old.is_none())).await.map_err(|e| ToolError::Failed(e.to_string()))?;
            fits.map_err(|o| ToolError::Failed(format!("Nothing was written: {}", o.scratch().unwrap_or_default())))?;
        }
        if let Some(parent) = p.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|e| ToolError::Failed(e.to_string()))?;
        }
        let mut how = tokio::fs::OpenOptions::new();
        how.write(true).create(true).truncate(true);
        // Nor one that comes now.
        #[cfg(unix)]
        how.custom_flags(libc::O_NOFOLLOW);
        let write = async {
            let mut f = how.open(p).await?;
            f.write_all(data).await?;
            f.flush().await
        };
        write.await.map_err(|e| ToolError::Failed(format!("{}: {e}", p.display())))
    }

    /// Get a declared secret by name (SEC-1). The value never enters the model context.
    pub fn secret(&self, name: &str) -> Result<String, ToolError> {
        if !self.declared_secrets.iter().any(|s| s == name) {
            return Err(ToolError::Denied(format!("secret {name} was not declared")));
        }
        self.secrets.get(name).ok_or_else(|| ToolError::Failed(format!("secret {name} is not available")))
    }

    /// Run a command through the sandbox, with the profile's limits.
    pub async fn run(&self, mut cmd: CommandSpec) -> Result<ExecOutput, ToolError> {
        if self.approved.pipelines.is_empty() {
            return Err(ToolError::Denied("process execution was not approved".into()));
        }
        if cmd.env.is_empty() {
            cmd.env = crate::sandbox::allowlisted_env(&self.env_allow);
        }
        // Temporary files go to the scratchpad, the only temp dir the sandbox lets commands write.
        let tmp = self.env.scratch.join("tmp");
        let _ = std::fs::create_dir_all(&tmp);
        let tmp_s = tmp.to_string_lossy().into_owned();
        // ~ in commands means the same home the policy planned with.
        cmd.env.insert("HOME".into(), self.env.home.to_string_lossy().into_owned());
        for k in ["TMPDIR", "TMP", "TEMP"] {
            cmd.env.insert(k.into(), tmp_s.clone());
        }
        let wrapped = match &self.confined {
            Some(Err(why)) => return Err(ToolError::Denied(why.clone())),
            Some(Ok(PartRun::Inside(c))) => c.wrap(cmd, &Default::default()),
            Some(Ok(PartRun::Outside(vars))) => {
                cmd.env.extend(vars.iter().cloned());
                Ok(cmd)
            }
            None => self.sandbox.wrap(cmd, &self.profile),
        };
        let wrapped = wrapped.map_err(|e| ToolError::Failed(e.to_string()))?;
        let waited = || self.profile.credentials.as_ref().map_or(Duration::ZERO, |c| c.gate.waited());
        let mut out = run_command_waiting(&wrapped, &self.profile.limits, &self.cancel, self.output.clone(), &waited)
            .await
            .map_err(|e| ToolError::Failed(format!("could not start process: {e}")))?;
        // It may have ended before anybody looked, or been over already.
        if out.over.is_none() {
            let pads = self.profile.limits.scratch.clone();
            let full = tokio::task::spawn_blocking(move || pads.iter().find_map(|p| p.over(None))).await.ok().flatten();
            if let Some(why) = full.and_then(|o| o.scratch()) {
                out.output.push_str(&format!("\n[Stewpot: {why}]"));
            }
        }
        Ok(out)
    }

    /// Timeout for this call.
    pub fn timeout(&self) -> Duration {
        self.profile.limits.wall
    }
}

/// Windows verbatim paths (`\\?\C:\x`, `\\?\UNC\host\share`) are not globs, whatever the `?` says.
pub(crate) fn unverbatim(scope: &str) -> String {
    match scope.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => scope.strip_prefix(r"\\?\").unwrap_or(scope).to_string(),
    }
}

/// Expand one path scope from a declaration into policy patterns.
pub fn expand_path_scope(scope: &str, env: &PlanEnv) -> policy::PathPattern {
    let plain = unverbatim(scope);
    let scope = plain.as_str();
    let ws = to_policy_path(&env.workspace);
    let scratch = to_policy_path(&env.scratch);
    let home = to_policy_path(&env.home);
    let has_glob = |s: &str| s.contains('*') || s.contains('?');
    let (base, rest) = if scope == "workspace" {
        return policy::PathPattern::Under(ws);
    } else if scope == "scratch" {
        return policy::PathPattern::Under(scratch);
    } else if scope == "/" || scope == "*" {
        return policy::PathPattern::Under("/".into());
    } else if let Some(r) = scope.strip_prefix("workspace/") {
        (ws, r.to_string())
    } else if let Some(r) = scope.strip_prefix("scratch/") {
        (scratch, r.to_string())
    } else if let Some((at, r)) = env.in_shared(scope) {
        (to_policy_path(at), r)
    } else if let Some(r) = scope.strip_prefix("~/") {
        (home, r.to_string())
    } else {
        return if has_glob(scope) {
            glob(&scope.replace('\\', "/"))
        } else if std::path::Path::new(scope).is_absolute() {
            // Canonical form, like the paths tools report: `\\?\C:\x` becomes `C:/x`, and
            // `/var/x` becomes `/private/var/x` on macOS, so user rules match.
            policy::PathPattern::Under(to_policy_path(&crate::paths::normalize(std::path::Path::new(scope))))
        } else {
            policy::PathPattern::Under(scope.trim_end_matches('/').into())
        };
    };
    let joined = format!("{}/{}", base.trim_end_matches('/'), rest);
    if has_glob(&joined) {
        glob(&joined)
    } else {
        policy::PathPattern::Under(joined.trim_end_matches('/').into())
    }
}

/// The folder or file that a scope names, as it is written: a link in it is not followed yet. Of a pattern, the folder
/// that it begins in.
#[derive(Debug, PartialEq)]
pub(crate) enum Named {
    All,
    At(PathBuf),
    /// A shared scratchpad that this session does not have.
    Nothing,
}

/// See [`Named`]. An error for what begins nowhere, such as `*.md`.
pub(crate) fn named_by(scope: &str, env: &PlanEnv) -> Result<Named, String> {
    let (base, rest) = match scope {
        "/" | "*" => return Ok(Named::All),
        "workspace" => (env.workspace.clone(), ""),
        "scratch" => (env.scratch.clone(), ""),
        s => match (s.strip_prefix("workspace/"), s.strip_prefix("scratch/"), s.strip_prefix("~/")) {
            (Some(r), ..) => (env.workspace.clone(), r),
            (_, Some(r), _) => (env.scratch.clone(), r),
            (.., Some(r)) => (env.home.clone(), r),
            _ if s.starts_with("shared:") => match env.in_shared(s) {
                Some((at, _)) => (at.to_path_buf(), s.split_once('/').map_or("", |r| r.1)),
                None => return Ok(Named::Nothing),
            },
            _ => (PathBuf::new(), s),
        },
    };
    let mut at = base.clone();
    for part in Path::new(rest).components().take_while(|c| !c.as_os_str().to_string_lossy().contains(['*', '?'])) {
        // `workspace//etc` is a folder of the project too.
        if base.as_os_str().is_empty() || !matches!(part, std::path::Component::RootDir) {
            at.push(part);
        }
    }
    // A whole drive, or a project at `/`, is a place. The beginning of a pattern such as `/*.md` is too much for one.
    match at.is_absolute() && (at.parent().is_some() || !scope.contains(['*', '?'])) {
        true => Ok(Named::At(at)),
        false => Err(format!("{scope:?} does not say which folder it is in; begin it with workspace/, scratch/, ~/ or a full path")),
    }
}

/// The same for what is forbidden. That holds for a shared scratchpad which this session does not have as well: it can
/// be told the folder. What is allowed or opened does not.
pub(crate) fn expand_denied_scope(scope: &str, env: &PlanEnv) -> policy::PathPattern {
    let other = scope.strip_prefix("shared:").filter(|_| env.in_shared(scope).is_none()).map(|r| r.split_once('/').unwrap_or((r, "")));
    match other.and_then(|(name, rest)| Some(env.shared.of_name(name)?.join(rest.trim_start_matches('/')))) {
        Some(at) => expand_path_scope(&at.to_string_lossy(), env),
        None => expand_path_scope(scope, env),
    }
}

/// A pattern whose fixed folders are in the canonical form that tools report, as for plain paths.
fn glob(s: &str) -> policy::PathPattern {
    let wild = s.find(['*', '?']).unwrap_or(s.len());
    let cut = s[..wild].rfind('/').unwrap_or(0);
    let dir = Path::new(&s[..cut]);
    policy::PathPattern::Glob(match dir.is_absolute() {
        true => format!("{}{}", to_policy_path(&normalize(dir)).trim_end_matches('/'), &s[cut..]),
        false => s.into(),
    })
}

/// Expand one host scope.
pub fn expand_host_scope(scope: &str) -> policy::HostPattern {
    if scope == "*" {
        policy::HostPattern::Any
    } else if let Some(d) = scope.strip_prefix("*.") {
        policy::HostPattern::Domain(ascii(d))
    } else {
        policy::HostPattern::Exact(ascii(scope))
    }
}

/// `bücher.example` as programs ask for it: `xn--bcher-kva.example`.
fn ascii(host: &str) -> String {
    if host.is_ascii() {
        return host.into();
    }
    url::Host::parse(host).map_or_else(|_| host.into(), |h| h.to_string())
}

/// The path scopes of a declaration. Who may use the scratchpad may use the shared ones as well.
pub(crate) fn scopes(all: &[String], env: &PlanEnv) -> Vec<policy::PathPattern> {
    let shared = env.shared.joined.iter().filter(|_| all.iter().any(|s| s == "scratch")).map(|(_, at)| policy::PathPattern::Under(to_policy_path(at)));
    all.iter().map(|s| expand_path_scope(s, env)).chain(shared).collect()
}

/// Turn a declaration into the capabilities the policy pipeline checks.
pub fn policy_capabilities(decl: &CapabilityDecl, env: &PlanEnv) -> policy::Capabilities {
    policy::Capabilities {
        fs_read: scopes(&decl.fs_read, env),
        fs_write: scopes(&decl.fs_write, env),
        network: decl.network.iter().map(|s| expand_host_scope(s)).collect(),
        exec: decl.exec.allowed,
        max_effect: to_policy_effect(decl.effect),
    }
}

/// Protocol effect to policy effect.
pub fn to_policy_effect(e: Effect) -> policy::Effect {
    match e {
        Effect::ReadOnly => policy::Effect::ReadOnly,
        Effect::Mutating => policy::Effect::Mutating,
        Effect::Destructive => policy::Effect::Destructive,
    }
}

/// Build the policy action for a planned call.
pub fn to_action(call_id: &str, tool: &str, plan: &CallPlan, decl: &CapabilityDecl) -> policy::Action {
    policy::Action {
        call_id: call_id.into(),
        tool: tool.into(),
        pipelines: plan.pipelines.clone(),
        reads: plan.reads.iter().map(|p| to_policy_path(p)).collect(),
        writes: plan.writes.iter().map(|p| to_policy_path(p)).collect(),
        hosts: plan.hosts.clone(),
        mcp: plan.mcp.as_ref().map(|(s, t)| policy::McpTarget { server: s.clone(), tool: t.clone() }),
        effect: to_policy_effect(plan.effect.unwrap_or(decl.effect)),
    }
}

/// Compile a tool's JSON Schema. Without `$schema` it is 2020-12, as MCP and the model APIs have it.
/// References to other addresses are never fetched; a schema with one is an error.
pub fn compile_schema(schema: &Value) -> Result<jsonschema::JSONSchema, String> {
    if let Some(r) = remote_ref(schema, 0)? {
        return Err(format!("it refers to {r}, which is not fetched"));
    }
    let mut options = jsonschema::JSONSchema::options();
    match schema.get("$schema") {
        None => drop(options.with_draft(jsonschema::Draft::Draft202012)),
        Some(Value::String(s)) if DIALECTS.contains(&s.trim_end_matches('#')) => {}
        Some(other) => return Err(format!("the dialect {other} is not supported")),
    }
    options.compile(schema).map_err(|e| e.to_string())
}

/// JSON Schema dialects tools can use.
const DIALECTS: [&str; 5] = [
    "http://json-schema.org/draft-04/schema",
    "http://json-schema.org/draft-06/schema",
    "http://json-schema.org/draft-07/schema",
    "https://json-schema.org/draft/2019-09/schema",
    "https://json-schema.org/draft/2020-12/schema",
];

/// The first reference that leads out of the schema. Also limits how deep it may be nested.
fn remote_ref(v: &Value, depth: usize) -> Result<Option<String>, String> {
    if depth > 100 {
        return Err("it is nested too deeply".into());
    }
    let children: Vec<&Value> = match v {
        Value::Object(o) => {
            if let Some(r) = o.get("$ref").and_then(Value::as_str).filter(|r| !r.starts_with('#')) {
                return Ok(Some(r.chars().take(200).collect()));
            }
            o.values().collect()
        }
        Value::Array(a) => a.iter().collect(),
        _ => vec![],
    };
    for c in children {
        if let Some(r) = remote_ref(c, depth + 1)? {
            return Ok(Some(r));
        }
    }
    Ok(None)
}

/// Validate input against a tool's JSON Schema.
pub fn validate_input(schema: &Value, input: &Value) -> Result<(), ToolError> {
    let compiled = compile_schema(schema)
        .map_err(|e| ToolError::InvalidInput(format!("tool schema is invalid: {e}")))?;
    let result = compiled.validate(input);
    if let Err(errors) = result {
        let msgs: Vec<String> = errors.take(3).map(|e| format!("{} at {}", e, e.instance_path)).collect();
        return Err(ToolError::InvalidInput(msgs.join("; ")));
    }
    Ok(())
}

/// A part of a tool's name made safe: ASCII letters, digits, `_` and `-` only, at most 64 bytes.
pub fn name_segment(s: &str) -> String {
    let out: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).take(64).collect();
    if out.is_empty() { "_".into() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemas_are_2020_12_unless_they_say_otherwise() {
        let pair = |more: serde_json::Value| {
            let mut s = serde_json::json!({"type": "object", "unevaluatedProperties": false});
            s.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            validate_input(&s, &serde_json::json!({"a": 1}))
        };
        assert!(pair(serde_json::json!({})).is_err(), "draft-07 does not have this word");
        assert!(pair(serde_json::json!({"$schema": "http://json-schema.org/draft-07/schema#"})).is_ok());
        let not = |s: serde_json::Value| compile_schema(&s).err().unwrap();
        assert!(not(serde_json::json!({"$schema": "https://example.com/mine"})).contains("dialect"));
        assert!(not(serde_json::json!({"properties": {"a": {"$ref": "https://example.com/a.json"}}})).contains("not fetched"));
        assert!(compile_schema(&serde_json::json!({"$defs": {"a": {"type": "string"}}, "$ref": "#/$defs/a"})).is_ok());
    }

    fn env(dir: &std::path::Path) -> PlanEnv {
        PlanEnv { workspace: dir.to_path_buf(), scratch: dir.join("scratch"), shared: Default::default(), home: dir.to_path_buf(), project: None }
    }

    #[test]
    fn verbatim_windows_paths_are_not_globs() {
        let dir = tempfile::tempdir().unwrap();
        for p in [r"\\?\C:\Users\me\.ssh", r"\\?\UNC\host\share\x"] {
            assert!(!matches!(expand_path_scope(p, &env(dir.path())), policy::PathPattern::Glob(_)), "{p}");
        }
    }

    #[test]
    fn literal_rule_paths_use_the_canonical_form() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        let canonical = to_policy_path(&normalize(&real));
        // A rule naming the folder by any spelling matches the canonical paths tools report.
        let p = expand_path_scope(&real.display().to_string(), &env(dir.path()));
        assert_eq!(p, policy::PathPattern::Under(canonical.clone()));
        // `canonicalize` spells it `\\?\C:\...` on Windows; the rule must still match what
        // a tool resolves for the same folder.
        let verbatim = std::fs::canonicalize(&real).unwrap().display().to_string();
        let ws = normalize(dir.path());
        let tool_path = to_policy_path(&env(&ws).resolve("real"));
        let p = expand_path_scope(&verbatim, &env(dir.path()));
        assert_eq!(p, policy::PathPattern::Under(tool_path), "rule from {verbatim}");
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let p = expand_path_scope(&link.display().to_string(), &env(dir.path()));
            assert_eq!(p, policy::PathPattern::Under(canonical));
        }
    }
}
