//! Panels of plugins (PLG-18): what the program of a plugin shows, as data that every client draws with its own parts.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::types::SessionId;

/// Where a panel is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PanelPlace {
    /// Beside the conversation of a session that has the plugin.
    #[default]
    Session,
    /// By itself, for all sessions.
    Page,
}

/// A panel that a plugin has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PanelInfo {
    /// The plugin. Show it with the panel, always.
    pub plugin: String,
    /// Its name in the plugin.
    pub name: String,
    /// Its title, for people. Show it as text.
    pub title: String,
    /// Where it is shown.
    pub place: PanelPlace,
    /// It has a page as well, which `panel/page` gives. A client that cannot keep a page away from everything else shows
    /// what `panel/show` gives.
    #[serde(default)]
    pub page: bool,
}

/// `panel/list` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PanelListParams {
    /// Those beside this session. Without it, those that are by themselves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

/// `panel/list` result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PanelListResult {
    /// The panels.
    pub panels: Vec<PanelInfo>,
}

/// `panel/show` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PanelShowParams {
    /// The plugin.
    pub plugin: String,
    /// The panel.
    pub name: String,
    /// The session it is beside. Needed for one with the place `session`, and only there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

/// `panel/page` result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PanelPageResult {
    /// The page, with scripts and styles in it. Show it only in a frame with an origin of its own and no network. It
    /// speaks as a view of MCP Apps does: `tools/call` is `panel/act`, and `structuredContent` is the `data` of what
    /// comes back.
    pub html: String,
}

/// `panel/act` parameters: a person pressed a button or sent a form.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PanelActParams {
    /// The plugin.
    pub plugin: String,
    /// The panel.
    pub name: String,
    /// The session it is beside.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// The `act` of the button or form.
    pub act: String,
    /// What was filled in, by the names of the fields. A switch is `true` or `false`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, String>,
}

/// What a panel shows now. All of it is text from a plugin: show it as text, and not as HTML or Markdown.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PanelView {
    /// From top to bottom.
    #[serde(default)]
    pub blocks: Vec<PanelBlock>,
    /// Ask again after so many seconds, while a person can see it. 5 at least. Without it, only when they ask.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub again_secs: Option<u32>,
    /// For the page of the panel, if it has one. Nothing else shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

/// What a text says besides its words. Never only by its colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PanelTone {
    /// Nothing more.
    #[default]
    Plain,
    /// Less important.
    Quiet,
    /// It went well.
    Good,
    /// Look at it.
    Warning,
    /// It went wrong.
    Bad,
}

/// A text with a tone.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PanelText {
    /// The words.
    pub text: String,
    /// What they say besides.
    #[serde(default)]
    pub tone: PanelTone,
}

/// Something in a list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PanelItem {
    /// The words.
    pub text: String,
    /// More about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// What they say besides.
    #[serde(default)]
    pub tone: PanelTone,
}

/// A part of a panel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PanelBlock {
    /// A heading.
    Heading {
        /// The words.
        text: String,
    },
    /// A paragraph. Line breaks count.
    Text {
        /// The words.
        text: String,
        /// What they say besides.
        #[serde(default)]
        tone: PanelTone,
    },
    /// Items below each other.
    List {
        /// The items.
        items: Vec<PanelItem>,
    },
    /// A table.
    Table {
        /// The heads of the columns.
        columns: Vec<String>,
        /// The rows, each with a cell for every column.
        rows: Vec<Vec<PanelText>>,
    },
    /// How far something is.
    Progress {
        /// What it is about.
        label: String,
        /// From 0 to 1.
        value: f64,
    },
    /// Buttons beside each other.
    Buttons {
        /// The buttons.
        buttons: Vec<PanelButton>,
    },
    /// Fields, and a button that sends them.
    Form {
        /// Given to `panel/act`.
        act: String,
        /// What the button says.
        label: String,
        /// The fields.
        fields: Vec<PanelField>,
    },
}

/// A button. It has either `act` or `command`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PanelButton {
    /// What it says.
    pub label: String,
    /// Given to `panel/act`, which tells the plugin and nobody else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act: Option<String>,
    /// Put this into the message box, such as `/acme.release 1.4`. It is one of the plugin's own commands, and a person
    /// sends it, never the client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Ask this before it is done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
}

/// What kind of field it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PanelFieldKind {
    /// A line of text. There is none for passwords: a plugin gets secrets as settings, and never sees them.
    #[default]
    Text,
    /// Several lines.
    Lines,
    /// On or off.
    Switch,
    /// One of the `options`.
    Choice,
}

/// A field of a form.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PanelField {
    /// Its name in the `values`.
    pub name: String,
    /// What it is for.
    pub label: String,
    /// What kind it is.
    #[serde(default)]
    pub kind: PanelFieldKind,
    /// What is in it.
    #[serde(default)]
    pub value: String,
    /// For a choice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}
