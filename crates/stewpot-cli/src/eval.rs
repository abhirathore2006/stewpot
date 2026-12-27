//! `stewpot eval`: tasks with checks, several attempts, and what came of them (TEL-8, CLD-56).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Subcommand};
use serde_json::json;
use stewpot_core::evaluation::{self, Compared, Outcome, Plan, Results, Summary, Variant, Verdict};
use stewpot_protocol::{EventKind, EventsReadResult, SessionReplayResult};
use tokio_util::sync::CancellationToken;

use crate::setup::{self, Backend, Patience};
use crate::tui::clean;
use crate::Common;

/// Measured, and worse than asked for or than before.
const WORSE: u8 = 1;
/// Not all of it was measured, or it cannot be compared.
const UNKNOWN: u8 = 2;

#[derive(Subcommand)]
pub enum EvalCmd {
    /// Run the tasks of a folder.
    ///
    /// Agents work in the sandbox without network. Exits with 1 when the result is worse than asked
    /// for, and with 2 when a part could not be measured or compared.
    Run(RunArgs),
    /// Compare two results. Exits with 1 when the second is worse.
    Compare {
        /// The earlier result.
        old: PathBuf,
        /// The later one.
        new: PathBuf,
        /// Fail also when it is lower by what can be chance.
        #[arg(long)]
        strict: bool,
    },
    /// Make a task from a recorded session: its first request, and the project as it was before. You
    /// write the checks.
    FromSession {
        /// Session ID or name, or `last` for the latest one in this folder.
        session: String,
        /// Folder to make for the task.
        folder: PathBuf,
    },
}

#[derive(Args)]
pub struct RunArgs {
    /// Folder with tasks, or one task. It has to be trusted (`stewpot trust`).
    folder: PathBuf,
    /// Only this task. Repeat for more.
    #[arg(long, value_name = "NAME")]
    task: Vec<String>,
    /// Compare these models instead of what suite.toml says. Repeat for more.
    #[arg(long)]
    model: Vec<String>,
    /// Attempts for each task and variant.
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(1..=1000))]
    attempts: u32,
    /// Most to spend in all, in US dollars. Only holds for models whose price is known; tokens are
    /// limited for each attempt either way.
    #[arg(long, value_name = "USD", default_value_t = 5.0)]
    max_cost: f64,
    /// Attempts at the same time. More of them make each one slower.
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u16).range(1..=64))]
    parallel: u16,
    /// File for the results. Written after each attempt; an existing one is replaced.
    #[arg(long, short, value_name = "FILE")]
    output: Option<PathBuf>,
    /// Compare with this earlier result, and fail when it got worse.
    #[arg(long, value_name = "FILE")]
    compare: Option<PathBuf>,
    /// With --compare: fail also when it is lower by what can be chance.
    #[arg(long, requires = "compare")]
    strict: bool,
    /// Fail when a variant passes less than this part of its attempts, such as 0.8.
    #[arg(long, value_name = "PART")]
    min_pass: Option<f64>,
    /// Run no agent: check the tasks, and say what a run may cost.
    #[arg(long)]
    dry_run: bool,
    /// Keep the folders the agents worked in.
    #[arg(long)]
    keep: bool,
    /// Print the results as JSON on the standard output.
    #[arg(long)]
    json: bool,
}

pub async fn main(common: &Common, cmd: EvalCmd) -> Result<ExitCode> {
    if common.remote().is_some() {
        bail!("evaluation runs on this computer; leave out --remote");
    }
    match cmd {
        EvalCmd::Run(a) => run(common, a).await,
        EvalCmd::Compare { old, new, strict } => {
            let c = evaluation::compare(&read(&old)?, &read(&new)?);
            show_compared(&c);
            Ok(judged(&c, strict).map_or(ExitCode::SUCCESS, ExitCode::from))
        }
        EvalCmd::FromSession { session, folder } => from_session(common, session, &folder).await,
    }
}

fn read(p: &Path) -> Result<Results> {
    let text = std::fs::read_to_string(p).with_context(|| p.display().to_string())?;
    let r: Results = serde_json::from_str(&text).with_context(|| format!("{} is not a result of `stewpot eval`", p.display()))?;
    if r.format != 1 {
        bail!("{} has format {}, which this version does not know", p.display(), r.format);
    }
    Ok(r)
}

/// Written whole or not at all, so that a stop in the middle leaves the one before.
fn write(p: &Path, r: &Results) -> std::io::Result<()> {
    let mut part = p.as_os_str().to_owned();
    part.push(".part");
    std::fs::write(&part, serde_json::to_vec_pretty(r)?)?;
    std::fs::rename(&part, p)
}

fn percent((k, n): (u32, u32)) -> String {
    if n == 0 { "-".into() } else { format!("{:.0}%", 100.0 * f64::from(k) / f64::from(n)) }
}

fn line(s: &Summary) -> String {
    let what = match &s.task {
        None => clean(&s.variant),
        Some(t) => format!("  {}", clean(t)),
    };
    let mut l = format!("{what:28} {:>3} of {:<3} {:>5}", s.passed, s.judged, percent((s.passed, s.judged)));
    if s.judged > 0 {
        l.push_str(&format!(
            "  ({:.0}-{:.0}%)  {:.0} tokens ({:.0}-{:.0}), {:.0} steps, {:.1} s ({:.1}-{:.1}), {}",
            100.0 * s.interval.0,
            100.0 * s.interval.1,
            s.tokens.median,
            s.tokens.min,
            s.tokens.max,
            s.steps.median,
            s.seconds.median,
            s.seconds.min,
            s.seconds.max,
            s.cost_usd.map_or("cost unknown".into(), |c| format!("${:.4} (${:.4}-${:.4})", c.median, c.min, c.max))
        ));
    }
    for (n, what) in [(s.errors, "with errors"), (s.missing, "not finished"), (s.needed_person, "calls needed a person")] {
        if n > 0 {
            l.push_str(&format!(", {n} {what}"));
        }
    }
    l
}

fn show(r: &Results) {
    println!("Passed, with the range the true rate is in with 95% confidence. Per attempt: the median, least and most.");
    for s in &r.summary {
        println!("{}", line(s));
    }
    for t in r.tasks.iter().filter(|t| t.passes_untouched) {
        println!("note: {} passes before an agent does anything, so passing says little", clean(&t.name));
    }
    let bad = r.attempts.iter().filter(|a| a.outcome != Outcome::Passed && a.outcome != Outcome::NotRun);
    for a in bad.take(20) {
        let why: Vec<String> = a.checks.iter().filter(|c| !c.passed).map(|c| format!("{}: {}", c.name, c.detail.lines().last().unwrap_or_default())).collect();
        let why = if why.is_empty() { a.reason.clone() } else { format!("{} ({})", why.join("; "), a.reason) };
        println!("{} {} #{}: {}", clean(&a.variant), clean(&a.task), a.attempt, clean(&why).replace('\n', " "));
    }
    if r.attempts_each < 5 {
        println!("{} attempts each say little: small differences here are most likely chance.", r.attempts_each);
    }
}

fn show_compared(all: &[Compared]) {
    for c in all {
        let what = match c.verdict {
            Verdict::Worse => "WORSE",
            Verdict::Lower => "lower, which can be chance",
            Verdict::Same => "the same",
            Verdict::Higher => "higher, which can be chance",
            Verdict::NotComparable => "cannot be compared: no task is in both unchanged and with results",
        };
        let name = if c.before == c.variant { clean(&c.variant) } else { format!("{} (was {})", clean(&c.variant), clean(&c.before)) };
        println!("{name}: {} of {} before, {} of {} now: {what}", c.then.0, c.then.1, c.now.0, c.now.1);
        if matches!(c.verdict, Verdict::Worse | Verdict::Lower) {
            println!("  if nothing had changed, so few would pass in {:.1}% of such runs", 100.0 * c.chance);
        }
        if !c.broken.is_empty() {
            println!("  always passed before and never now: {}", clean(&c.broken.join(", ")));
        }
        if !c.left_out.is_empty() {
            println!("  left out, because they changed or are not in both: {}", clean(&c.left_out.join(", ")));
        }
    }
}

/// The exit code a comparison asks for.
fn judged(all: &[Compared], strict: bool) -> Option<u8> {
    if all.iter().any(|c| c.verdict == Verdict::Worse || strict && c.verdict == Verdict::Lower) {
        return Some(WORSE);
    }
    (all.is_empty() || all.iter().any(|c| c.verdict == Verdict::NotComparable)).then_some(UNKNOWN)
}

async fn run(common: &Common, a: RunArgs) -> Result<ExitCode> {
    let cfg = setup::config_for_evaluation(common)?;
    let folder = std::fs::canonicalize(&a.folder).with_context(|| a.folder.display().to_string())?;
    // A task runs commands and tells a model what to do.
    if !stewpot_core::config::Trust::new(&cfg.data_dir).is_trusted(&folder) {
        bail!("{0} is not trusted. Look at its tasks, and then run: stewpot trust {0}", folder.display());
    }
    if !a.max_cost.is_finite() || a.max_cost <= 0.0 || a.min_pass.is_some_and(|m| !(0.0..=1.0).contains(&m)) {
        bail!("--max-cost must be more than zero, and --min-pass between 0 and 1");
    }
    // Before anything is spent.
    let before = a.compare.as_deref().map(read).transpose()?;
    let mut suite = evaluation::load(&folder).map_err(anyhow::Error::msg)?;
    if let Some(t) = a.task.iter().find(|n| suite.tasks.iter().all(|t| t.name != **n)) {
        bail!("there is no task {t}");
    }
    suite.tasks.retain(|t| a.task.is_empty() || a.task.contains(&t.name));
    let variants = match (a.model.is_empty(), suite.variants.is_empty()) {
        (false, _) => a.model.iter().map(|m| Variant { name: m.clone(), model: Some(m.clone()), ..Default::default() }).collect(),
        (true, false) => suite.variants.clone(),
        (true, true) => vec![Variant { name: "default".into(), ..Default::default() }],
    };
    if variants.iter().any(|v| v.model.is_none()) && cfg.providers.default_model().is_none() {
        bail!("no model is configured; pass --model, or run `stewpot login`");
    }
    let plan = Plan { owner: stewpot_server::current_user(), suite, variants, attempts: a.attempts, max_cost_usd: a.max_cost, parallel: a.parallel.into(), keep: a.keep };
    eprintln!(
        "{} tasks x {} variants x {} attempts = {} runs of an agent.\nThey stop at ${:.2} in all where the price of a model is known, and at {} tokens in any case, apart from calls that have begun.",
        plan.suite.tasks.len(),
        plan.variants.len(),
        plan.attempts,
        plan.count(),
        plan.ceiling_usd(),
        plan.ceiling_tokens()
    );
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("\nstopping; what is done so far is kept. Press Ctrl-C again to leave at once");
            stop.cancel();
            if tokio::signal::ctrl_c().await.is_ok() {
                std::process::exit(130);
            }
        }
    });
    if a.dry_run {
        for t in evaluation::look(cfg, plan, cancel).await.map_err(anyhow::Error::msg)? {
            println!("{}: {}", clean(&t.name), if t.passes_untouched { "its checks hold before an agent does anything, so passing would say little" } else { "ready" });
        }
        return Ok(ExitCode::SUCCESS);
    }
    let evals = cfg.data_dir.join("evals");
    let mut failed = None;
    let r = evaluation::run(cfg, plan, cancel, |r| {
        let own = evals.join(&r.run).join("results.json");
        for p in std::iter::once(&own).chain(&a.output) {
            if let Err(e) = write(p, r) {
                failed.get_or_insert(format!("{}: {e}", p.display()));
            }
        }
        if let Some(l) = r.attempts.iter().rfind(|_| !r.complete) {
            eprintln!("{}/{} {} {} #{}: {:?}", r.attempts.len(), r.attempts_each as usize * r.tasks.len() * r.variants.len(), clean(&l.variant), clean(&l.task), l.attempt, l.outcome);
        }
    })
    .await
    .map_err(anyhow::Error::msg)?;
    if a.json {
        println!("{}", serde_json::to_string_pretty(&r)?);
    } else {
        show(&r);
    }
    let own = evals.join(&r.run);
    eprintln!("Results and logs: {}", own.display());
    if let Some(l) = r.attempts.iter().find(|a| a.session.is_some()) {
        eprintln!("One attempt: stewpot --data-dir {} events {}", own.join(&l.log).display(), l.session.as_ref().map_or("", |s| &s.0));
    }
    let mut code = (!r.complete).then_some(UNKNOWN);
    if let Some(b) = &before {
        let c = evaluation::compare(b, &r);
        if a.json {
            eprintln!("{}", serde_json::to_string_pretty(&c)?);
        } else {
            show_compared(&c);
        }
        code = match judged(&c, a.strict) {
            Some(WORSE) => Some(WORSE),
            other => code.or(other),
        };
    }
    let low = |s: &&Summary| s.task.is_none() && s.judged > 0 && a.min_pass.is_some_and(|m| f64::from(s.passed) + 1e-9 < m * f64::from(s.judged));
    if let Some(s) = r.summary.iter().find(low) {
        eprintln!("{} passed {}, which is less than asked for", clean(&s.variant), percent((s.passed, s.judged)));
        code = Some(WORSE);
    }
    if let Some(why) = failed {
        bail!("the results could not be written: {why}");
    }
    Ok(code.map_or(ExitCode::SUCCESS, ExitCode::from))
}

async fn from_session(common: &Common, session: String, folder: &Path) -> Result<ExitCode> {
    if folder.exists() {
        bail!("{} exists already", folder.display());
    }
    let (b, _rx) = Backend::open(common, Patience::Waiting).await?;
    let id = crate::run::find(&b, session).await?;
    let call = |method: &'static str, p: serde_json::Value| {
        let b = b.clone();
        async move { b.call(method, p).await.map_err(|e| anyhow!("{}", e.message)) }
    };
    let events: EventsReadResult = serde_json::from_value(call("events/read", json!({"session_id": id})).await?)?;
    let said: Vec<&String> = events.events.iter().filter_map(|e| if let EventKind::TurnStarted { text, .. } = &e.kind { Some(text) } else { None }).collect();
    let request = said.first().context("the session has no turns")?;
    // A held replay is a copy of the project as it was, and nothing else.
    let r: SessionReplayResult = serde_json::from_value(call("session/replay", json!({"session_id": id, "hold": true})).await?)?;
    let copy = r.session.copy.as_ref().context("there is no copy of the project")?;
    let folders = [&copy.path, &r.session.workspace].map(|p| (p.clone(), ".".to_string()));
    let request = stewpot_core::replay::swap(request, folders.into_iter()).replace('\u{7f}', "");
    let made = (|| -> Result<Vec<String>> {
        std::fs::create_dir_all(folder)?;
        let start = folder.join("start");
        let left = evaluation::copy_tree(Path::new(&copy.path), &start, &Default::default())?;
        // Its history can hold the solution.
        if start.join(".git").is_dir() {
            std::fs::remove_dir_all(start.join(".git"))?;
        }
        // A JSON string is a TOML string, too.
        let text = format!(
            "# Made from a recorded session{}.\nrequest = {}\n\n# What has to hold afterwards. All of it, and nothing that holds already. For example:\n# [[check]]\n# command = \"make test\"   # exits with 0; files in checks/ go over the agent's work first\n# [[check]]\n# file = \"notes.md\"\n# contains = \"done\"\n",
            if said.len() > 1 { format!(" with {} requests; this is the first", said.len()) } else { String::new() },
            serde_json::to_string(&request)?
        );
        std::fs::write(folder.join("task.toml"), text)?;
        Ok(left)
    })();
    let _ = call("session/close", json!({"session_id": r.session.session_id})).await;
    let _ = call("copy/discard", json!({"copy_id": copy.copy_id, "unmerged": true})).await;
    let _ = call("session/delete", json!({"session_id": r.session.session_id})).await;
    b.shutdown().await;
    let mut left = made?;
    left.extend(r.left_out.iter().map(|l| format!("{} ({})", l.path, l.why)));
    for l in left {
        eprintln!("not as it was, or left out: {}", clean(&l));
    }
    println!("Made {}. Look at start/ before you share it, and write the checks in task.toml.", folder.display());
    Ok(ExitCode::SUCCESS)
}
