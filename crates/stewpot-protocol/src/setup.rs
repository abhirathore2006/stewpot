//! The commands that prepare a new copy of a project, such as `npm ci`, and how they ended (CPS-1 to CPS-8).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::checks::{files_shown, time};
use crate::EventKind;

/// How a setup command ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupOutcome {
    /// It ended with 0.
    Succeeded,
    /// It ended with another code, or was ended for going over a limit of memory or size.
    Failed,
    /// It took too long and was ended.
    Timeout,
    /// It was not run, because a rule closes what it does.
    Refused,
    /// The turn was interrupted. It runs again before the next one.
    Cancelled,
    /// It could not run.
    Error,
}

/// One setup command that ran.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SetupResult {
    /// Its name in the configuration.
    pub name: String,
    /// The command.
    pub command: String,
    /// How it ended.
    pub outcome: SetupOutcome,
    /// How long it ran, in milliseconds.
    pub duration_ms: u64,
    /// The exit code, if the command ended by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The end of what it printed. Empty when it succeeded.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
    /// Why it was refused or could not run, or what was different about this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl SetupResult {
    /// Whether it did what it is for.
    pub fn succeeded(&self) -> bool {
        self.outcome == SetupOutcome::Succeeded
    }

    /// Whether it ended by itself, and not as it should. One that was interrupted runs again.
    pub fn broke(&self) -> bool {
        !matches!(self.outcome, SetupOutcome::Succeeded | SetupOutcome::Cancelled)
    }

    /// In a few words, such as `npm failed (12 s)`. Nothing in it is from the project or the command, so
    /// an agent may get it as Stewpot's own words.
    pub fn how(&self) -> String {
        let took = time(self.duration_ms);
        match self.outcome {
            SetupOutcome::Succeeded => format!("{} succeeded ({took})", self.name),
            SetupOutcome::Failed => format!("{} failed ({took})", self.name),
            SetupOutcome::Timeout => format!("{} did not end in time ({took})", self.name),
            SetupOutcome::Refused => format!("{} not run", self.name),
            SetupOutcome::Cancelled => format!("{} interrupted", self.name),
            SetupOutcome::Error => format!("{} could not run", self.name),
        }
    }

    /// The same with the reason, for people.
    pub fn told(&self) -> String {
        let how = self.how();
        match &self.note {
            Some(n) if !self.succeeded() => format!("{how}: {n}"),
            None if self.outcome == SetupOutcome::Refused => format!("{how}: a rule closes it"),
            _ => how,
        }
    }
}

/// What to show people when the setup of a copy ended. The second part says whether something is
/// not as it should be. What the commands printed is in the results.
pub fn setup_shown(kind: &EventKind) -> Option<(String, bool)> {
    let EventKind::SetupFinished { results, changed, changed_more } = kind else { return None };
    let all = results.iter().map(SetupResult::told).collect::<Vec<_>>().join(", ");
    // After an interrupt nothing starts.
    let cut = results.iter().any(|r| r.outcome == SetupOutcome::Cancelled);
    let bad = results.iter().any(|r| !r.succeeded());
    let goes_on = if bad && !cut { ". The agent starts all the same, and was told" } else { "" };
    let files = if changed.is_empty() { String::new() } else { format!(". It changed files of the project in the copy: {}", files_shown(changed, *changed_more as usize)) };
    Some((format!("Setup of the copy: {all}{files}{goes_on}"), bad))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_words() {
        let r = |outcome, note: Option<&str>| SetupResult { name: "npm".into(), command: "npm ci".into(), outcome, duration_ms: 12_900, exit_code: None, output: String::new(), note: note.map(String::from) };
        let said = |r: SetupResult| setup_shown(&EventKind::SetupFinished { results: vec![r], changed: vec![], changed_more: 0 }).unwrap();
        let changed: Vec<String> = ["package-lock.json", "a\nb", "c", "d", "e", "f"].map(String::from).into();
        let (line, _) = setup_shown(&EventKind::SetupFinished { results: vec![r(SetupOutcome::Succeeded, None)], changed, changed_more: 3 }).unwrap();
        assert!(line.ends_with(r#"in the copy: package-lock.json, "a\nb", c, d, e and 4 more"#), "{line}");
        assert_eq!(said(r(SetupOutcome::Succeeded, None)), ("Setup of the copy: npm succeeded (12 s)".into(), false));
        assert_eq!(said(r(SetupOutcome::Failed, Some("it had no network"))), ("Setup of the copy: npm failed (12 s): it had no network. The agent starts all the same, and was told".into(), true));
        assert_eq!(said(r(SetupOutcome::Cancelled, None)), ("Setup of the copy: npm interrupted".into(), true));
    }
}
