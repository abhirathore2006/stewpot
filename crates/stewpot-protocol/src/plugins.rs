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
