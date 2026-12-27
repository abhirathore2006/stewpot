//! Pull requests and checks at GitHub, through its own program `gh` (REV-14). Everything that comes
//! back was written by somebody else: it is limited, and only links to the server itself are kept.

use serde_json::{json, Value};
use stewpot_protocol::RpcError;

use super::super::failed;
use super::address::link;
use super::outside::{Outside, Said};
use super::{Check, CheckState, PullRequest};
use crate::masking::Masker;
use stewpot_protocol::MaskPlace;

/// Checks of one commit that are shown.
const MAX_CHECKS: usize = 100;
/// Characters of a name or title.
const MAX_NAME: usize = 200;
/// Lines and characters of a log that the agent gets.
const LOG_LINES: usize = 120;
const LOG_CHARS: usize = 8_000;

/// One line of somebody else's text, limited, without what could make it look like something else.
pub(super) fn words(t: &str, most: usize, mask: &Masker) -> String {
    let plain: String = t.chars().take(4 * most).map(|c| if c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}') { ' ' } else { c }).collect();
    let plain = mask.at(MaskPlace::Stored).text(plain.trim()).into_owned();
    match plain.char_indices().nth(most) {
        Some((n, _)) => format!("{}…", &plain[..n]),
        None => plain,
    }
}

/// A part of an address, with everything else than plain letters written as numbers.
fn part(t: &str) -> String {
    t.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// A repository at a GitHub.
pub(super) struct Hub<'a, 'r> {
    pub outside: &'a Outside<'r>,
    pub mask: &'a Masker,
    pub host: &'a str,
    /// `owner/name`, of plain characters.
    pub repository: &'a str,
}

impl Hub<'_, '_> {
    fn refused(&self, s: &Said) -> RpcError {
        if s.late {
            return failed(format!("{} did not answer in time", self.host));
        }
        // What `gh` ends with when it has no sign-in.
        if s.status == Some(4) || s.err.contains("gh auth login") || s.err.contains("HTTP 401") {
            return RpcError::conflict(format!("GitHub's program gh is not signed in to {0}. Do that in a terminal: gh auth login --hostname {0}", self.host));
        }
        // The reason is in the answer, and `gh` says a part of it.
        let body: Value = serde_json::from_slice(&s.out).unwrap_or_default();
        let more = body["errors"].as_array().into_iter().flatten().filter_map(|e| e["message"].as_str()).next();
        let said = [body["message"].as_str(), more].into_iter().flatten().collect::<Vec<_>>().join(": ");
        let said = if said.is_empty() { s.err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it failed").to_string() } else { said };
        failed(format!("{} says: {}", self.host, words(&said, 400, self.mask)))
    }

    fn ask(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value, RpcError> {
        let s = self.outside.hub(self.host, method, &format!("repos/{}/{path}", self.repository), body.map(|b| b.to_string().into_bytes()), false)?;
        if s.status != Some(0) || s.cut {
            return Err(self.refused(&s));
        }
        serde_json::from_slice(&s.out).map_err(|_| failed(format!("the answer of {} is not understood", self.host)))
    }

    fn pull(&self, v: &Value) -> Option<PullRequest> {
        let text = |v: &Value| v.as_str().map(|t| words(t, MAX_NAME, self.mask));
        let state = match (v["state"].as_str()?, v["merged_at"].is_string(), v["draft"].as_bool()) {
            (_, true, _) => "merged",
            ("open", _, Some(true)) => "draft",
            ("open", ..) => "open",
            _ => "closed",
        };
        Some(PullRequest {
            number: v["number"].as_u64()?,
            title: text(&v["title"])?,
            state: state.into(),
            branch: text(&v["head"]["ref"])?,
            base: text(&v["base"]["ref"])?,
            commit: v["head"]["sha"].as_str().filter(|h| crate::copies::git::is_hash(h) && h.len() <= 64)?.into(),
            link: v["html_url"].as_str().and_then(|u| link(u, self.host)),
        })
    }

    /// The pull request from a branch of this repository: the open one, or else the newest.
    pub fn of(&self, branch: &str) -> Result<Option<PullRequest>, RpcError> {
        let owner = self.repository.split('/').next().unwrap_or_default();
        let v = self.ask("GET", &format!("pulls?head={}:{}&state=all&sort=created&direction=desc&per_page=20", part(owner), part(branch)), None)?;
        // GitHub leaves the filter out when it does not understand it.
        let ours = |v: &&Value| v["head"]["ref"].as_str() == Some(branch) && v["head"]["repo"]["full_name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(self.repository));
        let all: Vec<PullRequest> = v.as_array().into_iter().flatten().filter(ours).filter_map(|v| self.pull(v)).collect();
        Ok(all.iter().find(|p| p.is_open()).or(all.first()).cloned())
    }

    /// Open one. Everything the person wrote goes through stdin.
    pub fn open(&self, branch: &str, base: &str, title: &str, text: &str, draft: bool) -> Result<PullRequest, RpcError> {
        let v = self.ask("POST", "pulls", Some(json!({"title": title, "body": text, "head": branch, "base": base, "draft": draft, "maintainer_can_modify": false})))?;
        self.pull(&v).ok_or_else(|| failed(format!("the answer of {} is not understood; the pull request may be there", self.host)))
    }

    /// The checks of a commit, and whether there are more.
    pub fn checks(&self, commit: &str) -> Result<(Vec<Check>, bool), RpcError> {
        let runs = self.ask("GET", &format!("commits/{commit}/check-runs?per_page={MAX_CHECKS}"), None)?;
        let states = self.ask("GET", &format!("commits/{commit}/status?per_page={MAX_CHECKS}"), None)?;
        let name = |v: &Value| words(v.as_str().unwrap_or("a check without a name"), MAX_NAME, self.mask);
        let mut out: Vec<Check> = vec![];
        for r in runs["check_runs"].as_array().into_iter().flatten() {
            let state = match (r["status"].as_str(), r["conclusion"].as_str()) {
                (Some("completed"), Some("success")) => CheckState::Passed,
                (Some("completed"), Some("skipped" | "neutral" | "stale")) => CheckState::Skipped,
                (Some("completed"), Some("cancelled")) => CheckState::Cancelled,
                (Some("completed"), _) => CheckState::Failed,
                _ => CheckState::Running,
            };
            let said = [&r["output"]["title"], &r["output"]["summary"]].into_iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n");
            let job = r["id"].as_u64().filter(|_| r["app"]["slug"] == "github-actions");
            out.push(Check { name: name(&r["name"]), state, link: r["html_url"].as_str().and_then(|u| link(u, self.host)), job, said });
        }
        for s in states["statuses"].as_array().into_iter().flatten() {
            let state = match s["state"].as_str() {
                Some("success") => CheckState::Passed,
                Some("pending") => CheckState::Running,
                _ => CheckState::Failed,
            };
            let said = s["description"].as_str().unwrap_or_default().to_string();
            out.push(Check { name: name(&s["context"]), state, link: s["target_url"].as_str().and_then(|u| link(u, self.host)), job: None, said });
        }
        let more = out.len() > MAX_CHECKS || runs["total_count"].as_u64() > Some(MAX_CHECKS as u64);
        out.sort_by(|a, b| (a.state, &a.name).cmp(&(b.state, &b.name)));
        out.truncate(MAX_CHECKS);
        Ok((out, more))
    }

    /// The end of what a check wrote, for the agent.
    pub fn log(&self, c: &Check) -> Result<String, RpcError> {
        let Some(job) = c.job else { return Ok(end(&c.said, self.mask)) };
        let s = self.outside.hub(self.host, "GET", &format!("repos/{}/actions/jobs/{job}/logs", self.repository), None, true)?;
        if s.status != Some(0) {
            return Err(self.refused(&s));
        }
        let text = String::from_utf8_lossy(&s.out);
        // Without its start the first line can be half a key.
        let text = if s.cut { text.split_once('\n').map_or("", |t| t.1) } else { &text };
        Ok(end(text, self.mask))
    }
}

/// The last lines of a log up to its last error, as plain text. Hidden first and cut then: half a key
/// would not be known as one.
fn end(log: &str, mask: &Masker) -> String {
    let plain: Vec<String> = log.lines().map(bare).collect();
    let last = plain.iter().rposition(|l| l.starts_with("##[error]")).map_or(plain.len(), |n| n + 1);
    let hidden = mask.at(MaskPlace::Stored).text(plain[..last].join("\n").trim_end()).into_owned();
    let mut out: Vec<&str> = vec![];
    let mut room = LOG_CHARS;
    for l in hidden.lines().rev().take(LOG_LINES) {
        let size = l.chars().count() + 1;
        if size > room {
            if out.is_empty() {
                out.push(l.char_indices().nth(size - room).map_or(l, |(n, _)| &l[n..]));
            }
            break;
        }
        room -= size;
        out.push(l);
    }
    out.reverse();
    out.join("\n")
}

/// A line of a log without colours, control characters and the time that GitHub puts before it.
fn bare(l: &str) -> String {
    let mut out = String::new();
    let mut chars = l.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next_if_eq(&'[').is_some() {
                while chars.next().is_some_and(|c| !c.is_ascii_alphabetic()) {}
            }
        } else if !c.is_control() || c == '\t' {
            out.push(c);
        }
    }
    let time = |t: &str| t.len() >= 20 && t.ends_with('Z') && t.as_bytes()[10] == b'T' && t.bytes().all(|b| b.is_ascii_digit() || b"-:.TZ".contains(&b));
    match out.split_once(' ') {
        Some((t, rest)) if time(t) => rest.into(),
        _ => out,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask() -> Masker {
        Masker::new(std::sync::Arc::new(crate::secrets::EnvSecrets::new()), Default::default(), [0; 32])
    }

    #[test]
    fn a_log_ends_with_its_error_and_is_limited() {
        let m = mask();
        let log = "\u{feff}2026-12-01T10:00:00.1234567Z \u{1b}[31mone\u{1b}[0m\r\n2026-12-01T10:00:01.0Z ##[error]two\n2026-12-01T10:00:02.0Z clean up\n";
        assert_eq!(end(log, &m), "one\n##[error]two");
        assert_eq!(end(&"x\n".repeat(1000), &m).lines().count(), LOG_LINES);
        let long = end(&format!("{}\nlast", "y".repeat(50_000)), &m);
        assert_eq!(long, "last");
        assert!(end(&"z".repeat(50_000), &m).len() < LOG_CHARS + 2);
    }

    /// Cut in the middle, a key would no longer look like one.
    #[test]
    fn a_key_at_the_cut_is_hidden() {
        let key = format!("ghp_{}", "a1B2".repeat(9));
        let log = format!("TOKEN={key}{}", ".".repeat(LOG_CHARS - 20));
        let said = end(&log, &mask());
        assert!(!said.contains("a1B2a1B2"), "{}", &said[..60]);
    }

    #[test]
    fn names_are_one_line_of_plain_text() {
        let m = mask();
        assert_eq!(words(" a\nb\u{202e}c\u{1b}[1m ", 50, &m), "a b c [1m");
        assert_eq!(words(&"x".repeat(900), 10, &m).chars().count(), 11);
        assert_eq!(part("a/b c&d=é"), "a%2Fb%20c%26d%3D%C3%A9");
    }
}
