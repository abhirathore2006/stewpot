//! `stewpot schedules`: work that the service starts by itself (CLD-10).

use std::path::PathBuf;

use anyhow::{anyhow, bail, Result};
use clap::{ArgGroup, Args, Subcommand, ValueEnum};
use jiff::{civil, tz::TimeZone, Timestamp};
use serde_json::{json, Value};
use stewpot_protocol::{AfterUntrusted, MatcherSpec, Mode, RuleSpec, ScheduleInfo, ScheduleListResult, ScheduleSpec};

use crate::tui::clean;
use crate::{run, setup, Common};

#[derive(Subcommand)]
pub enum ScheduleCmd {
    /// Add one, such as: add nightly "Check the build and tell me what broke." --cron "0 3 * * *"
    Add(Box<AddArgs>),
    /// Show every schedule and when it runs next.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show one, with its latest runs.
    Show {
        /// The schedule.
        name: String,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Change one. What you leave out stays as it is.
    Change(Box<ChangeArgs>),
    /// Run one now, besides its usual times. The service does the work.
    Run {
        /// The schedule.
        name: String,
    },
    /// Pause one. It does not run at its times until you resume it; `run` still works.
    Pause {
        /// The schedule.
        name: String,
    },
    /// Resume a paused one. For times that passed meanwhile it does what its --missed says.
    Resume {
        /// The schedule.
        name: String,
    },
    /// Remove one. Sessions it started stay.
    Remove {
        /// The schedule.
        name: String,
    },
}

#[derive(Args)]
#[command(group(ArgGroup::new("time").args(["cron", "every", "at"])))]
struct Time {
    /// Minute, hour, day of month, month and day of week, such as "30 8 * * 1-5".
    #[arg(long)]
    cron: Option<String>,
    /// Again after this time, such as 90m, 6h or 1d.
    #[arg(long)]
    every: Option<String>,
    /// Once, such as "2027-01-31 18:00".
    #[arg(long)]
    at: Option<String>,
    /// Time zone of --cron and --at, such as Europe/Berlin (default: this computer's).
    #[arg(long)]
    zone: Option<String>,
}

#[derive(Args)]
struct How {
    /// Mode: plan, manual, auto or dangerous.
    #[arg(long, value_parser = run::parse_mode)]
    mode: Option<Mode>,
    /// Model, as provider/model.
    #[arg(long)]
    model: Option<String>,
    /// Folder to work in.
    #[arg(long)]
    workspace: Option<PathBuf>,
    /// Go on in the session or agent of this name, instead of a new session each time.
    #[arg(long, value_name = "NAME")]
    resume: Option<String>,
    /// What to do about times that passed while the service was not running or the schedule was paused.
    #[arg(long, value_enum)]
    missed: Option<Missed>,
    /// What to do when the last run is still going.
    #[arg(long, value_enum)]
    overlap: Option<Overlap>,
    /// The only tools runs may use, such as core.read,core.search. "all" lifts the limit.
    #[arg(long, value_delimiter = ',')]
    tools: Vec<String>,
    /// What runs may do without asking: tool:NAME, command:PROGRAM [ARG…], read:PATH, write:PATH,
    /// path:PATH or host:NAME. Repeat it for more; "none" removes the rules.
    #[arg(long, value_name = "RULE")]
    allow: Vec<String>,
    /// How strict runs are after they read untrusted content: review or ask (default: what
    /// config.toml says). A change can only make it stricter.
    #[arg(long, value_parser = ["off", "review", "ask"])]
    after_untrusted: Option<String>,
    /// What runs may never do, written like --allow. What you deny in config.toml holds anyway.
    #[arg(long, value_name = "RULE")]
    deny: Vec<String>,
    /// The most a run may cost, in US dollars. "none" lifts the limit.
    #[arg(long, value_name = "USD")]
    max_cost: Option<String>,
    /// The most tokens a run may use. "none" lifts the limit.
    #[arg(long, value_name = "TOKENS")]
    max_tokens: Option<String>,
}

/// A new limit, or `none`. The service judges the number.
fn limit<T: std::str::FromStr>(given: &str) -> Result<Option<T>> {
    match given {
        "none" => Ok(None),
        n => n.parse().map(Some).map_err(|_| anyhow!("{n:?} is not a limit; write a number, or none")),
    }
}

fn rules(given: &[String]) -> Result<Vec<RuleSpec>> {
    if given == ["none"] {
        return Ok(vec![]);
    }
    given.iter().enumerate().map(|(i, r)| parse_rule(format!("schedule.{}", i + 1), r)).collect()
}

/// A rule in one line, such as `command:cargo test`.
pub(crate) fn parse_rule(id: String, r: &str) -> Result<RuleSpec> {
    let (kind, what) = r.split_once(':').filter(|(_, w)| !w.trim().is_empty()).ok_or_else(|| anyhow!("{r:?} is not a rule; write one like command:cargo test"))?;
    let what = what.trim().to_string();
    let matcher = match kind {
        "tool" => MatcherSpec::Tool { tool: what },
        "command" => {
            let mut words = what.split_whitespace().map(String::from);
            MatcherSpec::Command { program: words.next().unwrap_or_default(), args: words.collect() }
        }
        "read" => MatcherSpec::Read { path: what },
        "write" => MatcherSpec::Write { path: what },
        "path" => MatcherSpec::Path { path: what },
        "host" => MatcherSpec::Host { host: what },
        _ => bail!("{kind:?} is not a kind of rule; use tool, command, read, write, path or host"),
    };
    Ok(RuleSpec { id, after_untrusted: false, matcher })
}

pub(crate) fn rule(r: &RuleSpec) -> String {
    clean(&match &r.matcher {
        MatcherSpec::Tool { tool } => format!("tool:{tool}"),
        MatcherSpec::Command { program, args } => format!("command:{program} {}", args.join(" ")).trim_end().to_string(),
        MatcherSpec::Read { path } => format!("read:{path}"),
        MatcherSpec::Write { path } => format!("write:{path}"),
        MatcherSpec::Path { path } => format!("path:{path}"),
        MatcherSpec::Host { host } => format!("host:{host}"),
        MatcherSpec::Mcp { server, tool } => format!("mcp:{server}/{tool}"),
    })
}

#[derive(Args)]
pub struct AddArgs {
    /// Name: letters, digits, - _ and .
    name: String,
    /// All it needs to know. Nobody is there to ask.
    prompt: String,
    #[command(flatten)]
    time: Time,
    #[command(flatten)]
    how: How,
}

#[derive(Args)]
pub struct ChangeArgs {
    /// The schedule.
    name: String,
    /// What it should do instead.
    #[arg(long = "do", value_name = "PROMPT")]
    prompt: Option<String>,
    #[command(flatten)]
    time: Time,
    #[command(flatten)]
    how: How,
}

#[derive(Clone, Copy, ValueEnum)]
enum Missed {
    /// Run once for all of them (default).
    Once,
    /// Run for each.
    All,
    /// Leave them out.
    Skip,
}

#[derive(Clone, Copy, ValueEnum)]
enum Overlap {
    /// Leave the new run out (default).
    Skip,
    /// Wait for the last one to end.
    Queue,
    /// Stop the last one.
    Replace,
}

fn here() -> String {
    TimeZone::system().iana_name().filter(|n| *n != "Etc/Unknown").unwrap_or("UTC").to_string()
}

/// A time as a person here reads it, with the zone.
pub fn local(t: Timestamp) -> String {
    let zone = here();
    t.in_tz(&zone).map_or_else(|_| t.to_string(), |z| format!("{} ({zone})", z.strftime("%a %-d %b %Y, %H:%M")))
}

/// How far a time is from now.
pub fn span(t: Timestamp) -> String {
    let s = (t.as_second() - Timestamp::now().as_second()).abs();
    let (n, unit) = match s {
        0..=89 => (s, "second"),
        90..=5399 => ((s + 30) / 60, "minute"),
        5400..=129_599 => ((s + 1800) / 3600, "hour"),
        _ => ((s + 43_200) / 86_400, "day"),
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

impl Time {
    /// The new time and zone, or `None` to keep the old one.
    fn put(self, spec: &mut ScheduleSpec) -> Result<()> {
        if let Some(z) = &self.zone {
            spec.time_zone.clone_from(z);
        } else if self.cron.is_some() || self.at.is_some() {
            spec.time_zone = here();
        }
        if let Some(c) = self.cron {
            spec.when = format!("cron:{c}");
        } else if let Some(e) = self.every {
            spec.when = format!("every:{e}");
        } else if let Some(at) = self.at {
            let at = at.trim();
            let t = match at.parse::<Timestamp>() {
                Ok(t) => t,
                Err(_) => {
                    let t: civil::DateTime = at.parse().map_err(|_| anyhow!("{at:?} is not a time like \"2027-01-31 18:00\""))?;
                    let zone = &spec.time_zone;
                    let z = t.in_tz(zone).map_err(|_| anyhow!("{at} in {zone:?} cannot be worked out; name a zone such as Europe/Berlin"))?;
                    // The clock change skips some times, and `in_tz` moves those.
                    if z.datetime() != t {
                        bail!("the clocks in {zone} skip {at}");
                    }
                    z.timestamp()
                }
            };
            spec.when = format!("once:{t}");
        }
        Ok(())
    }
}

impl How {
    fn put(self, spec: &mut ScheduleSpec, backend: &setup::Backend) -> Result<()> {
        if let Some(m) = self.mode {
            spec.mode = m;
        }
        if self.model.is_some() {
            spec.model = self.model;
        }
        if self.resume.is_some() {
            spec.resume = self.resume;
        }
        if let Some(w) = &self.workspace {
            spec.workspace = backend.folder(Some(w))?;
        }
        if let Some(m) = self.missed {
            spec.missed = match m { Missed::Once => "run_once", Missed::All => "run_all", Missed::Skip => "skip" }.into();
        }
        if let Some(o) = self.overlap {
            spec.overlap = match o { Overlap::Skip => "skip", Overlap::Queue => "queue", Overlap::Replace => "replace" }.into();
        }
        if !self.tools.is_empty() {
            spec.tools = Some(self.tools).filter(|t| t != &["all"]);
        }
        if !self.allow.is_empty() {
            spec.allow = rules(&self.allow)?;
        }
        if let Some(v) = self.after_untrusted {
            spec.after_untrusted = Some(serde_json::from_value(json!(v))?);
        }
        if !self.deny.is_empty() {
            spec.deny = rules(&self.deny)?;
        }
        if let Some(n) = &self.max_cost {
            spec.budgets.max_cost_usd = limit(n)?;
        }
        if let Some(n) = &self.max_tokens {
            spec.budgets.max_tokens = limit(n)?;
        }
        Ok(())
    }
}

fn when(s: &ScheduleSpec) -> String {
    let zone = clean(&s.time_zone);
    match s.when.split_once(':') {
        Some(("once", t)) => t.parse::<Timestamp>().map_or_else(|_| format!("once at {}", clean(t)), |t| format!("once, {}", local(t))),
        Some(("cron", c)) => format!("at \"{}\", {zone} time", clean(c)),
        Some(("every", e)) => format!("every {}", if e.trim().ends_with(|c: char| c.is_ascii_digit()) { format!("{} seconds", clean(e)) } else { clean(e) }),
        _ => clean(&s.when),
    }
}

fn next(i: &ScheduleInfo) -> String {
    if let Some(t) = &i.paused_at {
        return t.parse::<Timestamp>().map_or_else(|_| "paused".into(), |t| format!("paused since {}", local(t)));
    }
    match i.next_fire.as_deref().map(str::parse::<Timestamp>) {
        Some(Ok(t)) if t <= Timestamp::now() => "runs now, for times that passed".into(),
        Some(Ok(t)) => format!("next {}, in {}", local(t), span(t)),
        Some(Err(_)) => i.next_fire.clone().unwrap_or_default(),
        None => "does not run again".into(),
    }
}

fn mode(m: Mode) -> String {
    serde_json::to_value(m).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
}

fn show(i: &ScheduleInfo) {
    let s = &i.spec;
    println!("{}  {}", clean(&s.name), when(s));
    println!("    {}", next(i));
    println!("    does     {}", clean(&s.prompt).replace('\n', "\n             "));
    println!("    folder   {}", clean(&s.workspace));
    println!("    mode     {}{}", mode(s.mode), s.model.as_ref().map(|m| format!(", with {}", clean(m))).unwrap_or_default());
    println!("    session  {}", s.resume.as_ref().map_or("a new one each time".into(), |r| clean(r)));
    println!("    missed   {}", match s.missed.as_str() { "run_all" => "run for each time", "skip" => "left out", _ => "run once for all" });
    println!("    overlap  {}", match s.overlap.as_str() { "queue" => "wait for the last run", "replace" => "stop the last run", _ => "leave the new run out" });
    if let Some(t) = &s.tools {
        println!("    tools    {}", clean(&t.join(", ")));
    }
    for (what, rules) in [("allows  ", &s.allow), ("denies  ", &s.deny)] {
        for r in rules {
            println!("    {what} {}", rule(r));
        }
    }
    let b = &s.budgets;
    let most: Vec<String> = b.max_cost_usd.map(|c| format!("{c} US dollars")).into_iter().chain(b.max_tokens.map(|n| format!("{n} tokens"))).chain(b.max_steps_per_turn.map(|n| format!("{n} steps"))).chain(b.max_wall_secs.map(|n| format!("{n} seconds"))).collect();
    if !most.is_empty() {
        println!("    a run    at most {}", most.join(", "));
    }
    if let Some(v) = &s.after_untrusted {
        println!("    risky    {}", match v { AfterUntrusted::Ask => "after untrusted content, risky calls ask you", AfterUntrusted::Review => "after untrusted content, risky calls are reviewed", AfterUntrusted::Off => "untrusted content changes nothing" });
    }
    println!("    made by  {}", clean(&i.created_by));
    if !i.untrusted.is_empty() {
        let from: Vec<String> = i.untrusted.iter().map(|o| clean(&o.to_string())).collect();
        println!("    careful  untrusted content may be behind it: {}. Its runs count as having read some.", from.join("; "));
    }
    if i.history.is_empty() {
        println!("    has not run yet");
    }
    for r in &i.history {
        let at = r.at.parse::<Timestamp>().map_or_else(|_| clean(&r.at), local);
        let outcome = match r.outcome.as_str() { "ok" => "started", o => o };
        println!("    {at}  {:<8} {}", clean(outcome), r.session_id);
    }
}

pub async fn main(common: &Common, cmd: ScheduleCmd) -> Result<()> {
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let call = |method: &'static str, p: Value| {
        let backend = &backend;
        async move { backend.call(method, p).await.map_err(|e| {
                // Sign-ins from before this command existed cannot do it.
                let old = backend.remote().is_some() && e.message.contains("manage_schedules scope");
                anyhow!("{}{}", clean(&e.message), if old { ". Sign in again with: stewpot connect" } else { "" })
            })
        }
    };
    let all = || async { Ok::<_, anyhow::Error>(serde_json::from_value::<ScheduleListResult>(call("schedule/list", json!({})).await?)?.schedules) };
    let find = |name: String| {
        let all = all();
        async move { all.await?.into_iter().find(|s| s.spec.name == name).ok_or_else(|| anyhow!("no schedule named {}", clean(&name))) }
    };
    match cmd {
        ScheduleCmd::Add(a) => {
            let a = *a;
            if a.time.cron.is_none() && a.time.every.is_none() && a.time.at.is_none() {
                bail!("say when: --cron, --every or --at");
            }
            let mut spec: ScheduleSpec = serde_json::from_value(json!({
                "name": a.name, "when": "", "prompt": a.prompt, "workspace": backend.folder(a.how.workspace.as_deref())?,
            }))?;
            a.time.put(&mut spec)?;
            a.how.put(&mut spec, &backend)?;
            show(&serde_json::from_value(call("schedule/create", serde_json::to_value(spec)?).await?)?);
        }
        ScheduleCmd::Change(a) => {
            let a = *a;
            let mut spec = find(a.name).await?.spec;
            a.time.put(&mut spec)?;
            a.how.put(&mut spec, &backend)?;
            if let Some(p) = a.prompt {
                spec.prompt = p;
            }
            show(&serde_json::from_value(call("schedule/update", serde_json::to_value(spec)?).await?)?);
        }
        ScheduleCmd::List { json } => {
            let all = all().await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&all)?);
            } else if all.is_empty() {
                println!("There are no schedules.");
            } else {
                for i in &all {
                    let untrusted = if i.untrusted.is_empty() { "" } else { "; untrusted content may be behind it" };
                    println!("{:<16} {}; {}{untrusted}", clean(&i.spec.name), when(&i.spec), next(i));
                }
            }
        }
        ScheduleCmd::Show { name, json } => {
            let i = find(name).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&i)?);
            } else {
                show(&i);
            }
        }
        ScheduleCmd::Run { name } => {
            let r = call("schedule/run", json!({"name": name})).await?;
            println!("The service runs it in session {}", r["session_id"].as_str().unwrap_or_default());
        }
        ScheduleCmd::Pause { name } => {
            let i: ScheduleInfo = serde_json::from_value(call("schedule/pause", json!({"name": name})).await?)?;
            println!("{}: {}. A run that is going on goes on.", clean(&i.spec.name), next(&i));
        }
        ScheduleCmd::Resume { name } => {
            let i: ScheduleInfo = serde_json::from_value(call("schedule/resume", json!({"name": name})).await?)?;
            println!("{}: {}", clean(&i.spec.name), next(&i));
        }
        ScheduleCmd::Remove { name } => {
            call("schedule/delete", json!({"name": name})).await?;
            println!("Removed.");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_are_written_as_they_are_shown() {
        let given = ["tool:core.edit", "command:cargo test", "write:workspace/reports", "read:~/notes", "path:/srv", "host:*.example.com"].map(String::from);
        let read = rules(&given).unwrap();
        assert_eq!(read.iter().map(rule).collect::<Vec<_>>(), given);
        assert_eq!(read[1].matcher, MatcherSpec::Command { program: "cargo".into(), args: vec!["test".into()] });
        assert!(rules(&["none".into()]).unwrap().is_empty());
        for bad in ["cargo test", "tool:", "shell:ls"] {
            assert!(rules(&[bad.into()]).is_err(), "{bad}");
        }
    }
}
