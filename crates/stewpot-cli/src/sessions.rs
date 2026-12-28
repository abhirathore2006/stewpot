//! Sessions with their subagents below them, and which of their events were seen.

use std::collections::{HashMap, HashSet};

use std::process::ExitCode;

use anyhow::{anyhow, Result};
use clap::Subcommand;
use serde_json::{json, Value};
use stewpot_protocol::EventNotification;

use crate::team::one_line;
use crate::{setup, Common};

#[derive(Subcommand)]
pub enum SessionsCmd {
    /// Delete sessions for good, with their subagents, logs and scratchpads. Shows them first, and asks.
    ///
    /// The project stays as it is, and so does an own copy with work that was not brought back.
    Delete {
        /// Session IDs or names.
        #[arg(required = true, value_name = "SESSION")]
        sessions: Vec<String>,
        /// Do not ask.
        #[arg(long, short)]
        yes: bool,
    },
}

/// Delete the sessions named. One that cannot be deleted is named, and the others go.
pub async fn delete(common: &Common, named: Vec<String>, yes: bool) -> Result<ExitCode> {
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let mut ids = vec![];
    for n in named {
        ids.push(crate::run::find(&backend, n).await?);
    }
    let list = backend.call("session/list", json!({})).await.map_err(|e| anyhow!(e.message))?;
    let all = list["sessions"].as_array().cloned().unwrap_or_default();
    // Those below another one go with it, and would not be found any more by themselves.
    let (mut go, mut within) = (vec![], None);
    for (deep, s) in nested(&all) {
        within = within.filter(|top| deep > *top);
        if within.is_none() && ids.iter().any(|i| i == id(s)) {
            within = Some(deep);
            go.push(id(s).to_string());
        }
        if within.is_some() {
            let name = if s["name"].is_null() && s["title"].is_null() && deep == 0 { String::new() } else { "  ".repeat(deep) + &one_line(&label(deep, s)) + "  " };
            println!("{}  {name}{}", id(s), one_line(s["workspace"].as_str().unwrap_or_default()));
        }
    }
    // What the list does not have is for the engine to judge.
    let known: HashSet<&str> = all.iter().map(id).collect();
    for i in ids.iter().filter(|i| !known.contains(i.as_str())) {
        println!("{}", one_line(i));
        go.push(i.clone());
    }
    if !crate::copies::go_ahead(yes)? {
        return Ok(ExitCode::SUCCESS);
    }
    let mut failed = 0;
    for i in &go {
        if let Err(e) = backend.call("session/delete", json!({"session_id": i})).await {
            eprintln!("not deleted: {}: {}", one_line(i), one_line(&e.message));
            failed += 1;
        }
    }
    println!("deleted {} of {}", go.len() - failed, go.len());
    Ok(if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn id(s: &Value) -> &str {
    s["session_id"].as_str().unwrap_or_default()
}

/// The session a subagent works for.
fn lead(s: &Value) -> Option<&str> {
    s["parent"]["session_id"].as_str().filter(|_| s["parent"]["kind"] == "subagent")
}

/// Every session once, each followed by its subagents, with how deep it is. The order stays; subagents
/// come in the order they were started.
pub fn nested(all: &[Value]) -> Vec<(usize, &Value)> {
    let known: HashSet<&str> = all.iter().map(id).collect();
    let mut below: HashMap<&str, Vec<&Value>> = HashMap::new();
    for s in all {
        if let Some(l) = lead(s).filter(|l| known.contains(l)) {
            below.entry(l).or_default().push(s);
        }
    }
    below.values_mut().for_each(|v| v.sort_by_key(|s| std::cmp::Reverse(s["created_at"].as_str().unwrap_or_default().to_string())));
    let mut out = vec![];
    // The last is taken first.
    let mut next: Vec<(usize, &Value)> = all.iter().rev().filter(|s| lead(s).is_none_or(|l| !known.contains(l))).map(|s| (0, s)).collect();
    while let Some((deep, s)) = next.pop() {
        out.push((deep, s));
        next.extend(below.remove(id(s)).into_iter().flatten().map(|b| (deep + 1, b)));
    }
    out
}

/// The session at the top of the one named, with all below it: where one can go while it works.
pub fn tree<'a>(all: &'a [Value], of: &str) -> Vec<(usize, &'a Value)> {
    let rows = nested(all);
    let Some(at) = rows.iter().position(|(_, s)| id(s) == of) else { return vec![] };
    let from = rows[..=at].iter().rposition(|(deep, _)| *deep == 0).unwrap_or(0);
    let len = rows[from + 1..].iter().take_while(|(deep, _)| *deep > 0).count();
    rows[from..=from + len].to_vec()
}

/// What to call a session in a list.
pub fn label(deep: usize, s: &Value) -> String {
    let name = s["name"].as_str().or(s["title"].as_str());
    if deep == 0 {
        return name.unwrap_or(id(s)).into();
    }
    let agent = s["agent"].as_str().unwrap_or("subagent");
    let what = name.map(|n| format!(": {n}")).unwrap_or_default();
    format!("{}└ {agent}{what}", "  ".repeat(deep - 1))
}

/// The subscriptions of a client. A session can be closed and opened again, and is then subscribed to again:
/// from where it was, and without hearing twice what an earlier subscription still brings.
#[derive(Default)]
pub struct Followed {
    last: HashMap<String, u64>,
    now: HashMap<String, String>,
    old: HashSet<String>,
}

impl Followed {
    /// The first event of a session that was not seen.
    pub fn from(&self, session: &str) -> u64 {
        self.last.get(session).map_or(1, |l| l + 1)
    }

    /// Its events up to here were read, and those on their way are among them.
    pub fn read(&mut self, session: &str, last: u64) {
        self.last.insert(session.into(), last);
        self.old.extend(self.now.remove(session));
    }

    /// The answer to `events/subscribe`.
    pub fn begun(&mut self, session: &str, answer: &Value) {
        let id = answer["subscription"].as_str().unwrap_or_default().to_string();
        if let Some(before) = self.now.insert(session.into(), id.clone()).filter(|b| *b != id) {
            self.old.insert(before);
        }
    }

    /// Whether an event is to be shown.
    pub fn new_one(&mut self, n: &EventNotification) -> bool {
        if self.old.contains(&n.subscription) {
            return false;
        }
        if !n.event.ephemeral {
            self.last.insert(n.event.session_id.0.clone(), n.event.seq);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn session(id: &str, lead: &str, at: u32) -> Value {
        let mut s = json!({"session_id": id, "created_at": format!("2026-01-01T00:00:{at:02}Z")});
        if !lead.is_empty() {
            s["parent"] = json!({"kind": "subagent", "session_id": lead});
            s["agent"] = "reader".into();
        }
        s
    }

    #[test]
    fn subagents_are_listed_below_their_session() {
        let mut fork = session("fork", "", 9);
        fork["parent"] = json!({"kind": "fork", "session_id": "a"});
        // Newest first, as the engine lists them. The lead of "lost" was deleted, and two lead each other.
        let all = [fork, session("a2", "a", 8), session("b", "", 7), session("a11", "a1", 6), session("a1", "a", 5), session("a", "", 4), session("lost", "gone", 3), session("x", "y", 2), session("y", "x", 1)];
        let shown = |rows: Vec<(usize, &Value)>| rows.iter().map(|(d, s)| format!("{d}{}", id(s))).collect::<Vec<_>>().join(" ");
        assert_eq!(shown(nested(&all)), "0fork 0b 0a 1a1 2a11 1a2 0lost");
        for of in ["a", "a11", "a2"] {
            assert_eq!(shown(tree(&all, of)), "0a 1a1 2a11 1a2");
        }
        assert_eq!(shown(tree(&all, "b")), "0b");
        assert_eq!((label(0, &all[2]), label(2, &all[3])), ("b".into(), "  └ reader".into()));
    }

    #[test]
    fn nothing_is_heard_twice() {
        let mut f = Followed::default();
        let n = |sub: &str, seq: u64| serde_json::from_value::<EventNotification>(json!({"subscription": sub, "event": {"session_id": "s", "seq": seq, "ts": "t", "provenance": "user", "type": "session.closed"}})).unwrap();
        assert_eq!(f.from("s"), 1);
        f.begun("s", &json!({"subscription": "one"}));
        assert!(f.new_one(&n("one", 7)));
        assert_eq!(f.from("s"), 8);
        f.begun("s", &json!({"subscription": "two"}));
        assert!(!f.new_one(&n("one", 8)) && f.new_one(&n("two", 8)));
        f.read("s", 9);
        assert!(!f.new_one(&n("two", 9)) && f.from("s") == 10);
    }
}
