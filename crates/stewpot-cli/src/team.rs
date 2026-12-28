//! The team as lines of text, for `stewpot agents team` and `/team`.

use stewpot_protocol::{Activity, AgentState, TeamListResult, TeamMember, TeamSubagent, Usage};

use crate::tui::clean;

/// Safe to print, and without line breaks that would pass for more lines.
pub fn one_line(s: &str) -> String {
    clean(s).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn doing(activity: Activity, detail: &str, waiting_for: Option<&str>) -> String {
    let detail = one_line(detail);
    match (activity, waiting_for) {
        (Activity::Idle, _) => "ready".into(),
        (Activity::Waiting, Some(who)) => format!("waiting for {}: {detail}", one_line(who)),
        (Activity::Waiting, None) => format!("waiting: {detail}"),
        (Activity::Working, _) => format!("working: {detail}"),
    }
}

fn spent(u: &Usage) -> String {
    let cost = u.cost_usd.map(|c| format!(", {}", crate::usage::dollars(c))).unwrap_or_default();
    format!("{} tokens{cost}", u.total_tokens())
}

fn add_subagents(out: &mut Vec<(String, String)>, subagents: &[TeamSubagent], depth: usize) {
    for w in subagents {
        let pad = "  ".repeat(depth);
        out.push((format!("{pad}- {}", one_line(&w.name)), format!("{} ({})", doing(w.activity, &w.detail, w.waiting_for.as_deref()), one_line(&w.task))));
        add_subagents(out, &w.subagents, depth + 1);
    }
}

fn add(out: &mut Vec<(String, String)>, all: &[TeamMember], m: &TeamMember, depth: usize) {
    let pad = "  ".repeat(depth);
    let state = match m.state {
        AgentState::Paused => "paused".into(),
        AgentState::Stopped => "stopped".into(),
        AgentState::Active => doing(m.activity, &m.detail, m.waiting_for.as_deref()),
    };
    out.push((format!("{pad}{}", m.name), state));
    if m.activity != Activity::Idle {
        if let Some(t) = &m.last_event_at {
            out.push((String::new(), format!("last sign of life {} UTC", t.replace('T', " ").chars().take(19).collect::<String>())));
        }
    }
    for t in &m.tasks {
        out.push((String::new(), format!("has task {}", one_line(t))));
    }
    out.push((String::new(), format!("today {}, in all {}", spent(&m.today), spent(&m.usage))));
    add_subagents(out, &m.subagents, depth + 1);
    for led in all.iter().filter(|x| x.lead.as_deref() == Some(m.name.as_str())) {
        add(out, all, led, depth + 1);
    }
}

/// Agents under their lead agents, each with a label and what it is doing.
pub fn rows(t: &TeamListResult) -> Vec<(String, String)> {
    let mut out = vec![];
    let known = |l: &Option<String>| l.as_ref().is_some_and(|l| t.members.iter().any(|m| m.name == *l));
    for m in t.members.iter().filter(|m| !known(&m.lead)) {
        add(&mut out, &t.members, m, 0);
    }
    if !out.is_empty() {
        let mut sum = Usage::default();
        for m in &t.members {
            sum.add(&m.today);
        }
        out.push(("everyone".into(), format!("today {}", spent(&sum))));
    }
    out
}
