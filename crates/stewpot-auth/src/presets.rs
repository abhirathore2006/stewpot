//! Scope presets for common token kinds (CSEC-6, CSEC-7, CSEC-9).
//!
//! [`TokenIssuer::issue`](crate::TokenIssuer::issue) always takes an explicit
//! scope list; these helpers only make the least-privilege choice easy.

use stewpot_protocol::Scope;

/// Automation: read events, send turns, answer approvals. Never `change_mode`
/// (CSEC-9), so an automation token cannot relax a session's mode.
pub fn automation() -> Vec<Scope> {
    vec![Scope::ReadEvents, Scope::SendTurns, Scope::AnswerApprovals]
}

/// Read-only observer: read events only.
pub fn read_only() -> Vec<Scope> {
    vec![Scope::ReadEvents]
}

/// Interactive user front end: automation plus `change_mode`.
pub fn interactive() -> Vec<Scope> {
    vec![
        Scope::ReadEvents,
        Scope::SendTurns,
        Scope::AnswerApprovals,
        Scope::ChangeMode,
    ]
}

/// Full administrator.
pub fn admin() -> Vec<Scope> {
    vec![Scope::Administer]
}

#[cfg(test)]
mod tests {
    use super::*;
    use stewpot_protocol::grants;

    #[test]
    fn automation_never_changes_mode() {
        let a = automation();
        assert!(!grants(&a, Scope::ChangeMode));
        assert!(!grants(&a, Scope::Administer));
        assert!(grants(&a, Scope::AnswerApprovals));
        assert!(grants(&interactive(), Scope::ChangeMode));
        assert!(!grants(&read_only(), Scope::SendTurns));
        for s in Scope::ALL {
            assert!(grants(&admin(), s));
        }
    }
}
