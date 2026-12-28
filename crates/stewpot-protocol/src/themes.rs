//! Themes: colours as data (PLG-12).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Whether a theme is light or dark.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThemeBase {
    /// Dark text on light.
    #[default]
    Light,
    /// Light text on dark.
    Dark,
}

/// Who made a theme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThemeFrom {
    /// It is part of Stewpot.
    #[default]
    BuiltIn,
    /// A file in the user's own `themes` folder.
    User,
    /// A plugin, which `plugin` names.
    Plugin,
}

/// Which colours a person can tell apart, by the names of the setting. It counts more than any theme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeVision {
    /// All of them.
    #[default]
    Default,
    /// Red and green look alike.
    RedGreen,
    /// Blue and yellow look alike.
    BlueYellow,
    /// None.
    Monochrome,
}

/// A theme, without its colours.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThemeInfo {
    /// What it is chosen by, such as `dark`, `dusk` or `acme.dusk` for one of a plugin.
    pub id: String,
    /// Its name, for people. Show it as text.
    pub name: String,
    /// Light or dark. What the theme leaves out comes from the built-in theme of this kind.
    pub base: ThemeBase,
    /// Its text has a contrast of 7:1 or more. When a person asks for more contrast, one without this must not be shown.
    #[serde(default)]
    pub high_contrast: bool,
    /// Who made it.
    pub from: ThemeFrom,
    /// The plugin it comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    /// With which settings for colour vision it can be read. With any other, show the built-in theme of its kind.
    pub visions: Vec<ThemeVision>,
}

/// A file that is no theme that can be used.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThemeRefused {
    /// Its name, without its folder.
    pub file: String,
    /// What is wrong with it.
    pub why: String,
}

/// `theme/list` result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThemeListResult {
    /// The built-in ones first, then the others by their IDs.
    pub themes: Vec<ThemeInfo>,
    /// Files that were left out, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<ThemeRefused>,
}

/// `theme/get` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThemeGetParams {
    /// The ID from `theme/list`.
    pub id: String,
}

/// `theme/get` result. Every colour is `#rrggbb`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThemeGetResult {
    /// What it is.
    pub theme: ThemeInfo,
    /// The colour of every role, such as `text` or `accent`, also of those the theme leaves to its base.
    pub colors: BTreeMap<String, String>,
    /// For the web app: what differs from the built-in theme of its kind, by the names of its style sheet.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub page: BTreeMap<String, String>,
    /// The same for states, changes and code. These count only for who sees all colours: with another setting the
    /// built-in ones do.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub page_states: BTreeMap<String, String>,
}
