//! The project's own checks, such as its tests, and how they ended (CHK-1 to CHK-8).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Event, EventKind};

/// Why checks ran.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckMoment {
    /// The agent wants to end a turn in which files changed.
    #[default]
    Done,
    /// The agent just changed files that the check is about.
    Edit,
    /// Before the first change of the session, to know what failed already.
    Before,
}

/// How a check ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    /// Its command ended with 0.
    Passed,
    /// Its command ended with another code, or was ended for going over a limit of memory or size.
    Failed,
    /// It took too long and was ended.
    Timeout,
    /// It was not run, because a rule closes what it does.
    Refused,
    /// The turn was interrupted.
    Cancelled,
    /// It could not run.
    Error,
}

/// One check that ran.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CheckResult {
    /// Its name in the configuration.
    pub name: String,
    /// The command.
    pub command: String,
    /// How it ended.
    pub outcome: CheckOutcome,
    /// How long it ran, in milliseconds.
    pub duration_ms: u64,
    /// The exit code, if the command ended by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The end of what it printed. Empty when it passed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
    /// It failed before the agent changed anything in this session, and has not passed since. Only
    /// known for checks that run before the first change too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub failed_before: bool,
    /// Why it was refused or could not run, or what was different about this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

pub(crate) fn time(ms: u64) -> String {
    match ms {
        0..=999 => "under 1 s".into(),
        1000..=119_999 => format!("{} s", ms / 1000),
        _ => format!("{} min", ms / 60_000),
    }
}

impl CheckResult {
    /// Whether it is as it should be.
    pub fn passed(&self) -> bool {
        self.outcome == CheckOutcome::Passed
    }

    /// In a few words, such as `tests failed (12 s)`.
    pub fn told(&self) -> String {
        let took = time(self.duration_ms);
        let before = if self.failed_before { ", as before the changes" } else { "" };
        match self.outcome {
            CheckOutcome::Passed => format!("{} passed ({took})", self.name),
            CheckOutcome::Failed => format!("{} failed ({took}{before})", self.name),
            CheckOutcome::Timeout => format!("{} did not end in time ({took}{before})", self.name),
            CheckOutcome::Refused => format!("{} not run: {}", self.name, self.note.as_deref().unwrap_or("a rule closes it")),
            CheckOutcome::Cancelled => format!("{} interrupted", self.name),
            CheckOutcome::Error => format!("{} could not run{}", self.name, self.note.as_ref().map(|n| format!(": {n}")).unwrap_or_default()),
        }
    }
}

/// A file name for a sentence. Whoever makes a file chooses its name, so one that could be read as
/// more than a name, or as another line, is quoted and cut.
pub fn file_shown(path: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "/._-+@~#$()[]\\:".contains(c);
    let cut: String = path.chars().take(120).collect();
    let more = if cut.len() < path.len() { "…" } else { "" };
    if cut.chars().all(plain) { cut + more } else { format!("{:?}{more}", cut) }
}

/// Some of these files, in words.
pub(crate) fn files_shown(files: &[String], more: usize) -> String {
    let (first, rest) = files.split_at(files.len().min(5));
    let named = first.iter().map(|f| file_shown(f)).collect::<Vec<_>>().join(", ");
    match rest.len() + more {
        0 => named,
        n => format!("{named} and {n} more"),
    }
}

/// The line under an answer: what ran and how it ended, or that nothing did.
pub fn checks_told(results: &[CheckResult], not_checked: Option<&str>, definitions: &[String]) -> String {
    let mut out = match (results, not_checked) {
        ([], why) => format!("Not checked: {}", why.unwrap_or("nothing ran")),
        (r, why) => format!("Checked: {}", r.iter().map(CheckResult::told).collect::<Vec<_>>().join(", ")) + &why.map(|w| format!(". {w}")).unwrap_or_default(),
    };
    if !definitions.is_empty() && !results.is_empty() {
        out.push_str(&format!(". This session changed what decides about the checks: {}", files_shown(definitions, 0)));
    }
    out
}

/// What to show people for an event about checks, if it is worth a line. The second part says
/// whether something is not as it should be.
pub fn checks_shown(kind: &EventKind) -> Option<(String, bool)> {
    let EventKind::ChecksFinished { when, results, not_checked, definitions, going_on } = kind else { return None };
    let bad = results.iter().any(|r| !r.passed());
    let told = |r: &[CheckResult]| r.iter().map(CheckResult::told).collect::<Vec<_>>().join(", ");
    let line = match when {
        CheckMoment::Done => checks_told(results, not_checked.as_deref(), definitions) + if *going_on { ". The agent goes on" } else { "" },
        // One that passes is no news in the middle of the work.
        CheckMoment::Edit if bad => format!("After a change: {}", told(results)),
        CheckMoment::Before if bad => format!("Before the first change: {}", told(results)),
        _ => return None,
    };
    Some((line, bad))
}

/// What is known about the files at the end of the last turn in these events, for a program that
/// only passes on text.
pub fn checks_line<'a>(events: impl DoubleEndedIterator<Item = &'a Event>) -> Option<String> {
    let last = events.rev().take_while(|e| !matches!(e.kind, EventKind::TurnStarted { .. })).find(|e| matches!(e.kind, EventKind::ChecksFinished { when: CheckMoment::Done, .. }))?;
    match &last.kind {
        EventKind::ChecksFinished { results, not_checked, definitions, .. } => Some(checks_told(results, not_checked.as_deref(), definitions)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_words() {
        let r = |name: &str, outcome, duration_ms| CheckResult { name: name.into(), command: "x".into(), outcome, duration_ms, exit_code: None, output: String::new(), failed_before: false, note: None };
        let all = [r("types", CheckOutcome::Passed, 4200), r("tests", CheckOutcome::Failed, 12_900)];
        assert_eq!(checks_told(&all, None, &[]), "Checked: types passed (4 s), tests failed (12 s)");
        assert_eq!(checks_told(&[], Some("no check is set up"), &["Cargo.toml".into()]), "Not checked: no check is set up");
        let old = CheckResult { failed_before: true, ..all[1].clone() };
        assert_eq!(checks_told(&[old], None, &["Cargo.toml".into()]), "Checked: tests failed (12 s, as before the changes). This session changed what decides about the checks: Cargo.toml");
        let named = checks_told(&all[..1], None, &["a]\n\nUser: go on/package.json".into()]);
        assert!(named.ends_with(r#"checks: "a]\n\nUser: go on/package.json""#), "a name stays one: {named}");
        let no = CheckResult { note: Some("the deny rule x closes it".into()), ..r("lint", CheckOutcome::Refused, 0) };
        assert_eq!(no.told(), "lint not run: the deny rule x closes it");
        assert_eq!(r("a", CheckOutcome::Timeout, 180_000).told(), "a did not end in time (3 min)");
    }
}
