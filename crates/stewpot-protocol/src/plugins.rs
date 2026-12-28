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
    /// The repository it came from. Nothing for one from a folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<PluginOrigin>,
    /// The key that signed it, as `ed25519:` and base64. An update has to be signed by the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    /// The administrator requires it, so it cannot be turned off or removed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    /// Somebody writes it and tries it with `stewpot plugin dev`. It is gone when that ends.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub draft: bool,
}

/// The commit of a repository that a plugin was installed from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginOrigin {
    /// The address of the repository, as it was given.
    pub repository: String,
    /// The folder of the plugin in it, if it is not the top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// The tag, branch or commit that was asked for. Nothing: what others start from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// The whole ID of the commit.
    pub commit: String,
    /// When that was made, as it says itself, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed_at: Option<String>,
    /// No branch or tag there names the commit, so it can be from somebody's copy of the repository.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stray: bool,
    /// The catalogue that listed it, by its name in the user's settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogue: Option<String>,
    /// Where that catalogue is, such as `example.org/team/plugins`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogue_repository: Option<String>,
    /// The same as `stray`, about the commit of the catalogue.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub catalogue_stray: bool,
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
