//! Command hooks (HOOK-1 to HOOK-7).
//!
//! A hook is a program that gets JSON on stdin when something happens. There are three forms:
//!
//! - **Stewpot's own events** (`pre_tool`, `post_tool`, …). A hook may print
//!   `{"decision": "continue" | "reject", "reason": "...", "add_context": "..."}`. Exit code 2
//!   rejects with its output as the reason.
//! - **The events Claude Code and Codex share** (`PreToolUse`, `Stop`, …, see [`SHARED_EVENTS`]),
//!   with the input, output and exit codes those two document, so their scripts run unchanged.
//! - **The hooks of an Agent Plugins plugin**, whose input and output that specification defines.
//!
//! In every form a hook can reject, have the user asked, or add labelled context. It can never
//! grant: "allow" means no opinion. A tool hook that fails or times out rejects the call (HOOK-4).
//! `docs/hooks-and-plugins.md` lists what is supported and where it differs. What goes in and out in the first two
//! forms are the types of [`stewpot_protocol::hooks`], which the schema and the SDKs have too (HOOK-6).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Map, Value};
use stewpot_policy::{HookOutcome, HookVerdict, Mode};
use stewpot_protocol::{
    Given, HookBehavior, HookBlock, MaskPlace, HookEvent, HookInput, HookOutput, HookPermissionDecision, HookPermissionMode, OwnHookDecision, OwnHookEvent, OwnHookInput, OwnHookOutput, ParentKind, SessionId, ToolSpec,
};
use tokio_util::sync::CancellationToken;

use crate::config::HookDef;
use crate::confine::{Around, Confined, Whose};
use crate::eventlog::EventMeta;
use crate::interfaces::HookPost;
use crate::runtime::Runtime;
use crate::tool::Tool;
use crate::sandbox::{allowlisted_env, run_streams, CommandSpec, ResourceLimits};
use crate::session::{lock, Session};
use crate::shellparse;

/// The events shared with Claude Code and Codex that Stewpot fires.
pub const SHARED_EVENTS: &[&str] = &[
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "UserPromptSubmit",
    "Stop",
    "SubagentStart",
    "SubagentStop",
    "SessionStart",
    "SessionEnd",
    "PreCompact",
    "PostCompact",
    "Interrupt",
    "Notification",
];

/// The events of the Agent Plugins specification.
pub const PORTABLE_EVENTS: &[&str] = &["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop"];

/// Stewpot's own event names that fire.
pub const OWN_EVENTS: &[&str] = &[
    "session_start",
    "session_end",
    "user_prompt",
    "pre_model",
    "post_model",
    "pre_tool",
    "post_tool",
    "pre_compact",
    "subagent_start",
    "subagent_stop",
    "stop",
    "task_updated",
    "message_received",
];

/// Longest text taken from a hook, in characters: the limit Claude Code has.
pub(crate) const MAX_TEXT: usize = 10_000;
/// Most output read from a hook. It can hold a whole changed input.
const MAX_OUTPUT: usize = 1024 * 1024;
/// How long a program that a hook left running may keep the hook's output open.
const LINGER: Duration = Duration::from_secs(10);

/// A hook that is code of the program with the engine in it (HOOK-3), in [`crate::EngineConfig::hooks`]. It runs in this
/// process and is trusted as much as the rest of that program. It is asked in every session, before the hooks of files.
#[async_trait::async_trait]
pub trait Hook: Send + Sync {
    /// Its name, for the log.
    fn name(&self) -> &str;
    /// When it is asked: one of [`SHARED_EVENTS`] or [`OWN_EVENTS`].
    fn event(&self) -> &str;
    /// Which tools, or for shared events what else, it is for, as in a file. `None`: all.
    fn matcher(&self) -> Option<&str> {
        None
    }
    /// What a hook gets on its input, and what it would print: an object, or `null` for nothing to say. An error stops
    /// what the hook could have stopped.
    async fn run(&self, input: &Value) -> Result<Value, String>;
}

/// How a hook came to be loaded, and what that means for running it. Not read from config files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HookExtra {
    /// It follows the Agent Plugins specification.
    pub portable: bool,
    /// Where it came from, when that is not Stewpot's own config.
    pub origin: String,
    /// Variables added to its environment.
    pub env: BTreeMap<String, String>,
    /// Working folder, if not the workspace.
    pub cwd: Option<PathBuf>,
    /// A permission rule that the call must match (`if`).
    pub condition: Option<String>,
    /// Run without waiting for it; it then decides nothing (`async`).
    pub background: bool,
    /// A failure counts as a rejection where the event has one (`onFailure: "block"`).
    pub block_on_failure: bool,
    /// Files it runs, with the SHA-256 the user approved.
    pub pinned: Vec<(PathBuf, String)>,
    /// The project and the home folder in which those files were looked for.
    pub looked_in: Option<(PathBuf, PathBuf)>,
    /// Whose it is, which decides what gives it more in the sandbox.
    pub from: Whose,
    /// Its own folders inside Stewpot's, and whether it may write there.
    pub own: Vec<(PathBuf, bool)>,
    /// What it says itself that it may use, from a plugin that does.
    pub part: Option<crate::confine::Part>,
    /// The files of the plugin it is from, as approved.
    pub seal: Option<std::sync::Arc<crate::plugins::Seal>>,
    /// The program of its plugin answers it (PLG-15).
    pub served: bool,
    /// It is one of [`crate::EngineConfig::hooks`], by its name.
    pub built_in: bool,
    /// It is written for Cursor, whose events, input and answers are others.
    pub cursor: Option<crate::cursor_hooks::CursorHook>,
}

/// The result of running one hook.
#[derive(Clone, Debug, PartialEq)]
pub struct HookRun {
    /// Hook name.
    pub name: String,
    /// Policy verdict.
    pub verdict: HookOutcome,
    /// Context to add, labelled as hook-provided (HOOK-2).
    pub add_context: Option<String>,
    /// The turn is to end, and why (`continue: false`).
    pub stop: Option<String>,
    /// The input the tool should get instead.
    pub updated_input: Option<Value>,
    /// A refused permission also interrupts the turn.
    pub interrupt: bool,
    /// For the user: what the hook says, or why it failed.
    pub message: Option<String>,
    /// `updated_input` has the tool's own names for its fields, not the shared ones.
    pub own_input: bool,
    /// It ran for one of the events shared with other harnesses.
    pub event_is_shared: bool,
    /// Duration.
    pub duration_ms: u64,
}

impl HookRun {
    pub(crate) fn new(verdict: HookOutcome) -> Self {
        HookRun { name: String::new(), verdict, add_context: None, stop: None, updated_input: None, interrupt: false, message: None, own_input: false, event_is_shared: false, duration_ms: 0 }
    }

    pub(crate) fn failed(why: impl Into<String>) -> Self {
        HookRun { message: Some(why.into()), ..Self::new(HookOutcome::Failed) }
    }

    /// Outcome label for the `hook.ran` event.
    pub fn label(&self) -> &'static str {
        match &self.verdict {
            HookOutcome::Reject(_) => "reject",
            HookOutcome::Failed => "failed",
            HookOutcome::Ask(_) => "ask",
            HookOutcome::Continue if self.stop.is_some() => "stop",
            HookOutcome::Continue if self.updated_input.is_some() => "narrow",
            HookOutcome::Continue if self.add_context.is_some() => "context",
            HookOutcome::Continue => "continue",
        }
    }

    /// The `hook.ran` event for this run (HOOK-5).
    pub fn event(&self, event: &str) -> stewpot_protocol::EventKind {
        let message = self.message.clone().or_else(|| match (&self.verdict, &self.stop) {
            (HookOutcome::Reject(why) | HookOutcome::Ask(why), _) | (_, Some(why)) => Some(why.clone()),
            _ => self.updated_input.as_ref().map(|i| format!("changed the input to {i}")),
        });
        stewpot_protocol::EventKind::HookRan {
            hook: self.name.clone(),
            event: event.into(),
            outcome: match (event, &self.verdict) {
                ("Stop" | "SubagentStop", HookOutcome::Reject(_)) => "go_on".into(),
                _ => self.label().into(),
            },
            duration_ms: self.duration_ms,
            message: message.map(|m| cut(&m, 2000)).filter(|m| !m.is_empty()),
        }
    }

    /// As a policy hook verdict.
    pub fn as_verdict(&self) -> HookVerdict {
        let outcome = match (&self.verdict, &self.message) {
            (HookOutcome::Failed, Some(why)) => HookOutcome::Reject(format!("hook failed; rejecting: {why}")),
            (v, _) => v.clone(),
        };
        HookVerdict { name: self.name.clone(), outcome }
    }
}

pub(crate) fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

/// Hooks that fire for `event`, and for tool events whose matcher fits `tool`, in order.
pub fn matching<'a>(hooks: &'a [HookDef], event: &str, tool: Option<&str>) -> Vec<&'a HookDef> {
    hooks.iter().filter(|h| h.event == event && own_match(h, tool)).collect()
}

fn own_match(h: &HookDef, tool: Option<&str>) -> bool {
    match (&h.matcher, tool) {
        (Some(m), Some(t)) => stewpot_policy::glob_match(m, t),
        (Some(_), None) => false,
        (None, _) => true,
    }
}

/// Whether a shared hook's matcher fits one of `names`, by the rules Claude Code documents: all
/// when absent, empty or `*`; exact names when it has only letters, digits, `_`, `-`, spaces, `,`
/// and `|`; otherwise a regular expression that may match anywhere. An expression that cannot be
/// read matches everything, so that a mistake does not switch a safety hook off.
pub fn shared_match(matcher: Option<&str>, names: &[String]) -> bool {
    let m = matcher.unwrap_or_default();
    if m.is_empty() || m == "*" {
        return true;
    }
    if m.chars().all(|c| c.is_ascii_alphanumeric() || "_- ,|".contains(c)) {
        return m.split(['|', ',']).any(|p| names.iter().any(|n| n == p.trim()));
    }
    regex::Regex::new(m).map_or(true, |r| names.iter().any(|n| r.is_match(n)))
}

/// Whether a call fits a handler's `if`, a permission rule such as `Bash(git *)` or `Edit(*.ts)`.
/// What cannot be judged fits, so the hook runs.
pub(crate) fn condition_fits(rule: &str, names: &[String], input: &Value, workspace: &Path) -> bool {
    let (tool, pattern) = match rule.trim().strip_suffix(')').and_then(|r| r.split_once('(')) {
        Some((t, p)) => (t, p.trim()),
        None => (rule.trim(), ""),
    };
    if !shared_match(Some(tool), names) {
        return false;
    }
    if pattern.is_empty() || pattern == "*" {
        return true;
    }
    let glob = |p: &str| {
        let body: Vec<String> = p.split('*').map(regex::escape).collect();
        regex::Regex::new(&format!("(?s)^{}$", body.join(".*"))).ok()
    };
    if let Some(command) = input.get("command").and_then(Value::as_str).filter(|_| tool == "Bash") {
        // `git *` also means plain `git`, and `git:*` is an older way to write it.
        let p = pattern.strip_suffix(":*").map(|p| format!("{p} *")).unwrap_or_else(|| pattern.into());
        let Some(re) = glob(&p) else { return true };
        let parsed = shellparse::parse(command);
        return parsed.opaque
            || parsed.pipelines.iter().flatten().any(|argv| {
                let line = argv.join(" ");
                re.is_match(&line) || p.strip_suffix(" *") == Some(line.as_str())
            });
    }
    let Some(path) = input.get("file_path").or(input.get("path")).and_then(Value::as_str) else { return true };
    let norm = |p: &str| p.replace('\\', "/");
    let (path, ws) = (norm(path), norm(&workspace.display().to_string()));
    let inside = path.strip_prefix(&format!("{ws}/")).unwrap_or(&path);
    // `//x` is an absolute path in these rules, `/x` and `./x` are relative to the project.
    let p = pattern.trim_start_matches("./");
    let (p, subject) = match p.strip_prefix("//") {
        Some(rest) => (format!("/{rest}"), path.as_str()),
        None => (p.trim_start_matches('/').to_string(), inside),
    };
    if p.starts_with('~') {
        return true;
    }
    let bare = !p.contains('/');
    let names = [subject, subject.rsplit('/').next().unwrap_or(subject)];
    glob(&p.replace("**/", "*").replace("**", "*")).is_none_or(|re| re.is_match(names[0]) || bare && re.is_match(names[1]))
}

/// Run one hook of Stewpot's own events.
pub async fn run_hook(hook: &HookDef, payload: &Value, cwd: &Path) -> HookRun {
    run(hook, &hook.event, payload, cwd, &How::default(), &CancellationToken::new()).await
}

/// What a session lets its hooks use.
#[derive(Default)]
struct How {
    limits: ResourceLimits,
    /// The sandbox, and the folder for temporary files.
    sandbox: Option<(Confined, PathBuf)>,
    /// Why it cannot run here.
    refused: Option<String>,
    /// Who to ask for one that is not a program of its own.
    asks: Option<(Arc<Runtime>, Arc<Session>)>,
}

fn how(rt: &Arc<Runtime>, s: &Arc<Session>, h: &HookDef) -> How {
    if h.elsewhere() {
        return How { asks: Some((rt.clone(), s.clone())), ..Default::default() };
    }
    let limits = ResourceLimits { scratch: vec![s.pad.clone()], ..s.cfg.command_limits() };
    let deny = lock(&s.live).deny_rules.clone();
    let owner = lock(&s.meta).owner.clone();
    let around = Around { sandbox: &rt.cfg.sandbox, home: &s.env.home, workspace: &s.env.workspace, data_dir: &rt.cfg.data_dir, owner: &owner, deny: &deny, limits: limits.clone() };
    let mut command = s.profile_for(&crate::tools::ShellTool.spec());
    // The agent may have written what it runs, with untrusted content behind it, and nobody is asked. So it has only the
    // hosts that somebody gave this hook by name (SEC-5).
    // The same goes for a script that an earlier session wrote that way.
    let written = || {
        let at = h.extra.cwd.as_deref().unwrap_or(&s.env.workspace);
        let known = crate::untrusted::Files::load(&*rt.store);
        crate::import::files_run(h, at, &s.env.workspace, &s.env.home).iter().any(|(f, _)| known.cover(f))
    };
    let off = command.network == crate::sandbox::NetworkAccess::None || s.cfg.after_untrusted == stewpot_protocol::AfterUntrusted::Off;
    if !off && (s.has_untrusted() || written()) {
        command.network = crate::sandbox::NetworkAccess::None;
    }
    let tmp = s.env.scratch.join("tmp");
    match crate::confine::hook(&around, &s.cfg.sandbox_allow, h, command, rt.cfg.credentials.as_ref()) {
        Ok(c) => How { limits, sandbox: c.map(|c| (c, tmp)), refused: None, asks: None },
        Err(why) => How { limits, sandbox: None, refused: Some(why), asks: None },
    }
}

/// Run the program of a guardrail (GRD-2), which works like a hook: whether it found something, and
/// what it says about that.
pub(crate) async fn check(rt: &Arc<Runtime>, s: &Arc<Session>, (name, command, timeout_ms, from): (&str, &str, Option<u64>, Whose), program: Option<&crate::confine::Program>, payload: &Value, cancel: &CancellationToken) -> Result<(bool, Option<String>), String> {
    let mut hook = HookDef { name: name.into(), event: "guardrail".into(), command: command.into(), timeout_ms, extra: HookExtra { from, ..Default::default() }, ..Default::default() };
    if let Some(p) = program {
        (hook.command, hook.args) = (p.part.command.clone(), Some(p.args.clone()));
        (hook.extra.part, hook.extra.seal) = (Some(p.part.clone()), Some(p.seal.clone()));
    }
    let how = how(rt, s, &hook);
    let p = print(&hook, &hook.event, payload, &s.env.workspace, &how, cancel).await?;
    match p.status {
        Some(0) => Ok((false, None)),
        Some(2) => Ok((true, p.both.lines().map(str::trim).find(|l| !l.is_empty()).map(|l| cut(l, 300)))),
        status => {
            let help = how.sandbox.as_ref().filter(|(c, _)| c.looks_refused(&p.stderr)).map(|(c, _)| format!(". {}", c.help(&p.stderr)));
            Err(ended(status, &p.stderr) + &help.unwrap_or_default())
        }
    }
}

/// Ask the address of a hook. What the user keeps from leaving this computer does not go there either.
async fn post(rt: &Runtime, s: &Session, hook: &HookDef, payload: &Value, wait: Duration) -> Result<Value, String> {
    let to = rt.cfg.webhooks.as_ref().ok_or("this program cannot ask an address")?;
    if let Some(why) = s.mask.refuses_in(MaskPlace::Outside, payload) {
        return Err(why);
    }
    let mut body = payload.clone();
    s.mask.at(MaskPlace::Outside).json(&mut body);
    let bearer = match &hook.bearer_env {
        Some(name) => Some(std::env::var(name).ok().filter(|v| !v.is_empty()).ok_or_else(|| format!("the variable {name} with its token is not set"))?),
        None => None,
    };
    let url = hook.url.as_deref().unwrap_or_default();
    let text = to.ask(&HookPost { url, allow_internal: hook.allow_internal, bearer: bearer.as_deref(), body: &body, timeout: wait, most: MAX_OUTPUT }).await?;
    match text.trim() {
        "" => Ok(Value::Null),
        t => serde_json::from_str(t).map_err(|_| "its answer is not JSON".into()),
    }
}

/// How long a hook may take.
fn time_limit(hook: &HookDef, event: &str) -> Duration {
    let shared = SHARED_EVENTS.contains(&event) && !hook.extra.portable;
    let given = hook.timeout_ms.map(Duration::from_millis);
    match event {
        // Closing a session must not hang on a hook.
        "SessionEnd" => given.unwrap_or(Duration::from_millis(1500)).min(Duration::from_secs(60)),
        "UserPromptSubmit" | "Interrupt" if shared => given.unwrap_or(Duration::from_secs(30)),
        // Notifications came before the shared names and keep Stewpot's own limit.
        "Notification" => given.unwrap_or(Duration::from_secs(10)),
        _ if shared => given.unwrap_or(Duration::from_secs(600)),
        _ if hook.extra.portable => given.unwrap_or(Duration::from_secs(60)),
        _ => given.unwrap_or(Duration::from_secs(10)),
    }
}

/// What a hook's program printed and how it ended.
pub(crate) struct Printed {
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// Both together, in the order they came.
    pub both: String,
}

/// What a hook without a name is called: its program, and nothing else of the command, which can hold a
/// key. The name goes to logs and telemetry.
fn program(command: &str) -> String {
    let first = command.split_whitespace().next().unwrap_or_default();
    let plain = first.chars().all(|c| c.is_alphanumeric() || "._-/\\:".contains(c));
    first.rsplit(['/', '\\']).next().filter(|n| plain && !n.is_empty()).unwrap_or("hook").chars().take(40).collect()
}

async fn run(hook: &HookDef, event: &str, payload: &Value, cwd: &Path, how: &How, cancel: &CancellationToken) -> HookRun {
    let start = Instant::now();
    let name = match &hook.url {
        _ if !hook.name.is_empty() => hook.name.clone(),
        Some(_) => "web".into(),
        None => program(&hook.command),
    };
    let printed = print(hook, event, payload, cwd, how, cancel).await;
    let stderr = printed.as_ref().map(|p| p.stderr.clone()).unwrap_or_default();
    let mut run = match printed {
        Err(why) => HookRun::failed(why),
        Ok(p) if hook.extra.portable => portable_result(event, &p),
        Ok(p) if hook.extra.cursor.is_some() => hook.extra.cursor.as_ref().map(|c| crate::cursor_hooks::result(c, &p)).unwrap_or_else(|| HookRun::failed("")),
        Ok(p) if SHARED_EVENTS.contains(&event) => shared_result(event, &p),
        Ok(p) => own_result(&p, &name),
    };
    // It may have failed because of the sandbox, or gone on without what it could not do.
    if let Some((sandbox, _)) = &how.sandbox {
        let said = if run.verdict == HookOutcome::Failed { run.message.clone().unwrap_or_default() + "\n" + &stderr } else { stderr };
        if matches!(run.verdict, HookOutcome::Failed | HookOutcome::Continue) && sandbox.looks_refused(&said) {
            let help = sandbox.help(&said);
            run.message = Some(match run.message.take() {
                Some(m) => format!("{}\n{help}", cut(&m, 1000)),
                None => format!("{}\n{help}", cut(said.trim(), 500)),
            });
        }
    }
    if let (HookOutcome::Reject(why), Some((sandbox, _))) = (&mut run.verdict, &how.sandbox) {
        // Some shells end with 2, which means to reject, when they cannot write a file.
        let low = why.to_ascii_lowercase();
        if ["read-only file system", "operation not permitted"].iter().any(|s| low.contains(s)) {
            *why = format!("{}\n{}", cut(why, 1000), sandbox.help(why));
        }
    }
    if run.verdict == HookOutcome::Failed && hook.extra.block_on_failure && matches!(event, "user_prompt" | "pre_compact" | "UserPromptSubmit" | "PermissionRequest" | "PreCompact" | "PostToolUse") {
        run.verdict = HookOutcome::Reject(format!("the hook failed, and it is set to block then: {}", run.message.take().unwrap_or_default()));
    }
    if run.verdict == HookOutcome::Failed && hook.extra.block_on_failure && event == "SubagentStart" {
        run.stop = Some(format!("the hook failed, and it is set to block then: {}", run.message.clone().unwrap_or_default()));
    }
    run.name = name;
    run.event_is_shared = SHARED_EVENTS.contains(&event);
    run.duration_ms = start.elapsed().as_millis() as u64;
    run
}

async fn print(hook: &HookDef, event: &str, payload: &Value, cwd: &Path, how: &How, cancel: &CancellationToken) -> Result<Printed, String> {
    if hook.elsewhere() {
        let Some((rt, s)) = &how.asks else { return Err("only a session can ask this hook".into()) };
        let wait = time_limit(hook, event);
        let ask = async {
            match &hook.extra.from {
                Whose::Plugin(plugin) => crate::programs::ask(rt, s, plugin, stewpot_protocol::ProgramPart::Hook, &hook.name, payload.clone(), wait).await,
                _ if hook.extra.built_in => {
                    let of = rt.cfg.hooks.iter().find(|h| h.name() == hook.name && h.event() == event).ok_or("this program has no such hook")?;
                    tokio::time::timeout(wait, of.run(payload)).await.map_err(|_| format!("no answer within {} s", wait.as_secs_f32()))?
                }
                _ => post(rt, s, hook, payload, wait).await,
            }
        };
        let v = tokio::select! {
            v = ask => v?,
            _ = cancel.cancelled() => return Err("cancelled".into()),
        };
        // As if it had printed that. Nothing is no answer, and something else is no hook's.
        let stdout = match v {
            Value::Null => String::new(),
            Value::Object(_) => v.to_string(),
            _ => return Err("its answer is no object".into()),
        };
        return Ok(Printed { status: Some(0), both: stdout.clone(), stdout, stderr: String::new() });
    }
    if let Some((ws, home)) = &hook.extra.looked_in {
        // Looked for again: one that was not there can be by now.
        let (then, now) = (&hook.extra.pinned, crate::import::files_run(hook, hook.extra.cwd.as_deref().unwrap_or(ws), ws, home));
        if let Some((file, _)) = then.iter().find(|f| !now.contains(f)).or_else(|| now.iter().find(|f| !then.contains(f))) {
            return Err(format!("{} changed since you approved this hook; run `stewpot hooks` to look at it again", file.display()));
        }
    }
    if let Some(why) = how.refused.clone().or_else(|| hook.extra.seal.as_ref().and_then(|s| s.check().err())) {
        return Err(why);
    }
    let project = cwd.display().to_string();
    let fill = |s: &str| s.replace("${CLAUDE_PROJECT_DIR}", &project);
    let (program, args) = match &hook.args {
        // Portable commands are used as they are; only their arguments were expanded, when loaded.
        Some(args) if hook.extra.portable => (hook.command.clone(), args.clone()),
        Some(args) => (fill(&hook.command), args.iter().map(|a| fill(a)).collect()),
        None if hook.is_wasm() => (fill(&hook.command), vec![]),
        None if cfg!(windows) => ("cmd".to_string(), vec!["/C".to_string(), fill(&hook.command)]),
        None => ("/bin/sh".to_string(), vec!["-c".to_string(), hook.command.clone()]),
    };
    let mut env = allowlisted_env(&[]);
    if !hook.extra.portable {
        env.insert("CLAUDE_PROJECT_DIR".into(), project.clone());
    }
    env.extend(hook.extra.env.clone());
    env.extend(hook.extra.part.iter().flat_map(|p| p.vars()));
    let cwd = hook.extra.cwd.clone().unwrap_or_else(|| cwd.to_path_buf());
    if let Some((_, tmp)) = &how.sandbox {
        let _ = std::fs::create_dir_all(tmp);
        for k in ["TMPDIR", "TMP", "TEMP"] {
            env.entry(k.into()).and_modify(|v| *v = tmp.display().to_string()).or_insert_with(|| tmp.display().to_string());
        }
    }
    let program_name = program.clone();
    let mut cmd = CommandSpec { program, args, cwd, env, stdin: Some(serde_json::to_vec(payload).unwrap_or_default()), after_kill: None };
    if let Some((sandbox, _)) = &how.sandbox {
        cmd = sandbox.wrap(cmd, &hook.extra.env).map_err(|e| format!("{e}. {}", sandbox.help("")))?;
    }
    let own = !SHARED_EVENTS.contains(&event);
    let wall = time_limit(hook, event);
    let limits = ResourceLimits { wall, max_output: if own { 64 * 1024 } else { MAX_OUTPUT }, absent: how.sandbox.iter().flat_map(|(c, _)| c.profile.limits.absent.clone()).collect(), ..how.limits.clone() };
    let (mut stdout, mut stderr) = (vec![], vec![]);
    let start = Instant::now();
    let out = run_streams(&cmd, &limits, cancel, (!own).then_some(LINGER), &|| std::time::Duration::ZERO, |is_err, bytes| {
        let to = if is_err { &mut stderr } else { &mut stdout };
        to.extend_from_slice(&bytes[..bytes.len().min(MAX_OUTPUT.saturating_sub(to.len()))]);
    })
    .await
    .map_err(|e| format!("could not start {program_name}: {e}"))?;
    if out.cancelled {
        return Err("cancelled".into());
    }
    if let Some(over) = out.over {
        return Err(over.to_string());
    }
    if out.timed_out {
        return Err(match start.elapsed() < wall {
            true => "a program it left running kept its output open".into(),
            false => format!("no answer within {} s", wall.as_secs_f32()),
        });
    }
    if out.truncated && !own {
        return Err("it printed too much".into());
    }
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    Ok(Printed { status: out.status, stdout: text(&stdout), stderr: text(&stderr), both: out.output })
}

pub(crate) fn ended(status: Option<i32>, stderr: &str) -> String {
    let code = status.map_or("it was killed".to_string(), |c| format!("exit code {c}"));
    match stderr.trim() {
        "" => code,
        why => format!("{code}: {}", cut(why, 500)),
    }
}

/// Read the answer of a hook of Stewpot's own events.
fn own_result(p: &Printed, name: &str) -> HookRun {
    match p.status {
        Some(0) => {}
        Some(2) => {
            let reason = cut(p.both.trim(), 500);
            return HookRun::new(HookOutcome::Reject(if reason.is_empty() { format!("rejected by hook {name}") } else { reason }));
        }
        s => return HookRun::failed(ended(s, &p.stderr)),
    }
    // Plain text is ignored, as Claude Code does for most events.
    let Ok(v) = serde_json::from_str::<Value>(p.both.trim()) else { return HookRun::new(HookOutcome::Continue) };
    let said = OwnHookOutput::deserialize(if v.is_object() { v } else { json!({}) }).unwrap_or_default();
    let text = |t: Option<Given<String>>| t.and_then(|t| t.right().cloned());
    let verdict = match said.decision {
        Some(Given::Right(OwnHookDecision::Reject)) => HookOutcome::Reject(text(said.reason).unwrap_or_else(|| "rejected by hook".into())),
        // An unknown decision is malformed output: fail closed.
        Some(Given::Other(Value::String(d))) => return HookRun::failed(format!("unknown decision {d:?}")),
        _ => HookOutcome::Continue,
    };
    HookRun { add_context: text(said.add_context), ..HookRun::new(verdict) }
}

/// Events on which exit code 2 and `decision: "block"` mean something.
fn blocks(event: &str) -> bool {
    matches!(event, "PreToolUse" | "PostToolUse" | "UserPromptSubmit" | "Stop" | "SubagentStop" | "PreCompact")
}

/// Read the answer of a hook of the shared events.
fn shared_result(event: &str, p: &Printed) -> HookRun {
    let stdout = p.stdout.trim();
    let object = stdout.starts_with('{') && stdout.ends_with('}');
    let parsed = if object {
        serde_json::from_str::<Map<String, Value>>(stdout).map_err(|e| format!("its output is not valid JSON: {e}")).and_then(|v| shared_json(event, v))
    } else {
        let mut r = HookRun::new(HookOutcome::Continue);
        if matches!(event, "UserPromptSubmit" | "SessionStart" | "SubagentStart" | "PreCompact") && !stdout.is_empty() {
            r.add_context = Some(cut(stdout, MAX_TEXT));
        }
        Ok(r)
    };
    match p.status {
        Some(0) => parsed.unwrap_or_else(HookRun::failed),
        Some(2) if blocks(event) => {
            let stderr = p.stderr.trim();
            // A script that is not there: python3 and sh end with 2 as well.
            let missing = ["No such file", "can't open"].iter().any(|m| stderr.contains(m));
            if missing && stdout.is_empty() && matches!(event, "Stop" | "SubagentStop") {
                return HookRun::failed(ended(p.status, stderr));
            }
            let mut r = parsed.ok().filter(|_| object).unwrap_or_else(|| HookRun::new(HookOutcome::Continue));
            if !matches!(r.verdict, HookOutcome::Reject(_)) {
                r.verdict = HookOutcome::Reject(if stderr.is_empty() { "blocked by the hook".into() } else { cut(stderr, MAX_TEXT) });
            }
            r
        }
        // Not a decision here, but what else it says counts.
        Some(2) if event == "PermissionRequest" && object => parsed.unwrap_or_else(HookRun::failed),
        s => HookRun::failed(ended(s, &p.stderr)),
    }
}

/// Text in a field, if it says anything.
fn text(field: &Option<Given<String>>, key: &str) -> Result<Option<String>, String> {
    match field {
        None => Ok(None),
        Some(Given::Right(s)) => Ok(Some(cut(s, MAX_TEXT)).filter(|s| !s.trim().is_empty())),
        Some(Given::Other(_)) => Err(format!("{key} is not text")),
    }
}

/// One of the known words in a field, or as an error inside, the text that is there instead.
fn word<T: Copy>(field: &Option<Given<T>>, key: &str) -> Result<Option<Result<T, String>>, String> {
    match field {
        Some(Given::Right(w)) => Ok(Some(Ok(*w))),
        Some(Given::Other(Value::String(s))) => Ok(text(&Some(s.clone().into()), key)?.map(Err)),
        Some(Given::Other(_)) => Err(format!("{key} is not text")),
        None => Ok(None),
    }
}

/// An object in a field, or an empty one.
fn object<T: Clone + Default>(field: Option<Given<T>>, key: &str) -> Result<T, String> {
    match field {
        None => Ok(T::default()),
        Some(Given::Right(o)) => Ok(o),
        Some(Given::Other(_)) => Err(format!("{key} is not an object")),
    }
}

fn shared_json(event: &str, v: Map<String, Value>) -> Result<HookRun, String> {
    let mut r = HookRun::new(HookOutcome::Continue);
    // These only watch: whatever they print changes nothing.
    if matches!(event, "SessionEnd" | "Interrupt" | "Notification" | "PostCompact") {
        return Ok(r);
    }
    let v = HookOutput::deserialize(Value::Object(v)).map_err(|e| e.to_string())?;
    r.message = text(&v.system_message, "systemMessage")?;
    let reason = text(&v.reason, "reason")?;
    let stop_reason = text(&v.stop_reason, "stopReason")?;
    match v.go_on {
        None | Some(Given::Right(true)) => {}
        Some(Given::Right(false)) if event == "PreCompact" => r.verdict = HookOutcome::Reject(stop_reason.unwrap_or_else(|| "stopped by the hook".into())),
        Some(Given::Right(false)) => r.stop = Some(stop_reason.unwrap_or_else(|| "stopped by the hook".into())),
        Some(Given::Other(_)) => return Err("continue is not true or false".into()),
    }
    match word(&v.decision, "decision")? {
        None => {}
        Some(Ok(HookBlock::Block)) if blocks(event) => r.verdict = HookOutcome::Reject(reason.unwrap_or_else(|| "blocked by the hook".into())),
        // An older form of "allow", which is no opinion here.
        Some(Ok(HookBlock::Approve)) => {}
        Some(Ok(HookBlock::Block)) => return Err(format!("unknown decision \"block\" for {event}")),
        Some(Err(d)) => return Err(format!("unknown decision {d:?} for {event}")),
    }
    let special = object(v.hook_specific_output, "hookSpecificOutput")?;
    if let Some(other) = text(&special.hook_event_name, "hookEventName")?.filter(|n| n != event) {
        return Err(format!("hookSpecificOutput is for {other}, not {event}"));
    }
    r.add_context = text(&special.additional_context, "additionalContext")?;
    match event {
        "PreToolUse" => {
            let why = text(&special.permission_decision_reason, "permissionDecisionReason")?;
            match word(&special.permission_decision, "permissionDecision")? {
                None | Some(Ok(HookPermissionDecision::Allow)) => {}
                Some(Ok(HookPermissionDecision::Deny)) => r.verdict = HookOutcome::Reject(why.unwrap_or_else(|| "denied by the hook".into())),
                // There is no way to put a call aside for another program, so the user decides.
                Some(Ok(HookPermissionDecision::Ask | HookPermissionDecision::Defer)) if r.verdict == HookOutcome::Continue => r.verdict = HookOutcome::Ask(why.unwrap_or_default()),
                Some(Ok(HookPermissionDecision::Ask | HookPermissionDecision::Defer)) => {}
                Some(Err(d)) => return Err(format!("unknown permissionDecision {d:?}")),
            }
            r.updated_input = match special.updated_input {
                None => None,
                Some(Given::Right(i)) => Some(Value::Object(i)),
                Some(Given::Other(_)) => return Err("updatedInput is not an object".into()),
            };
        }
        "PermissionRequest" => {
            let answer = object(special.decision, "decision")?;
            match word(&answer.behavior, "behavior")? {
                None => {}
                Some(Ok(HookBehavior::Allow)) if answer.updated_input.is_some() => {
                    r.verdict = HookOutcome::Reject("the hook wants another input. It can only be changed before the call is checked, by a PreToolUse hook".into());
                }
                Some(Ok(HookBehavior::Allow)) => {}
                Some(Ok(HookBehavior::Deny)) => {
                    r.verdict = HookOutcome::Reject(text(&answer.message, "message")?.unwrap_or_else(|| "denied by the hook".into()));
                    r.interrupt = answer.interrupt == Some(Given::Right(true));
                }
                Some(Err(b)) => return Err(format!("unknown behavior {b:?}")),
            }
        }
        "PostToolUse" => {
            if let Some((key, _)) = [("updatedToolOutput", special.updated_tool_output), ("updatedMCPToolOutput", special.updated_mcp_tool_output)].into_iter().find(|(_, o)| o.is_some()) {
                return Err(format!("{key} is not supported: the agent got the tool's own output"));
            }
        }
        _ => {}
    }
    Ok(r)
}

/// Read the answer of an Agent Plugins hook: nothing, or exactly one object of its event's schema.
fn portable_result(event: &str, p: &Printed) -> HookRun {
    if p.status != Some(0) {
        return HookRun::failed(ended(p.status, &p.stderr));
    }
    if p.stdout.trim().is_empty() {
        return HookRun::new(HookOutcome::Continue);
    }
    let Ok(v) = serde_json::from_str::<Map<String, Value>>(p.stdout.trim()) else {
        return HookRun::failed("its output is not one JSON object");
    };
    let text = |key: &str| v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(|s| cut(s, MAX_TEXT));
    let context = text("additional_context").filter(|_| v.len() == 1 && matches!(event, "SessionStart" | "UserPromptSubmit" | "PostToolUse"));
    if context.is_some() {
        return HookRun { add_context: context, ..HookRun::new(HookOutcome::Continue) };
    }
    match (event, text("decision").as_deref(), text("reason"), v.len()) {
        ("PreToolUse", Some("allow"), None, 1) => HookRun::new(HookOutcome::Continue),
        ("PreToolUse" | "UserPromptSubmit", Some("deny"), Some(why), 2) | ("Stop", Some("continue"), Some(why), 2) => HookRun::new(HookOutcome::Reject(why)),
        _ => HookRun::failed(format!("its output does not fit {event}")),
    }
}

/// A moment at which hooks run.
#[derive(Default)]
pub(crate) struct Moment<'a> {
    /// Stewpot's own event, as its hooks get it.
    pub own: Option<OwnHookEvent>,
    /// The shared event, which its hooks get with the common fields.
    pub shared: Option<HookEvent>,
    /// What a shared matcher looks at. Empty when the event has no matcher.
    pub subject: Vec<String>,
    /// A tool call as shared hooks see it, for `if`.
    pub call: Option<&'a Value>,
    /// The input for Agent Plugins hooks beyond their common fields, if they have this event.
    pub portable: Option<Value>,
    /// What Cursor's hooks get besides.
    pub around: crate::cursor_hooks::Around<'a>,
}

fn joined(mut base: Value, more: &Value) -> Value {
    if let (Some(b), Some(m)) = (base.as_object_mut(), more.as_object()) {
        b.extend(m.clone());
    }
    base
}

/// The session at the top, for a subagent; the session itself otherwise.
fn root_of(rt: &Runtime, s: &Session) -> SessionId {
    let mut id = s.id.clone();
    let mut parent = lock(&s.meta).parent.clone();
    for _ in 0..=crate::subagent::MAX_DEPTH {
        let Some(p) = parent.take().filter(|p| p.kind == ParentKind::Subagent) else { break };
        parent = rt.meta(&p.session_id).and_then(|m| m.parent);
        id = p.session_id;
    }
    id
}

/// Whether the session is a subagent's.
pub(crate) fn is_subagent(s: &Session) -> bool {
    lock(&s.meta).parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent)
}

/// The name of the agent a session runs.
pub(crate) fn agent_type(s: &Session) -> String {
    lock(&s.meta).agent.clone().unwrap_or_else(|| "subagent".into())
}

/// What a shared hook gets: the fields all of them have, and those of its event.
fn shared_input(rt: &Runtime, s: &Session, meta: &EventMeta, event: HookEvent) -> HookInput {
    let permission_mode = match lock(&s.live).policy.mode() {
        Mode::Plan => HookPermissionMode::Plan,
        Mode::Manual => HookPermissionMode::Default,
        Mode::Auto => HookPermissionMode::Auto,
        Mode::Dangerous => HookPermissionMode::BypassPermissions,
    };
    let sub = is_subagent(s);
    let model = lock(&s.meta).model.clone();
    HookInput {
        session_id: root_of(rt, s),
        transcript_path: None,
        cwd: s.env.workspace.display().to_string(),
        permission_mode,
        model,
        scratchpad_dir: s.env.scratch.display().to_string(),
        turn_id: meta.turn_id.clone(),
        agent_id: sub.then(|| s.id.clone()),
        agent_type: sub.then(|| agent_type(s)),
        event,
    }
}

/// Whether the session has a hook for one of `events`.
pub(crate) fn any(s: &Session, events: &[&str]) -> bool {
    s.cfg.hooks.iter().any(|h| events.contains(&h.event.as_str()))
}

/// Tell the hooks of something that happened. Nothing waits for them, and they cannot change it.
pub(crate) fn told(rt: &Arc<Runtime>, s: &Arc<Session>, event: OwnHookEvent) {
    if any(s, &[event.name()]) {
        let (rt, s) = (rt.clone(), s.clone());
        tokio::spawn(async move { fire(&rt, &s, &EventMeta::default(), &Default::default(), Moment { own: Some(event), ..Default::default() }).await });
    }
}

/// Run every hook that fits a moment, in the order they were declared, and log each.
pub(crate) async fn fire(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, cancel: &CancellationToken, m: Moment<'_>) -> Vec<HookRun> {
    let mut runs = vec![];
    for h in &s.cfg.hooks {
        let (event, payload) = match (&m.own, &m.shared) {
            (Some(own), _) if h.event == own.name() => {
                if !own_match(h, own.tool()) {
                    continue;
                }
                (own.name(), json!(OwnHookInput { session_id: s.id.clone(), event: own.clone() }))
            }
            (_, Some(shared)) if h.event == shared.name() && h.extra.portable => {
                let Some(more) = &m.portable else { continue };
                let name = shared.name();
                let base = json!({"hook_event_name": name, "session_id": root_of(rt, s), "cwd": s.env.workspace.display().to_string()});
                (name, joined(base, more))
            }
            (_, Some(shared)) if h.event == shared.name() && h.extra.cursor.is_some() => {
                let input = shared_input(rt, s, meta, shared.clone());
                let Some(v) = h.extra.cursor.as_ref().and_then(|c| crate::cursor_hooks::input(c, h.matcher.as_deref(), &input, &m.subject, m.around)) else { continue };
                (shared.name(), v)
            }
            (_, Some(shared)) if h.event == shared.name() => {
                let name = shared.name();
                let fits = m.subject.is_empty() || shared_match(h.matcher.as_deref(), &m.subject)
                    // Notifications could be matched with a glob before they shared these rules.
                    || name == "Notification" && h.matcher.as_deref().is_some_and(|g| m.subject.iter().any(|t| stewpot_policy::glob_match(g, t)));
                // On an event that is not a tool call, a hook with `if` never runs.
                let holds = h.extra.condition.as_ref().is_none_or(|c| m.call.is_some_and(|i| condition_fits(c, &m.subject, i, &s.env.workspace)));
                if !fits || !holds {
                    continue;
                }
                (name, json!(shared_input(rt, s, meta, shared.clone())))
            }
            _ => continue,
        };
        if h.extra.background {
            let (h, s, meta, how) = (h.clone(), s.clone(), meta.clone(), how(rt, s, h));
            let rt = rt.clone();
            tokio::spawn(async move {
                let around = crate::checkpoint::around(&rt, &s, &meta, format!("hook {}", h.name)).await;
                let run = run(&h, event, &payload, &s.env.workspace, &how, &CancellationToken::new()).await;
                crate::checkpoint::over(&rt, &s, around).await;
                // It came too late to decide anything.
                let only_said = HookRun { verdict: if run.verdict == HookOutcome::Failed { HookOutcome::Failed } else { HookOutcome::Continue }, add_context: None, stop: None, updated_input: None, ..run };
                s.emit(only_said.event(event), meta);
            });
            continue;
        }
        let run = if h.elsewhere() {
            // It has no files of the project, so there is nothing to keep of them.
            run(h, event, &payload, &s.env.workspace, &how(rt, s, h), cancel).await
        } else {
            let around = crate::checkpoint::around(rt, s, meta, format!("hook {}", h.name)).await;
            let run = run(h, event, &payload, &s.env.workspace, &how(rt, s, h), cancel).await;
            crate::checkpoint::over(rt, s, around).await;
            run
        };
        s.emit(run.event(event), meta.clone());
        runs.push(run);
    }
    runs
}

/// A tool call under the names and with the input that shared hooks know.
pub(crate) struct SharedCall {
    /// The name, then others a matcher may use for it.
    pub names: Vec<String>,
    /// The input.
    pub input: Value,
}

/// Stewpot's tools and the shared names for them. `core.edit` is `Write` when it makes a new file.
pub const TOOL_NAMES: &[(&str, &str)] = &[
    ("core.shell", "Bash"),
    ("core.edit", "Edit"),
    ("core.read", "Read"),
    ("core.search", "Grep"),
    ("core.lsp", "LSP"),
    ("core.agent", "Agent"),
    ("core.skill", "Skill"),
];

/// How a field of a built-in tool is called: Stewpot's name, then the shared one.
fn fields(shared: &str) -> &'static [(&'static str, &'static str)] {
    match shared {
        "Bash" => &[("command", "command"), ("timeout_ms", "timeout"), ("background", "run_in_background")],
        "Edit" => &[("path", "file_path"), ("old_string", "old_string"), ("new_string", "new_string"), ("replace_all", "replace_all")],
        "Write" => &[("path", "file_path"), ("new_string", "content")],
        "Read" => &[("path", "file_path"), ("offset", "offset"), ("limit", "limit")],
        "LSP" => &[("operation", "operation"), ("path", "filePath"), ("line", "line")],
        "Grep" => &[("pattern", "pattern"), ("path", "path"), ("glob", "glob")],
        "Agent" => &[("task", "prompt"), ("agent", "subagent_type"), ("background", "run_in_background"), ("resume", "resume")],
        "Skill" => &[("name", "skill")],
        _ => &[],
    }
}

/// Describe a call the way shared hooks expect it.
pub(crate) fn shared_call(spec: &ToolSpec, input: &Value, env: &crate::tool::PlanEnv) -> SharedCall {
    use stewpot_protocol::{ToolKind, ToolRole};
    let names = |all: &[&str]| all.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    if spec.kind == ToolKind::Mcp {
        return SharedCall { names: vec![spec.name.replacen('.', "__", 2), spec.name.clone()], input: input.clone() };
    }
    let known = TOOL_NAMES.iter().find(|(own, _)| *own == spec.name && spec.kind == ToolKind::Builtin);
    let Some((_, shared)) = known else {
        // A tool that takes the place of a built-in one keeps its name and input, and a hook for the built-in one sees it.
        let role: &[&str] = match spec.role {
            Some(ToolRole::Shell) => &["Bash"],
            Some(ToolRole::Edit) => &["Edit", "Write", "apply_patch"],
            Some(ToolRole::Read) => &["Read"],
            Some(ToolRole::Search) => &["Grep"],
            None => &[],
        };
        return SharedCall { names: [names(&[&spec.name]), names(role)].concat(), input: input.clone() };
    };
    let shared = if *shared == "Edit" && input.get("old_string").is_none() { "Write" } else { shared };
    let mut out = Map::new();
    for (own, theirs) in fields(shared) {
        if let Some(v) = input.get(*own) {
            let v = match v.as_str().filter(|_| *own == "path") {
                Some(p) => json!(env.resolve(p).display().to_string()),
                None => v.clone(),
            };
            out.insert(theirs.to_string(), v);
        }
    }
    if shared == "Agent" {
        let task = input.get("task").and_then(Value::as_str).unwrap_or_default();
        out.insert("description".into(), json!(cut(task.lines().next().unwrap_or_default(), 60)));
        out.entry("subagent_type").or_insert_with(|| json!("subagent"));
    }
    let also: &[&str] = match shared {
        "Edit" | "Write" => &["apply_patch"],
        "Agent" => &["Task"],
        _ => &[],
    };
    SharedCall { names: [names(&[shared]), names(also), names(&[&spec.name])].concat(), input: Value::Object(out) }
}

/// The tool's own input for what a hook wants instead of `call`, or why there is none.
pub(crate) fn own_input(spec: &ToolSpec, input: &Value, call: &SharedCall, wanted: &Value) -> Result<Value, String> {
    let map = fields(&call.names[0]);
    let (Some(wanted), Some(old), false) = (wanted.as_object(), input.as_object(), map.is_empty()) else {
        return Ok(wanted.clone());
    };
    // What the hook could not see stays.
    let mut out: Map<String, Value> = old.iter().filter(|(k, _)| !map.iter().any(|(own, _)| own == k)).map(|(k, v)| (k.clone(), v.clone())).collect();
    for (key, v) in wanted.iter().filter(|(_, v)| !v.is_null()) {
        match map.iter().find(|(_, theirs)| theirs == key) {
            Some((own, _)) if call.input.get(key) == Some(v) => {
                // Unchanged: keep the agent's own spelling, such as a relative path.
                if let Some(v) = old.get(*own) {
                    out.insert(own.to_string(), v.clone());
                }
            }
            Some((own, _)) => {
                out.insert(own.to_string(), v.clone());
            }
            None if matches!(key.as_str(), "description" | "output_mode") => {}
            None => return Err(format!("{} has no field for {key}", spec.name)),
        }
    }
    Ok(Value::Object(out))
}

/// What a shell call printed and its exit code, from the text the built-in tool returns.
fn shell_output(output: &str) -> Option<(&str, i32)> {
    let (body, code) = output.strip_suffix(']')?.rsplit_once("\n[exit ")?;
    Some((if body == "(no output)" { "" } else { body }, code.parse().ok()?))
}

/// A tool's result as shared hooks get it.
pub(crate) fn shared_response(spec: &ToolSpec, call: &SharedCall, output: &str, ok: bool) -> Value {
    let field = |k: &str| call.input.get(k).cloned().unwrap_or_default();
    if spec.kind == stewpot_protocol::ToolKind::Mcp {
        return json!({"content": [{"type": "text", "text": output}], "isError": !ok});
    }
    match call.names[0].as_str() {
        "Bash" if spec.name == "core.shell" => match shell_output(output) {
            Some((out, code)) => json!({"stdout": out, "stderr": "", "interrupted": false, "isImage": false, "exit_code": code}),
            None => json!(output),
        },
        "Write" if ok => json!({"filePath": field("file_path"), "type": "create"}),
        "Edit" if ok => json!({"filePath": field("file_path"), "oldString": field("old_string"), "newString": field("new_string")}),
        _ => json!(output),
    }
}

/// The Agent Plugins profile of a call, for the calls that certainly fit one. With `result`, the
/// tool's output and whether it worked.
pub(crate) fn profile(spec: &ToolSpec, input: &Value, env: &crate::tool::PlanEnv, mcp: Option<&(String, String)>, result: Option<(&str, bool)>) -> Option<Value> {
    let path = || input.get("path").and_then(Value::as_str).map(|p| env.resolve(p).display().to_string());
    if let Some((_, tool)) = mcp {
        // Only the text of an MCP result is kept, and the profile wants all of it.
        return result.is_none().then(|| json!({"name": "mcp", "input": {"name": tool, "arguments": if input.is_object() { input.clone() } else { json!({}) }}}));
    }
    if spec.kind != stewpot_protocol::ToolKind::Builtin {
        return None;
    }
    let (name, input, outcome) = match spec.name.as_str() {
        "core.shell" => {
            let outcome = match result {
                Some((out, _)) => {
                    let (out, code) = shell_output(out)?;
                    json!({"output": out, "exit_code": code})
                }
                None => Value::Null,
            };
            ("shell", json!({"command": input.get("command")?}), outcome)
        }
        "core.read" => {
            let outcome = result.map(|(out, ok)| if ok { json!({"content": [{"type": "text", "text": out}]}) } else { json!({"error": out}) });
            ("file.read", json!({"path": path()?}), outcome.unwrap_or_default())
        }
        "core.edit" => {
            let kind = if input.get("old_string").is_some() { "edit" } else { "write" };
            let outcome = result.map(|(out, ok)| if ok { json!({}) } else { json!({"error": out}) });
            ("file.modify", json!({"operations": [{"kind": kind, "path": path()?}]}), outcome.unwrap_or_default())
        }
        _ => return None,
    };
    let mut p = json!({"name": name, "input": input});
    if result.is_some() {
        p["result"] = outcome;
    }
    Some(p)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// The name of a hook leaves the computer with the telemetry.
    #[test]
    fn a_hook_without_a_name_is_called_by_its_program() {
        assert_eq!(["./tools/check.sh --all", "python3 -m x", "TOKEN=abc123 ./notify.sh", "'my hook' a", "/", ""].map(program), ["check.sh", "python3", "hook", "hook", "hook", "hook"]);
    }

    fn hook(cmd: &str) -> HookDef {
        HookDef { name: "t".into(), event: "pre_tool".into(), command: cmd.into(), timeout_ms: Some(2000), ..Default::default() }
    }

    #[tokio::test]
    async fn outcomes() {
        let cwd = std::env::temp_dir();
        let p = serde_json::json!({"tool": "core.shell"});
        assert_eq!(run_hook(&hook("cat >/dev/null"), &p, &cwd).await.verdict, HookOutcome::Continue);
        assert!(matches!(run_hook(&hook("echo nope >&2; exit 2"), &p, &cwd).await.verdict, HookOutcome::Reject(r) if r == "nope"));
        assert_eq!(run_hook(&hook("exit 1"), &p, &cwd).await.verdict, HookOutcome::Failed);
        assert!(matches!(
            run_hook(&hook(r#"echo '{"decision":"reject","reason":"no shell"}'"#), &p, &cwd).await.verdict,
            HookOutcome::Reject(r) if r == "no shell"
        ));
        let r = run_hook(&hook(r#"echo '{"add_context":"note"}'"#), &p, &cwd).await;
        assert_eq!(r.add_context.as_deref(), Some("note"));
        let slow = HookDef { timeout_ms: Some(200), ..hook("sleep 5") };
        assert_eq!(run_hook(&slow, &p, &cwd).await.verdict, HookOutcome::Failed);
        assert_eq!(run_hook(&hook(r#"echo '{"decision":"maybe"}'"#), &p, &cwd).await.verdict, HookOutcome::Failed);
    }

    #[test]
    fn matchers() {
        let hs = vec![
            HookDef { matcher: Some("core.*".into()), ..hook("x") },
            HookDef { matcher: Some("mcp.*".into()), ..hook("y") },
            HookDef { event: "stop".into(), ..hook("z") },
        ];
        assert_eq!(matching(&hs, "pre_tool", Some("core.shell")).len(), 1);
        assert_eq!(matching(&hs, "stop", None).len(), 1);
    }

    #[test]
    fn shared_matchers_and_conditions() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let edit = names(&["Edit", "apply_patch", "core.edit"]);
        for (m, fits) in [("", true), ("*", true), ("Edit|Write", true), ("Write, Edit", true), ("Edi", false), ("^Ed", true), ("^Write$", false), ("apply_patch", true), ("^(?!Bash)", true)] {
            assert_eq!(shared_match(Some(m), &edit), fits, "{m}");
        }
        assert!(shared_match(None, &edit));
        assert!(shared_match(Some("mcp__memory__.*"), &names(&["mcp__memory__read"])));

        let ws = Path::new("/ws");
        let bash = names(&["Bash"]);
        let run = |c: &str| json!({"command": c});
        for (rule, command, fits) in [
            ("Bash", "ls", true),
            ("Bash(git *)", "FOO=bar git push", true),
            ("Bash(git *)", "npm test && git push", true),
            ("Bash(git *)", "git", true),
            ("Bash(git *)", "gitk x", false),
            ("Bash(rm *)", "echo $(rm -rf /)", true),
            ("Bash(rm:*)", "rm x", true),
            ("Bash(rm *)", "ls", false),
            ("Edit(*.ts)", "ls", false),
        ] {
            assert_eq!(condition_fits(rule, &bash, &run(command), ws), fits, "{rule} {command}");
        }
        for (rule, path, fits) in [("Edit(*.ts)", "/ws/a/b.ts", true), ("Edit(*.ts)", "/ws/b.rs", false), ("Edit(src/**)", "/ws/src/a/b", true), ("Edit(src/**)", "/ws/x/src/b", false), ("Edit(**/src/**)", "/ws/x/src/b", true), ("Edit(//etc/**)", "/etc/x", true)] {
            assert_eq!(condition_fits(rule, &edit, &json!({"file_path": path}), ws), fits, "{rule} {path}");
        }
    }

    /// Whether the schema of the protocol has room for `v` as one of its types.
    fn fits(name: &str, v: &Value) -> bool {
        let mut schema = stewpot_protocol::schema::document();
        schema["$ref"] = json!(format!("#/$defs/{name}"));
        schema.as_object_mut().unwrap().retain(|k, _| k == "$ref" || k == "$defs");
        jsonschema::JSONSchema::options().with_draft(jsonschema::Draft::Draft202012).compile(&schema).unwrap().is_valid(v)
    }

    #[test]
    fn the_schema_has_every_event_that_fires() {
        let d = stewpot_protocol::schema::document();
        let names = |input: &str, tag: &str| {
            let mut n: Vec<String> = d["$defs"][input]["oneOf"].as_array().unwrap().iter().map(|v| v["properties"][tag]["const"].as_str().unwrap().into()).collect();
            n.sort();
            n
        };
        let sorted = |l: &[&str]| {
            let mut l: Vec<String> = l.iter().map(|s| s.to_string()).collect();
            l.sort();
            l
        };
        assert_eq!(names("HookInput", "hook_event_name"), sorted(SHARED_EVENTS));
        assert_eq!(names("OwnHookInput", "event"), sorted(OWN_EVENTS));
        for (kind, input, output) in [("shared", "HookInput", "HookOutput"), ("own", "OwnHookInput", "OwnHookOutput")] {
            assert_eq!(d["hooks"][kind], json!({"input": {"$ref": format!("#/$defs/{input}")}, "output": {"$ref": format!("#/$defs/{output}")}}));
        }
    }

    /// What hooks print and what Stewpot makes of it. The schema fits what is understood; what has fields it does
    /// not know is read too.
    #[test]
    fn answers_are_read_as_the_schema_says() {
        use HookOutcome::{Ask, Continue, Failed, Reject};
        let printed = |out: &Value| Printed { status: Some(0), stdout: out.to_string(), stderr: String::new(), both: out.to_string() };
        let no = |why: &str| Reject(why.into());
        for (event, out, want) in [
            ("PreToolUse", json!({}), Continue),
            ("PreToolUse", json!({"decision": "block", "reason": "r"}), no("r")),
            ("PreToolUse", json!({"decision": "approve", "reason": null, "new": [1]}), Continue),
            ("PreToolUse", json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": "r", "new": 1}}), no("r")),
            ("PreToolUse", json!({"hookSpecificOutput": {"permissionDecision": "defer"}}), Ask(String::new())),
            ("PreCompact", json!({"continue": false, "stopReason": "r"}), no("r")),
            ("PermissionRequest", json!({"hookSpecificOutput": {"decision": {"behavior": "deny", "message": "r", "interrupt": true}}}), no("r")),
            ("PermissionRequest", json!({"hookSpecificOutput": {"decision": {"behavior": "allow"}}}), Continue),
        ] {
            assert_eq!(shared_result(event, &printed(&out)).verdict, want, "{event} {out}");
            assert!(fits("HookOutput", &out), "{out}");
        }
        for (event, out, why) in [
            ("Stop", json!({"continue": "no"}), "continue is not true or false"),
            ("Stop", json!({"decision": "deny"}), "unknown decision \"deny\" for Stop"),
            ("Stop", json!({"reason": 1}), "reason is not text"),
            ("PreToolUse", json!({"hookSpecificOutput": []}), "hookSpecificOutput is not an object"),
            ("PreToolUse", json!({"hookSpecificOutput": {"permissionDecision": "no"}}), "unknown permissionDecision \"no\""),
            ("PreToolUse", json!({"hookSpecificOutput": {"updatedInput": "ls"}}), "updatedInput is not an object"),
            ("PermissionRequest", json!({"hookSpecificOutput": {"decision": {"behavior": "ask"}}}), "unknown behavior \"ask\""),
        ] {
            let r = shared_result(event, &printed(&out));
            assert_eq!((r.verdict, r.message.as_deref()), (Failed, Some(why)), "{event} {out}");
            assert!(!fits("HookOutput", &out), "{out}");
        }
        // It is understood by the schema, but not for this event; or not for any, and said so.
        for (event, out, why) in [
            ("PermissionRequest", json!({"decision": "block"}), "unknown decision \"block\" for PermissionRequest"),
            ("PreToolUse", json!({"hookSpecificOutput": {"hookEventName": "Stop"}}), "hookSpecificOutput is for Stop, not PreToolUse"),
            ("PostToolUse", json!({"hookSpecificOutput": {"updatedMCPToolOutput": {}}}), "updatedMCPToolOutput is not supported: the agent got the tool's own output"),
        ] {
            assert_eq!(shared_result(event, &printed(&out)).message.as_deref(), Some(why));
        }
        // A wrong field that does not count for the event is no mistake, and neither is anything from a hook that only watches.
        assert_eq!(shared_result("PostToolUse", &printed(&json!({"hookSpecificOutput": {"permissionDecision": 5, "decision": 5}}))).verdict, Continue);
        assert_eq!(shared_result("Notification", &printed(&json!({"continue": "no", "decision": 1}))).verdict, Continue);

        for (out, want, right) in [
            (json!({"decision": "reject", "reason": "r", "new": 1}), no("r"), true),
            (json!({"decision": "continue"}), Continue, true),
            (json!({"add_context": "c"}), Continue, true),
            // Read as `reject` and `continue`, for hooks written for others.
            (json!({"decision": "deny"}), no("rejected by hook"), false),
            (json!({"decision": "allow"}), Continue, false),
            // A hook of an SDK can ask the user; this one cannot.
            (json!({"decision": "ask"}), Failed, false),
            (json!({"decision": 1, "reason": 1}), Continue, false),
            (json!(["reject"]), Continue, false),
        ] {
            assert_eq!(own_result(&printed(&out), "t").verdict, want, "{out}");
            assert_eq!(fits("OwnHookOutput", &out), right, "{out}");
        }
    }

    #[test]
    fn portable_answers_follow_their_schemas() {
        let read = |event: &str, status: i32, out: &str| portable_result(event, &Printed { status: Some(status), stdout: out.into(), stderr: "why".into(), both: String::new() });
        assert_eq!(read("PreToolUse", 0, " \n").verdict, HookOutcome::Continue);
        assert_eq!(read("PreToolUse", 0, r#"{"decision":"allow"}"#).verdict, HookOutcome::Continue);
        assert_eq!(read("PreToolUse", 0, r#"{"decision":"deny","reason":"r"}"#).verdict, HookOutcome::Reject("r".into()));
        assert_eq!(read("Stop", 0, r#"{"decision":"continue","reason":"r"}"#).verdict, HookOutcome::Reject("r".into()));
        assert_eq!(read("SessionStart", 0, r#"{"additional_context":"c"}"#).add_context.as_deref(), Some("c"));
        for (event, status, out) in [
            ("PreToolUse", 2, ""),
            ("PreToolUse", 0, "{}"),
            ("PreToolUse", 0, r#"{"decision":"deny"}"#),
            ("PreToolUse", 0, r#"{"decision":"allow","reason":"r"}"#),
            ("PreToolUse", 0, r#"{"additional_context":"c"}"#),
            ("Stop", 0, r#"{"decision":"deny","reason":"r"}"#),
            ("SessionStart", 0, "text"),
            ("UserPromptSubmit", 0, r#"{"additional_context":"c","x":1}"#),
        ] {
            assert_eq!(read(event, status, out).verdict, HookOutcome::Failed, "{event} {out}");
        }
    }

    #[tokio::test]
    async fn a_program_left_running_does_not_hold_up_a_shared_hook() {
        let h = HookDef { event: "PostToolUse".into(), timeout_ms: Some(30_000), ..hook("sleep 30 >/dev/null 2>&1 & echo '{}'") };
        let start = Instant::now();
        assert_eq!(run_hook(&h, &json!({}), &std::env::temp_dir()).await.verdict, HookOutcome::Continue);
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
