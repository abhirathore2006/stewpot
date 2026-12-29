//! What Stewpot and the program of a plugin say to each other (PLG-15).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::types::SessionId;

/// A kind of part that a program serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProgramPart {
    /// A command. The input has the `text` typed after it, and so has the output, with what the agent is to read.
    Command,
    /// A tool. The input has the `call_id` and, as `input`, what fits its schema. The output has the `text` for the
    /// model, and `is_error` if it did not work.
    Tool,
    /// A hook. The input is that of a hook, and the output what a hook prints as JSON.
    Hook,
    /// A guardrail. The input has the `text`, when it is looked `at`, and the `tool` and its `input` for a call. The
    /// output says with `found` whether there is something, and `why`.
    Guardrail,
    /// A way to be notified. The input is the notification, with the `url` of its page in the web app, and the output
    /// does not matter: any answer without an error says that it got there.
    Channel,
    /// Speech to text. The input has the recording as `data` in base64, its `media_type`, and the `language` if it is
    /// known. The output has the `text`.
    Speech,
    /// A model. The input is the request: `model`, `system`, `messages`, `tools`, `max_tokens`, `temperature` and
    /// `thinking_budget`. What comes piece by piece goes to `program/stream`. The output has the whole `message`, its
    /// `stop_reason` and the `usage`.
    Provider,
    /// Memory. The input has the `op`: `list` and `search` give the `entries` of `spaces`, `write` keeps an `entry`,
    /// and `delete`, `undo` and `erase` say with `done` whether the one with the `id` in the `space` was there. An
    /// entry has `space`, `id`, `text`, `origin` and `created_at`, and `expires_at` if it is
    /// over then: it comes back as it was, and the program deletes it when its time is over.
    Memory,
    /// Telemetry. The input has the `signal` (`traces`, `metrics` or `logs`) and, as `body`, a request of OTLP in its JSON
    /// form. Any answer without an error says that it got there; one with `retry` has it sent again.
    Telemetry,
    /// A panel. The input has, if a person did something there, the `act` and the `values`, and is empty otherwise. The
    /// output is what it shows now.
    Panel,
    /// Who judges calls in auto mode, from a connected program only. The input has the `user_requests`, the
    /// `proposed_action` (`tool`, `input`, `summary`, `effect`), the `declared_capabilities` and the `working_directory`,
    /// and if there are any `user_guidance`, `acting_subagent` and `untrusted_context`. The output has the `verdict`, which
    /// is `allow`, `reject` or `escalate`, and the `reason`.
    Reviewer,
    /// Who sums up a conversation that has become long, from a connected program only. The input has the `system` prompt,
    /// the `messages`, and as `instructions` what the summary has to keep. The output has the `summary`.
    Summary,
}

/// A part that a connected program serves.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ServedPart {
    /// `provider`, `memory`, `reviewer` or `summary`.
    pub part: ProgramPart,
    /// Its name: up to 64 letters, digits, `-` and `_`.
    pub name: String,
    /// For a provider: models to show in lists. Others are asked for all the same.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// For a provider: its models take pictures.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pictures: bool,
    /// For a provider: its models take PDFs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pdfs: bool,
}

/// `program/serve` parameters (SDK-8). A session gets a part by its name: the model `client.NAME/MODEL`, or `memory`, `reviewer`
/// and `summarizer` of `session/create`. It is there for sessions of the same user, for as long as the connection lasts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProgramServeParams {
    /// All that this client serves from now on.
    pub parts: Vec<ServedPart>,
}

/// Parameters of the notification `program.asked`, which goes to the program that serves the part and to nobody else.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProgramAsked {
    /// For the answer.
    pub id: String,
    /// The kind of part.
    pub part: ProgramPart,
    /// Its name in the manifest, or in `program/serve`.
    pub name: String,
    /// The session it is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// Which of the plugin's own flags are on in that session, by the names they have in the manifest.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub flags: BTreeMap<String, bool>,
    /// What it is asked.
    pub input: Value,
}

/// `program/answer` parameters. Each question takes one answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProgramAnswerParams {
    /// ID of the question.
    pub id: String,
    /// The answer.
    #[serde(default)]
    pub output: Value,
    /// Why there is none, for people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Trying again may help. Counts for a model.
    #[serde(default)]
    pub retry: bool,
}

/// `program/notify` parameters: something the user should know.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProgramNotifyParams {
    /// One line. The name of the plugin is put before it.
    pub message: String,
    /// A session it is about, which the program may read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

/// `program/stream` parameters: a piece of a model's answer, before all of it is there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProgramStreamParams {
    /// ID of the question.
    pub id: String,
    /// Text of the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Text of its reasoning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
}

/// Parameters of the notification `program.dropped`: nobody waits for an answer any more, so the work can end.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProgramDropped {
    /// ID of the question.
    pub id: String,
}
