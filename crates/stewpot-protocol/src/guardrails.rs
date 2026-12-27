//! Guardrails: checks of what goes in and out of an agent (GRD-1 to GRD-5).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// When a guardrail looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GuardMoment {
    /// Text that asks something of the agent, before the model gets it.
    Request,
    /// A tool call, before it runs.
    Call,
    /// What a tool gave, before the model gets it.
    Result,
    /// What the model says, before it is stored and shown.
    Answer,
}

/// What a guardrail does when it finds something.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GuardAction {
    /// The text or the call goes no further.
    #[default]
    Refuse,
    /// A person decides.
    Ask,
    /// The found part is hidden. Where that cannot be done, it is refused.
    Hide,
    /// Only the log says so.
    Report,
}

/// One guardrail. It has one check: `words` and `pattern`, `sensitive`, `longer_than`, `ask` or `run`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GuardrailRule {
    /// Its name, for the log and for people: letters, digits, `-`, `_` and `.`.
    pub name: String,
    /// When it looks.
    pub at: Vec<GuardMoment>,
    /// For calls and results: which tools, as names with `*`. `@outside` is every tool that reaches
    /// out of this computer. Every tool when absent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// Words or phrases, found in any letter case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<String>,
    /// A regular expression, in the syntax of Rust's `regex`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// Kinds or forms of sensitive information, named as in `[masking.kinds]`. What masking hid
    /// before is not in the text any more.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sensitive: Vec<String>,
    /// More characters than this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longer_than: Option<u64>,
    /// A question about the text, in plain words, that a model answers with yes or no. Yes counts as found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<String>,
    /// A program, started by the shell, that gets JSON on standard input. It ends with 0 when all
    /// is well and with 2 when it found something. Only in configuration files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// How long the model or the program may take, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// What happens then.
    #[serde(default)]
    pub then: GuardAction,
}

/// `[guardrails]` in `config.toml`, and `guardrails` in `session/create`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GuardrailsSpec {
    /// Ready-made sets.
    #[serde(default, rename = "use", skip_serializing_if = "Vec::is_empty")]
    pub sets: Vec<String>,
    /// The model that answers questions, as `provider/model`. Without one it is the reviewer's, or
    /// the session's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Most tokens for questions in one session; 200000 when nobody says. When they are used up,
    /// questions fail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Most cost for questions in one session, in USD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_usd: Option<f64>,
    /// The guardrails.
    #[serde(default, rename = "rule", skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<GuardrailRule>,
}

/// What a guardrail decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GuardOutcome {
    /// It found nothing.
    Passed,
    /// It found something, and only says so.
    Reported,
    /// The found part was hidden.
    Hidden,
    /// A person is asked.
    Asked,
    /// It refused.
    Refused,
    /// It could not check, which counts as refusing unless it only reports.
    Failed,
    /// Only when guardrails are tried: a question or a program, which would cost or run something.
    NotTried,
}

/// The decision of one guardrail.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardResult {
    /// The guardrail.
    pub name: String,
    /// Whose it is: `administrator`, `user`, `project` or `session`.
    pub from: String,
    /// The decision.
    pub outcome: GuardOutcome,
    /// Why, without what was found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// A guardrail that holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardInfo {
    /// Whose it is.
    pub from: String,
    /// The guardrail.
    pub rule: GuardrailRule,
}

/// What guardrails would decide at one place of a text or a session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GuardTried {
    /// The event, for a session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// The moment.
    pub at: GuardMoment,
    /// The tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// The decisions.
    pub results: Vec<GuardResult>,
    /// The text as it would go on, when a part of it is hidden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}
