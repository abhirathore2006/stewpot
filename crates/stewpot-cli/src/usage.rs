//! `stewpot usage`, `stewpot context` and `stewpot inbox`: what was used, what fills a session's context,
//! and what waits for you.

use std::collections::BTreeMap;

use anyhow::{anyhow, Result};
use clap::ValueEnum;
use serde_json::json;
use stewpot_core::plural;
use stewpot_protocol::{ContextGetResult, ContextItemState, ContextPartKind, ContextReadParams, ContextReadResult, ContextSetParams, InboxItem, InboxKind, InboxListResult, ModelCallPurpose, Usage, UsageGetResult, UsageRow};

use crate::tui::clean;
use crate::{setup, Common};

/// What `stewpot usage` adds up by.
#[derive(Clone, Copy, PartialEq, ValueEnum)]
pub enum By {
    /// One line for each day.
    Day,
    /// Folder the sessions worked in.
    Project,
    /// Named and external agents.
    Agent,
    /// Provider and model.
    Model,
    /// Work, summaries, reviews and guardrails.
    Purpose,
    /// The sessions that used most.
    Session,
}

#[derive(clap::Args)]
pub struct UsageArgs {
    /// How many days, today included.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..=3660))]
    days: u32,
    /// What to add up by.
    #[arg(long, value_enum, default_value = "day")]
    by: By,
    /// Only this workspace.
    #[arg(long)]
    workspace: Option<std::path::PathBuf>,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

/// Small amounts with more digits, as in the web app: `$0.00` would read as if it had been free.
pub fn dollars(c: f64) -> String {
    if c > 0.0 && c < 0.1 { format!("${c:.4}") } else { format!("${c:.2}") }
}

fn purpose(p: Option<ModelCallPurpose>) -> &'static str {
    match p {
        Some(ModelCallPurpose::Turn) => "work",
        Some(ModelCallPurpose::Compaction) => "summaries",
        Some(ModelCallPurpose::Review) => "reviews of commands",
        Some(ModelCallPurpose::Guardrail) => "guardrails",
        Some(ModelCallPurpose::SideQuestion) => "side questions",
        None => "not recorded",
    }
}

/// `1234567` as `1.2M`: columns stay narrow.
pub fn short(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1000..=999_999 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// The cost of some calls. What is not known is said, so that nobody takes a part for the whole.
fn cost(u: &Usage, calls: u32, unpriced: u32) -> String {
    match u.cost_usd {
        _ if unpriced == calls => "not known".into(),
        c if unpriced > 0 => format!("{} + {unpriced} not known", dollars(c.unwrap_or(0.0))),
        c => dollars(c.unwrap_or(0.0)),
    }
}

type Line = (String, Usage, u32, u32);

fn lines(rows: &[UsageRow], by: By) -> Vec<Line> {
    let mut sums: BTreeMap<String, (Usage, u32, u32)> = BTreeMap::new();
    for r in rows {
        let name = match by {
            By::Day => r.day.clone(),
            By::Project => r.workspace.clone(),
            By::Agent => r.agent.clone().unwrap_or_else(|| "(no name)".into()),
            By::Model => r.model.clone(),
            By::Purpose | By::Session => purpose(r.purpose).into(),
        };
        let s = sums.entry(name).or_default();
        s.0.add(&r.usage);
        (s.1, s.2) = (s.1 + r.calls, s.2 + r.unpriced);
    }
    let mut all: Vec<Line> = sums.into_iter().map(|(n, (u, c, p))| (n, u, c, p)).collect();
    if by == By::Day {
        all.reverse();
    } else {
        all.sort_by(|a, b| b.1.cost_usd.unwrap_or(0.0).total_cmp(&a.1.cost_usd.unwrap_or(0.0)).then(b.1.total_tokens().cmp(&a.1.total_tokens())));
    }
    all
}

fn print(all: &[Line]) {
    let wide = all.iter().map(|l| clean(&l.0).chars().count()).max().unwrap_or(0).clamp(10, 60);
    println!("{:wide$}  {:>7}  {:>8}  {:>8}  {:>8}  cost", "", "calls", "in", "cached", "out");
    for (name, u, calls, unpriced) in all {
        println!("{:wide$}  {calls:>7}  {:>8}  {:>8}  {:>8}  {}", clean(name), short(u.input_tokens + u.cache_write_tokens), short(u.cache_read_tokens), short(u.output_tokens), cost(u, *calls, *unpriced));
    }
}

pub async fn usage(common: &Common, a: UsageArgs) -> Result<()> {
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let now = jiff::Zoned::now();
    let first = now.start_of_day()?.checked_sub(jiff::Span::new().days(i64::from(a.days) - 1))?;
    let mut p = json!({"since": first.timestamp().to_string(), "utc_offset_minutes": now.offset().seconds() / 60});
    if let Some(w) = &a.workspace {
        p["workspace"] = json!(backend.folder(Some(w))?);
    }
    let raw = backend.call("usage/get", p).await.map_err(|e| anyhow!(e.message))?;
    if a.json {
        println!("{}", serde_json::to_string_pretty(&raw)?);
        return Ok(());
    }
    let r: UsageGetResult = serde_json::from_value(raw)?;
    if r.rows.is_empty() {
        println!("nothing used in {}", plural(a.days as usize, "day"));
    } else if a.by == By::Session {
        print(&r.sessions.iter().map(|s| (format!("{}  {}", s.session_id, s.title.as_deref().unwrap_or("").chars().take(20).collect::<String>()), s.usage, s.calls, s.unpriced)).collect::<Vec<_>>());
    } else {
        print(&lines(&r.rows, a.by));
        let all = lines(&r.rows, By::Purpose).into_iter().reduce(|mut a, b| {
            a.1.add(&b.1);
            (a.0, a.1, a.2 + b.2, a.3 + b.3)
        });
        if let Some((_, u, calls, unpriced)) = all {
            println!("\n{} tokens in {}, {}", short(u.total_tokens()), plural(calls as usize, "call"), cost(&u, calls, unpriced));
        }
    }
    if r.unreadable > 0 {
        println!("The logs of {} could not be read. What was used there is missing here.", plural(r.unreadable as usize, "session"));
    }
    Ok(())
}

fn part_words(kind: ContextPartKind) -> &'static str {
    match kind {
        ContextPartKind::System => "Stewpot's own words, skills and memory",
        ContextPartKind::Instructions => "instructions",
        ContextPartKind::Tools => "descriptions of tools",
        ContextPartKind::Messages => "messages to the agent",
        ContextPartKind::Files => "pictures and PDFs",
        ContextPartKind::Answers => "answers",
        ContextPartKind::Thinking => "thinking",
        ContextPartKind::Calls => "calls of",
        ContextPartKind::Results => "results of",
    }
}

/// What the user did with parts of the context, in words.
pub fn changed(seqs: &[u64], state: ContextItemState) -> String {
    let parts = if seqs.len() == 1 { "One part of the context".into() } else { format!("{} parts of the context", seqs.len()) };
    match state {
        ContextItemState::Pinned => format!("{parts}: pinned, no summary replaces it."),
        ContextItemState::LeftOut => format!("{parts}: left out, the model does not get it."),
        ContextItemState::Normal => format!("{parts}: neither pinned nor left out any more."),
    }
}

/// The parts of a context, or the whole text of one.
pub async fn context_parts(common: &Common, session: &str, part: Option<u64>, at: Option<u64>, as_json: bool) -> Result<()> {
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let raw = backend.call("context/read", json!(ContextReadParams { session_id: stewpot_protocol::SessionId(session.into()), seq: part, at })).await.map_err(|e| anyhow!(e.message))?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&raw)?);
        return Ok(());
    }
    let r: ContextReadResult = serde_json::from_value(raw)?;
    if part.is_some() {
        // Lines stay, and nothing in them steers the terminal.
        r.items.iter().flat_map(|i| i.text.lines()).for_each(|l| println!("{}", clean(l)));
        return Ok(());
    }
    if r.earlier > 0 {
        println!("{} older parts are not listed.", r.earlier);
    }
    for i in &r.items {
        let state = match i.state {
            ContextItemState::Normal => "",
            ContextItemState::Pinned => "  pinned",
            ContextItemState::LeftOut => "  left out",
        };
        let name = i.name.as_ref().map(|n| format!(" {}", clean(n))).unwrap_or_default();
        let number = if i.seq == 0 { "-".into() } else { i.seq.to_string() };
        println!("{number:>6}  {:>8}  {}{name}{state}", short(i.tokens), part_words(i.kind));
        let start = clean(&i.text).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(100).collect::<String>();
        if !start.is_empty() {
            println!("                  {start}");
        }
    }
    Ok(())
}

/// Change what stays in a context, and show its parts by size.
pub async fn context(common: &Common, session: &str, changes: [(Vec<u64>, ContextItemState); 3], as_json: bool) -> Result<()> {
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    for (seqs, state) in changes.into_iter().filter(|(s, _)| !s.is_empty()) {
        backend.call("context/set", json!(ContextSetParams { session_id: stewpot_protocol::SessionId(session.into()), seqs, state })).await.map_err(|e| anyhow!(e.message))?;
    }
    let raw = backend.call("context/get", json!({"session_id": session})).await.map_err(|e| anyhow!(e.message))?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&raw)?);
        return Ok(());
    }
    let c: ContextGetResult = serde_json::from_value(raw)?;
    context_rows(&c).iter().for_each(|(size, what)| println!("{size}  {what}"));
    println!();
    context_sums(&c).iter().for_each(|l| println!("{l}"));
    Ok(())
}

/// The parts of a context, each with its size.
pub fn context_rows(c: &ContextGetResult) -> Vec<(String, String)> {
    let name = |n: &String| format!(" {}", clean(n));
    c.parts.iter().map(|p| (format!("{:>8}  {:>3} %", short(p.tokens), p.tokens * 100 / c.tokens.max(1)), format!("{}{}", part_words(p.kind), p.name.as_ref().map(name).unwrap_or_default()))).collect()
}

/// What to know about all of it.
pub fn context_sums(c: &ContextGetResult) -> Vec<String> {
    let mut out = vec![format!("about {} tokens, estimated", short(c.tokens))];
    out.extend(c.last_call.map(|n| format!("{} tokens went in at the last call, as the provider counted", short(n))));
    out.extend(c.compact_at.map(|n| format!("the conversation is summarised from about {} tokens on, without the tools", short(n))));
    if !c.open {
        out.push("The session is not open in this program, so the descriptions of its tools are not in this.".into());
    }
    out
}

/// What an item of the inbox is, which session, when, and why.
fn inbox_words(i: &InboxItem) -> [String; 4] {
    let what = match i.kind {
        InboxKind::Waiting => "waits",
        InboxKind::Failed => "failed",
        InboxKind::Finished => "done",
    };
    let why = match (i.kind, &i.reason) {
        (InboxKind::Waiting, _) => format!("{} to approve, {} to answer", i.approvals, i.questions),
        (InboxKind::Failed, Some(r)) => format!("ended with: {r}"),
        _ => String::new(),
    };
    let s = &i.session;
    let about = [s.name.as_ref().or(s.title.as_ref()), s.agent.as_ref()].into_iter().flatten().cloned().collect::<Vec<_>>().join(", ");
    [what.into(), clean(&about), i.at.parse().map_or_else(|_| clean(&i.at), crate::schedules::local), if why.is_empty() { why } else { clean(&format!("  ({why})")) }]
}

/// The inbox for the terminal interface.
pub fn inbox_rows(l: &InboxListResult) -> Vec<(String, String)> {
    l.items.iter().map(inbox_words).map(|[what, about, at, why]| (what, format!("{at}  {about}{why}"))).collect()
}

pub async fn inbox(common: &Common, seen: Vec<String>, all_seen: bool, as_json: bool) -> Result<()> {
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let raw = backend.call("inbox/list", json!({})).await.map_err(|e| anyhow!(e.message))?;
    let l: InboxListResult = serde_json::from_value(raw.clone())?;
    if all_seen || !seen.is_empty() {
        let ids = if all_seen { l.items.iter().filter(|i| i.kind != InboxKind::Waiting).map(|i| i.session.session_id.to_string()).collect() } else { seen };
        backend.call("inbox/seen", json!({"sessions": ids})).await.map_err(|e| anyhow!(e.message))?;
        return Ok(());
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&raw["items"])?);
        return Ok(());
    }
    if l.items.is_empty() {
        println!("nothing waits for you");
    }
    for i in &l.items {
        let [what, about, at, why] = inbox_words(i);
        println!("{what:<6}  {}  {at}  {about}{why}", i.session.session_id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_inbox_says_what_waits_and_nothing_steers_the_terminal() {
        let one = |kind: &str, more: serde_json::Value| {
            let mut i = json!({"kind": kind, "at": "2026-12-30T08:00:00Z", "approvals": 2, "questions": 1, "session": {"session_id": "s", "state": "idle", "mode": "manual", "model": "a/b", "workspace": "/w", "created_at": "2026-12-30T08:00:00Z", "last_seq": 1, "name": "pay\u{1b}[2Jroll"}});
            i.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            i
        };
        let l = serde_json::from_value(json!({"items": [one("waiting", json!({})), one("failed", json!({"reason": "error"}))]})).unwrap();
        let rows = inbox_rows(&l);
        assert!(rows[0].0 == "waits" && rows[0].1.contains("roll") && rows[0].1.ends_with("(2 to approve, 1 to answer)"), "{rows:?}");
        assert!(rows[1].0 == "failed" && rows[1].1.ends_with("(ended with: error)") && !format!("{rows:?}").contains("\\u{1b}"), "{rows:?}");
    }

    #[test]
    fn a_small_cost_does_not_look_free() {
        assert_eq!([0.0, 0.0013, 0.1, 2.345].map(super::dollars), ["$0.00", "$0.0013", "$0.10", "$2.35"].map(String::from));
    }

    #[test]
    fn a_cost_says_what_is_missing() {
        let u = |c| Usage { cost_usd: c, ..Default::default() };
        assert_eq!((cost(&u(None), 3, 3), cost(&u(Some(1.5)), 3, 0), cost(&u(Some(1.5)), 3, 2)), ("not known".into(), "$1.50".into(), "$1.50 + 2 not known".into()));
        assert_eq!((short(999), short(1500), short(2_500_000)), ("999".into(), "1.5k".into(), "2.5M".into()));
    }
}
