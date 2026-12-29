//! Measurements for clients: `evaluation/*`. The service runs them as `stewpot eval` does, with its own models and sandbox.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use stewpot_protocol::{
    EvaluationAddTaskParams, EvaluationAddTaskResult, EvaluationAttempt, EvaluationCheck, EvaluationChecked, EvaluationDeleteParams, EvaluationInfo, EvaluationListResult, EvaluationOutcome, EvaluationRef,
    EvaluationResults, EvaluationSpread, EvaluationStartParams, EvaluationStartResult, EvaluationSummary, EvaluationTask, EvaluationVariant, Event, EventKind, LeftOut, RpcError, SessionReplayResult, ToolOutcome,
};
use tokio_util::sync::CancellationToken;

use super::{copy_tree, load, tasks::Check, Outcome, Plan, Results, Run, Spread, Suite, Variant};
use crate::engine::ClientCtx;
use crate::runtime::Runtime;
use crate::session::lock;

/// Most commands that are suggested as checks, and the longest one.
const MAX_SUGGESTED: usize = 5;
const MAX_COMMAND: usize = 300;
/// Most checks of a task that a client makes, and the longest request, in characters.
const MAX_CHECKS: usize = 50;
const MAX_REQUEST: usize = 100_000;
/// Most attempts at one task.
const MAX_ATTEMPTS: u32 = 100;

/// Those that this service began.
#[derive(Default)]
pub(crate) struct Running(Mutex<HashMap<String, One>>);

struct One {
    owner: String,
    info: EvaluationInfo,
    stop: CancellationToken,
}

/// Where the tasks are that `owner` made from sessions. In Stewpot's own folder, which is closed to agents.
pub fn own_tasks(data_dir: &Path, owner: &str) -> PathBuf {
    data_dir.join("eval-tasks").join(&crate::ids::sha256_hex(owner.as_bytes())[..12])
}

/// Whether the tasks in a folder may run: they start commands and tell a model what to do. The user's own were made and
/// looked at by the user.
pub fn may_run(data_dir: &Path, owner: &str, folder: &Path) -> bool {
    std::fs::canonicalize(own_tasks(data_dir, owner)).is_ok_and(|own| folder.starts_with(own)) || crate::config::Trust::new(data_dir).is_trusted(folder)
}

/// What a run compares: the models that were asked for, or what the suite says, or the usual model.
pub fn variants(suite: &Suite, models: &[String]) -> Vec<Variant> {
    match (models.is_empty(), suite.variants.is_empty()) {
        (false, _) => models.iter().map(|m| Variant { name: m.clone(), model: Some(m.clone()), ..Default::default() }).collect(),
        (true, false) => suite.variants.clone(),
        (true, true) => vec![Variant { name: "default".into(), ..Default::default() }],
    }
}

// ------------------------------------------------------------------ results
fn told(v: &[Variant]) -> Vec<EvaluationVariant> {
    v.iter().map(|v| EvaluationVariant { name: v.name.clone(), model: v.model.clone() }).collect()
}

fn info_of(r: &Results) -> EvaluationInfo {
    EvaluationInfo {
        run: r.run.clone(),
        started: r.started.clone(),
        running: false,
        complete: r.complete,
        tasks: r.tasks.iter().map(|t| t.name.clone()).collect(),
        variants: told(&r.variants),
        done: r.attempts.iter().filter(|a| a.outcome != Outcome::NotRun).count() as u32,
        runs: r.attempts_each * (r.tasks.len() * r.variants.len()) as u32,
        problem: None,
    }
}

fn spread(s: Spread) -> EvaluationSpread {
    EvaluationSpread { median: s.median, min: s.min, max: s.max }
}

fn whole(r: Results, info: EvaluationInfo) -> EvaluationResults {
    let outcome = |o| match o {
        Outcome::Passed => EvaluationOutcome::Passed,
        Outcome::Failed => EvaluationOutcome::Failed,
        Outcome::Error => EvaluationOutcome::Error,
        Outcome::Interrupted => EvaluationOutcome::Interrupted,
        Outcome::NotRun => EvaluationOutcome::NotRun,
    };
    EvaluationResults {
        info,
        pass_untouched: r.tasks.into_iter().filter(|t| t.passes_untouched).map(|t| t.name).collect(),
        summary: r
            .summary
            .into_iter()
            .map(|s| EvaluationSummary {
                variant: s.variant,
                task: s.task,
                passed: s.passed,
                judged: s.judged,
                errors: s.errors,
                missing: s.missing,
                rate_from: s.interval.0,
                rate_to: s.interval.1,
                tokens: spread(s.tokens),
                seconds: spread(s.seconds),
                cost_usd: s.cost_usd.map(spread),
                needed_person: s.needed_person,
            })
            .collect(),
        attempts: r
            .attempts
            .into_iter()
            .map(|a| EvaluationAttempt {
                task: a.task,
                variant: a.variant,
                attempt: a.attempt,
                outcome: outcome(a.outcome),
                reason: a.reason,
                checks: a.checks.into_iter().map(|c| EvaluationChecked { name: c.name, passed: c.passed, detail: c.detail }).collect(),
                figures: a.figures,
            })
            .collect(),
    }
}

fn runs_dir(rt: &Runtime) -> PathBuf {
    rt.cfg.data_dir.join("evals")
}

/// The results of a run, if it is one of this owner.
fn results(rt: &Runtime, owner: &str, run: &str) -> Option<Results> {
    if !crate::credentials::is_token(run) {
        return None;
    }
    let r: Results = serde_json::from_slice(&std::fs::read(runs_dir(rt).join(run).join("results.json")).ok()?).ok()?;
    (r.owner == owner && r.run == run).then_some(r)
}

/// Written whole or not at all, so that a stop in the middle leaves the one before.
pub fn write(p: &Path, r: &Results) -> std::io::Result<()> {
    let mut part = p.as_os_str().to_owned();
    part.push(".part");
    std::fs::write(&part, serde_json::to_vec_pretty(r)?)?;
    std::fs::rename(&part, p)
}

fn known(rt: &Runtime, owner: &str, run: &str) -> Option<EvaluationInfo> {
    lock(&rt.evaluations.0).get(run).filter(|o| o.owner == owner).map(|o| o.info.clone())
}

fn none() -> RpcError {
    RpcError::not_found("no such measurement")
}

// ------------------------------------------------------------------ methods
pub(crate) async fn start(rt: &Arc<Runtime>, client: &ClientCtx, p: EvaluationStartParams) -> Result<EvaluationStartResult, RpcError> {
    let own = own_tasks(&rt.cfg.data_dir, &client.owner);
    let folder = match &p.folder {
        Some(f) if !Path::new(f).is_absolute() => return Err(RpcError::invalid_params("the folder has to be a whole path")),
        Some(f) => std::fs::canonicalize(f).map_err(|e| RpcError::invalid_params(format!("{f}: {e}")))?,
        None if !own.is_dir() => return Err(RpcError::conflict("there are no tasks yet; make one from a session")),
        None => std::fs::canonicalize(&own).map_err(|e| RpcError::internal(e.to_string()))?,
    };
    if !may_run(&rt.cfg.data_dir, &client.owner, &folder) {
        return Err(RpcError::forbidden(format!("{0} is not trusted. Look at its tasks, and then run: stewpot trust {0}", folder.display())));
    }
    let (attempts, max_cost_usd) = (p.attempts.unwrap_or(3), p.max_cost_usd.unwrap_or(5.0));
    if !(1..=MAX_ATTEMPTS).contains(&attempts) || !max_cost_usd.is_finite() || max_cost_usd <= 0.0 || p.models.len() > 20 {
        return Err(RpcError::invalid_params(format!("it takes 1 to {MAX_ATTEMPTS} attempts, a limit of more than zero, and at most 20 models")));
    }
    // It reads all files of the tasks.
    let mut suite = tokio::task::spawn_blocking(move || load(&folder)).await.map_err(|e| RpcError::internal(e.to_string()))?.map_err(RpcError::conflict)?;
    if let Some(t) = p.tasks.iter().find(|n| suite.tasks.iter().all(|t| t.name != **n)) {
        return Err(RpcError::not_found(format!("there is no task {t}")));
    }
    suite.tasks.retain(|t| p.tasks.is_empty() || p.tasks.contains(&t.name));
    let mut variants = variants(&suite, &p.models);
    super::check_variants(&variants).map_err(RpcError::invalid_params)?;
    for v in &mut variants {
        // Which one it is belongs to what is agreed to.
        v.model = v.model.take().or_else(|| rt.cfg.providers.default_model());
        let Some(m) = &v.model else { return Err(RpcError::conflict("no model is set up")) };
        if crate::client_parts::is_model(m) || rt.cfg.providers.resolve(m).is_none() {
            return Err(RpcError::invalid_params(rt.cfg.providers.missing(m)));
        }
    }
    let plan = Plan { owner: client.owner.clone(), suite, variants, attempts, max_cost_usd, parallel: 2, keep: false };
    let mut out = EvaluationStartResult {
        run: None,
        tasks: tasks_of(&plan.suite),
        variants: told(&plan.variants),
        attempts,
        runs: plan.count(),
        max_cost_usd: plan.ceiling_usd(),
        max_tokens: plan.ceiling_tokens(),
    };
    if p.preview {
        return Ok(out);
    }
    let info = EvaluationInfo { started: crate::ids::now(), running: true, tasks: out.tasks.iter().map(|t| t.name.clone()).collect(), variants: out.variants.clone(), runs: out.runs, ..Default::default() };
    let (cfg, stop) = (rt.cfg.clone(), rt.stopping.child_token());
    let cancel = stop.clone();
    let run = tokio::task::spawn_blocking(move || Run::new(cfg, plan, cancel)).await.map_err(|e| RpcError::internal(e.to_string()))?.map_err(RpcError::conflict)?;
    let id = run.id();
    {
        let mut all = lock(&rt.evaluations.0);
        // Two at once would slow each other down, and cost twice what was agreed to.
        if all.values().any(|o| o.owner == client.owner && o.info.running) {
            run.forget();
            return Err(RpcError::conflict("a measurement is running; stop it or wait for it"));
        }
        all.insert(id.clone(), One { owner: client.owner.clone(), info: EvaluationInfo { run: id.clone(), ..info }, stop });
    }
    out.run = Some(id.clone());
    go(rt, run, id);
    Ok(out)
}

/// No `async fn`, because a session of an attempt goes through all of this again, and the compiler wants an end to that.
fn go(rt: &Arc<Runtime>, run: Run, id: String) {
    let (weak, own) = (Arc::downgrade(rt), run.own.join("results.json"));
    tokio::spawn(async move {
        let mut failed = None;
        let r = super::run_it(run, |r| {
            if let Err(e) = write(&own, r) {
                failed.get_or_insert(format!("the results could not be written: {e}"));
            }
            if let Some(rt) = weak.upgrade() {
                lock(&rt.evaluations.0).entry(id.clone()).and_modify(|o| o.info.done = info_of(r).done);
            }
        })
        .await;
        if let Some(rt) = weak.upgrade() {
            if let Some(o) = lock(&rt.evaluations.0).get_mut(&id) {
                o.info.running = false;
                o.info.complete = r.as_ref().is_ok_and(|r| r.complete);
                o.info.problem = failed.or(r.err());
            }
        }
    });
}

fn tasks_of(s: &Suite) -> Vec<EvaluationTask> {
    s.tasks.iter().map(|t| EvaluationTask { name: t.name.clone(), request: t.request.clone(), checks: t.checks.iter().map(Check::title).collect() }).collect()
}

pub(crate) async fn list(rt: &Arc<Runtime>, client: &ClientCtx) -> Result<EvaluationListResult, RpcError> {
    let (rt, owner) = (rt.clone(), client.owner.clone());
    tokio::task::spawn_blocking(move || {
        let own = own_tasks(&rt.cfg.data_dir, &owner);
        let some = std::fs::read_dir(&own).is_ok_and(|mut d| d.any(|e| e.is_ok_and(|e| e.path().join("task.toml").is_file())));
        let (tasks, problem) = match some.then(|| load(&own)).transpose() {
            Ok(s) => (s.as_ref().map(tasks_of).unwrap_or_default(), None),
            Err(e) => (vec![], Some(e)),
        };
        let mut runs: Vec<EvaluationInfo> = lock(&rt.evaluations.0).values().filter(|o| o.owner == owner).map(|o| o.info.clone()).collect();
        let names = std::fs::read_dir(runs_dir(&rt)).map(|d| d.flatten().filter_map(|e| e.file_name().into_string().ok()).collect::<Vec<_>>()).unwrap_or_default();
        let before: Vec<_> = names.iter().filter(|n| runs.iter().all(|r| r.run != **n)).filter_map(|n| results(&rt, &owner, n)).map(|r| info_of(&r)).collect();
        runs.extend(before);
        runs.sort_by(|a, b| b.started.cmp(&a.started));
        EvaluationListResult { tasks, runs, problem }
    })
    .await
    .map_err(|e| RpcError::internal(e.to_string()))
}

pub(crate) fn get(rt: &Runtime, client: &ClientCtx, p: EvaluationRef) -> Result<EvaluationResults, RpcError> {
    match (known(rt, &client.owner, &p.run), results(rt, &client.owner, &p.run)) {
        (Some(info), Some(r)) => Ok(whole(r, info)),
        (None, Some(r)) => {
            let info = info_of(&r);
            Ok(whole(r, info))
        }
        // It still looks at the tasks.
        (Some(info), None) => Ok(EvaluationResults { info, ..Default::default() }),
        (None, None) => Err(none()),
    }
}

pub(crate) fn stop(rt: &Runtime, client: &ClientCtx, p: EvaluationRef) -> Result<(), RpcError> {
    let all = lock(&rt.evaluations.0);
    let one = all.get(&p.run).filter(|o| o.owner == client.owner && o.info.running).ok_or_else(|| RpcError::not_found("no such measurement is running"))?;
    one.stop.cancel();
    Ok(())
}

pub(crate) fn delete(rt: &Runtime, client: &ClientCtx, p: EvaluationDeleteParams) -> Result<(), RpcError> {
    let gone = |d: PathBuf| std::fs::remove_dir_all(d).map_err(|e| RpcError::internal(e.to_string()));
    match (p.run, p.task) {
        (Some(run), None) => {
            let known = known(rt, &client.owner, &run);
            if known.as_ref().is_some_and(|i| i.running) {
                return Err(RpcError::conflict("it is running; stop it first"));
            }
            if known.is_none() && results(rt, &client.owner, &run).is_none() {
                return Err(none());
            }
            let d = runs_dir(rt).join(&run);
            if d.is_dir() {
                gone(d)?;
            }
            lock(&rt.evaluations.0).remove(&run);
            Ok(())
        }
        (None, Some(task)) => {
            let d = own_tasks(&rt.cfg.data_dir, &client.owner).join(&task);
            if !crate::credentials::is_token(&task) || !d.is_dir() {
                return Err(RpcError::not_found("no such task"));
            }
            // The attempts to come would begin with nothing.
            if lock(&rt.evaluations.0).values().any(|o| o.owner == client.owner && o.info.running && o.info.tasks.contains(&task)) {
                return Err(RpcError::conflict("it is being measured; stop that first"));
            }
            gone(d)
        }
        _ => Err(RpcError::invalid_params("name a run or a task")),
    }
}

/// Wait until those that run have ended. They are told by `stopping`.
pub(crate) async fn close(rt: &Runtime) {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < end && lock(&rt.evaluations.0).values().any(|o| o.info.running) {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

// ------------------------------------------------------------------ tasks from sessions
/// Words of commands that look whether something is right.
const LOOKS: &[&str] = &[
    "test", "tests", "check", "checks", "lint", "build", "clippy", "typecheck", "verify", "validate", "spec", "make", "ctest", "pytest", "unittest", "tox", "mypy", "ruff", "tsc", "eslint", "jest", "vitest", "rspec", "phpunit",
];
/// Programs that only show or change something, whatever the words after them are.
const NOT: &[&str] = &["cat", "ls", "echo", "printf", "head", "tail", "less", "grep", "rg", "sed", "awk", "find", "wc", "git", "gh", "rm", "mkdir", "touch", "cp", "mv", "ln", "chmod", "curl", "wget", "which", "kill"];

/// A command as a check: `None` if it would not say whether the work is right.
fn as_check(command: &str, failed_before: bool) -> Option<String> {
    let c = command.trim();
    // After `;` and in the background, only the last command counts.
    if c.is_empty() || c.len() > MAX_COMMAND || c.contains(['\n', ';', '`']) || c.contains("$(") || c.ends_with('&') {
        return None;
    }
    // What follows a pipe only cuts the output, and would hide that the command failed.
    let mut end = c.len();
    let b = c.as_bytes();
    for (i, _) in c.match_indices('|') {
        if b.get(i + 1) == Some(&b'|') || i > 0 && b[i - 1] == b'|' {
            // `a || b` holds when either does.
            return None;
        }
        end = end.min(i);
    }
    let c = c[..end].trim();
    let c = c.strip_suffix("2>&1").unwrap_or(c).trim_end();
    let mut words = vec![];
    for part in c.split("&&") {
        let program = part.split_whitespace().find(|w| !w.contains('='))?;
        let program = program.rsplit('/').next().unwrap_or(program);
        if program == "cd" {
            continue;
        }
        if NOT.contains(&program) {
            return None;
        }
        words.extend(part.split(|c: char| !c.is_ascii_alphanumeric()).map(str::to_ascii_lowercase));
    }
    let looks = words.iter().any(|w| LOOKS.contains(&w.as_str()));
    (!words.is_empty() && (looks || failed_before)).then(|| c.to_string())
}

/// Commands of the first turn that worked in the end, as checks. Those that failed before that come first: they told
/// the work that was not done from the work that was.
fn suggested(events: &[Event]) -> Vec<String> {
    let mut asked: HashMap<&str, String> = HashMap::new();
    // In the order in which they first ran: the command, whether it failed once, and whether it worked at last.
    let mut ran: Vec<(String, bool, bool)> = vec![];
    let mut turns = 0;
    for e in events {
        match (&e.kind, e.call_id.as_deref()) {
            (EventKind::TurnStarted { .. }, _) => turns += 1,
            (EventKind::ToolRequested { tool, input, .. }, Some(id)) if turns == 1 && tool == "core.shell" => {
                if let Some(c) = input["command"].as_str().and_then(|c| as_check(c, true)) {
                    asked.insert(id, c);
                }
            }
            (EventKind::ToolFinished { outcome, task_id: None, .. }, Some(id)) => {
                let Some(c) = asked.remove(id) else { continue };
                let (ok, no) = (*outcome == ToolOutcome::Ok, *outcome == ToolOutcome::Error);
                match ran.iter_mut().find(|r| r.0 == c) {
                    Some(r) => (r.1, r.2) = (r.1 || no, ok),
                    None => ran.push((c, no, ok)),
                }
            }
            _ => {}
        }
    }
    ran.retain(|r| r.2);
    ran.sort_by_key(|r| !r.1);
    ran.into_iter().filter_map(|(c, failed, _)| as_check(&c, failed)).take(MAX_SUGGESTED).collect()
}

/// `task.toml`. A JSON string is a TOML string, too.
pub fn task_toml(request: &str, more_requests: u32, checks: &[EvaluationCheck]) -> String {
    let q = |t: &str| json!(t.replace('\u{7f}', "")).to_string();
    let mut out = format!("# Made from a recorded session{}.\nrequest = {}\n\n# What has to hold afterwards. All of it, and nothing that holds already.\n", match more_requests {
        0 => String::new(),
        n => format!(" with {} requests; this is the first", n + 1),
    }, q(request));
    for c in checks {
        out += "[[check]]\n";
        for (key, v) in [("command", &c.command), ("file", &c.file), ("contains", &c.contains)] {
            if let Some(v) = v {
                out += &format!("{key} = {}\n", q(v));
            }
        }
        for (key, on) in [("unchanged", c.unchanged), ("absent", c.absent)] {
            if on {
                out += &format!("{key} = true\n");
            }
        }
        out.push('\n');
    }
    if checks.is_empty() {
        out += "# For example:\n# [[check]]\n# command = \"make test\"   # exits with 0; files in checks/ go over the agent's work first\n# [[check]]\n# file = \"notes.md\"\n# contains = \"done\"\n";
    }
    out
}

/// A name that says what a request is about.
fn name_from(request: &str) -> String {
    let words: Vec<String> = request.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).take(5).map(str::to_ascii_lowercase).collect();
    let name: String = words.join("-").chars().take(40).collect();
    if name.is_empty() { "task".into() } else { name.trim_matches('-').into() }
}

pub(crate) async fn add_task(rt: &Arc<Runtime>, client: &ClientCtx, p: EvaluationAddTaskParams) -> Result<EvaluationAddTaskResult, RpcError> {
    let of = crate::dispatch::check_visible(rt, client, &p.session_id)?;
    let events = rt.events(&p.session_id).map_err(|e| RpcError::internal(e.to_string()))?;
    let said: Vec<&String> = events.iter().filter_map(|e| if let EventKind::TurnStarted { text, .. } = &e.kind { Some(text) } else { None }).collect();
    let Some(first) = said.first() else { return Err(RpcError::invalid_params("the session has no turns")) };
    // The folders have other names in an attempt.
    let folders: Vec<String> = of.copy.iter().map(|c| c.path.clone()).chain([of.workspace.clone()]).collect();
    let here = |t: &str| crate::replay::swap(t, folders.iter().map(|f| (f.clone(), ".".to_string())));
    let elsewhere = rt.scratch_of(&of).display().to_string();
    let request = p.request.clone().filter(|r| !r.trim().is_empty()).unwrap_or_else(|| here(first));
    let checks = p.checks.clone().unwrap_or_else(|| {
        suggested(&events).iter().map(|c| here(c)).filter(|c| !c.contains(&elsewhere)).map(|c| EvaluationCheck { command: Some(c), ..Default::default() }).collect()
    });
    if request.chars().count() > MAX_REQUEST || checks.len() > MAX_CHECKS {
        return Err(RpcError::invalid_params(format!("a task has at most {MAX_CHECKS} checks, and a request of {MAX_REQUEST} characters")));
    }
    let own = own_tasks(&rt.cfg.data_dir, &client.owner);
    let name = match &p.name {
        Some(n) if crate::credentials::is_token(n) => n.clone(),
        Some(_) => return Err(RpcError::invalid_params("a name has 1 to 100 letters, digits, - and _")),
        None => {
            let n = name_from(&request);
            (1..).map(|i| if i == 1 { n.clone() } else { format!("{n}-{i}") }).find(|n| !own.join(n).exists()).unwrap_or(n)
        }
    };
    let mut out = EvaluationAddTaskResult { name, request, more_requests: said.len() as u32 - 1, checks, left_out: vec![] };
    if p.preview {
        return Ok(out);
    }
    if out.checks.is_empty() {
        return Err(RpcError::invalid_params("a task needs a check, or nothing would be measured"));
    }
    let folder = own.join(&out.name);
    for c in &out.checks {
        let c = Check { command: c.command.clone(), file: c.file.clone(), contains: c.contains.clone(), unchanged: c.unchanged, absent: c.absent, ..Default::default() };
        if let Some(why) = c.problem(&folder) {
            return Err(RpcError::invalid_params(why));
        }
    }
    if folder.exists() {
        return Err(RpcError::conflict(format!("there is a task {} already", out.name)));
    }
    // A held replay is a copy of the project as it was, and nothing else.
    let call = |method: &'static str, p: Value| crate::dispatch::again(rt.clone(), client.clone(), method, p);
    let r: SessionReplayResult = serde_json::from_value(call("session/replay", json!({"session_id": p.session_id, "hold": true})).await?).map_err(|e| RpcError::internal(e.to_string()))?;
    let copy = r.session.copy.clone().ok_or_else(|| RpcError::conflict("there is no copy of the project"))?;
    let (from, toml, at) = (PathBuf::from(&copy.path), task_toml(&out.request, out.more_requests, &out.checks), folder.clone());
    let made = tokio::task::spawn_blocking(move || make(&from, &at, &toml)).await.map_err(|e| e.to_string()).and_then(|r| r.map_err(|e| e.to_string()));
    let _ = call("session/close", json!({"session_id": r.session.session_id})).await;
    let _ = call("copy/discard", json!({"copy_id": copy.copy_id, "unmerged": true})).await;
    let _ = call("session/delete", json!({"session_id": r.session.session_id})).await;
    let left = made.map_err(|e| {
        let _ = std::fs::remove_dir_all(&folder);
        RpcError::internal(e)
    })?;
    out.left_out = r.left_out;
    out.left_out.extend(left.into_iter().map(|path| LeftOut { path, why: "it is a link that leads out, or no file".into() }));
    Ok(out)
}

/// The folder of a task from a copy of the project, without its history, which can hold the solution. What was left out.
pub fn make(copy: &Path, folder: &Path, toml: &str) -> std::io::Result<Vec<String>> {
    std::fs::create_dir_all(folder)?;
    let start = folder.join("start");
    let left = copy_tree(copy, &start, &Default::default())?;
    if start.join(".git").is_dir() {
        std::fs::remove_dir_all(start.join(".git"))?;
    }
    // Last: a folder without it is no task.
    std::fs::write(folder.join("task.toml"), toml)?;
    Ok(left)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_that_look_whether_the_work_is_right_become_checks() {
        for (c, failed, want) in [
            ("cargo test -p core", false, Some("cargo test -p core")),
            ("cd web && npm run lint", false, Some("cd web && npm run lint")),
            ("RUST_LOG=off make check 2>&1 | tail -5", false, Some("RUST_LOG=off make check")),
            ("./run.sh", true, Some("./run.sh")),
            ("./run.sh", false, None),
            ("cat tests/a.txt", false, None),
            ("cd tests && ls", true, None),
            ("make test || true", false, None),
            ("make test; echo done", false, None),
            ("cat $(make test)", true, None),
            ("npm test &", false, None),
            ("cd tests", true, None),
        ] {
            assert_eq!(as_check(c, failed).as_deref(), want, "{c}");
        }
    }

    #[test]
    fn a_task_is_named_after_its_request() {
        assert_eq!(name_from("Fix the PARSER, please: it loses lines"), "fix-the-parser-please-it");
        assert_eq!(name_from("修复"), "task");
    }
}
