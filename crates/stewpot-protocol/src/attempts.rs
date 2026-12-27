//! Several attempts at one task, side by side (ATM-1 to ATM-8). Each is a session in its own copy of the
//! project. What they did is brought back and thrown away with the methods for copies.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::attachments::AttachmentInput;
use crate::checks::CheckResult;
use crate::methods::{RunFigures, SessionCreateParams};
use crate::types::{Budgets, LeftOut, SessionId, SessionInfo};
use crate::RewindAction;

/// Most attempts at one task, and most that work at the same time.
pub const MAX_ATTEMPTS: usize = 6;

/// `attempt/start` parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttemptStartParams {
    /// What all of them have in common, as for `session/create`. It cannot have a name, an agent, a model
    /// or an idempotency key, and each attempt gets its own copy.
    pub session: SessionCreateParams,
    /// The task.
    pub text: String,
    /// Pictures and PDFs that belong to it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentInput>,
    /// Two to six attempts. The same model can be there more than once.
    pub attempts: Vec<AttemptSpec>,
}

/// Who makes one attempt.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttemptSpec {
    /// Model as `provider/model`, or `external/NAME` for an external agent.
    pub model: String,
    /// Limits of this attempt. What is left out comes from `session`, which holds for each and not for
    /// all together.
    #[serde(default)]
    pub budgets: Budgets,
}

/// Which attempt at a task a session is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptRef {
    /// ID that all attempts at the task share.
    pub attempts_id: String,
    /// Which one, from 1.
    pub nth: u32,
    /// How many were started.
    pub count: u32,
}

/// `attempt/list` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptListParams {
    /// Only tasks in this folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// `attempt/list` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptListResult {
    /// Tasks with several attempts, newest first, at most 200. Without what the attempts did.
    pub tasks: Vec<AttemptsInfo>,
}

/// `attempt/get` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptGetParams {
    /// ID of the attempts.
    pub attempts_id: String,
}

/// The attempts at one task.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptsInfo {
    /// Their ID.
    pub attempts_id: String,
    /// The project.
    pub workspace: String,
    /// The task: whole in `attempt/get`, its first line in `attempt/list`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// When they were started, RFC 3339.
    pub created_at: String,
    /// How many were started. Those that are not listed were deleted, or this client may not see them.
    pub count: u32,
    /// The attempts, in the order they were asked for.
    pub attempts: Vec<AttemptInfo>,
}

/// One attempt.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptInfo {
    /// Which one, from 1.
    pub nth: u32,
    /// Model or external agent it was started with.
    pub model: String,
    /// Its session.
    pub session: SessionInfo,
    /// Why it never began, when the others did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// What it did so far. Only in `attempt/get`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<AttemptResult>,
}

/// What an attempt did so far.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptResult {
    /// How its last turn ended, such as `end_turn`, `budget` or `error`. Absent while it works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<String>,
    /// Time, tokens, calls and the last answer. The time of a turn that still runs counts too.
    pub figures: RunFigures,
    /// Calls of models whose price is not known, so that the cost is more than it says.
    pub unpriced: u32,
    /// How the project's checks ended when it was last done, with the end of what they printed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<CheckResult>,
    /// Why nothing was checked, or what was left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_checked: Option<String>,
    /// Files it changed that decide about the checks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub check_definitions: Vec<String>,
    /// Files it changed since the start.
    pub changed: u64,
    /// The first 200 of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<AttemptFile>,
    /// It made commits. They stay in its copy.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub commits: bool,
    /// Files of it that were brought back into the project.
    pub brought_back: u64,
    /// Why nobody can tell what it changed, such as that its copy was thrown away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_problem: Option<String>,
}

/// A file that differs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptFile {
    /// The file, relative to the folder.
    pub path: String,
    /// What happened to it.
    pub action: RewindAction,
    /// Lines added. Absent for what is no text, and when there is too much to count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<u32>,
    /// Lines removed, likewise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<u32>,
    /// The difference as a unified diff, or what kind of change it is. Only for files that were asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
}

/// `attempt/diff` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AttemptDiffParams {
    /// ID of the attempts.
    pub attempts_id: String,
    /// The session of the attempt to look at.
    pub session_id: SessionId,
    /// The session of another attempt to compare it with. Absent: with how both started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub against: Option<SessionId>,
    /// Files whose difference is wanted, at most 200. Empty: which files differ, without differences.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

/// `attempt/diff` result: from the start, or from the attempt in `against`, to the attempt in `session_id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptDiffResult {
    /// Files that differ, at most 1000.
    pub files: Vec<AttemptFile>,
    /// How many more there are.
    pub more: u64,
    /// What is not covered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<LeftOut>,
}
