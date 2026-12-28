//! What was done to plugins and hooks outside of any session (TEL-5).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Effect;

/// What was changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// A plugin.
    Plugin,
    /// A hook of Claude Code or Codex that a project or the user has.
    Hook,
    /// An MCP server that a project or the user has for Claude Code, Codex or Cursor.
    McpServer,
}

/// What was done.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeAction {
    /// Installed, which approves what it can do.
    Installed,
    /// Installed over another version of itself.
    Updated,
    /// Turned on.
    Enabled,
    /// Turned off.
    Disabled,
    /// A setting of it was changed.
    Configured,
    /// Removed.
    Removed,
    /// Approved.
    Approved,
    /// An approval was taken back.
    Revoked,
}

/// What a plugin or hook can do.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangeCapabilities {
    /// Where it may read files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fs_read: Vec<String>,
    /// Where it may change files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fs_write: Vec<String>,
    /// Hosts it may contact.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub network: Vec<String>,
    /// Programs it may start. For a hook the program, without its arguments, and the files that were approved with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exec: Vec<String>,
    /// The most severe effect of its tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<Effect>,
}

/// One change to a plugin, or to the approval of a hook or MCP server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Change {
    /// When, RFC 3339.
    pub ts: String,
    /// Who did it: `user` for the one at the command line of that computer, otherwise the ID of a client.
    pub by: String,
    /// Name that user has on the computer.
    pub user: String,
    /// What was changed.
    pub kind: ChangeKind,
    /// What was done.
    pub action: ChangeAction,
    /// Name of the plugin, or the event of the hook.
    pub name: String,
    /// Version, of a plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Hash of its files, or of the hook with the files it runs.
    pub hash: String,
    /// Folder or file it came from.
    pub source: String,
    /// What it can do.
    pub capabilities: ChangeCapabilities,
}

/// `change/list` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangeListParams {
    /// At most this many, 1 to 1000. Default 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// `change/list` result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangeListResult {
    /// The changes, the newest first.
    pub changes: Vec<Change>,
    /// There are older ones.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub more: bool,
}
