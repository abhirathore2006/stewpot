//! What the program of a command hook gets on stdin and may print (HOOK-6).
//!
//! [`HookInput`] and [`HookOutput`] are for the events Claude Code and Codex share, with the names those two use.
//! [`OwnHookInput`] and [`OwnHookOutput`] are for Stewpot's own events. The core writes and reads hooks with these
//! types. Hooks of an Agent Plugins plugin follow that specification, which has schemas of its own, and hooks that
//! are functions of a program with an SDK are `hook/register` and the `hook.requested` event.

use std::borrow::Cow;

use schemars::{generate::SchemaGenerator, JsonSchema, Schema};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::{NotificationType, SessionId};

/// Something a hook's answer has under a known name: what belongs there, or anything else. A wrong value in a
/// field that does not count for an event is no mistake, so reading it does not fail here.
#[derive(Clone, Debug, PartialEq)]
pub enum Given<T> {
    /// What belongs there.
    Right(T),
    /// Something else.
    Other(Value),
}

impl<T> Given<T> {
    /// The value, when it is one that belongs there.
    pub fn right(&self) -> Option<&T> {
        match self {
            Given::Right(t) => Some(t),
            Given::Other(_) => None,
        }
    }
}

impl<T> From<T> for Given<T> {
    fn from(t: T) -> Self {
        Given::Right(t)
    }
}

impl<T: Serialize> Serialize for Given<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Given::Right(t) => t.serialize(s),
            Given::Other(v) => v.serialize(s),
        }
    }
}

impl<'de, T: DeserializeOwned + Serialize> Deserialize<'de> for Given<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        // Serde also reads a struct from a list, and a name from an object. Neither is meant here.
        let same = |t: &T| serde_json::to_value(t).is_ok_and(|w| std::mem::discriminant(&w) == std::mem::discriminant(&v));
        Ok(match T::deserialize(&v) {
            Ok(t) if same(&t) => Given::Right(t),
            _ => Given::Other(v),
        })
    }
}

/// The schema says what belongs there.
impl<T: JsonSchema> JsonSchema for Given<T> {
    fn inline_schema() -> bool {
        T::inline_schema()
    }
    fn schema_name() -> Cow<'static, str> {
        T::schema_name()
    }
    fn schema_id() -> Cow<'static, str> {
        T::schema_id()
    }
    fn json_schema(g: &mut SchemaGenerator) -> Schema {
        T::json_schema(g)
    }
}

// ------------------------------------------------------------------ the shared events

/// What a hook of the events shared with Claude Code and Codex gets on stdin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HookInput {
    /// Session. For a subagent, the one at the top.
    pub session_id: SessionId,
    /// Always `null`: Stewpot's log has a form of its own, which no script written for another tool can read.
    pub transcript_path: Option<String>,
    /// The project folder.
    pub cwd: String,
    /// The mode the session works in.
    pub permission_mode: HookPermissionMode,
    /// The session's model.
    pub model: String,
    /// The session's folder for temporary files.
    pub scratchpad_dir: String,
    /// The turn, when it belongs to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// The subagent's own session, when it is about one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<SessionId>,
    /// The subagent's name, when it is about one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    /// What happened.
    #[serde(flatten)]
    pub event: HookEvent,
}

/// The mode of a session, by the names of Claude Code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum HookPermissionMode {
    /// Plan mode.
    #[serde(rename = "plan")]
    Plan,
    /// Manual mode.
    #[serde(rename = "default")]
    Default,
    /// Auto mode.
    #[serde(rename = "auto")]
    Auto,
    /// Dangerous mode.
    #[serde(rename = "bypassPermissions")]
    BypassPermissions,
}

/// Why a session starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookSessionSource {
    /// It is new.
    Startup,
    /// It was opened again.
    Resume,
    /// It is a fork of another one.
    Fork,
    /// Its conversation was summed up. Only for the shared events.
    Compact,
}

impl HookSessionSource {
    /// Its name in the input, which is also what a matcher looks at.
    pub fn as_str(self) -> &'static str {
        match self {
            HookSessionSource::Startup => "startup",
            HookSessionSource::Resume => "resume",
            HookSessionSource::Fork => "fork",
            HookSessionSource::Compact => "compact",
        }
    }
}

/// A file that came with a message, as hooks see it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HookAttachment {
    /// Its name.
    pub name: String,
    /// What the content is, such as `image/png`.
    pub media_type: String,
    /// Bytes.
    pub size: u64,
}

/// A shared event and its fields.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "hook_event_name")]
pub enum HookEvent {
    /// Before a tool call is checked.
    PreToolUse {
        /// The tool, by its shared name.
        tool_name: String,
        /// Its input, with the shared names of the fields.
        tool_input: Value,
        /// The call.
        tool_use_id: String,
    },
    /// Before the user is asked about a call.
    PermissionRequest {
        /// The tool, by its shared name.
        tool_name: String,
        /// Its input, with the shared names of the fields.
        tool_input: Value,
    },
    /// After a call ran, also when it failed.
    PostToolUse {
        /// The tool, by its shared name.
        tool_name: String,
        /// Its input, with the shared names of the fields.
        tool_input: Value,
        /// The call.
        tool_use_id: String,
        /// What it gave: an object for some tools, text for the others.
        tool_response: Value,
        /// How long it ran.
        duration_ms: u64,
    },
    /// A user or a client sent something.
    UserPromptSubmit {
        /// The text.
        prompt: String,
        /// The files that came with it. Absent when there are none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<HookAttachment>,
    },
    /// The agent has finished answering.
    Stop {
        /// Whether a hook had it go on before, in this turn.
        stop_hook_active: bool,
        /// The answer.
        last_assistant_message: String,
    },
    /// Before the first turn of a subagent.
    SubagentStart {},
    /// A subagent has finished answering.
    SubagentStop {
        /// Whether a hook had it go on before, in this turn.
        stop_hook_active: bool,
        /// The answer.
        last_assistant_message: String,
        /// Always `null`, like `transcript_path`.
        agent_transcript_path: Option<String>,
    },
    /// Before the first turn after a start, and after the conversation was summed up.
    SessionStart {
        /// Why it starts.
        source: HookSessionSource,
    },
    /// A session is closed.
    SessionEnd {
        /// Always `other`.
        reason: String,
    },
    /// Before the conversation is summed up.
    PreCompact {
        /// Always `auto`.
        trigger: String,
        /// Always `null`.
        custom_instructions: Option<String>,
    },
    /// After the conversation was summed up.
    PostCompact {
        /// Always `auto`.
        trigger: String,
        /// The summary.
        compact_summary: String,
    },
    /// A user or a client stopped a turn.
    Interrupt {
        /// Always `user`.
        source: String,
        /// Always `stop`.
        reason: String,
    },
    /// The user is notified of something.
    Notification {
        /// What the notification says.
        message: String,
        /// What it is about.
        notification_type: NotificationType,
    },
}

impl HookEvent {
    /// Its name, as in `hook_event_name` and in a config file.
    pub fn name(&self) -> &'static str {
        match self {
            HookEvent::PreToolUse { .. } => "PreToolUse",
            HookEvent::PermissionRequest { .. } => "PermissionRequest",
            HookEvent::PostToolUse { .. } => "PostToolUse",
            HookEvent::UserPromptSubmit { .. } => "UserPromptSubmit",
            HookEvent::Stop { .. } => "Stop",
            HookEvent::SubagentStart {} => "SubagentStart",
            HookEvent::SubagentStop { .. } => "SubagentStop",
            HookEvent::SessionStart { .. } => "SessionStart",
            HookEvent::SessionEnd { .. } => "SessionEnd",
            HookEvent::PreCompact { .. } => "PreCompact",
            HookEvent::PostCompact { .. } => "PostCompact",
            HookEvent::Interrupt { .. } => "Interrupt",
            HookEvent::Notification { .. } => "Notification",
        }
    }
}

/// What a hook of the shared events may print, as one JSON object. Every field may be absent, and unknown ones are
/// passed over. A hook can refuse, have the user asked or add context; it can never allow.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", default)]
pub struct HookOutput {
    /// `false` ends the turn, or for `PreCompact` refuses the summary.
    #[serde(rename = "continue", skip_serializing_if = "Option::is_none")]
    pub go_on: Option<Given<bool>>,
    /// Why it ends.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<Given<String>>,
    /// For the user, not for the model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_message: Option<Given<String>>,
    /// Whether to block what happens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<Given<HookBlock>>,
    /// Why it blocks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<Given<String>>,
    /// What only some events have.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hook_specific_output: Option<Given<HookSpecificOutput>>,
}

/// The `decision` of a hook of `PreToolUse`, `PostToolUse`, `UserPromptSubmit`, `Stop`, `SubagentStop` or `PreCompact`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookBlock {
    /// Refuse it. After `Stop` and `SubagentStop` the agent goes on instead.
    Block,
    /// No opinion.
    Approve,
}

/// The part of a hook's answer that depends on the event.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", default)]
pub struct HookSpecificOutput {
    /// The event it is for. When it is there, it has to be the one the hook runs for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hook_event_name: Option<Given<String>>,
    /// Text for the model, labelled as from a hook.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<Given<String>>,
    /// `PreToolUse`: what it says to the call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_decision: Option<Given<HookPermissionDecision>>,
    /// `PreToolUse`: why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_decision_reason: Option<Given<String>>,
    /// `PreToolUse`: the whole input the tool should get instead. It is checked like the first one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_input: Option<Given<Map<String, Value>>>,
    /// `PermissionRequest`: the answer to the request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<Given<HookPermissionAnswer>>,
    /// Not supported. It is read to say so, and is not in the schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub updated_tool_output: Option<Value>,
    /// Not supported, like `updatedToolOutput`.
    #[serde(rename = "updatedMCPToolOutput", skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub updated_mcp_tool_output: Option<Value>,
}

/// What a `PreToolUse` hook says to a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookPermissionDecision {
    /// No opinion: the policy decides as it would without the hook.
    Allow,
    /// Refuse the call.
    Deny,
    /// The user decides, even if a rule allows the call.
    Ask,
    /// The same as `ask`.
    Defer,
}

/// What a `PermissionRequest` hook answers.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", default)]
pub struct HookPermissionAnswer {
    /// What it says to the request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behavior: Option<Given<HookBehavior>>,
    /// With `deny`: why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<Given<String>>,
    /// With `deny`: whether the turn ends too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interrupt: Option<Given<bool>>,
    /// Not supported: the call is refused. It is read to say so, and is not in the schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub updated_input: Option<Value>,
}

/// What a `PermissionRequest` hook says to the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookBehavior {
    /// No opinion: the user is asked.
    Allow,
    /// Refuse the call without asking.
    Deny,
}

// ------------------------------------------------------------------ Stewpot's own events

/// What a hook of Stewpot's own events gets on stdin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OwnHookInput {
    /// Session.
    pub session_id: SessionId,
    /// What happened.
    #[serde(flatten)]
    pub event: OwnHookEvent,
}

/// One of Stewpot's own events and its fields.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum OwnHookEvent {
    /// Before the first turn after a start.
    SessionStart {
        /// Why it starts.
        source: HookSessionSource,
    },
    /// A session is closed.
    SessionEnd {},
    /// Something was sent to the agent.
    UserPrompt {
        /// The text.
        prompt: String,
        /// The files that came with it. Absent when there are none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<HookAttachment>,
    },
    /// Before the model is asked.
    PreModel {},
    /// The model answered.
    PostModel {
        /// The text of the answer.
        text: String,
    },
    /// Before a tool call is checked.
    PreTool {
        /// The tool, by Stewpot's name.
        tool: String,
        /// Its input.
        input: Value,
        /// What the call does, in a line.
        summary: String,
    },
    /// After a tool call.
    PostTool {
        /// The tool, by Stewpot's name.
        tool: String,
        /// Its input.
        input: Value,
    },
    /// Before the conversation is summed up.
    PreCompact {},
    /// Before the first turn of a subagent.
    SubagentStart {
        /// Its name.
        agent: String,
    },
    /// A subagent has finished answering.
    SubagentStop {
        /// Its name.
        agent: String,
    },
    /// A turn ended.
    Stop {
        /// Why, such as `end_turn` or `interrupted`.
        reason: String,
    },
    /// A background task started or ended.
    TaskUpdated {
        /// The task.
        task: crate::TaskInfo,
    },
    /// A message or an event from outside came in.
    MessageReceived {
        /// Who sent it.
        from: String,
        /// The text. The user did not write it.
        text: String,
    },
}

impl OwnHookEvent {
    /// Its name, as in `event` and in a config file.
    pub fn name(&self) -> &'static str {
        match self {
            OwnHookEvent::SessionStart { .. } => "session_start",
            OwnHookEvent::SessionEnd {} => "session_end",
            OwnHookEvent::UserPrompt { .. } => "user_prompt",
            OwnHookEvent::PreModel {} => "pre_model",
            OwnHookEvent::PostModel { .. } => "post_model",
            OwnHookEvent::PreTool { .. } => "pre_tool",
            OwnHookEvent::PostTool { .. } => "post_tool",
            OwnHookEvent::PreCompact {} => "pre_compact",
            OwnHookEvent::SubagentStart { .. } => "subagent_start",
            OwnHookEvent::SubagentStop { .. } => "subagent_stop",
            OwnHookEvent::Stop { .. } => "stop",
            OwnHookEvent::TaskUpdated { .. } => "task_updated",
            OwnHookEvent::MessageReceived { .. } => "message_received",
        }
    }

    /// The tool a matcher looks at.
    pub fn tool(&self) -> Option<&str> {
        match self {
            OwnHookEvent::PreTool { tool, .. } | OwnHookEvent::PostTool { tool, .. } => Some(tool),
            _ => None,
        }
    }
}

/// What a hook of Stewpot's own events may print, as one JSON object. Every field may be absent, and unknown ones
/// are passed over.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct OwnHookOutput {
    /// What it says. Nothing means `continue`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<Given<OwnHookDecision>>,
    /// Why it rejects.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<Given<String>>,
    /// Text for the model, labelled as from a hook.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_context: Option<Given<String>>,
}

/// The `decision` of a hook of Stewpot's own events. Unlike a hook of an SDK, it cannot have the user asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OwnHookDecision {
    /// Refuse it. `block` and `deny` are read as this too.
    #[serde(alias = "block", alias = "deny")]
    Reject,
    /// No opinion. `approve` and `allow` are read as this too.
    #[serde(alias = "approve", alias = "allow")]
    Continue,
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::json;

    use super::*;

    /// Every event of a kind of input in the schema, by its name there.
    fn listed(input: &str, tag: &str) -> BTreeSet<String> {
        let d = crate::schema::document();
        d["$defs"][input]["oneOf"].as_array().unwrap().iter().map(|v| v["properties"][tag]["const"].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn events_have_the_names_of_the_schema() {
        let (tool_name, tool_input, tool_use_id) = (String::new(), json!({}), String::new());
        let (trigger, reason, last_assistant_message) = (String::new(), String::new(), String::new());
        let shared = [
            HookEvent::PreToolUse { tool_name: tool_name.clone(), tool_input: tool_input.clone(), tool_use_id: tool_use_id.clone() },
            HookEvent::PermissionRequest { tool_name: tool_name.clone(), tool_input: tool_input.clone() },
            HookEvent::PostToolUse { tool_name, tool_input, tool_use_id, tool_response: json!(""), duration_ms: 0 },
            HookEvent::UserPromptSubmit { prompt: String::new(), attachments: vec![] },
            HookEvent::Stop { stop_hook_active: false, last_assistant_message: last_assistant_message.clone() },
            HookEvent::SubagentStart {},
            HookEvent::SubagentStop { stop_hook_active: false, last_assistant_message, agent_transcript_path: None },
            HookEvent::SessionStart { source: HookSessionSource::Startup },
            HookEvent::SessionEnd { reason: reason.clone() },
            HookEvent::PreCompact { trigger: trigger.clone(), custom_instructions: None },
            HookEvent::PostCompact { trigger, compact_summary: String::new() },
            HookEvent::Interrupt { source: String::new(), reason: reason.clone() },
            HookEvent::Notification { message: String::new(), notification_type: NotificationType::Test },
        ];
        assert!(shared.iter().all(|e| json!(e)["hook_event_name"] == e.name()));
        assert_eq!(shared.iter().map(|e| e.name().to_string()).collect::<BTreeSet<_>>(), listed("HookInput", "hook_event_name"));
        let (tool, input, agent) = (String::new(), json!({}), String::new());
        let own = [
            OwnHookEvent::SessionStart { source: HookSessionSource::Fork },
            OwnHookEvent::SessionEnd {},
            OwnHookEvent::UserPrompt { prompt: String::new(), attachments: vec![] },
            OwnHookEvent::PreModel {},
            OwnHookEvent::PostModel { text: String::new() },
            OwnHookEvent::PreTool { tool: tool.clone(), input: input.clone(), summary: String::new() },
            OwnHookEvent::PostTool { tool, input },
            OwnHookEvent::PreCompact {},
            OwnHookEvent::SubagentStart { agent: agent.clone() },
            OwnHookEvent::SubagentStop { agent },
            OwnHookEvent::Stop { reason },
            OwnHookEvent::TaskUpdated {
                task: crate::TaskInfo { task_id: String::new(), kind: crate::TaskKind::Shell, state: crate::TaskState::Working, title: String::new(), progress: None, doing: None, result_ref: None, summary: None, at_server: None },
            },
            OwnHookEvent::MessageReceived { from: String::new(), text: String::new() },
        ];
        assert!(own.iter().all(|e| json!(e)["event"] == e.name()));
        assert_eq!(own.iter().map(|e| e.name().to_string()).collect::<BTreeSet<_>>(), listed("OwnHookInput", "event"));
        for s in [HookSessionSource::Startup, HookSessionSource::Resume, HookSessionSource::Fork, HookSessionSource::Compact] {
            assert_eq!(json!(s), s.as_str());
        }
    }

    /// What does not belong in a field is kept as it is, so that whoever reads it can say what is wrong, or not care.
    #[test]
    fn a_wrong_value_in_an_answer_is_told_from_a_right_one() {
        let read = |v: Value| serde_json::from_value::<HookOutput>(v).unwrap();
        let right = read(json!({"continue": false, "decision": "block", "more": 1, "hookSpecificOutput": {"updatedInput": {"a": 1}, "more": 1}}));
        assert_eq!((right.go_on, right.decision), (Some(false.into()), Some(HookBlock::Block.into())));
        assert!(right.hook_specific_output.unwrap().right().unwrap().updated_input.as_ref().unwrap().right().unwrap().contains_key("a"));
        assert_eq!(read(json!({"continue": null, "decision": null, "hookSpecificOutput": null})), HookOutput::default());
        for wrong in [json!({"continue": "no"}), json!({"decision": "perhaps"}), json!({"decision": {"block": null}}), json!({"hookSpecificOutput": []}), json!({"reason": 1})] {
            let (key, v) = wrong.as_object().unwrap().iter().next().unwrap();
            let r = read(wrong.clone());
            assert!(r != HookOutput::default() && json!(r)[key] == *v, "{wrong}");
            let other = [matches!(r.go_on, Some(Given::Other(_))), matches!(r.decision, Some(Given::Other(_))), matches!(r.reason, Some(Given::Other(_))), matches!(r.hook_specific_output, Some(Given::Other(_)))];
            assert_eq!(other.iter().filter(|o| **o).count(), 1, "{wrong}");
        }
    }
}
