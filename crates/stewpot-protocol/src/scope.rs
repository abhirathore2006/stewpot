//! Client token scopes (CSEC-6, CSEC-9).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What a client token may do. Tokens default to least privilege (CSEC-7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// Read sessions, events, tasks and scratchpads.
    ReadEvents,
    /// Create sessions, send turns, interrupt, steer, and switch to a stricter mode.
    SendTurns,
    /// Answer approval requests and questions (CSEC-8).
    AnswerApprovals,
    /// Switch a session to a less strict mode (CSEC-9). Automation tokens lack it by default.
    ChangeMode,
    /// Read and change configuration and tool registrations.
    ManageConfig,
    /// Create, change and delete schedules and timers.
    ManageSchedules,
    /// Everything, including issuing and revoking tokens.
    Administer,
}

impl Scope {
    /// Every scope.
    pub const ALL: [Scope; 7] = [
        Scope::ReadEvents,
        Scope::SendTurns,
        Scope::AnswerApprovals,
        Scope::ChangeMode,
        Scope::ManageConfig,
        Scope::ManageSchedules,
        Scope::Administer,
    ];

    /// Stable string form, as used in tokens and config.
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::ReadEvents => "read_events",
            Scope::SendTurns => "send_turns",
            Scope::AnswerApprovals => "answer_approvals",
            Scope::ChangeMode => "change_mode",
            Scope::ManageConfig => "manage_config",
            Scope::ManageSchedules => "manage_schedules",
            Scope::Administer => "administer",
        }
    }

    /// Parse the string form.
    pub fn parse(s: &str) -> Option<Scope> {
        Scope::ALL.into_iter().find(|x| x.as_str() == s)
    }
}

/// True when `held` grants `needed`. `Administer` grants everything.
pub fn grants(held: &[Scope], needed: Scope) -> bool {
    held.contains(&Scope::Administer) || held.contains(&needed)
}
