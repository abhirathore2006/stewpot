//! Measuring agents on the user's own tasks (CLD-56). `docs/evaluation.md` says what a task is and what the numbers say.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{LeftOut, RunFigures, SessionId};

/// One condition on what an agent left behind: a command that exits with 0, or something about a file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationCheck {
    /// Command, run in the folder without network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// File that has to be there, below the folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The file has this text in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contains: Option<String>,
    /// The file is as it was at the start.
    #[serde(default)]
    pub unchanged: bool,
    /// The file is not there.
    #[serde(default)]
    pub absent: bool,
}

/// A task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationTask {
    /// Its name, which is that of its folder.
    pub name: String,
    /// What the agent is told.
    pub request: String,
    /// What is looked at afterwards, in words.
    pub checks: Vec<String>,
}

/// One way of working that is measured.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationVariant {
    /// Name in results.
    pub name: String,
    /// Its model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// `evaluation/start` parameters.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationStartParams {
    /// Folder with tasks, which the user has to trust. Without one, the tasks made with `evaluation/add_task`.
    #[serde(default)]
    pub folder: Option<String>,
    /// Only these tasks.
    #[serde(default)]
    pub tasks: Vec<String>,
    /// Compare these models. Without any, what the folder's `suite.toml` says, or else the usual model.
    #[serde(default)]
    pub models: Vec<String>,
    /// Attempts for each task and model, 1 to 100. Without it, 3.
    #[serde(default)]
    pub attempts: Option<u32>,
    /// Most to spend in all, in US dollars, where the price of a model is known. Without it, 5.
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
    /// Only say what would run, and what it may cost.
    #[serde(default)]
    pub preview: bool,
}

/// `evaluation/start` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationStartResult {
    /// ID of the measurement, for `evaluation/get`. Not for a preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// The tasks.
    pub tasks: Vec<EvaluationTask>,
    /// What is compared.
    pub variants: Vec<EvaluationVariant>,
    /// Attempts for each task and variant.
    pub attempts: u32,
    /// Runs of an agent in all.
    pub runs: u32,
    /// It begins nothing more at this many US dollars.
    pub max_cost_usd: f64,
    /// The most tokens, apart from calls that have begun.
    pub max_tokens: u64,
}

/// `evaluation/list` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationListParams {}

/// `evaluation/list` result.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationListResult {
    /// The tasks made with `evaluation/add_task`.
    pub tasks: Vec<EvaluationTask>,
    /// Measurements, newest first.
    pub runs: Vec<EvaluationInfo>,
    /// Why the tasks cannot be used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// A measurement.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationInfo {
    /// Its ID.
    pub run: String,
    /// When it began, RFC 3339.
    pub started: String,
    /// It goes on.
    pub running: bool,
    /// Every attempt was judged.
    pub complete: bool,
    /// Names of the tasks.
    pub tasks: Vec<String>,
    /// What is compared.
    pub variants: Vec<EvaluationVariant>,
    /// Attempts that are over.
    pub done: u32,
    /// Attempts in all.
    pub runs: u32,
    /// What went wrong with all of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Names a measurement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationRef {
    /// Its ID.
    pub run: String,
}

/// Middle, least and most.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationSpread {
    /// The middle one.
    pub median: f64,
    /// The least.
    pub min: f64,
    /// The most.
    pub max: f64,
}

/// The attempts of one variant summed up.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationSummary {
    /// The variant.
    pub variant: String,
    /// The task. Without one, all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// Attempts where every check held.
    pub passed: u32,
    /// Attempts that were judged.
    pub judged: u32,
    /// Attempts that say nothing, because the model or this computer failed.
    pub errors: u32,
    /// Attempts that were not finished or not begun.
    pub missing: u32,
    /// The least that the true pass rate is, with 95% confidence.
    pub rate_from: f64,
    /// The most that it is.
    pub rate_to: f64,
    /// Tokens of one attempt.
    pub tokens: EvaluationSpread,
    /// Seconds of one attempt.
    pub seconds: EvaluationSpread,
    /// US dollars of one attempt, when the price is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<EvaluationSpread>,
    /// Calls that needed a person and were refused.
    pub needed_person: u32,
}

/// What became of an attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EvaluationOutcome {
    /// Every check held.
    Passed,
    /// One did not.
    Failed,
    /// The model could not be reached, or this computer failed.
    Error,
    /// Stopped by the user.
    Interrupted,
    /// Not begun.
    NotRun,
}

/// How one check went.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationChecked {
    /// The check.
    pub name: String,
    /// Whether it holds.
    pub passed: bool,
    /// Why not.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

/// One attempt at one task.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationAttempt {
    /// Task.
    pub task: String,
    /// Variant.
    pub variant: String,
    /// Which attempt, from 1.
    pub attempt: u32,
    /// What became of it.
    pub outcome: EvaluationOutcome,
    /// Why the agent stopped, or what went wrong.
    pub reason: String,
    /// The checks.
    pub checks: Vec<EvaluationChecked>,
    /// What it took.
    pub figures: RunFigures,
}

/// `evaluation/get` result.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationResults {
    /// The measurement.
    pub info: EvaluationInfo,
    /// Tasks whose checks held before an agent did anything. To pass them says little.
    pub pass_untouched: Vec<String>,
    /// Each variant over all tasks, and then in each.
    pub summary: Vec<EvaluationSummary>,
    /// Every attempt that is over.
    pub attempts: Vec<EvaluationAttempt>,
}

/// `evaluation/add_task` parameters: a task from a recorded session.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationAddTaskParams {
    /// The session.
    pub session_id: SessionId,
    /// Name of the task: letters, digits, `-` and `_`. Without one, it is made from the request.
    #[serde(default)]
    pub name: Option<String>,
    /// What the agent is told. Without it, the first request of the session.
    #[serde(default)]
    pub request: Option<String>,
    /// What has to hold afterwards. Without it, what a preview suggests.
    #[serde(default)]
    pub checks: Option<Vec<EvaluationCheck>>,
    /// Only say what it would be, with checks that are suggested by the commands that worked in the session.
    #[serde(default)]
    pub preview: bool,
}

/// `evaluation/add_task` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationAddTaskResult {
    /// Name of the task.
    pub name: String,
    /// What the agent is told.
    pub request: String,
    /// Requests of the session after the first, which are not in the task.
    pub more_requests: u32,
    /// What has to hold afterwards.
    pub checks: Vec<EvaluationCheck>,
    /// Files that are not as they were then, or not in the task.
    pub left_out: Vec<LeftOut>,
}

/// `evaluation/delete` parameters: a measurement or a task made with `evaluation/add_task`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluationDeleteParams {
    /// A measurement that is over, with its logs.
    #[serde(default)]
    pub run: Option<String>,
    /// Name of a task.
    #[serde(default)]
    pub task: Option<String>,
}
