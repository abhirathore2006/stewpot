//! Commands made of a prompt, such as `/release 1.4` (PLG-13).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::types::SessionId;

/// Who wrote a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CommandFrom {
    /// The user, for all projects.
    User,
    /// The project.
    Project,
    /// A plugin.
    Plugin,
}

/// A command that a session has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CommandInfo {
    /// Its name, without the slash. That of a plugin starts with the plugin's.
    pub name: String,
    /// What it does, in the words of who wrote it.
    pub description: String,
    /// What can be typed after it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hint: String,
    /// Who wrote it.
    pub from: CommandFrom,
    /// The plugin it is from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
}

/// `command/list` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CommandListParams {
    /// Session.
    pub session_id: SessionId,
}

/// `command/list` result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CommandListResult {
    /// By name.
    pub commands: Vec<CommandInfo>,
}
