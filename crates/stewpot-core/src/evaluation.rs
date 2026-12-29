//! Running tasks many times and measuring how often they work (TEL-8, CLD-56).
//!
//! A task is a folder: `task.toml` with the request and the checks, `start/` with what the agent
//! begins with, and `checks/` with files that go over its work before commands check it. Each
//! attempt is a normal session of its own engine, so policy, sandbox and budgets are those of any
//! other session.
//!
//! What keeps an agent from passing without doing the work:
//!
//! - Tasks, results, logs and the folders of other attempts are closed to it by deny rules, for its
//!   file tools and in the sandbox. So is the repository the tasks are in, whose history has them too.
//! - The checks run after its session is closed, on a copy in a folder it never could reach. Files of
//!   the task go over that copy, and links out of it are not taken along.
//! - Nobody answers for a person. What needs one is refused, and counted.
//!
//! `docs/evaluation.md` says what this does not prevent.

mod compare;
mod judge;
pub mod service;
mod tasks;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stewpot_policy as policy;
use stewpot_protocol::{
    Budgets, ClientCapabilities, ConfigSource, Event, EventKind, EventNotification, MatcherSpec, Mode, Notification, RpcError, RuleSpec, RunFigures, Scope, SessionId,
    SessionInfo,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub use compare::{chance, compare, interval, sum_up, Compared, Spread, Summary, Verdict};
pub use judge::CheckResult;
pub use tasks::{check_variants, copy_tree, load, Check, Limits, Suite, Task, Variant};

use crate::engine::{ClientCtx, Engine, EngineConfig};
use crate::paths::to_policy_path;

/// Built-in tools an agent has here. All of them stay in the sandbox.
const TOOLS: &[&str] = &["core.read", "core.search", "core.edit", "core.shell"];
/// Version of the result file.
const FORMAT: u32 = 1;

/// What became of an attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Every check held.
    Passed,
    /// One did not.
    Failed,
    /// The model could not be reached, or this computer failed. Says nothing about the agent.
    Error,
    /// Stopped by the user.
    Interrupted,
    /// Not begun: the total limit was reached, or the user stopped before.
    NotRun,
}

impl Outcome {
    /// Whether it counts in the pass rate.
    pub fn judged(self) -> bool {
        matches!(self, Self::Passed | Self::Failed)
    }
}

/// One attempt at one task.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attempt {
    /// Task.
    pub task: String,
    /// Variant.
    pub variant: String,
    /// Which attempt, from 1.
    pub attempt: u32,
    /// What became of it.
    pub outcome: Outcome,
    /// Why the agent stopped: `end_turn` when it was done, else `budget`, `stuck` and so on; for an error, what went wrong.
    pub reason: String,
    /// The checks.
    pub checks: Vec<CheckResult>,
    /// What it took.
    pub figures: RunFigures,
    /// Calls that needed a person and were refused.
    pub needed_person: u32,
    /// Folder below that of the run with the session's log.
    pub log: String,
    /// The session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
}

/// A task in results.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskNote {
    /// Its name.
    pub name: String,
    /// Results are compared only when this is the same.
    pub hash: String,
    /// Every check holds before an agent did anything. Then passing says little.
    pub passes_untouched: bool,
}

/// Results, as they are written to a file.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Results {
    /// Version of this format.
    pub format: u32,
    /// ID of the run.
    pub run: String,
    /// Whose it is.
    #[serde(default)]
    pub owner: String,
    /// Version of Stewpot.
    pub stewpot: String,
    /// When it began.
    pub started: String,
    /// Every attempt was judged. False while it runs, and when something is missing.
    pub complete: bool,
    /// The most it could cost, in US dollars.
    pub ceiling_usd: f64,
    /// Tasks.
    pub tasks: Vec<TaskNote>,
    /// Variants, with the model each really had.
    pub variants: Vec<Variant>,
    /// Attempts asked for, for each task and variant.
    pub attempts_each: u32,
    /// Every attempt.
    pub attempts: Vec<Attempt>,
    /// The attempts summed up, for each variant over all tasks and for each task.
    pub summary: Vec<Summary>,
}

/// What to run.
#[derive(Clone, Debug)]
pub struct Plan {
    /// Whose sessions these are.
    pub owner: String,
    /// The tasks.
    pub suite: Suite,
    /// The variants.
    pub variants: Vec<Variant>,
    /// Attempts for each task and variant.
    pub attempts: u32,
    /// The most to spend in all.
    pub max_cost_usd: f64,
    /// Attempts at the same time.
    pub parallel: usize,
    /// Do not delete the folders the agents worked in.
    pub keep: bool,
}

impl Plan {
    fn each(&self) -> u32 {
        self.attempts * self.variants.len() as u32
    }

    /// Number of attempts.
    pub fn count(&self) -> u32 {
        self.each() * self.suite.tasks.len() as u32
    }

    /// The most it can cost, apart from a last call of each attempt that goes over.
    pub fn ceiling_usd(&self) -> f64 {
        let all: f64 = self.suite.tasks.iter().map(|t| t.limits.max_cost_usd * f64::from(self.each())).sum();
        all.min(self.max_cost_usd)
    }

    /// The most tokens it can take, in the same way.
    pub fn ceiling_tokens(&self) -> u64 {
        self.suite.tasks.iter().map(|t| t.limits.max_tokens.saturating_mul(u64::from(self.each()))).fold(0, u64::saturating_add)
    }
}

struct Run {
    cfg: EngineConfig,
    plan: Plan,
    /// Results, logs and the copies that are checked. In Stewpot's own folder, which is closed to agents.
    own: PathBuf,
    /// What agents work in.
    work: PathBuf,
    closed: Vec<PathBuf>,
    not: HashSet<(u64, u64)>,
    cancel: CancellationToken,
}

/// The repository a folder is in, and where its history is if that is elsewhere.
fn repository(folder: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    for at in folder.ancestors() {
        let git = at.join(".git");
        if git.is_dir() {
            out.push(at.to_path_buf());
        } else if let Some(to) = std::fs::read_to_string(&git).ok().as_deref().and_then(|t| t.trim().strip_prefix("gitdir:")) {
            out.push(at.to_path_buf());
            if let Ok(dir) = std::fs::canonicalize(at.join(to.trim())) {
                // `…/.git/worktrees/name` or `…/.git/modules/name`: all of the first `.git`.
                let whole = dir.ancestors().filter(|a| a.file_name().is_some_and(|n| n == ".git")).last().map(Path::to_path_buf);
                out.push(whole.unwrap_or(dir));
            }
        }
    }
    out
}

/// What the deny list closes, as folders.
fn closed_paths(rules: &[policy::Rule]) -> Vec<PathBuf> {
    let path = |r: &policy::Rule| match &r.matcher {
        policy::Matcher::Path(p) | policy::Matcher::Read(p) => match p {
            policy::PathPattern::Under(d) | policy::PathPattern::Exact(d) => Some(PathBuf::from(d)),
            policy::PathPattern::Glob(_) => None,
        },
        _ => None,
    };
    rules.iter().filter_map(path).collect()
}

impl Run {
    fn new(mut cfg: EngineConfig, plan: Plan, cancel: CancellationToken) -> Result<Run, String> {
        if !cfg.sandbox.is_enforcing() {
            return Err("tasks only run in a sandbox, and there is none here; `stewpot doctor` says why".into());
        }
        check_variants(&plan.variants)?;
        if plan.count() == 0 {
            return Err("there is nothing to run".into());
        }
        for v in &plan.variants {
            for m in v.model.iter().chain(&v.reviewer_model) {
                if cfg.providers.resolve(m).is_none() {
                    return Err(format!("variant {}: {}", v.name, cfg.providers.missing(m)));
                }
            }
        }
        let id = crate::ids::new_id("eval");
        let make = |p: PathBuf| {
            std::fs::create_dir_all(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            std::fs::canonicalize(&p).map_err(|e| format!("{}: {e}", p.display()))
        };
        let own = make(cfg.data_dir.join("evals").join(&id))?;
        let place = cfg.scratch_dir.with_file_name("evals");
        let work = make(place.join(&id))?;
        let mut closed = vec![plan.suite.folder.clone()];
        closed.extend(repository(&plan.suite.folder));
        if let Some(c) = closed.iter().find(|c| work.starts_with(c)) {
            return Err(format!("agents would work in {}, which is inside {}, where the tasks are; choose another --scratch-dir", work.display(), c.display()));
        }
        closed.push(cfg.data_dir.clone());
        closed.push(cfg.session_keys_dir());
        // What earlier runs left.
        let others = std::fs::read_dir(work.parent().unwrap_or(&place)).map_err(|e| e.to_string())?;
        closed.extend(others.flatten().map(|e| e.path()).filter(|p| *p != work));
        let not = plan.suite.tasks.iter().map(|t| tasks::identities(&t.folder)).collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?.into_iter().flatten().collect();

        // Nothing but the model is reached.
        (cfg.mcp, cfg.webhooks, cfg.push, cfg.credentials, cfg.memory) = (None, None, None, None, None);
        cfg.telemetry.clear();
        cfg.extra_tools.clear();
        cfg.hooks.clear();
        (cfg.speech, cfg.external, cfg.trace) = (None, None, None);
        cfg.service = false;
        Ok(Run { cfg, plan, own, work, closed, not, cancel })
    }

    fn id(&self) -> String {
        self.own.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    /// Before anything ran.
    fn forget(&self) {
        let _ = std::fs::remove_dir_all(&self.own);
        let _ = std::fs::remove_dir_all(&self.work);
    }

    fn judge<'a>(&'a self, not: &'a HashSet<(u64, u64)>) -> judge::Judge<'a> {
        let mut closed = closed_paths(&crate::paths::closed(&self.cfg.home, &self.cfg.data_dir));
        closed.extend(self.closed.clone());
        judge::Judge { sandbox: self.cfg.sandbox.clone(), closed, not, cancel: &self.cancel }
    }

    /// The checks on what the agent would begin with.
    async fn untouched(&self, t: &Task) -> Result<bool, String> {
        // This time they are the task's own files.
        let own = HashSet::new();
        let r = self.judge(&own).look(t, &t.folder.join("start"), &self.own.join(format!("untouched-{}", t.name))).await;
        Ok(r.map_err(|e| format!("task {}: {e}", t.name))?.iter().all(|c| c.passed))
    }

    async fn attempt(&self, t: &Task, v: &Variant, attempt: u32, n: usize) -> Attempt {
        let log = format!("a{n}");
        let place = self.work.join(&log);
        let mut a = Attempt {
            task: t.name.clone(),
            variant: v.name.clone(),
            attempt,
            outcome: Outcome::Error,
            reason: String::new(),
            checks: vec![],
            figures: RunFigures::default(),
            needed_person: 0,
            log: log.clone(),
            session: None,
        };
        if let Err(why) = self.try_it(t, v, n, &place, &mut a).await {
            // An unfinished attempt is not a failed one.
            a.outcome = if self.cancel.is_cancelled() { Outcome::Interrupted } else { Outcome::Error };
            a.reason = why;
        }
        if !self.plan.keep {
            let _ = std::fs::remove_dir_all(&place);
        }
        a
    }

    async fn try_it(&self, t: &Task, v: &Variant, n: usize, place: &Path, a: &mut Attempt) -> Result<(), String> {
        let text = |e: std::io::Error| e.to_string();
        let work = place.join("work");
        std::fs::create_dir_all(&work).map_err(text)?;
        let start = t.folder.join("start");
        if start.is_dir() {
            copy_tree(&start, &work, &HashSet::new()).map_err(text)?;
        }
        let mut cfg = self.cfg.clone();
        cfg.scratch_dir = place.join("scratch");
        // The log is opened from there, and deleted with the folder.
        cfg.keys_dir = Some(self.own.join(&a.log).join("session-keys"));
        cfg.copies_dir = place.join("copies");
        cfg.store = Some(Arc::new(crate::store::FileStore::new(self.own.join(&a.log))));
        let siblings = (0..self.plan.count() as usize).filter(|i| *i != n).map(|i| self.work.join(format!("a{i}")));
        for (i, p) in self.closed.iter().cloned().chain(siblings).enumerate() {
            cfg.admin_deny.push(policy::Rule::new(format!("evaluation.{i}"), policy::Layer::System, policy::Matcher::Path(policy::PathPattern::Under(to_policy_path(&p)))));
        }
        let engine = Engine::new(cfg).map_err(|e| e.to_string())?;
        let mut seen = vec![];
        let done = self.session(&engine, t, v, &work, a, &mut seen).await;
        // Whatever the agent started ends here, before anybody looks.
        engine.shutdown().await;
        drop(engine);
        // What was paid counts, also when the session or its log broke.
        let events = done.as_ref().unwrap_or(&seen);
        a.figures = crate::replay::figures(events, &a.figures.model);
        a.needed_person = events.iter().filter(|e| matches!(e.kind, EventKind::ApprovalRequested { .. })).count() as u32;
        let events = done?;
        // Of these the agent is not the cause.
        let problem = events.iter().rev().find_map(|e| if let EventKind::Error { message, .. } = &e.kind { Some(message.clone()) } else { None });
        if a.reason == "error" {
            if let Some(why) = problem {
                return Err(why);
            }
        }
        if a.reason == "interrupted" {
            return Err("interrupted".into());
        }
        a.checks = self.judge(&self.not).look(t, &work, &self.own.join(format!("judge-{}", a.log))).await?;
        a.outcome = if a.checks.iter().all(|c| c.passed) { Outcome::Passed } else { Outcome::Failed };
        Ok(())
    }

    /// One session, from its start until it is closed. `seen` gets its events as they happen.
    async fn session(&self, engine: &Engine, t: &Task, v: &Variant, work: &Path, a: &mut Attempt, seen: &mut Vec<Event>) -> Result<Vec<Event>, String> {
        let (tx, mut rx) = mpsc::unbounded_channel::<Notification>();
        let client = ClientCtx {
            client_id: "evaluation".into(),
            owner: self.plan.owner.clone(),
            scopes: Scope::ALL.to_vec(),
            sessions: None,
            agent: None,
            capabilities: ClientCapabilities { approvals: true, client_tools: false, ui_formats: vec![] },
            outbound: tx,
        };
        let say = |e: RpcError| e.message;
        let mut told: Vec<String> = vec![];
        if let Ok(text) = std::fs::read_to_string(t.folder.join("start/AGENTS.md")) {
            told.push(format!("<instructions origin=\"AGENTS.md\">\n{text}\n</instructions>"));
        }
        told.extend(v.instructions.clone());
        // What the sandbox confines needs no person, unless the mode is what is tried.
        let allow = |t: &&str| RuleSpec { id: format!("evaluation.{t}"), after_untrusted: true, matcher: MatcherSpec::Tool { tool: t.to_string() } };
        let budgets = Budgets { max_tokens: Some(t.limits.max_tokens), max_cost_usd: Some(t.limits.max_cost_usd), max_wall_secs: Some(t.limits.max_minutes * 60), ..Default::default() };
        let p = json!({
            "workspace": work,
            "mode": v.mode.unwrap_or(Mode::Manual),
            "model": v.model,
            "reviewer_model": v.reviewer_model,
            "system_prompt": (!told.is_empty()).then(|| told.join("\n\n")),
            "tools": TOOLS,
            // The user's deny rules hold here too, and nothing else of theirs.
            "config_sources": [ConfigSource::UserLimits],
            "allow": if v.mode.is_none() { TOOLS.iter().map(allow).collect() } else { vec![] },
            "budgets": budgets,
        });
        let s: SessionInfo = from(engine.handle(&client, "session/create", p).await.map_err(say)?)?;
        let id = json!({"session_id": s.session_id});
        (a.session, a.figures.model) = (Some(s.session_id.clone()), s.model.clone());
        engine.handle(&client, "events/subscribe", id.clone()).await.map_err(say)?;
        engine.handle(&client, "turn/send", json!({"session_id": s.session_id, "text": t.request})).await.map_err(say)?;
        // The budget ends a turn between two steps; a step that hangs ends here.
        let last = tokio::time::sleep(Duration::from_secs(t.limits.max_minutes * 60 + 120));
        tokio::pin!(last);
        let mut stopping = false;
        let reason = loop {
            let n = tokio::select! {
                n = rx.recv() => n.ok_or("the session ended without a word")?,
                _ = self.cancel.cancelled(), if !stopping => {
                    stopping = true;
                    let _ = engine.handle(&client, "turn/interrupt", id.clone()).await;
                    continue;
                }
                _ = &mut last => {
                    let _ = engine.handle(&client, "turn/interrupt", id.clone()).await;
                    break "budget".to_string();
                }
            };
            let Ok(EventNotification { event, .. }) = serde_json::from_value(n.params) else { continue };
            if !matches!(event.kind, EventKind::ModelDelta { .. }) {
                seen.push(event.clone());
            }
            match event.kind {
                EventKind::ApprovalRequested { request_id, .. } => {
                    let no = json!({"session_id": s.session_id, "request_id": request_id, "decision": "reject", "unanswered": true});
                    let _ = engine.handle(&client, "approval/respond", no).await;
                }
                EventKind::TurnFinished { reason, .. } => break reason,
                _ => {}
            }
        };
        a.reason = reason;
        let _ = engine.handle(&client, "session/close", id.clone()).await;
        let r: stewpot_protocol::EventsReadResult = from(engine.handle(&client, "events/read", id).await.map_err(say)?)?;
        Ok(r.events)
    }
}

fn from<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, String> {
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// Look at the tasks without a model: whether the checks can run, and whether they hold already
/// before an agent did anything.
pub async fn look(cfg: EngineConfig, plan: Plan, cancel: CancellationToken) -> Result<Vec<TaskNote>, String> {
    let run = Run::new(cfg, plan, cancel)?;
    let r = notes(&run).await;
    run.forget();
    r
}

async fn notes(run: &Run) -> Result<Vec<TaskNote>, String> {
    let mut out = vec![];
    for t in &run.plan.suite.tasks {
        out.push(TaskNote { name: t.name.clone(), hash: t.hash.clone(), passes_untouched: run.untouched(t).await? });
    }
    Ok(out)
}

/// Run everything. `on` gets the results so far, first without any and then after each attempt, so
/// that whoever keeps them has something however this ends. When `cancel` is cancelled, running
/// attempts are stopped and the rest is not begun.
pub async fn run(cfg: EngineConfig, plan: Plan, cancel: CancellationToken, on: impl FnMut(&Results)) -> Result<Results, String> {
    run_it(Run::new(cfg, plan, cancel)?, on).await
}

async fn run_it(run: Run, mut on: impl FnMut(&Results)) -> Result<Results, String> {
    let run = Arc::new(run);
    let plan = &run.plan;
    let mut variants = plan.variants.clone();
    for v in &mut variants {
        v.model = v.model.take().or_else(|| run.cfg.providers.default_model());
    }
    let mut results = Results {
        format: FORMAT,
        run: run.id(),
        owner: plan.owner.clone(),
        stewpot: env!("CARGO_PKG_VERSION").into(),
        started: crate::ids::now(),
        complete: false,
        ceiling_usd: plan.ceiling_usd(),
        tasks: notes(&run).await?,
        variants,
        attempts_each: plan.attempts,
        attempts: vec![],
        summary: vec![],
    };
    // First one attempt at everything, then the second, so that a part of it is of use too.
    let mut todo = std::collections::VecDeque::new();
    for i in 1..=plan.attempts {
        for t in 0..plan.suite.tasks.len() {
            todo.extend((0..plan.variants.len()).map(|v| (i, t, v)));
        }
    }
    // Folders exist before anybody works, because a rule about a folder that comes later may not hold.
    for n in 0..todo.len() {
        std::fs::create_dir_all(run.work.join(format!("a{n}"))).map_err(|e| e.to_string())?;
    }
    let (variant_names, task_names): (Vec<String>, Vec<String>) = (results.variants.iter().map(|v| v.name.clone()).collect(), results.tasks.iter().map(|t| t.name.clone()).collect());
    let sum = |r: &mut Results| r.summary = sum_up(&r.attempts, &variant_names, &task_names);
    sum(&mut results);
    on(&results);

    let mut running = tokio::task::JoinSet::new();
    let (mut spent, mut held, mut n) = (0.0f64, 0.0f64, 0usize);
    loop {
        while let Some(&(i, t, v)) = todo.front() {
            let most = plan.suite.tasks[t].limits.max_cost_usd;
            // A little room, because sums of fractions are not exact.
            if running.len() >= plan.parallel.max(1) || run.cancel.is_cancelled() || spent + held + most > plan.max_cost_usd + 1e-9 {
                break;
            }
            todo.pop_front();
            held += most;
            let (run, at) = (run.clone(), n);
            running.spawn(async move { (run.attempt(&run.plan.suite.tasks[t], &run.plan.variants[v], i, at).await, most) });
            n += 1;
        }
        // Nothing runs, and nothing more may begin.
        let Some(done) = running.join_next().await else { break };
        let (a, most) = done.map_err(|e| format!("an internal error: {e}"))?;
        held -= most;
        spent += a.figures.usage.cost_usd.unwrap_or(0.0);
        results.attempts.push(a);
        sum(&mut results);
        on(&results);
    }
    let why = if run.cancel.is_cancelled() { "interrupted before it began" } else { "the total limit left too little for it" };
    for (i, t, v) in todo {
        results.attempts.push(Attempt {
            task: task_names[t].clone(),
            variant: variant_names[v].clone(),
            attempt: i,
            outcome: Outcome::NotRun,
            reason: why.into(),
            checks: vec![],
            figures: RunFigures::default(),
            needed_person: 0,
            log: String::new(),
            session: None,
        });
    }
    let place = |a: &Attempt| (task_names.iter().position(|t| *t == a.task), variant_names.iter().position(|v| *v == a.variant), a.attempt);
    results.attempts.sort_by_key(place);
    results.complete = results.attempts.iter().all(|a| a.outcome.judged());
    sum(&mut results);
    on(&results);
    if !plan.keep {
        let _ = std::fs::remove_dir_all(&run.work);
    }
    Ok(results)
}
