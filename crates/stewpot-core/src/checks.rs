//! The project's own checks, such as its types and tests, before an agent says that it is done
//! (CHK-1 to CHK-8). `docs/checks.md` has the rules in words.
//!
//! - The configuration of the user, or of a project the user trusts, names a command for each check
//!   and the files it is about. That is what allows the command, as it allows a hook's. The agent
//!   has no say in it, and the configuration is read when the session starts.
//! - A check runs as `core.shell` would: in the session's folder and sandbox, under its deny rules,
//!   with its hosts and limits, and what it prints is masked. It never gets the user's credentials.
//! - What failed goes back to the agent as data. Rounds without progress have a limit. What counts
//!   for people is the event with the results, not what the model says about them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use stewpot_policy::{self as policy, Decision};
use stewpot_protocol::{AfterUntrusted, CheckMoment, CheckOutcome, CheckResult, Effect, Event, EventKind, ParentKind, Provenance, TaskKind, ToolOutcome, ToolSpec};
use tokio_util::sync::CancellationToken;

use crate::config::LoadedConfig;
use crate::eventlog::EventMeta;
use crate::masking::Masker;
use crate::runtime::Runtime;
use crate::sandbox::{CommandSpec, NetworkAccess, Reached, SandboxProfile};
use crate::session::{lock, Session, SessionMeta};
use crate::tool::{policy_capabilities, to_action, PlanEnv, Tool, ToolContext, ToolResult};
use crate::tools::ShellTool;

/// How often an agent goes on without progress, when the configuration does not say.
const ROUNDS: u32 = 3;
/// Checks that run at the same time.
const AT_ONCE: usize = 4;
/// Characters shown of what a check printed.
const SHOWN: usize = 4000;
/// Bytes kept of what a check printed. Much more than is shown, so that a secret that is cut in two
/// How often checks run in a row when files change while they do.
const MOVING: usize = 3;
/// at the start is never in the part that is.
const KEPT: usize = 256 * 1024;
/// Seconds a check may take, by default and at most.
const TIMEOUT: u64 = 300;
const MAX_TIMEOUT: u64 = 3600;
/// Files named as deciding about the checks.
const MAX_DEFINITIONS: usize = 50;
/// The cause of events about what a check changed itself.
const CAUSE: &str = "checks";

// ------------------------------------------------------------------ configuration

/// `[checks]` as written.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChecksToml {
    /// How often the agent goes on without fewer checks failing. With 0 it is not sent on at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounds: Option<u32>,
    /// The checks by name.
    #[serde(flatten)]
    pub each: BTreeMap<String, CheckToml>,
}

/// When a check runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    /// When the agent wants to end its turn.
    #[default]
    Done,
    /// Also right after a change.
    Edit,
}

fn yes() -> bool {
    true
}

/// One check as written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckToml {
    /// The command, for a shell. 0 means that it passed.
    #[serde(default)]
    pub run: String,
    /// The files it is about, as names or paths with `*`. Without any, every file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Seconds it may take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// When it runs.
    #[serde(default)]
    pub when: When,
    /// It may run at the same time as others that say so.
    #[serde(default)]
    pub parallel: bool,
    /// Run it before the first change of a session too, to know what failed already.
    #[serde(default)]
    pub before: bool,
    /// `false` turns off a check with this name.
    #[serde(default = "yes")]
    pub enabled: bool,
}

impl ChecksToml {
    /// What is wrong with it.
    pub(crate) fn check(&self) -> Result<(), String> {
        for (name, c) in &self.each {
            let no = |why: &str| Err(format!("[checks.{name}] {why}"));
            if name.is_empty() || name.len() > 40 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c) || c == '.' && !self.each[name].enabled) {
                return no("has a name that is not possible; use letters, digits, - and _");
            }
            if c.run.trim().is_empty() && c.enabled {
                return no("needs run, the command");
            }
            if c.timeout.is_some_and(|t| t == 0 || t > MAX_TIMEOUT) {
                return no(&format!("has a timeout that is not possible; it is in seconds, up to {MAX_TIMEOUT}"));
            }
            if let Some(f) = c.files.iter().find(|f| f.trim().is_empty() || f.starts_with(['!', '/', '~']) || f.contains(['{', '['])) {
                return no(&format!("names files as {f:?}; only * and ? stand for others, and paths start in the project"));
            }
        }
        Ok(())
    }
}

/// A check of a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    /// Its name.
    pub name: String,
    /// What it does.
    pub def: CheckToml,
    /// Which configuration it is from.
    pub origin: String,
    /// For one of a plugin: what it runs, instead of the line for a shell.
    pub program: Option<crate::confine::Program>,
}

/// The checks of all configuration together.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checks {
    rounds: Option<u32>,
    each: BTreeMap<String, Check>,
}

impl Checks {
    /// Add those of one file. The user may replace what the administrator did not lock. A project
    /// adds its own, and changes none of theirs. Returns what was left out.
    pub(crate) fn add(&mut self, t: ChecksToml, origin: &str, weak: bool) -> Vec<(String, String)> {
        let mut left_out = vec![];
        self.rounds = match (self.rounds, t.rounds) {
            // More rounds cost the user more.
            (was, Some(n)) if weak => Some(n.min(was.unwrap_or(ROUNDS))),
            (was, n) => n.or(was),
        };
        for (name, def) in t.each {
            match self.each.get(&name) {
                // That of a plugin, which comes later.
                _ if weak && name.contains('.') => left_out.push((name, "a project cannot turn off a check of a plugin".into())),
                Some(c) if weak => left_out.push((name, format!("the {} configuration decides about this check", c.origin))),
                _ => _ = self.each.insert(name.clone(), Check { name, def, origin: origin.into(), program: None }),
            }
        }
        left_out
    }

    /// Add one of a plugin. Returns whether somebody turned it off, by its whole name. Nobody can when the plugin
    /// is `required`.
    pub(crate) fn add_of(&mut self, mut c: Check, required: bool) -> bool {
        c.def.enabled = required || self.each.get(&c.name).is_none_or(|had| had.def.enabled);
        let off = !c.def.enabled;
        self.each.insert(c.name.clone(), c);
        off
    }

    /// Those of plugins that `keep` does not take are gone. The others can change.
    pub(crate) fn of_plugins(&mut self, mut keep: impl FnMut(&str, &mut crate::confine::Program) -> bool) {
        self.each.retain(|name, c| c.program.as_mut().is_none_or(|p| keep(name, p)));
    }

    /// All that are named, also those that are turned off.
    pub fn all(&self) -> impl Iterator<Item = &Check> {
        self.each.values()
    }

    /// How often an agent goes on without progress.
    pub fn rounds(&self) -> u32 {
        self.rounds.unwrap_or(ROUNDS)
    }

    /// Leave only these.
    pub(crate) fn only(&mut self, keep: impl Fn(&str) -> bool) {
        self.each.retain(|name, _| keep(name));
    }

    /// For a session that runs nothing by itself.
    pub(crate) fn clear(&mut self) {
        self.each.clear();
    }
}

impl Check {
    /// What it runs, for the policy.
    fn plan(&self, env: &PlanEnv) -> Result<crate::tool::CallPlan, crate::tool::ToolError> {
        match &self.program {
            Some(p) => Ok(crate::tool::CallPlan { summary: format!("$ {}", self.def.run), pipelines: vec![vec![p.argv()]], ..Default::default() }),
            None => ShellTool.plan(&json!({"command": self.def.run}), env),
        }
    }

    /// Whether it is about a file, by its path in the project.
    pub fn about(&self, path: &str) -> bool {
        let name = path.rsplit('/').next().unwrap_or(path);
        self.def.files.is_empty()
            || self.def.files.iter().any(|f| {
                let f = f.trim_start_matches("./").replace("**/", "*");
                policy::glob_match(&f, if f.contains('/') { path } else { name })
            })
    }
}

/// Whether one that is turned on runs in a session. What the administrator fixed runs in any case.
pub(crate) fn runs(admin: &crate::admin::Admin, on: bool, skip: &[String], name: &str) -> bool {
    on && !skip.iter().any(|k| k == "*" || k == name) || admin.fixed(&format!("checks.{name}"))
}

/// The checks that count in a session: neither turned off in the configuration, nor for the session.
/// What the administrator locked cannot be turned off for one.
fn active(s: &Session) -> Vec<Check> {
    let skip = lock(&s.meta).params.skip_checks.clone();
    let on = stewpot_protocol::flags::is_on(&s.flags, "checks");
    let open = |c: &&Check| runs(&s.cfg.admin, on, &skip, &c.name);
    s.cfg.checks.all().filter(|c| c.def.enabled).filter(open).cloned().collect()
}

// ------------------------------------------------------------------ what changed

/// The files a session changed, by their path in its folder, with the place in the log.
#[derive(Default)]
pub(crate) struct Changed {
    pub(crate) files: BTreeMap<String, u64>,
    /// Something changed and nothing says what.
    pub(crate) unknown: Option<u64>,
}

impl Changed {
    fn last(&self) -> Option<u64> {
        self.files.values().copied().max().max(self.unknown)
    }

    /// The last change that a check is about.
    fn for_check(&self, c: &Check) -> Option<u64> {
        self.files.iter().filter(|(p, _)| c.about(p)).map(|(_, seq)| *seq).max().max(self.unknown)
    }

    fn file(&mut self, root: &Path, path: &str, seq: u64) {
        let p = Path::new(path);
        let rel = if p.is_absolute() { crate::shared::relative(root, p) } else { Some(path.trim_start_matches("./").to_string()) };
        match rel {
            Some(r) => _ = self.files.insert(r, seq),
            // The folder as a whole: nothing could be kept of it.
            None if crate::paths::to_policy_path(root) == path => self.unknown = Some(seq),
            // Somewhere else on the computer.
            None => {}
        }
    }
}

/// What the agent changed in these events. What a check changed itself does not count.
pub(crate) fn changes(rt: &Runtime, s: &Session, events: &[Event]) -> Changed {
    changed_by(rt, s, events, false)
}

/// As [`changes`], and on demand with what the checks changed.
fn changed_by(rt: &Runtime, s: &Session, events: &[Event], checks_too: bool) -> Changed {
    let own = lock(&s.meta).copy.clone();
    changed_in(rt, (&s.env.workspace, &own), stewpot_protocol::flags::is_on(&s.flags, "checkpoints"), events, checks_too)
}

/// What a session and those it works with changed: its lead, and all the subagents of that. By the path in
/// the folder of each, since what is in a copy came from the project or goes there. Unknown while one of
/// them has something at work that may change files.
pub(crate) fn changes_together(rt: &Runtime, s: &Session, events: &[Event]) -> Changed {
    let mut out = changes(rt, s, events);
    let known = stewpot_protocol::flags::is_on(&s.flags, "checkpoints");
    let all = rt.all_meta();
    let lead = |m: &SessionMeta| m.parent.as_ref().filter(|p| p.kind == ParentKind::Subagent).map(|p| p.session_id.clone());
    let mut top = s.id.clone();
    let mut seen = BTreeSet::from([top.0.clone()]);
    while let Some(up) = all.iter().find(|m| m.session_id == top).and_then(lead).filter(|p| seen.insert(p.0.clone())) {
        top = up;
    }
    let (mut look, mut with) = (vec![top.clone()], BTreeSet::from([top.0]));
    while let Some(id) = look.pop() {
        for m in all.iter().filter(|m| lead(m).as_ref() == Some(&id)) {
            if with.insert(m.session_id.0.clone()) {
                look.push(m.session_id.clone());
            }
        }
    }
    for m in all.iter().filter(|m| with.contains(&m.session_id.0)) {
        let live = rt.live(&m.session_id);
        let at_work = live.as_ref().is_some_and(|l| crate::checkpoint::others_run(l))
            || !known && lock(&rt.longrun.tasks).values().any(|t| t.0 == m.session_id);
        if at_work {
            out.unknown = Some(0);
        }
        if m.session_id == s.id {
            continue;
        }
        let Ok(theirs) = rt.events(&m.session_id) else {
            out.unknown = Some(0);
            continue;
        };
        if live.is_some_and(|l| lock(&l.turn).is_some()) && (crate::external_agents::name_in(&m.model).is_some() || open_write(&theirs)) {
            out.unknown = Some(0);
        }
        let root = m.copy.as_ref().map_or(Path::new(&m.workspace), |c| Path::new(&c.path));
        let theirs = changed_in(rt, (root, &m.copy), known, &theirs, true);
        out.files.extend(theirs.files);
        out.unknown = out.unknown.or(theirs.unknown);
    }
    out
}

/// Whether a call that may change files has not ended.
fn open_write(events: &[Event]) -> bool {
    let mut open: BTreeSet<&str> = BTreeSet::new();
    for e in events {
        match (&e.kind, e.call_id.as_deref()) {
            (EventKind::PolicyDecided { effect, .. }, Some(c)) if *effect != Effect::ReadOnly => _ = open.insert(c),
            (EventKind::ToolFinished { .. }, Some(c)) => _ = open.remove(c),
            (EventKind::TurnFinished { .. }, _) => open.clear(),
            _ => {}
        }
    }
    !open.is_empty()
}

fn changed_in(rt: &Runtime, (root, own): (&Path, &Option<crate::copies::InCopy>), known: bool, events: &[Event], checks_too: bool) -> Changed {
    let mut out = Changed::default();
    let mut writes: BTreeSet<&str> = BTreeSet::new();
    for e in events.iter().filter(|e| checks_too || e.cause.as_deref() != Some(CAUSE)) {
        match &e.kind {
            EventKind::FileChanged { change } => out.file(root, &change.path, e.seq),
            EventKind::CheckpointCreated { files, more, not_kept, .. } => {
                files.iter().for_each(|f| out.file(root, f, e.seq));
                let aside = |why: &str| ["made by tools", "outside the project folder", "Git's own data"].contains(&why);
                not_kept.iter().filter(|l| !aside(&l.why)).for_each(|l| out.file(root, &l.path, e.seq));
                if *more > 0 {
                    out.unknown = Some(e.seq);
                }
            }
            // Without checkpoints nobody looks at what a command changed.
            EventKind::PolicyDecided { effect, .. } if !known && *effect != Effect::ReadOnly => writes.extend(e.call_id.as_deref()),
            EventKind::ToolFinished { tool, outcome, .. } if !known && !matches!(outcome, ToolOutcome::Rejected | ToolOutcome::Cancelled) => {
                if tool != "core.edit" && e.call_id.as_deref().is_some_and(|c| writes.contains(c)) {
                    out.unknown = Some(e.seq);
                }
            }
            // Nor when one in the background did.
            EventKind::TaskUpdated { task } if !known && task.kind == TaskKind::Shell && task.state.is_terminal() => out.unknown = Some(e.seq),
            // One that ran in the background in this same folder left its changes in its own log.
            // Without checkpoints, so did one that this session waited for.
            EventKind::SubagentFinished { subagent, .. } if (e.call_id.is_none() || !known) && rt.meta(subagent).is_some_and(|m| m.copy == *own) => match rt.events(subagent) {
                Ok(theirs) => {
                    let theirs = changed_in(rt, (root, own), known, &theirs, checks_too);
                    out.files.extend(theirs.files.into_keys().map(|f| (f, e.seq)));
                    out.unknown = theirs.unknown.map(|_| e.seq).or(out.unknown);
                }
                Err(_) => out.unknown = Some(e.seq),
            },
            _ => {}
        }
    }
    out
}

/// The events since the last turn ended, with those of one that a restart cut short.
fn this_turn(events: &[Event]) -> &[Event] {
    let over = |e: &Event| match &e.kind {
        EventKind::TurnFinished { reason, result, .. } => reason != "shutdown" && result.as_deref() != Some(crate::agent::RESTARTED),
        _ => false,
    };
    &events[events.iter().rposition(over).map_or(0, |i| i + 1)..]
}

/// Files that decide what a check does, wherever they are in the project.
const DEFINES: &[&str] = &[
    "Cargo.toml", "clippy.toml", ".clippy.toml", "rustfmt.toml", ".rustfmt.toml", "rust-toolchain", "rust-toolchain.toml", "deny.toml", "package.json", "tsconfig*.json", "jsconfig.json",
    ".eslintrc*", "eslint.config.*", ".eslintignore", ".prettierrc*", "prettier.config.*", ".prettierignore", "biome.json*", "jest.config.*", "vitest.config.*", "vite.config.*",
    "playwright.config.*", "babel.config.*", "pyproject.toml", "setup.cfg", "tox.ini", "noxfile.py", "pytest.ini", "conftest.py", "ruff.toml", ".ruff.toml", "mypy.ini", ".mypy.ini", ".flake8",
    "pyrightconfig.json", ".pre-commit-config.yaml", "go.mod", ".golangci.*", "Makefile", "makefile", "GNUmakefile", "*.mk", "justfile", "Justfile", "Taskfile.y*ml", "CMakeLists.txt", "meson.build",
    "build.gradle*", "pom.xml", "Gemfile", "Rakefile", ".rubocop.yml", ".rspec", "composer.json", "phpunit.xml*", "phpstan.neon*",
];

/// Of the files that changed, those that decide what these checks do: settings of the usual tools,
/// and what their commands name.
fn definitions(checks: &[Check], changed: &Changed) -> Vec<String> {
    let named: Vec<String> = checks
        .iter()
        .flat_map(|c| crate::shellparse::parse(&c.def.run).pipelines.into_iter().flatten().flatten())
        .map(|w| w.trim_start_matches("./").to_string())
        .collect();
    let decides = |p: &&String| {
        let name = p.rsplit('/').next().unwrap_or(p);
        DEFINES.iter().any(|d| policy::glob_match(d, name))
            || p.starts_with(".stewpot/")
            || p.ends_with(".cargo/config.toml")
            || named.iter().any(|n| n == *p)
    };
    changed.files.keys().filter(decides).take(MAX_DEFINITIONS).cloned().collect()
}

// ------------------------------------------------------------------ running

/// Where checks run, and what holds them.
pub(crate) struct Place<'a> {
    pub rt: &'a Runtime,
    pub env: PlanEnv,
    pub policy: policy::Policy,
    pub profile: SandboxProfile,
    pub mask: Arc<Masker>,
    /// Why the network is closed although the session has hosts.
    pub closed: Option<String>,
    /// Why nothing may run here.
    pub refused: Option<String>,
    /// Variables besides the usual ones.
    pub vars: BTreeMap<String, String>,
    /// Folders that a command may name to write there, besides those of every command.
    pub opened: Vec<std::path::PathBuf>,
    /// The session that is marked when a command reaches a host.
    pub session: Option<Arc<Session>>,
    /// For programs of plugins.
    pub parts: Parts,
}

/// What decides how a program of a plugin runs here.
#[derive(Default)]
pub(crate) struct Parts {
    pub owner: String,
    pub deny: Vec<policy::Rule>,
    pub allow: Vec<crate::confine::AllowToml>,
    /// Untrusted content is about, so it gets no network and no way out of the sandbox.
    pub closed: bool,
}

/// What a check left behind besides its result.
pub(crate) struct Ran {
    pub result: CheckResult,
    pub action: Option<policy::Action>,
    pub reached: Option<Reached>,
    pub network: NetworkAccess,
    /// What it printed, as it came. Only to find out which files it shows.
    pub raw: String,
}

/// How much time there is, asked when a check starts.
pub(crate) type Left<'a> = dyn Fn() -> Option<Duration> + Sync + 'a;

pub(crate) fn shell() -> ToolSpec {
    ShellTool.spec()
}

impl Place<'_> {
    pub(crate) async fn run(&self, c: &Check, left: &Left<'_>, cancel: &CancellationToken) -> Ran {
        let begun = Instant::now();
        let spec = shell();
        let mut profile = self.profile.clone();
        if let Some(s) = &self.session {
            s.open_named(&mut profile, &c.def.run);
        }
        let mut ran = Ran {
            result: CheckResult { name: c.name.clone(), command: self.clean(&c.def.run), outcome: CheckOutcome::Refused, duration_ms: 0, exit_code: None, output: String::new(), failed_before: false, note: None },
            action: None,
            reached: None,
            network: profile.network.clone(),
            raw: String::new(),
        };
        if let Some(why) = &self.refused {
            ran.result.note = Some(why.clone());
            return ran;
        }
        let plan = match c.plan(&self.env) {
            Ok(p) => p,
            Err(e) => {
                ran.result.note = Some(e.to_string());
                return ran;
            }
        };
        let action = to_action("check", &spec.name, &plan, &spec.capabilities);
        let mut may = policy_capabilities(&spec.capabilities, &self.env);
        may.fs_write.extend(self.opened.iter().map(|p| policy::PathPattern::Under(crate::paths::to_policy_path(p))));
        // Who wrote the configuration allowed the command, but nobody allows what is denied.
        if let Decision::Rejected(r) = policy::decide(&self.policy, &may, &action, &[]) {
            ran.result.note = Some(r.reason);
            return ran;
        }
        let own = Duration::from_secs(c.def.timeout.unwrap_or(TIMEOUT));
        let left = left();
        profile.limits.wall = left.map_or(own, |l| l.min(own));
        let mut confined = c.program.as_ref().map(|p| -> Result<_, String> {
            let around = crate::confine::Around { sandbox: &self.rt.cfg.sandbox, home: &self.env.home, workspace: &self.env.workspace, data_dir: &self.rt.cfg.data_dir, owner: &self.parts.owner, deny: &self.parts.deny, limits: profile.limits.clone() };
            let run = p.run(&around, &self.parts.allow, self.rt.cfg.credentials.as_ref(), self.parts.closed)?;
            Ok(run.sandbox.map_or_else(|| crate::confine::PartRun::Outside(p.part.vars()), |c| crate::confine::PartRun::Inside(Box::new(c))))
        });
        // What it brings counts by what it may reach, and not the agent's commands.
        match &confined {
            Some(Ok(crate::confine::PartRun::Inside(i))) => profile.network = i.network().clone(),
            Some(Ok(crate::confine::PartRun::Outside(_))) => profile.network = NetworkAccess::Any,
            Some(Err(_)) => profile.network = NetworkAccess::None,
            None => {}
        }
        ran.network.clone_from(&profile.network);
        profile.reached = crate::untrusted::watch(self.rt, self.session.as_ref(), &spec, &action, &profile);
        ran.reached.clone_from(&profile.reached);
        ran.action = Some(action.clone());
        if let Some(Ok(crate::confine::PartRun::Inside(i))) = &mut confined {
            i.watch(profile.reached.clone());
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let tail = tokio::spawn(async move {
            let (mut tail, mut all) = (Vec::<u8>::new(), 0usize);
            while let Some(piece) = rx.recv().await {
                all += piece.len();
                tail.extend_from_slice(piece.as_bytes());
                if tail.len() > 2 * KEPT {
                    tail.drain(..tail.len() - KEPT);
                }
            }
            let from = tail.len().saturating_sub(KEPT);
            (String::from_utf8_lossy(&tail[from..]).into_owned(), all)
        });
        let ctx = ToolContext {
            call_id: format!("check_{}", c.name),
            env: self.env.clone(),
            approved: action,
            sandbox: self.rt.cfg.sandbox.clone(),
            profile,
            cancel: cancel.clone(),
            output: Some(tx),
            secrets: self.rt.cfg.secrets.clone(),
            declared_secrets: vec![],
            env_allow: vec![],
            traceparent: None,
            ask: None,
            mask: Some(self.mask.clone()),
            shown: None,
            confined,
            opened: self.opened.clone(),
        };
        let line = if let Some(p) = &c.program { (p.part.command.clone(), p.args.clone()) } else if cfg!(windows) { ("cmd".into(), vec!["/C".into(), c.def.run.clone()]) } else { ("/bin/sh".into(), vec!["-c".into(), c.def.run.clone()]) };
        let mut vars = if self.vars.is_empty() { BTreeMap::new() } else { crate::sandbox::allowlisted_env(&[]) };
        vars.extend(self.vars.clone());
        let command = CommandSpec { program: line.0, args: line.1, cwd: self.env.workspace.clone(), env: vars, stdin: None, after_kill: None };
        let out = ctx.run(command).await;
        drop(ctx);
        let (raw, all) = tail.await.unwrap_or_default();
        let r = &mut ran.result;
        r.duration_ms = begun.elapsed().as_millis() as u64;
        r.note.clone_from(&self.closed);
        match out {
            Err(e) => (r.outcome, r.note) = (CheckOutcome::Error, Some(self.clean(&e.to_string()))),
            Ok(o) => {
                r.exit_code = o.status.filter(|_| !o.timed_out && !o.cancelled);
                r.outcome = match (o.status, &o.over) {
                    _ if o.cancelled => CheckOutcome::Cancelled,
                    _ if o.timed_out => CheckOutcome::Timeout,
                    (_, Some(_)) => CheckOutcome::Failed,
                    (Some(0), _) => CheckOutcome::Passed,
                    // The shell's own words for a program that is not there or cannot be started.
                    (Some(126 | 127), _) => CheckOutcome::Error,
                    _ => CheckOutcome::Failed,
                };
                if let Some(over) = o.over {
                    r.note = Some(over.to_string());
                } else if r.outcome == CheckOutcome::Error {
                    r.note = Some("a program it needs is not there or cannot be started".into());
                } else if o.timed_out && left.is_some_and(|l| l < own) {
                    r.note = Some("the time of the turn was used up".into());
                }
            }
        }
        if r.outcome != CheckOutcome::Passed {
            r.output = end_of(&self.clean(&raw), all > raw.len());
        }
        ran.raw = raw;
        ran
    }

    fn clean(&self, text: &str) -> String {
        self.mask.at(stewpot_protocol::MaskPlace::Stored).text(text).into_owned()
    }

    /// Run several: first those that may run together, then the others one by one.
    async fn run_all(&self, checks: &[&Check], left: &Left<'_>, cancel: &CancellationToken) -> Vec<Ran> {
        let (together, alone): (Vec<&Check>, Vec<&Check>) = checks.iter().partition(|c| c.def.parallel);
        let calls: Vec<_> = together.iter().map(|c| self.run(c, left, cancel)).collect();
        let mut out: Vec<Ran> = futures::stream::iter(calls).buffer_unordered(AT_ONCE).collect().await;
        for c in alone {
            if cancel.is_cancelled() {
                break;
            }
            out.push(self.run(c, left, cancel).await);
        }
        let place = |r: &Ran| checks.iter().position(|c| c.name == r.result.name);
        out.sort_by_key(place);
        out
    }
}

/// The end of what a check printed, which is where most tools say what is wrong, from the start of a line.
fn end_of(text: &str, cut: bool) -> String {
    let text = text.trim_end();
    let skip = text.chars().count().saturating_sub(SHOWN);
    if skip == 0 && !cut {
        return text.to_string();
    }
    let from = text.char_indices().nth(skip).map_or(0, |(i, _)| i);
    let rest = &text[from..];
    // A single line longer than all that is shown is shown from its middle.
    let rest = rest.split_once('\n').map_or(rest, |(_, r)| r);
    format!("[…]\n{rest}")
}

/// What holds a session's checks.
fn place<'a>(rt: &'a Runtime, s: &Arc<Session>) -> Place<'a> {
    let mut profile = s.profile_for(&shell());
    let (mut closed, mut refused) = (None, None);
    // The agent may have written what runs here, with untrusted content behind it, and nobody is
    // asked. So it gets no way out (SEC-5).
    if s.has_untrusted() && s.cfg.after_untrusted != AfterUntrusted::Off {
        if !rt.cfg.sandbox.is_enforcing() {
            refused = Some("this session has read untrusted content, and no sandbox holds the command; run it yourself with `stewpot checks run`".to_string());
        } else if profile.network != NetworkAccess::None {
            profile.network = NetworkAccess::None;
            closed = Some("it ran without network, because this session has read untrusted content".to_string());
        }
    }
    let (policy, deny) = { let live = lock(&s.live); (live.policy.clone(), live.deny_rules.clone()) };
    let parts = Parts { owner: lock(&s.meta).owner.clone(), deny, allow: s.cfg.sandbox_allow.clone(), closed: s.has_untrusted() && s.cfg.after_untrusted != AfterUntrusted::Off };
    let opened = profile.write_roots.clone();
    Place { rt, env: s.env.clone(), policy, profile, mask: s.mask.clone(), closed, refused, vars: BTreeMap::new(), opened, session: Some(s.clone()), parts }
}

/// How much of the turn's time is left.
pub(crate) fn left(s: &Session) -> Option<Duration> {
    let live = lock(&s.live);
    live.time.map(|(begun, all)| all.saturating_sub(begun.elapsed().saturating_sub(live.waited)))
}

/// Run checks in a session and write down what happened.
async fn round(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, when: CheckMoment, checks: &[&Check], cancel: &CancellationToken) -> Vec<CheckResult> {
    let names = checks.iter().map(|c| c.name.clone()).collect();
    s.emit(EventKind::ChecksStarted { when, names }, meta.clone());
    let spec = shell();
    // What a check changes, as one that formats does, can be taken back like everything else.
    let own = meta.clone().with_cause(Some(CAUSE.into()));
    let busy = crate::checkpoint::others_run(s);
    let mut around = crate::checkpoint::around(rt, s, &own, "a check".into()).await;
    // A command that takes untrusted content with it counts before it runs, as with any other: it
    // decides about the network below.
    for c in checks {
        if let Ok(plan) = c.plan(&s.env) {
            crate::untrusted::before(s, &spec, &to_action("check", &spec.name, &plan, &spec.capabilities), &json!({"command": c.def.run}));
        }
    }
    let ran = place(rt, s).run_all(checks, &|| left(s), cancel).await;
    let mut out = vec![];
    for r in ran {
        if let Some(a) = &r.action {
            // It can show text of a file that somebody else wrote, as any command can.
            crate::untrusted::after(rt, s, &spec, a, r.reached.as_ref(), &r.network, &Ok(ToolResult::ok(r.raw)));
        }
        if let Some(r) = r.reached {
            r.release();
        }
        s.mask.count(&r.result.output, &mut lock(&s.found));
        out.push(r.result);
    }
    // What a command in the background changed meanwhile is the agent's, and cannot be told apart.
    if let Some(a) = around.as_mut().filter(|_| busy || crate::checkpoint::others_run(s)) {
        a.without_cause();
    }
    crate::checkpoint::over(rt, s, around).await;
    out
}

/// Whether a session runs no checks of its own, because the one that started it works in the same
/// folder and looks at everything when it is done. When it works for the user, nobody else looks.
fn left_to_parent(rt: &Runtime, s: &Session) -> bool {
    if crate::subagent::working(rt, &s.id).is_none() {
        return false;
    }
    let meta = lock(&s.meta).clone();
    let parent = meta.parent.filter(|_| crate::hooks::is_subagent(s));
    parent.and_then(|p| rt.meta(&p.session_id)).is_some_and(|p| p.copy == meta.copy)
}

fn applies(rt: &Runtime, s: &Session) -> bool {
    s.replay.is_none() && lock(&s.live).policy.mode() != policy::Mode::Plan && !left_to_parent(rt, s)
}

fn bad(r: &CheckResult) -> bool {
    matches!(r.outcome, CheckOutcome::Failed | CheckOutcome::Timeout)
}

/// Checks that failed before the agent changed anything and have not passed since.
fn failed_before(events: &[Event]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for e in events {
        if let EventKind::ChecksFinished { when, results, .. } = &e.kind {
            for r in results {
                match when {
                    CheckMoment::Before if bad(r) => _ = out.insert(r.name.clone()),
                    _ if r.passed() => _ = out.remove(&r.name),
                    _ => {}
                }
            }
        }
    }
    out
}

/// Before the first change of a session: run the checks that are to say what failed already.
pub(crate) async fn before_change(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, cancel: &CancellationToken) {
    // A subagent in this folder does not look itself, so its first change may be the first of all.
    if left_to_parent(rt, s) {
        let parent = lock(&s.meta).parent.as_ref().and_then(|p| rt.live(&p.session_id));
        if let Some(p) = parent {
            Box::pin(before_change(rt, &p, &EventMeta::default(), cancel)).await;
        }
        return;
    }
    if !applies(rt, s) {
        return;
    }
    s.looked_before.get_or_init(|| look_before(rt, s, meta, cancel)).await;
}

async fn look_before(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, cancel: &CancellationToken) {
    let all = active(s);
    let due: Vec<&Check> = all.iter().filter(|c| c.def.before).collect();
    if due.is_empty() {
        return;
    }
    let events = s.log.read_from(1).unwrap_or_default();
    let done = events.iter().any(|e| matches!(e.kind, EventKind::ChecksFinished { when: CheckMoment::Before, .. }));
    // After a restart it may be too late to know.
    if done || changes(rt, s, &events).last().is_some() {
        return;
    }
    let results = round(rt, s, meta, CheckMoment::Before, &due, cancel).await;
    s.emit(EventKind::ChecksFinished { when: CheckMoment::Before, results, not_checked: None, definitions: vec![], going_on: false }, meta.clone());
}

/// What is known about the checks in one turn.
#[derive(Default)]
pub(crate) struct Turn {
    /// The last result of each, and where the log was then.
    last: BTreeMap<String, (CheckResult, u64)>,
    /// Fewest that failed at the end of a round.
    fewest: Option<usize>,
    /// Rounds since that got better.
    idle: u32,
    /// What the agent was told of each after a change.
    told: BTreeMap<String, String>,
}

/// Which of these checks have to run (again).
fn due<'a>(t: &Turn, checks: &'a [Check], changed: &Changed, turn: &[Event]) -> Vec<&'a Check> {
    let again = |c: &Check| match (changed.for_check(c), t.last.get(&c.name)) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(at), Some((r, ran))) => {
            // One that failed may pass now although no file of the project changed, if the agent did anything.
            at > *ran || bad(r) && turn.iter().any(|e| e.seq > *ran && matches!(e.kind, EventKind::ToolFinished { .. }))
        }
    };
    checks.iter().filter(|c| again(c)).collect()
}

/// Files changed: run the checks that are to run at once. What failed is told to the agent.
pub(crate) async fn edited(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, t: &mut Turn, cancel: &CancellationToken) {
    let checks: Vec<Check> = active(s).into_iter().filter(|c| c.def.when == When::Edit).collect();
    if checks.is_empty() || cancel.is_cancelled() || !applies(rt, s) || left(s).is_some_and(|l| l.is_zero()) {
        return;
    }
    let Ok(events) = s.log.read_from(1) else { return };
    let turn = this_turn(&events);
    let changed = changes(rt, s, turn);
    let due: Vec<&Check> = due(t, &checks, &changed, &[]);
    if due.is_empty() {
        return;
    }
    let from = s.log.last_seq();
    let results = keep(t, from, &events, round(rt, s, meta, CheckMoment::Edit, &due, cancel).await);
    let new: Vec<&CheckResult> = results.iter().filter(|r| bad(r) && t.told.get(&r.name) != Some(&r.output)).collect();
    let told: Vec<(String, String)> = new.iter().map(|r| (r.name.clone(), r.output.clone())).collect();
    if !new.is_empty() && !cancel.is_cancelled() {
        tell(s, &new, "ran after your change. If more changes are to come that settle it, go on with them");
    }
    t.told.extend(told);
    results.iter().filter(|r| r.passed()).for_each(|r| _ = t.told.remove(&r.name));
    s.emit(EventKind::ChecksFinished { when: CheckMoment::Edit, results, not_checked: None, definitions: vec![], going_on: false }, meta.clone());
}

/// `from`: where the log was when they started. What changed later they may not have seen.
fn keep(t: &mut Turn, from: u64, events: &[Event], mut results: Vec<CheckResult>) -> Vec<CheckResult> {
    let old = failed_before(events);
    for r in &mut results {
        r.failed_before = bad(r) && old.contains(&r.name);
        t.last.insert(r.name.clone(), (r.clone(), from));
    }
    results
}

/// Give the agent what failed. What a check prints can hold anything, so it is data (P-8).
fn tell(s: &Session, failed: &[&CheckResult], what: &str) {
    let names: Vec<String> = failed.iter().map(|r| r.told()).collect();
    let since = if s.cfg.checks.all().any(|c| c.def.before) { "" } else { " Stewpot does not know whether it failed before your changes." };
    s.queue(
        format!(
            "[Stewpot: the user's checks of this project {what}. {}. Below is the end of what each printed. Fix what your changes broke.{since} If a failure has nothing to do with your work, or you cannot fix it, say so plainly. Do not weaken or turn off a check to make it pass.]",
            names.join(", ")
        ),
        Provenance::System,
        None,
    );
    for r in failed {
        let note = r.note.as_ref().map(|n| format!("\n[{n}]")).unwrap_or_default();
        let out = if r.output.is_empty() { "(it printed nothing)" } else { &r.output };
        s.queue_passing(format!("Check {}: $ {}\n{out}{note}", r.name, r.command), Provenance::Tool);
    }
}

/// The agent has an answer. Run the checks that its changes call for, and write down how they ended.
/// True when it was told what failed and goes on.
pub(crate) async fn done(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, t: &mut Turn, cancel: &CancellationToken) -> bool {
    if !applies(rt, s) {
        return false;
    }
    let Ok(events) = s.log.read_from(1) else { return false };
    let turn = this_turn(&events);
    let changed = changes(rt, s, turn);
    let Some(last) = changed.last() else { return false };
    let all = active(s);
    let about: Vec<&Check> = all.iter().filter(|c| changed.for_check(c).is_some()).collect();
    if about.is_empty() {
        not_checked(s, meta, turn, last, &all);
        return false;
    }
    let no_time = || left(s).is_some_and(|l| l.is_zero());
    let mut again = due(t, &all, &changed, turn);
    let (mut ran, mut moved) = (false, false);
    // What changed while they ran, as by a command in the background, they may not have seen.
    for _ in 0..MOVING {
        if again.is_empty() || no_time() || cancel.is_cancelled() {
            break;
        }
        let from = s.log.last_seq();
        let results = round(rt, s, meta, CheckMoment::Done, &again, cancel).await;
        keep(t, from, &events, results);
        ran = true;
        let Ok(now) = s.log.read_from(1) else { break };
        again = due(t, &all, &changes(rt, s, this_turn(&now)), &[]);
        moved = !again.is_empty();
    }
    let events = s.log.read_from(1).unwrap_or(events);
    let changed = changes(rt, s, this_turn(&events));
    let about: Vec<&Check> = all.iter().filter(|c| changed.for_check(c).is_some()).collect();
    // In the order of their names; those that did not have to run again keep what they said.
    let results: Vec<CheckResult> = about.iter().filter_map(|c| t.last.get(&c.name)).map(|(r, _)| r.clone()).collect();
    let failing: Vec<&CheckResult> = results.iter().filter(|r| bad(r) && !r.failed_before).collect();
    if t.fewest.is_none_or(|f| failing.len() < f) {
        (t.fewest, t.idle) = (Some(failing.len()), 0);
    } else {
        t.idle += 1;
    }
    // An agent that answers again without having done anything has nothing more to try.
    let fails = ran && !failing.is_empty() && !cancel.is_cancelled();
    let late = fails && no_time();
    let on = fails && !late && t.idle < s.cfg.checks.rounds();
    if on {
        tell(s, &failing, "ran before your answer is final. When you are done, give your whole final answer again, because only the last one counts");
    }
    let missing = about.iter().any(|c| !t.last.contains_key(&c.name)) && !cancel.is_cancelled();
    let not_checked = match () {
        _ if missing => Some("Not all could run, because the time of the turn was used up".to_string()),
        _ if moved && !cancel.is_cancelled() => Some("Files changed while the checks ran, so they may not hold for all of them".to_string()),
        _ => None,
    };
    // Also what a check changed: the agent may have written what it ran.
    let definitions = definitions(&all, &changed_by(rt, s, &events, true));
    s.emit(EventKind::ChecksFinished { when: CheckMoment::Done, results, not_checked, definitions, going_on: on }, meta.clone());
    // Without time left, the next step ends the turn and says why.
    on || late
}

/// Files changed and no check is about them: say so, once.
fn not_checked(s: &Session, meta: &EventMeta, turn: &[Event], last: u64, all: &[Check]) {
    let said = |e: &Event| e.seq > last && matches!(e.kind, EventKind::ChecksFinished { when: CheckMoment::Done, .. });
    // With the feature off nobody wants to hear about it.
    if turn.iter().any(said) || !stewpot_protocol::flags::is_on(&s.flags, "checks") {
        return;
    }
    let set = s.cfg.checks.all().any(|c| c.def.enabled);
    // As those of schedules, and of programs that do not ask for the configuration.
    let bare = !lock(&s.meta).params.config_sources.iter().any(|c| matches!(c, stewpot_protocol::ConfigSource::User | stewpot_protocol::ConfigSource::Project));
    let why = match (set, all.is_empty()) {
        (false, _) if bare => "this session was started without the checks of the configuration",
        (false, _) => "no check is set up for this project",
        (true, true) => "the checks are turned off for this session",
        (true, false) => "no check is about the files that changed",
    };
    s.emit(EventKind::ChecksFinished { when: CheckMoment::Done, results: vec![], not_checked: Some(why.into()), definitions: vec![], going_on: false }, meta.clone());
}

/// A turn ended before the agent had an answer. If it changed files, nothing is known about them.
pub(crate) fn cut_short(rt: &Runtime, s: &Session, meta: &EventMeta) {
    if !applies(rt, s) || active(s).is_empty() {
        return;
    }
    let Ok(events) = s.log.read_from(1) else { return };
    let turn = this_turn(&events);
    let Some(last) = changes(rt, s, turn).last() else { return };
    let said = |e: &Event| e.seq > last && matches!(e.kind, EventKind::ChecksFinished { when: CheckMoment::Done, .. });
    if !turn.iter().any(said) {
        let why = Some("the turn ended before the checks could run".to_string());
        s.emit(EventKind::ChecksFinished { when: CheckMoment::Done, results: vec![], not_checked: why, definitions: vec![], going_on: false }, meta.clone());
    }
}

/// For the agent's next turn: what became of its last answer, in names only.
pub(crate) fn for_context(kind: &EventKind) -> Option<String> {
    let EventKind::ChecksFinished { when: CheckMoment::Done, results, going_on: false, .. } = kind else { return None };
    let failed: Vec<String> = results.iter().filter(|r| !r.passed()).map(CheckResult::told).collect();
    (!failed.is_empty()).then(|| format!("[Stewpot: the user was shown that not all checks of the project passed after this answer: {}]", failed.join(", ")))
}

// ------------------------------------------------------------------ for people

/// A check as `stewpot checks` shows it.
pub struct Listed {
    /// The check.
    pub check: Check,
    /// Why it does not run, if so.
    pub off: Option<String>,
}

/// The checks that sessions in this folder have, how often an agent goes on without progress, and
/// what was left out and why.
pub fn list(cfg: &LoadedConfig) -> (Vec<Listed>, u32, Vec<String>) {
    let (flags, _) = stewpot_protocol::flags::resolve(&cfg.flags, &cfg.locked_flags);
    let on = stewpot_protocol::flags::is_on(&flags, "checks");
    let off = |c: &Check| match () {
        _ if !c.def.enabled => Some(format!("turned off in the {} configuration", c.origin)),
        _ if !on && !cfg.admin.fixed(&format!("checks.{}", c.name)) => Some("the feature checks is off".into()),
        _ => None,
    };
    let left_out = cfg.skipped.iter().filter(|i| i.kind == "check" || i.kind == "config" || i.name.starts_with("checks"));
    let left_out = left_out.map(|i| format!("{} {}: {}", i.kind, i.name, i.note.as_deref().unwrap_or("left out"))).collect();
    (cfg.checks.all().map(|c| Listed { check: c.clone(), off: off(c) }).collect(), cfg.checks.rounds(), left_out)
}

impl crate::Engine {
    /// Run the checks of a folder now, as a session there would, without one. `only` names some of
    /// them; without names all run that are on. `owner` is whose folders programs of plugins get. Returns `Err` when the settings cannot be used.
    pub async fn run_checks(&self, workspace: &Path, owner: &str, only: &[String], cancel: &CancellationToken) -> Result<Vec<CheckResult>, String> {
        let rt = &self.inner;
        let admin = rt.admin()?;
        let scratch = rt.cfg.scratch_dir.join(crate::ids::new_id("checks"));
        crate::scratch::ensure(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
        let _gone = Gone(scratch.clone());
        let env = PlanEnv { workspace: crate::paths::normalize(workspace), scratch: crate::paths::normalize(&scratch), shared: Default::default(), home: rt.cfg.home.clone(), project: None };
        let sources = [stewpot_protocol::ConfigSource::User, stewpot_protocol::ConfigSource::Project];
        let cfg = crate::config::Loader { data_dir: &rt.cfg.data_dir, admin: &admin, env: &env }.load(&sources);
        if let Some(why) = cfg.broken.as_ref().or(cfg.unsafe_config.as_ref()) {
            return Err(why.clone());
        }
        let known: Vec<&Check> = cfg.checks.all().collect();
        if let Some(n) = only.iter().find(|n| known.iter().all(|c| c.name != **n)) {
            return Err(format!("there is no check {n} here"));
        }
        // One that is named runs also when it is turned off: the user asks for it.
        let wanted: Vec<&Check> = known.into_iter().filter(|c| !c.def.run.trim().is_empty() && if only.is_empty() { c.def.enabled } else { only.contains(&c.name) }).collect();
        let deny = crate::session::deny_rules(rt, &cfg, &[], &env);
        let mut pol = policy::Policy::new(crate::paths::to_policy_path(&env.workspace));
        deny.iter().for_each(|r| pol.add_deny(r.clone()));
        let profile = crate::session::profile(&cfg, &env, &deny, vec![], &shell());
        let parts = Parts { owner: owner.into(), deny, allow: cfg.sandbox_allow.clone(), closed: false };
        let mask = Arc::new(Masker::new(rt.cfg.secrets.clone(), cfg.masking.clone(), rt.mask_key));
        let opened = profile.write_roots.clone();
        let place = Place { rt, env, policy: pol, profile, mask, closed: None, refused: None, vars: BTreeMap::new(), opened, session: None, parts };
        let ran = place.run_all(&wanted, &|| None, cancel).await;
        Ok(ran.into_iter().map(|r| {
            r.reached.iter().for_each(|x| x.release());
            r.result
        }).collect())
    }
}

/// A folder that goes with this.
pub(crate) struct Gone(pub(crate) PathBuf);

impl Drop for Gone {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Checks that fit what a project has, as a piece of configuration. `None` when nothing is known.
/// Files are read and nothing is run.
pub fn suggest(dir: &Path) -> Option<String> {
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok().filter(|t| t.len() < 1 << 20);
    let mut out: Vec<(String, String, Vec<&str>, &str)> = vec![];
    // With several languages in one project, the second one's checks get its name too.
    let mut add = |lang: &str, name: &str, run: &str, files: &[&'static str], more: &'static str| {
        let free = |name: &str| out.iter().all(|(n, ..)| n != name);
        let name = if free(name) || lang.is_empty() { name.to_string() } else { format!("{name}-{lang}") };
        if free(&name) {
            out.push((name, run.into(), files.to_vec(), more));
        }
    };
    if read("Cargo.toml").is_some() {
        let rust = ["*.rs", "Cargo.toml"];
        add("rust", "format", "cargo fmt --all --check", &rust, "");
        add("rust", "types", "cargo clippy --workspace --all-targets -q -- -D warnings", &rust, "");
        add("rust", "tests", "cargo test --workspace -q", &rust, "timeout = 900\n");
    }
    if let Some(p) = read("package.json").and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) {
        let with = [("pnpm-lock.yaml", "pnpm"), ("yarn.lock", "yarn"), ("bun.lock", "bun"), ("bun.lockb", "bun")].into_iter().find(|(f, _)| dir.join(f).exists()).map_or("npm", |f| f.1);
        let web = ["*.ts", "*.tsx", "*.js", "*.jsx", "*.mjs", "*.cjs", "package.json"];
        for (name, scripts) in [("format", &["format:check", "check:format", "prettier:check"][..]), ("types", &["typecheck", "type-check", "check:types", "tsc"]), ("lint", &["lint"]), ("tests", &["test"])] {
            let has = |s: &&&str| p["scripts"][**s].as_str().is_some_and(|c| !c.contains("no test specified"));
            if let Some(s) = scripts.iter().find(has) {
                add("js", name, &format!("{with} run {s}"), &web, "");
            }
        }
    }
    if let Some(t) = read("pyproject.toml") {
        let py = ["*.py", "pyproject.toml"];
        for (word, name, run) in [("[tool.ruff", "lint", "ruff check ."), ("[tool.black", "format", "black --check ."), ("[tool.mypy", "types", "mypy ."), ("[tool.pyright", "types", "pyright"), ("pytest", "tests", "python -m pytest -q")] {
            if t.contains(word) {
                add("python", name, run, &py, "");
            }
        }
    }
    if read("go.mod").is_some() {
        let go = ["*.go", "go.mod"];
        add("go", "types", "go vet ./...", &go, "");
        add("go", "tests", "go test ./...", &go, "");
    }
    if let Some(t) = ["Makefile", "makefile", "GNUmakefile"].into_iter().find_map(read) {
        for (target, name) in [("fmt-check", "format"), ("lint", "lint"), ("typecheck", "types"), ("test", "tests"), ("check", "tests")] {
            if t.lines().any(|l| l.strip_prefix(target).is_some_and(|r| r.trim_start().starts_with(':') && !r.contains(":="))) {
                add("", name, &format!("make {target}"), &[], "");
            }
        }
    }
    let quoted = |s: &str| toml::Value::from(s).to_string();
    let one = |(name, run, files, more): &(String, String, Vec<&str>, &str)| {
        let files = if files.is_empty() { String::new() } else { format!("files = [{}]\n", files.iter().map(|f| quoted(f)).collect::<Vec<_>>().join(", ")) };
        format!("[checks.{name}]\nrun = {}\n{files}{more}", quoted(run))
    };
    (!out.is_empty()).then(|| out.iter().map(one).collect::<Vec<_>>().join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toml(text: &str) -> ChecksToml {
        let t: ChecksToml = toml::from_str(text).unwrap();
        t.check().unwrap();
        t
    }

    fn check(files: &[&str]) -> Check {
        Check { name: "x".into(), def: CheckToml { files: files.iter().map(|f| f.to_string()).collect(), ..toml("[x]\nrun = \"true\"").each["x"].clone() }, origin: "user".into(), program: None }
    }

    #[test]
    fn a_check_names_its_files() {
        assert!(check(&[]).about("any/thing"));
        let rust = check(&["*.rs", "src/**/*.sql", "./docs/*"]);
        for yes in ["a.rs", "deep/er/a.rs", "src/a.sql", "src/b/a.sql", "docs/x.md"] {
            assert!(rust.about(yes), "{yes}");
        }
        for no in ["a.rsx", "a.sql", "lib/docs/x.md", "rs"] {
            assert!(!rust.about(no), "{no}");
        }
    }

    #[test]
    fn mistakes_are_told() {
        for bad in ["[a]\nfiles = [\"*\"]", "[a]\nrun = \" \"", "[a]\nrun = \"x\"\ntimeout = 0", "[a]\nrun = \"x\"\ntimeout = 99999", "[\"a b\"]\nrun = \"x\"", "[a]\nrun = \"x\"\nfiles = [\"*.{ts,js}\"]", "[a]\nrun = \"x\"\nfiles = [\"/x\"]"] {
            assert!(toml::from_str::<ChecksToml>(bad).unwrap().check().is_err(), "{bad}");
        }
        assert!(toml::from_str::<ChecksToml>("[a]\nrum = \"x\"").is_err());
        assert!(toml::from_str::<ChecksToml>("round = 3").is_err());
        assert!(!toml("[a]\nenabled = false").each["a"].enabled);
    }

    #[test]
    fn the_end_of_an_output_starts_with_a_line() {
        assert_eq!(end_of("a\nb\n", false), "a\nb");
        let long: String = (0..5000).map(|i| format!("line {i}\n")).collect();
        let e = end_of(&long, false);
        assert!(e.starts_with("[…]\nline ") && e.ends_with("line 4999") && e.chars().count() <= SHOWN + 4, "{}", &e[..40]);
        assert!(end_of(&"x".repeat(10_000), false).len() < SHOWN + 10);
        // What was not kept is said even if the rest is short.
        assert_eq!(end_of("half\nb", true), "[…]\nb");
    }

    #[test]
    fn files_that_decide_are_found() {
        let mut c = Changed::default();
        for f in ["src/a.rs", "web/package.json", "Cargo.toml", "tools/test.sh", "tools/other.sh", ".cargo/config.toml", "tsconfig.base.json"] {
            c.files.insert(f.into(), 1);
        }
        let mut one = check(&[]);
        one.def.run = "./tools/test.sh --all && true".into();
        assert_eq!(definitions(&[one], &c), [".cargo/config.toml", "Cargo.toml", "tools/test.sh", "tsconfig.base.json", "web/package.json"]);
    }

    #[test]
    fn suggestions_come_from_what_is_there() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(suggest(dir.path()), None);
        let put = |n: &str, t: &str| std::fs::write(dir.path().join(n), t).unwrap();
        put("package.json", r#"{"scripts": {"test": "echo \"Error: no test specified\" && exit 1", "lint": "eslint .", "typecheck": "tsc"}}"#);
        put("pnpm-lock.yaml", "");
        let s = suggest(dir.path()).unwrap();
        assert!(s.contains("[checks.lint]\nrun = \"pnpm run lint\"") && s.contains("pnpm run typecheck") && !s.contains("tests"), "{s}");
        put("Makefile", "VAR := 1\ntest: build\n\tgo test\n");
        assert!(suggest(dir.path()).unwrap().contains("[checks.tests]\nrun = \"make test\""));
        put("Cargo.toml", "[package]");
        let s = suggest(dir.path()).unwrap();
        // What is suggested can be used as it is.
        let t: toml::Table = s.parse().unwrap();
        let t: ChecksToml = t["checks"].clone().try_into().unwrap();
        t.check().unwrap();
        assert_eq!(t.each["tests"].run, "cargo test --workspace -q");
        std::fs::remove_file(dir.path().join("Cargo.toml")).unwrap();
        put("go.mod", "module x");
        put("pyproject.toml", "[tool.ruff]\n[tool.pytest.ini_options]\n");
        let s = suggest(dir.path()).unwrap();
        assert!(s.contains("[checks.types-go]\nrun = \"go vet ./...\"") && s.contains("python -m pytest -q"), "{s}");
    }

    #[test]
    fn what_wins_over_what() {
        let mut c = Checks::default();
        assert!(c.add(toml("rounds = 5\n[a]\nrun = \"admin\"\n[b]\nrun = \"admin\""), "system", false).is_empty());
        assert!(c.add(toml("[b]\nrun = \"user\"\n[c]\nenabled = false"), "user", false).is_empty());
        let out = c.add(toml("rounds = 9\n[a]\nenabled = false\n[c]\nrun = \"project\"\n[d]\nrun = \"project\""), "project", true);
        assert_eq!(out.iter().map(|o| o.0.as_str()).collect::<Vec<_>>(), ["a", "c"]);
        let on: Vec<&str> = c.all().filter(|c| c.def.enabled).map(|c| c.def.run.as_str()).collect();
        assert_eq!((on, c.rounds()), (vec!["admin", "user", "project"], 5));
        c.add(toml("rounds = 1"), "project", true);
        assert_eq!(c.rounds(), 1);
    }
}
