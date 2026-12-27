//! Review: the changes of a session, and comments on them (REV-1 to REV-5).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::types::{LeftOut, SessionId};
use crate::RewindAction;

/// `review/get` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewParams {
    /// Session.
    pub session_id: SessionId,
    /// Only these files, relative to the folder. Empty means all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

/// `review/get` result: everything a session changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewResult {
    /// The folder the files are in: the project, or the session's own copy of it.
    pub folder: String,
    /// The copy, when the session works in one. The difference is then from the project as it is
    /// now. Otherwise it is from before the session's first change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_id: Option<String>,
    /// Files that differ, by name.
    pub files: Vec<ReviewFile>,
    /// What cannot be shown, and why. The session may have changed it.
    #[serde(default)]
    pub left_out: Vec<LeftOut>,
    /// Comments that were not sent yet, oldest first.
    #[serde(default)]
    pub comments: Vec<ReviewComment>,
}

/// One file in a review.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewFile {
    /// The file, relative to the folder.
    pub path: String,
    /// What the session did: create, replace or remove it.
    pub action: RewindAction,
    /// Why the difference may not be this session's alone, such as that somebody else changed the
    /// file too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// A unified diff, or what kind of change it is when there is no text to show.
    pub diff: String,
    /// Values are hidden in the diff.
    #[serde(default)]
    pub hidden: bool,
    /// Names the file as it is shown here, before and after. Send it back with a comment.
    pub state: String,
}

/// Which text a line number is about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewSide {
    /// The file before the change.
    Old,
    /// The file after it.
    #[default]
    New,
}

/// A comment that was not sent yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewComment {
    /// Comment ID.
    pub comment_id: String,
    /// The file, relative to the folder.
    pub path: String,
    /// Which text the line is in.
    #[serde(default)]
    pub side: ReviewSide,
    /// The line, from 1. Absent for a comment on the file as a whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// What the line said then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    /// What the user wrote.
    pub text: String,
    /// The file is no longer as it was when this was written, so the line may be another one.
    #[serde(default)]
    pub outdated: bool,
}

/// `review/comment` parameters: add a comment, or change the words of one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewCommentParams {
    /// Session.
    pub session_id: SessionId,
    /// The comment to change. Its place stays, and only `text` counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_id: Option<String>,
    /// For a new one: the file, relative to the folder.
    #[serde(default)]
    pub path: String,
    /// Which text the line is in.
    #[serde(default)]
    pub side: ReviewSide,
    /// The line, from 1. Without it, the comment is on the file as a whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// `state` of the file that the user saw. When it is another by now, the call fails with
    /// `conflict`.
    #[serde(default)]
    pub state: String,
    /// What the user wrote.
    pub text: String,
}

/// `review/uncomment` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewUncommentParams {
    /// Session.
    pub session_id: SessionId,
    /// Comment to remove.
    pub comment_id: String,
}

/// `review/send` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewSendParams {
    /// Session.
    pub session_id: SessionId,
    /// Words of the user that go before the comments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// `review/send` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewSendResult {
    /// The comments that were sent. Those marked `outdated` went with a note that their line is
    /// from before the file changed.
    pub sent: Vec<ReviewComment>,
}
