//! What is hidden of sensitive information, and where (MSK-3 to MSK-6).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What happens to something sensitive. The later ones are stricter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MaskAction {
    /// It is not looked for.
    #[default]
    Off,
    /// It stays, and is counted.
    Report,
    /// A stand-in takes its place: the same one for the same value, from which only this computer
    /// can tell the value.
    StandIn,
    /// A mark with the name of its form takes its place.
    Hide,
    /// The text it is in is withheld, a request with it is refused, and so is a call that would
    /// send it out.
    Refuse,
}

/// Where that holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MaskPlace {
    /// What a model provider gets.
    Model,
    /// What is stored in the session and shown to clients. A model reads the session, so this
    /// holds for the provider too.
    Stored,
    /// What telemetry gets.
    Telemetry,
    /// What a call gives to MCP servers, tools of clients and tools that reach the network.
    Outside,
}

/// The action for one kind or form.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum MaskRule {
    /// The action, in the places the whole part names.
    Action(MaskAction),
    /// The action, in places of its own.
    In(MaskIn),
}

/// An action in places of its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MaskIn {
    /// The action.
    pub action: MaskAction,
    /// Where.
    #[serde(rename = "where")]
    pub places: Vec<MaskPlace>,
}

/// Something of the user's own to look for. It is looked for in each line by itself.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MaskPattern {
    /// Name, shown in marks: letters, digits, `-` and `_`.
    pub name: String,
    /// A regular expression, in the syntax of Rust's `regex`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// Words or phrases, found in any letter case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<String>,
    /// The action; `hide` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<MaskAction>,
    /// Where, when not in the places the whole part names.
    #[serde(default, rename = "where", skip_serializing_if = "Option::is_none")]
    pub places: Option<Vec<MaskPlace>>,
}

/// `[masking]` in `config.toml`, and `masking` in `session/create`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MaskingSpec {
    /// Where it holds; everywhere when absent.
    #[serde(default, rename = "where", skip_serializing_if = "Option::is_none")]
    pub places: Option<Vec<MaskPlace>>,
    /// The action for each kind (`credentials`, `email`, `phone`, `card`, `bank_account`,
    /// `national_id`) or for one form, such as `jwt`. The rule for a form goes before that for its kind.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub kinds: BTreeMap<String, MaskRule>,
    /// The user's own patterns and words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patterns: Vec<MaskPattern>,
}

/// How often one form was found. Never what was found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MaskCount {
    /// The form, or the name of a pattern of the user's own.
    pub form: String,
    /// Its kind; `own` for a pattern of the user's own.
    pub kind: String,
    /// What was done, the strictest over all places.
    pub action: MaskAction,
    /// How often.
    pub count: u32,
}

/// What holds for one form.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MaskEffective {
    /// The form, or the name of a pattern of the user's own.
    pub form: String,
    /// Its kind.
    pub kind: String,
    /// What a model provider gets.
    pub model: MaskAction,
    /// What is stored and shown.
    pub stored: MaskAction,
    /// What telemetry gets.
    pub telemetry: MaskAction,
    /// What calls give to the outside.
    pub outside: MaskAction,
}
