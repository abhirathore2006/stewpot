//! What a session is told about an MCP server that ends while it runs (MCP-30).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::EventKind;

/// What became of an MCP server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServerChangeState {
    /// It ended, cannot be reached or does not answer.
    Ended,
    /// It runs again.
    Back,
}

/// An MCP server of a running session that ended or runs again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ServerChange {
    /// Name of the server.
    pub name: String,
    /// What became of it.
    pub state: ServerChangeState,
    /// Why it ended, short. It can hold what the server printed, so it is not to be trusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// It ended and is started again. If not, the next use of it does that.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restarting: bool,
}

/// What to show people when an MCP server ended or is back. The second part says whether it ended.
pub fn server_shown(kind: &EventKind) -> Option<(String, bool)> {
    let EventKind::ConfigLoaded { server: Some(c), .. } = kind else { return None };
    let why = c.reason.as_ref().map(|r| format!(": {r}")).unwrap_or_default();
    Some(match (c.state, c.restarting) {
        (ServerChangeState::Back, _) => (format!("MCP server {} runs again", c.name), false),
        (ServerChangeState::Ended, true) => (format!("MCP server {} ended and is started again{why}", c.name), true),
        (ServerChangeState::Ended, false) => (format!("MCP server {} ended and stays off until it is used{why}", c.name), true),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_that_ended_is_told_in_words() {
        let told = |state, reason: Option<&str>, restarting| {
            let server = Some(ServerChange { name: "docs".into(), state, reason: reason.map(String::from), restarting });
            server_shown(&EventKind::ConfigLoaded { source: "session".into(), items: vec![], skipped: vec![], server}).unwrap()
        };
        assert_eq!(told(ServerChangeState::Ended, Some("exit 1"), true), ("MCP server docs ended and is started again: exit 1".into(), true));
        assert_eq!(told(ServerChangeState::Ended, None, false), ("MCP server docs ended and stays off until it is used".into(), true));
        assert_eq!(told(ServerChangeState::Back, None, false), ("MCP server docs runs again".into(), false));
        // A log from before says nothing about servers, and is read as it was.
        let old: EventKind = serde_json::from_str(r#"{"type": "config.loaded", "source": "session", "items": ["hook:a (user)"]}"#).unwrap();
        assert_eq!(server_shown(&old), None);
        assert_eq!(serde_json::to_value(&old).unwrap().get("server"), None);
    }
}
