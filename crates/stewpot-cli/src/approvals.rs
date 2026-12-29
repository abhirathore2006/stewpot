//! `stewpot approvals`: what the service's agents ask permission for, answered one by one (CLD-9).

use std::io::{IsTerminal, Write};

use anyhow::{anyhow, bail, Result};
use clap::Subcommand;
use jiff::Timestamp;
use serde_json::{json, Value};
use stewpot_protocol::{ApprovalInfo, ApprovalListResult};

use crate::schedules::{local, span};
use crate::tui::reveal;
use crate::{setup, Common};

#[derive(Subcommand)]
pub enum ApprovalCmd {
    /// Show every open request: who asks, all that would run, and until when it waits.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Look at one request and decide on it. Needs you at a terminal.
    Answer {
        /// The request, such as req_….
        id: String,
    },
}

/// Whether a Stewpot started this command, directly or through others: then an agent runs it.
#[cfg(unix)]
pub fn run_by_an_agent() -> bool {
    // SAFETY: always succeeds and touches no memory.
    let mut pid = unsafe { libc::getppid() }.to_string();
    #[cfg(not(target_os = "linux"))]
    let all = {
        // Without the list nobody can tell, so it counts as one.
        let Ok(o) = std::process::Command::new("/bin/ps").args(["-A", "-o", "pid=,ppid=,comm="]).output() else { return true };
        if !o.status.success() {
            return true;
        }
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    #[cfg(not(target_os = "linux"))]
    let look = |pid: &str| {
        all.lines().find_map(|l| {
            let (p, rest) = l.trim_start().split_once(char::is_whitespace)?;
            let (parent, name) = rest.trim_start().split_once(char::is_whitespace)?;
            (p == pid).then(|| (parent.to_string(), name.trim().to_string()))
        })
    };
    #[cfg(target_os = "linux")]
    let look = |pid: &str| {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The name is in brackets and may hold any character.
        let (head, tail) = stat.rsplit_once(')')?;
        Some((tail.split_whitespace().nth(1)?.to_string(), head.split_once('(')?.1.to_string()))
    };
    for _ in 0..64 {
        let Some((parent, name)) = look(&pid) else { return false };
        if name.rsplit('/').next() == Some("stewpot") {
            return true;
        }
        pid = parent;
    }
    false
}

#[cfg(not(unix))]
pub fn run_by_an_agent() -> bool {
    false
}

/// What was typed before the question was on the screen is no answer to it.
fn forget_typed() {
    // SAFETY: only drops unread input of the terminal.
    #[cfg(unix)]
    unsafe {
        libc::tcflush(0, libc::TCIFLUSH);
    }
}

/// The whole request, with hidden characters shown: nobody can approve what they cannot see.
fn show(a: &ApprovalInfo) {
    let who = a.agent.as_deref().map_or_else(|| format!("session {}", a.session_id), str::to_string);
    println!("{}  {} wants to use {}", reveal(&a.request_id), reveal(&who).replace('\n', " "), reveal(&a.tool));
    for (k, v) in a.input.as_object().into_iter().flatten() {
        let v = reveal(&v.as_str().map_or_else(|| v.to_string(), str::to_string));
        println!("    {}: {}", reveal(k), v.replace('\n', "\n      "));
    }
    println!("    why:     {}", reveal(&a.reason).replace('\n', "\n      "));
    if let Some(l) = &a.lead {
        println!("    asked:   {} too, its lead agent. The first answer counts", reveal(l));
    }
    if let Ok(t) = a.requested_at.parse::<Timestamp>() {
        let end = i64::try_from(a.timeout_ms).ok().and_then(|ms| t.checked_add(jiff::SignedDuration::from_millis(ms)).ok());
        println!("    since:   {}", local(t));
        if let Some(end) = end {
            println!("    waits:   until {}, {} more. Then it counts as rejected", local(end), span(end));
        }
    }
    println!("    session: {}", a.session_id);
}

/// What somebody typed as an answer. After a no, the rest of the line is for the agent.
pub fn answer(line: &str) -> Option<Value> {
    let (word, rest) = line.trim().split_once(char::is_whitespace).unwrap_or((line.trim(), ""));
    match (word.to_lowercase().as_str(), rest.trim()) {
        ("y" | "yes", "") => Some(json!({"decision": "allow_once"})),
        ("s" | "session", "") => Some(json!({"decision": "allow_session"})),
        ("n" | "no" | "n," | "no,", "") => Some(json!({"decision": "reject"})),
        ("n" | "no" | "n," | "no,", why) => Some(json!({"decision": "reject", "reason": why})),
        _ => None,
    }
}

pub async fn main(common: &Common, cmd: Option<ApprovalCmd>) -> Result<()> {
    let cmd = cmd.unwrap_or(ApprovalCmd::List { json: false });
    if matches!(cmd, ApprovalCmd::Answer { .. }) {
        if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() || !std::io::stderr().is_terminal() {
            bail!("answering a request needs you at a terminal; run it there yourself");
        }
        if run_by_an_agent() {
            bail!("a command that Stewpot started cannot answer requests; run it in a terminal of your own");
        }
    }
    let backend = setup::Backend::open(common, setup::Patience::Waiting).await?.0;
    let r: Value = backend.call("approval/list", json!({})).await.map_err(|e| anyhow!(e.message))?;
    let id = match cmd {
        ApprovalCmd::List { json: true } => {
            println!("{}", serde_json::to_string_pretty(&r["approvals"])?);
            return Ok(());
        }
        ApprovalCmd::List { .. } => {
            let all = serde_json::from_value::<ApprovalListResult>(r)?.approvals;
            if all.is_empty() {
                println!("Nothing waits for you in the service.");
            }
            for a in &all {
                show(a);
                println!();
            }
            if !all.is_empty() {
                println!("Decide on one with: stewpot approvals answer <ID>");
            }
            return Ok(());
        }
        ApprovalCmd::Answer { id } => id,
    };
    let all = serde_json::from_value::<ApprovalListResult>(r)?.approvals;
    let Some(a) = all.iter().find(|a| a.request_id == id) else { bail!("no open request has the ID {}; see: stewpot approvals", reveal(&id)) };
    show(a);
    forget_typed();
    let mut p = loop {
        print!("\nAllow it? [y] once  [s] and everything like it in this session  [n] no, and why if you like  [Enter] decide later › ");
        std::io::stdout().flush()?;
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line)? == 0 {
            line.clear();
        }
        if let Some(a) = answer(&line) {
            break a;
        }
        if line.trim().is_empty() {
            println!("Left open.");
            return Ok(());
        }
    };
    let said = match p["decision"].as_str() {
        Some("allow_once") => "Allowed once.",
        Some("allow_session") => "Allowed for this session.",
        _ => "Rejected.",
    };
    (p["session_id"], p["request_id"]) = (json!(a.session_id), json!(a.request_id));
    backend.call("approval/respond", p).await.map_err(|e| anyhow!(e.message))?;
    println!("{said}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_no_can_say_why_and_a_yes_is_only_that() {
        assert_eq!(answer(" No, use the test database \n"), Some(json!({"decision": "reject", "reason": "use the test database"})));
        assert_eq!((answer("n"), answer("Y"), answer("s")), (Some(json!({"decision": "reject"})), Some(json!({"decision": "allow_once"})), Some(json!({"decision": "allow_session"}))));
        assert_eq!((answer("yes but not here"), answer("nothing"), answer("")), (None, None, None));
    }
}
