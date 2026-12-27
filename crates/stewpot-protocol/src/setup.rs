//! The commands that prepare a new copy of a project, such as `npm ci`, and how they ended (CPS-1 to CPS-8).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::checks::time;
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

    /// In a few words, such as `npm failed (12 s)`.
    pub fn told(&self) -> String {
        let took = time(self.duration_ms);
        let why = |or: &str| self.note.as_deref().map(|n| format!(": {n}")).unwrap_or_else(|| or.into());
        match self.outcome {
            SetupOutcome::Succeeded => format!("{} succeeded ({took})", self.name),
            SetupOutcome::Failed => format!("{} failed ({took}){}", self.name, why("")),
            SetupOutcome::Timeout => format!("{} did not end in time ({took}){}", self.name, why("")),
            SetupOutcome::Refused => format!("{} not run{}", self.name, why(": a rule closes it")),
            SetupOutcome::Cancelled => format!("{} interrupted", self.name),
            SetupOutcome::Error => format!("{} could not run{}", self.name, why("")),
        }
    }
}

/// What to show people when the setup of a copy ended. The second part says whether something is
/// not as it should be. What the commands printed is in the results.
pub fn setup_shown(kind: &EventKind) -> Option<(String, bool)> {
    let EventKind::SetupFinished { results } = kind else { return None };
    let all = results.iter().map(SetupResult::told).collect::<Vec<_>>().join(", ");
    // After an interrupt nothing starts.
    let cut = results.iter().any(|r| r.outcome == SetupOutcome::Cancelled);
    let bad = results.iter().any(|r| !r.succeeded());
    Some((format!("Setup of the copy: {all}{}", if bad && !cut { ". The agent starts all the same, and was told" } else { "" }), bad))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_words() {
        let r = |outcome, note: Option<&str>| SetupResult { name: "npm".into(), command: "npm ci".into(), outcome, duration_ms: 12_900, exit_code: None, output: String::new(), note: note.map(String::from) };
        let said = |r: SetupResult| setup_shown(&EventKind::SetupFinished { results: vec![r] }).unwrap();
        assert_eq!(said(r(SetupOutcome::Succeeded, None)), ("Setup of the copy: npm succeeded (12 s)".into(), false));
        assert_eq!(said(r(SetupOutcome::Failed, Some("it had no network"))), ("Setup of the copy: npm failed (12 s): it had no network. The agent starts all the same, and was told".into(), true));
        assert_eq!(said(r(SetupOutcome::Cancelled, None)), ("Setup of the copy: npm interrupted".into(), true));
    }
}
