//! Installed plugins (PLG-20). No method installs, turns on or removes one: that is up to a person, at the
//! command line or in the web app with a code from the computer.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::changes::ChangeCapabilities;

/// A plugin, installed or looked at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginInfo {
    /// Its name.
    pub name: String,
    /// Its version, as it says itself.
    pub version: String,
    /// What it says about itself. Not the user's words.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Stands for the exact content of its files.
    pub hash: String,
    /// On for this user. A project or a session can still turn it off.
    pub enabled: bool,
    /// Where it was installed from. With the name it says which plugin this is.
    pub source: String,
    /// When, RFC 3339. Empty for one that was only looked at.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub installed_at: String,
    /// What it may use.
    pub capabilities: ChangeCapabilities,
    /// What it brings and can do, one line each, for a person to approve.
    pub does: Vec<String>,
    /// What of it is not used, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unused: Vec<String>,
    /// It sees what is said in sessions, and can send something out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// What can be set for it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<PluginSetting>,
    /// Why it does not load, although it is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// `plugin/list` result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginListResult {
    /// By name.
    pub plugins: Vec<PluginInfo>,
}

/// Kind of a plugin's setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PluginSettingKind {
    /// One line of text.
    Text,
    /// A number.
    Number,
    /// On or off.
    Switch,
    /// One of some words.
    Choice,
    /// Name of a server. Who sets it lets the plugin contact it.
    Host,
    /// A key. Stewpot adds it to requests to certain hosts, and the plugin does not get it.
    Secret,
}

/// A setting that a plugin has (PLG-17).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginSetting {
    /// Its name.
    pub name: String,
    /// Its kind.
    pub kind: PluginSettingKind,
    /// What it is for, in the plugin's words.
    pub about: String,
    /// What counts now. Never there for a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
    /// Whether the user set it. A secret is not set any more when it would now go elsewhere.
    pub set: bool,
    /// What uses it does not load before it is set.
    pub needed: bool,
    /// For a choice: the words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// For a secret: where it goes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub goes_to: Vec<String>,
}
