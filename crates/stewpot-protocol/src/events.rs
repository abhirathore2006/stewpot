//! Events: the append-only record of everything a session does (P-4, PROTO-7).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::content::{Message, StopReason, Usage};
use crate::error::ErrorCode;
use crate::flags::FlagState;
use crate::methods::ContextItemState;
use crate::tools::{FileChange, ToolOutcome, ToolSpec};
use crate::types::{AfterUntrusted, Budgets, Effect, LeftOut, Mode, Origin, UntrustedSource, ParentRef, Provenance, SessionId};

/// The envelope every event carries.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Event {
    /// Session the event belongs to.
    pub session_id: SessionId,
    /// Per-session sequence number, starting at 1. Ephemeral events repeat the
    /// sequence number of the last durable event.
    pub seq: u64,
    /// Which writer added it: 1 for the process that created the session, one more each time
    /// the session is opened again. 0 in logs from before this field existed.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub epoch: u64,
    /// Time, RFC 3339 with milliseconds.
    pub ts: String,
    /// Turn it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// Tool call it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// Where its content came from.
    pub provenance: Provenance,
    /// Client whose call caused it (CSEC-14).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// What made it happen when no client did, such as `timer:<id>`, `message:<id>`,
    /// `task:<id>` or `session:<parent>`. Set on the events of the turn it started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// OpenTelemetry trace ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    /// OpenTelemetry span ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span_id: Option<String>,
    /// True for events that are streamed but not stored (model deltas).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ephemeral: bool,
    /// SHA-256 chaining this event to the previous one (SEC-9). Durable events only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// The event itself.
    #[serde(flatten)]
    pub kind: EventKind,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Which model was asked, when, and what for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelCallInfo {
    /// Why it was made.
    pub purpose: ModelCallPurpose,
    /// Provider that was asked last.
    pub provider: String,
    /// Model that was asked last.
    pub model: String,
    /// When it started, RFC 3339.
    pub started: String,
    /// How long it took, with its retries.
    pub duration_ms: u64,
}

/// What a model call was for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelCallPurpose {
    /// The next step of a turn.
    Turn,
    /// Summarising the conversation.
    Compaction,
    /// Judging a tool call in auto mode.
    Review,
    /// A question of a guardrail.
    Guardrail,
    /// A side question of the user (SID-13).
    SideQuestion,
}

/// Telemetry that the administrator set and the user cannot turn off.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ManagedTelemetry {
    /// Where it goes.
    pub host: String,
    /// Prompts, answers, and what tools read and write are sent as well.
    pub content: bool,
}

/// How a policy decision came out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    /// May run.
    Approved,
    /// Must not run.
    Rejected,
    /// Waiting for the user.
    NeedsUser,
    /// Waiting for the reviewer model.
    NeedsReview,
}

/// What decided a call (POL-19).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DecisionSource {
    /// A deny rule.
    DenyRule,
    /// The capability check.
    CapabilityCheck,
    /// A hook.
    Hook,
    /// An allow rule.
    AllowRule,
    /// Plan mode.
    PlanMode,
    /// A static danger check.
    StaticCheck,
    /// Auto mode let a read-only call through.
    ReadOnlyAuto,
    /// The reviewer model.
    Reviewer,
    /// The user.
    User,
    /// Dangerous mode.
    DangerousMode,
}

/// An answer to an approval request (POL-9).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    /// Allow this call only.
    AllowOnce,
    /// Allow matching calls for the rest of the session.
    AllowSession,
    /// Reject.
    Reject,
}

/// Kind of background task (TASK-1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    /// An MCP task.
    Mcp,
    /// A long shell command.
    Shell,
    /// A subagent.
    Subagent,
    /// Scheduled work.
    Scheduled,
}

/// State of a task (TASK-2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// Running.
    Working,
    /// Waiting for input.
    InputRequired,
    /// Finished.
    Completed,
    /// Failed.
    Failed,
    /// Cancelled.
    Cancelled,
    /// Lost across a restart (TASK-3).
    Lost,
}

impl TaskState {
    /// True for states that will not change again.
    pub fn is_terminal(self) -> bool {
        matches!(self, TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Lost)
    }
}

/// A background task.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskInfo {
    /// Task ID.
    pub task_id: String,
    /// Kind.
    pub kind: TaskKind,
    /// State.
    pub state: TaskState,
    /// Short description.
    pub title: String,
    /// How far it is, from 0 to 1. Only while it works, when the last line of its output says so, as `42%` or `[12/80]` do. `task/list` and `task/get` have it, events do not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    /// What it does now: the last line of a command's output, or the call a subagent is at. Only while it works, in `task/list` and `task/get`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doing: Option<String>,
    /// Where the result is stored, once there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_ref: Option<String>,
    /// Short result or error text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// For a task of an MCP server: how Stewpot finds it again after a restart. Only the session that started the task uses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_server: Option<TaskAtServer>,
}

/// Where a task of an MCP server is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskAtServer {
    /// The tool that was called, by its name in the session.
    pub tool: String,
    /// The server's ID for the task. With some servers, whoever has it can read the result.
    pub handle: String,
}

/// Every event type. Receivers skip types they do not know (PROTO-4).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
pub enum EventKind {
    // ---- Lifecycle ----
    /// The session was created or resumed.
    #[serde(rename = "session.started")]
    SessionStarted {
        /// Who owns the session.
        #[serde(default)]
        owner: String,
        /// Agent it belongs to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        /// Workspace root.
        workspace: String,
        /// Mode.
        mode: Mode,
        /// Main model.
        model: String,
        /// System prompt for the main model.
        system_prompt: String,
        /// Tools available to the model.
        tools: Vec<ToolSpec>,
        /// Resolved feature flags (FLG-7).
        flags: Vec<FlagState>,
        /// Budgets.
        budgets: Budgets,
        /// Parent link for forks and subagents.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<ParentRef>,
        /// True when this event records a resume rather than a creation.
        #[serde(default)]
        resumed: bool,
        /// The system prompt counts in place of the earlier one, which a resume otherwise keeps.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        new_prompt: bool,
        /// The administrator has telemetry of this session sent (TEL-10).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        telemetry: Option<ManagedTelemetry>,
        /// Name of the active sandbox backend, or `none` (SBX-7).
        sandbox: String,
        /// What happens to risky calls after untrusted content is read. Absent in logs written before
        /// that was kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_untrusted: Option<AfterUntrusted>,
    },
    /// A turn started with a user message.
    #[serde(rename = "turn.started")]
    TurnStarted {
        /// The message text.
        text: String,
        /// JSON Schema the final answer must match (SDK-7).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_schema: Option<serde_json::Value>,
        /// The key the client sent the turn with, so that it is recognised if it is sent again,
        /// also after a restart (PROTO-12).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_key: Option<String>,
        /// Pictures and PDFs that go with it (ATT-1).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<crate::Attachment>,
    },
    /// Input added to a running turn at a step boundary: a steer message, a
    /// delivered message, a task completion or a fired timer.
    #[serde(rename = "input.added")]
    InputAdded {
        /// The text, as shown to the model.
        text: String,
        /// Pictures and PDFs that go with it (ATT-1).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<crate::Attachment>,
    },
    /// A turn ended.
    #[serde(rename = "turn.finished")]
    TurnFinished {
        /// Why it ended: `end_turn`, `interrupted`, `budget`, `paused`, `stuck`, `error`, or
        /// `shutdown` when the server stopped; a service continues such a turn when it restarts.
        reason: String,
        /// Final answer text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<String>,
        /// Final answer parsed against the output schema.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        structured: Option<serde_json::Value>,
    },
    /// The session was closed.
    #[serde(rename = "session.closed")]
    SessionClosed {},
    /// An error that did not end the session (STB-8).
    #[serde(rename = "error")]
    Error {
        /// Stable code.
        code: ErrorCode,
        /// Message.
        message: String,
        /// Whether retrying can succeed.
        retryable: bool,
    },

    // ---- Model ----
    /// Streamed text from the model. Ephemeral.
    #[serde(rename = "model.delta")]
    ModelDelta {
        /// Text fragment.
        text: String,
        /// True for reasoning text.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        thinking: bool,
    },
    /// A complete model message.
    #[serde(rename = "model.message")]
    ModelMessage {
        /// The message.
        message: Message,
        /// Why the model stopped.
        stop_reason: StopReason,
        /// Model that produced it.
        model: String,
    },
    /// Usage after a model call.
    #[serde(rename = "usage.updated")]
    UsageUpdated {
        /// This call.
        call: Usage,
        /// Session total.
        total: Usage,
        /// The provider read much less from its cache than the last call left there, though that was
        /// minutes ago, so the start of the request must have changed (MDL-5). Never set for what a
        /// reviewer or a subagent used, or for providers that do not report cache use.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        cache_broken: bool,
        /// The one model call this is about. Absent for what a subagent or an external agent used, and
        /// in logs written before it was kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_call: Option<ModelCallInfo>,
        /// The subagent that used this. Its own log has the calls, so do not count them twice.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent: Option<SessionId>,
    },

    // ---- Tools ----
    /// The model asked for a tool call.
    #[serde(rename = "tool.requested")]
    ToolRequested {
        /// Tool name.
        tool: String,
        /// Input.
        input: serde_json::Value,
        /// True when the tool runs in a client (SDK-4): the client must answer with tool/result.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        client_side: bool,
    },
    /// The tool started.
    #[serde(rename = "tool.started")]
    ToolStarted {
        /// Tool name.
        tool: String,
    },
    /// Streamed output. Ephemeral.
    #[serde(rename = "tool.output")]
    ToolOutputChunk {
        /// Output fragment.
        chunk: String,
    },
    /// The tool finished.
    #[serde(rename = "tool.finished")]
    ToolFinished {
        /// Tool name.
        tool: String,
        /// How it ended.
        outcome: ToolOutcome,
        /// Output given to the model, after truncation and redaction.
        output: String,
        /// Pointer to the full output when it was truncated (TOOL-11).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_ref: Option<String>,
        /// Task handle for long-running tools.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
        /// Duration in milliseconds.
        duration_ms: u64,
        /// The MCP server brings a page for this result: `mcp/page`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        page: bool,
    },
    /// A file changed (TOOL-4).
    #[serde(rename = "file.changed")]
    FileChanged {
        /// The change.
        change: FileChange,
    },

    // ---- Policy ----
    /// The pipeline decided a call (POL-19).
    #[serde(rename = "policy.decided")]
    PolicyDecided {
        /// Tool name.
        tool: String,
        /// Outcome.
        decision: DecisionKind,
        /// What decided it.
        source: DecisionSource,
        /// Rule or hook name, when one decided.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rule: Option<String>,
        /// Reason.
        reason: String,
        /// Mode at the time.
        mode: Mode,
        /// Declared effect.
        effect: Effect,
        /// True in dangerous mode, so every audit record marks it (POL-17).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        dangerous: bool,
    },
    /// The core asks a client to approve a call (PROTO-9, POL-9).
    #[serde(rename = "approval.requested")]
    ApprovalRequested {
        /// Request ID to answer with approval/respond.
        request_id: String,
        /// Tool name.
        tool: String,
        /// One-line summary of the call.
        summary: String,
        /// Tool input.
        input: serde_json::Value,
        /// Why approval is needed.
        reason: String,
        /// Timeout; unanswered requests are rejected.
        timeout_ms: u64,
        /// Name of the lead agent that was asked too, if any.
        #[serde(default, alias = "leader", skip_serializing_if = "Option::is_none")]
        lead: Option<String>,
    },
    /// An approval request was answered or timed out.
    #[serde(rename = "approval.resolved")]
    ApprovalResolved {
        /// Request ID.
        request_id: String,
        /// Answer.
        decision: ApprovalDecision,
        /// True when nobody answered in time.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        timed_out: bool,
        /// Name of the lead agent that answered. Absent when the user did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
        /// The lead's reason.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The user is asked a question. Only they may answer it, except when `lead` is there. It comes again
    /// with the same ID and without `lead` when the lead agent leaves it to the user.
    #[serde(rename = "question.requested")]
    QuestionRequested {
        /// Request ID to answer with question/respond.
        request_id: String,
        /// The question.
        question: String,
        /// Timeout.
        timeout_ms: u64,
        /// The MCP server that asks, `external/NAME` for an external agent, or `subagent NAME`. Show its
        /// name. The question, `fields` and `url` are its own words, and untrusted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server: Option<String>,
        /// What to fill in. When this and `url` are absent, it is a yes or no.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fields: Vec<crate::FormField>,
        /// A page the user is asked to open. Show all of it, and open it only when they say so.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        /// The lead agent that was asked too, and may answer first. The user can answer all the same.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lead: Option<String>,
    },
    /// A question was answered or timed out.
    #[serde(rename = "question.resolved")]
    QuestionResolved {
        /// Request ID.
        request_id: String,
        /// `accepted`, `declined` or `cancelled`; absent when nobody answered. What was filled in
        /// is not recorded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer: Option<String>,
        /// Name of the lead agent that answered. Absent when the user did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// A stored credential was added to a command's request, which the command itself never saw.
    #[serde(rename = "credential.used")]
    CredentialUsed {
        /// Its name.
        name: String,
        /// Method of the request.
        method: String,
        /// Host it went to.
        host: String,
        /// Path, without the query.
        path: String,
    },
    /// The mode changed (PROTO-10).
    #[serde(rename = "mode.changed")]
    ModeChanged {
        /// Previous mode.
        from: Mode,
        /// New mode.
        to: Mode,
        /// Who asked.
        origin: Origin,
    },
    /// Policy or configuration changed (PROTO-10).
    #[serde(rename = "config.changed")]
    ConfigChanged {
        /// What changed.
        what: String,
        /// Who asked.
        origin: Origin,
    },
    /// A configuration source was loaded (TEL-5).
    #[serde(rename = "config.loaded")]
    ConfigLoaded {
        /// Source name.
        source: String,
        /// Items loaded.
        items: Vec<String>,
        /// Items skipped, each with its reason (XH-12).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skipped: Vec<String>,
        /// An MCP server of the running session that ended or runs again (MCP-30). The lists are about it then.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server: Option<crate::ServerChange>,
    },

    // ---- Extensions ----
    /// A hook ran (HOOK-5).
    #[serde(rename = "hook.ran")]
    HookRan {
        /// Hook name.
        hook: String,
        /// Hook event.
        event: String,
        /// `continue`, `reject`, `ask`, `narrow`, `context`, `stop`, `failed`, or `go_on` when
        /// the agent is not to finish yet.
        outcome: String,
        /// Duration in milliseconds.
        duration_ms: u64,
        /// What the hook says to the user, why it failed, or what it changed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// A hook that runs in a client is asked before a tool call, or told after it (SDK-5). It is in the log of
    /// the session with the hook, for the calls of its subagents too. The client answers one from before a
    /// call with `hook/result`.
    #[serde(rename = "hook.requested")]
    HookRequested {
        /// ID to answer to.
        request_id: String,
        /// Name of the hook.
        hook: String,
        /// Which registration of it is asked, from `hook/register`. Only that program answers.
        registration: String,
        /// Before or after.
        at: crate::HookMoment,
        /// The session of the call: this one, or that of a subagent.
        session: SessionId,
        /// Tool name.
        tool: String,
        /// Its input, with what is masked in the log hidden.
        input: serde_json::Value,
        /// How long the answer may take.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
        /// After a call: how it ended.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<ToolOutcome>,
        /// After a call: what came out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    /// A skill body was loaded (SKL-2).
    #[serde(rename = "skill.loaded")]
    SkillLoaded {
        /// Skill name.
        name: String,
        /// Where it came from.
        origin: String,
        /// SHA-256 of the skill body. Not `hash`, which is the envelope's chain hash.
        content_hash: String,
    },

    // ---- Context ----
    /// The context was compacted (CTX-2).
    #[serde(rename = "context.compacted")]
    ContextCompacted {
        /// Estimated tokens before.
        before_tokens: u64,
        /// Estimated tokens after.
        after_tokens: u64,
        /// The summary that replaces earlier turns.
        summary: String,
        /// The connected program that wrote it, if not a model.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
        /// Why the one that was to write it did not.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        problem: Option<String>,
        /// Last event the summary covers.
        through_seq: u64,
    },
    /// The user pinned parts of the context, left them out, or took that back (CTX-1). It counts from the next request on.
    #[serde(rename = "context.changed")]
    ContextChanged {
        /// The events that brought the parts.
        seqs: Vec<u64>,
        /// What holds for them now.
        state: ContextItemState,
    },
    /// The files a call changes, as they were before it, are kept for a rewind (STB-3). For a tool
    /// that names its files this comes before the change; for a command, a hook or a server's tool
    /// it comes after, with what turned out to have changed.
    #[serde(rename = "checkpoint.created")]
    CheckpointCreated {
        /// Checkpoint ID. Empty when nothing could be kept; `not_kept` says why.
        checkpoint_id: String,
        /// Files captured.
        files: Vec<String>,
        /// How many more files were captured than `files` names.
        #[serde(default, skip_serializing_if = "is_zero")]
        more: u64,
        /// What the call changed too, but a rewind cannot bring back.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        not_kept: Vec<LeftOut>,
    },
    /// Files and conversation were rewound to a checkpoint.
    #[serde(rename = "checkpoint.restored")]
    CheckpointRestored {
        /// Checkpoint ID.
        checkpoint_id: String,
        /// Files restored.
        files: Vec<String>,
        /// Files left as they are, because someone else changed them after the agent did.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        conflicts: Vec<String>,
        /// Checkpoint that undoes this rewind.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        undo: Option<String>,
    },
    /// Two sessions, or a session and something outside Stewpot, changed the same file (STB-7).
    #[serde(rename = "workspace.conflict")]
    WorkspaceConflict {
        /// The file.
        path: String,
        /// The other session, when it is known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        other: Option<SessionId>,
        /// The call was stopped before it could overwrite the other change. When false, the file
        /// was already replaced.
        prevented: bool,
        /// What happened, for people.
        detail: String,
    },
    /// Untrusted content is about to enter the context. From here on risky calls are stricter
    /// (SEC-5). Each source is written once, and nothing takes it back.
    #[serde(rename = "context.untrusted")]
    ContextUntrusted {
        /// Where it comes from.
        source: UntrustedSource,
        /// What happens to risky calls in this session now.
        #[serde(default)]
        after_untrusted: AfterUntrusted,
    },
    /// A command asked for a host that it may not reach (NET-5).
    #[serde(rename = "network.refused")]
    NetworkRefused {
        /// The host.
        host: String,
        /// The setting that refused it, such as `network.only` or `sandbox.network`.
        rule: String,
    },
    /// Something sensitive was found in a text that came in (MSK-6). It follows the event with that
    /// text, and says how often and what was done, never what it was.
    #[serde(rename = "sensitive.found")]
    SensitiveFound {
        /// How often each form was found.
        found: Vec<crate::masking::MaskCount>,
    },
    /// Guardrails looked at something (GRD-5). It comes before the event with that text, or before
    /// the policy decides about that call.
    #[serde(rename = "guardrail.checked")]
    GuardrailChecked {
        /// The moment.
        at: crate::guardrails::GuardMoment,
        /// The tool, for a call and its result.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
        /// What each decided. Never what was found.
        results: Vec<crate::guardrails::GuardResult>,
        /// Tokens and cost of all questions to a model in this session so far.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<Usage>,
    },
    /// A language server reports errors in files that the agent changed, or could not say anything (LSP-1).
    #[serde(rename = "lsp.diagnostics")]
    LspDiagnostics {
        /// Its name in the configuration.
        server: String,
        /// The errors that the agent was told.
        #[serde(default)]
        errors: Vec<crate::lsp::LspDiagnostic>,
        /// How many there are besides those.
        #[serde(default)]
        more: u32,
        /// Some of them may have been there before the change.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unsure: bool,
        /// Why nothing is known, such as that the server was not ready.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// The agent came to a folder of the project that has instructions of its own, and has them from here
    /// on (CTX-7).
    #[serde(rename = "instructions.loaded")]
    InstructionsLoaded {
        /// The file, relative to the project.
        path: String,
        /// What the agent is told.
        text: String,
        /// The file changed, and this is instead of what the agent was told before.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        again: bool,
        /// It is longer than what is read of one, and the rest is left out.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        cut: bool,
    },
    /// The user asked something on the side (SID-13). It is no part of the conversation: the agent never
    /// sees it.
    #[serde(rename = "side_question.answered")]
    SideQuestionAnswered {
        /// What the user asked.
        question: String,
        /// The answer, if there is one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer: Option<String>,
        /// Why there is none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        problem: Option<String>,
    },
    /// Checks of the project start to run (CHK-4).
    #[serde(rename = "checks.started")]
    ChecksStarted {
        /// Why now.
        when: crate::checks::CheckMoment,
        /// Their names.
        names: Vec<String>,
    },
    /// Checks of the project ended, or files changed and none ran (CHK-4). The last one with `done`
    /// in a turn says what is known about the files as the agent left them.
    #[serde(rename = "checks.finished")]
    ChecksFinished {
        /// Why they ran.
        when: crate::checks::CheckMoment,
        /// How each ended. One that no file changed for since it last ran keeps that result.
        #[serde(default)]
        results: Vec<crate::checks::CheckResult>,
        /// Why no check ran, or not all.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        not_checked: Option<String>,
        /// Files that decide what the checks do, and that changed in this session.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        definitions: Vec<String>,
        /// The agent was told, and goes on.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        going_on: bool,
    },
    /// The commands that prepare the session's new copy start to run (CPS-4).
    #[serde(rename = "setup.started")]
    SetupStarted {
        /// Their names.
        names: Vec<String>,
    },
    /// The commands that prepare the session's new copy ended. The agent starts after this, also
    /// when one failed (CPS-4).
    #[serde(rename = "setup.finished")]
    SetupFinished {
        /// How each ended.
        results: Vec<crate::setup::SetupResult>,
        /// Files that the project had and that are different or gone in the copy now. The first few.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        changed: Vec<String>,
        /// How many more there are.
        #[serde(default, skip_serializing_if = "is_zero")]
        changed_more: u64,
    },
    /// The session works in an own copy of its workspace (SUB-5).
    #[serde(rename = "copy.created")]
    CopyCreated {
        /// Copy ID.
        copy_id: String,
        /// Its folder.
        path: String,
        /// The folder it is a copy of.
        source: String,
        /// What is not in it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        left_out: Vec<LeftOut>,
    },
    /// Changes in a copy were brought back into its source.
    #[serde(rename = "copy.applied")]
    CopyApplied {
        /// Copy ID.
        copy_id: String,
        /// Files brought back.
        files: Vec<String>,
        /// Files left as they are.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        conflicts: Vec<String>,
    },
    /// A copy was discarded.
    #[serde(rename = "copy.discarded")]
    CopyDiscarded {
        /// Copy ID.
        copy_id: String,
        /// It held work that was not brought back.
        unmerged: bool,
    },
    /// The user pushed commits of the project's branch from Stewpot (REV-11). The client is in `client_id`.
    #[serde(rename = "branch.pushed")]
    BranchPushed {
        /// The server.
        server: String,
        /// The repository there, such as `owner/name`.
        repository: String,
        /// The branch.
        branch: String,
        /// The commit it names now.
        commit: String,
        /// The one it named before, if it was there.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        /// How many commits went.
        commits: u64,
    },
    /// The user opened a pull request from Stewpot (REV-11). The client is in `client_id`.
    #[serde(rename = "pull_request.opened")]
    PullRequestOpened {
        /// The server.
        server: String,
        /// The repository there, such as `owner/name`.
        repository: String,
        /// Its number.
        number: u64,
        /// The branch with the changes.
        branch: String,
        /// The branch they are for.
        base: String,
        /// It is a draft.
        draft: bool,
    },
    /// A budget was reached (CTX-5).
    #[serde(rename = "budget.exceeded")]
    BudgetExceeded {
        /// Which budget.
        budget: String,
        /// The limit.
        limit: f64,
        /// The value reached.
        value: f64,
    },

    /// A replay is over (TEL-7). It is in the log of the new session.
    #[serde(rename = "replay.finished")]
    ReplayFinished {
        /// How the two runs differ.
        report: crate::methods::ReplayReport,
    },

    // ---- Background ----
    /// A task changed state.
    #[serde(rename = "task.updated")]
    TaskUpdated {
        /// The task.
        task: TaskInfo,
    },
    /// A message arrived from another session (MSG-1).
    #[serde(rename = "message.received")]
    MessageReceived {
        /// Message ID, for de-duplication (MSG-3).
        message_id: String,
        /// Sender address.
        from: String,
        /// Text.
        text: String,
        /// Hop count (MSG-7).
        hops: u32,
    },
    /// A subagent started.
    #[serde(rename = "subagent.started")]
    SubagentStarted {
        /// The subagent's session.
        #[serde(alias = "child")]
        subagent: SessionId,
        /// Subagent name.
        name: String,
        /// Task given to it.
        task: String,
    },
    /// A subagent finished.
    #[serde(rename = "subagent.finished")]
    SubagentFinished {
        /// The subagent's session.
        #[serde(alias = "child")]
        subagent: SessionId,
        /// Summary returned to the parent.
        summary: String,
        /// True when it ended well.
        ok: bool,
    },
    /// A timer fired (TMR-5).
    #[serde(rename = "timer.fired")]
    TimerFired {
        /// Timer ID.
        timer_id: String,
        /// Note set when the timer was created.
        note: String,
    },
    /// A timer was set.
    #[serde(rename = "timer.set")]
    TimerSet {
        /// Timer ID.
        timer_id: String,
        /// When it fires, RFC 3339.
        fires_at: String,
        /// Note.
        note: String,
    },

    // ---- UI ----
    /// A typed UI payload such as A2UI or MCP Apps content (ADP-7).
    #[serde(rename = "ui.block")]
    UiBlock {
        /// The tool that shows it. The call is `call_id`.
        #[serde(default)]
        tool: String,
        /// Payload format: `stewpot.blocks` is `{"blocks": [...]}` with the parts of a panel, and others, such as `a2ui`,
        /// are passed on as they are.
        format: String,
        /// The payload.
        payload: serde_json::Value,
        /// Text for clients that cannot render it.
        fallback_text: String,
    },
}

impl EventKind {
    /// The `type` string of this event.
    pub fn type_name(&self) -> &'static str {
        match self {
            EventKind::SessionStarted { .. } => "session.started",
            EventKind::TurnStarted { .. } => "turn.started",
            EventKind::InputAdded { .. } => "input.added",
            EventKind::TurnFinished { .. } => "turn.finished",
            EventKind::SessionClosed {} => "session.closed",
            EventKind::Error { .. } => "error",
            EventKind::ModelDelta { .. } => "model.delta",
            EventKind::ModelMessage { .. } => "model.message",
            EventKind::UsageUpdated { .. } => "usage.updated",
            EventKind::ToolRequested { .. } => "tool.requested",
            EventKind::ToolStarted { .. } => "tool.started",
            EventKind::ToolOutputChunk { .. } => "tool.output",
            EventKind::ToolFinished { .. } => "tool.finished",
            EventKind::FileChanged { .. } => "file.changed",
            EventKind::PolicyDecided { .. } => "policy.decided",
            EventKind::ApprovalRequested { .. } => "approval.requested",
            EventKind::ApprovalResolved { .. } => "approval.resolved",
            EventKind::QuestionRequested { .. } => "question.requested",
            EventKind::QuestionResolved { .. } => "question.resolved",
            EventKind::CredentialUsed { .. } => "credential.used",
            EventKind::ModeChanged { .. } => "mode.changed",
            EventKind::ConfigChanged { .. } => "config.changed",
            EventKind::ConfigLoaded { .. } => "config.loaded",
            EventKind::HookRan { .. } => "hook.ran",
            EventKind::HookRequested { .. } => "hook.requested",
            EventKind::SkillLoaded { .. } => "skill.loaded",
            EventKind::ContextCompacted { .. } => "context.compacted",
            EventKind::ContextChanged { .. } => "context.changed",
            EventKind::CheckpointCreated { .. } => "checkpoint.created",
            EventKind::CheckpointRestored { .. } => "checkpoint.restored",
            EventKind::WorkspaceConflict { .. } => "workspace.conflict",
            EventKind::ContextUntrusted { .. } => "context.untrusted",
            EventKind::NetworkRefused { .. } => "network.refused",
            EventKind::SensitiveFound { .. } => "sensitive.found",
            EventKind::GuardrailChecked { .. } => "guardrail.checked",
            EventKind::LspDiagnostics { .. } => "lsp.diagnostics",
            EventKind::InstructionsLoaded { .. } => "instructions.loaded",
            EventKind::SideQuestionAnswered { .. } => "side_question.answered",
            EventKind::ChecksStarted { .. } => "checks.started",
            EventKind::ChecksFinished { .. } => "checks.finished",
            EventKind::SetupStarted { .. } => "setup.started",
            EventKind::SetupFinished { .. } => "setup.finished",
            EventKind::CopyCreated { .. } => "copy.created",
            EventKind::CopyApplied { .. } => "copy.applied",
            EventKind::CopyDiscarded { .. } => "copy.discarded",
            EventKind::BranchPushed { .. } => "branch.pushed",
            EventKind::PullRequestOpened { .. } => "pull_request.opened",
            EventKind::BudgetExceeded { .. } => "budget.exceeded",
            EventKind::ReplayFinished { .. } => "replay.finished",
            EventKind::TaskUpdated { .. } => "task.updated",
            EventKind::MessageReceived { .. } => "message.received",
            EventKind::SubagentStarted { .. } => "subagent.started",
            EventKind::SubagentFinished { .. } => "subagent.finished",
            EventKind::TimerFired { .. } => "timer.fired",
            EventKind::TimerSet { .. } => "timer.set",
            EventKind::UiBlock { .. } => "ui.block",
        }
    }

    /// True for events streamed to clients but not written to the log. What a hook is told after a call is in the
    /// log as the end of that call.
    pub fn is_ephemeral(&self) -> bool {
        matches!(self, EventKind::ModelDelta { .. } | EventKind::ToolOutputChunk { .. } | EventKind::HookRequested { at: crate::HookMoment::PostTool, .. })
    }
}

/// Decode an event, returning `None` for an unknown type instead of failing (PROTO-4).
pub fn decode_event(v: serde_json::Value) -> Result<Option<Event>, serde_json::Error> {
    match serde_json::from_value::<Event>(v.clone()) {
        Ok(e) => Ok(Some(e)),
        Err(err) => {
            let known = v
                .get("type")
                .and_then(|t| t.as_str())
                .map(|t| KNOWN_EVENT_TYPES.contains(&t))
                .unwrap_or(false);
            if known {
                Err(err)
            } else {
                Ok(None)
            }
        }
    }
}

/// Every event type name this build knows.
pub const KNOWN_EVENT_TYPES: &[&str] = &[
    "session.started",
    "turn.started",
    "input.added",
    "turn.finished",
    "session.closed",
    "error",
    "model.delta",
    "model.message",
    "usage.updated",
    "tool.requested",
    "tool.started",
    "tool.output",
    "tool.finished",
    "file.changed",
    "policy.decided",
    "approval.requested",
    "approval.resolved",
    "question.requested",
    "question.resolved",
    "credential.used",
    "mode.changed",
    "config.changed",
    "config.loaded",
    "hook.ran",
    "hook.requested",
    "skill.loaded",
    "context.compacted",
    "context.changed",
    "checkpoint.created",
    "checkpoint.restored",
    "workspace.conflict",
    "context.untrusted",
    "network.refused",
    "sensitive.found",
    "guardrail.checked",
    "lsp.diagnostics",
    "instructions.loaded",
    "side_question.answered",
    "checks.started",
    "checks.finished",
    "setup.started",
    "setup.finished",
    "copy.created",
    "copy.applied",
    "copy.discarded",
    "branch.pushed",
    "pull_request.opened",
    "budget.exceeded",
    "replay.finished",
    "task.updated",
    "message.received",
    "subagent.started",
    "subagent.finished",
    "timer.fired",
    "timer.set",
    "ui.block",
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Logs that earlier versions wrote.
    #[test]
    fn events_with_the_old_names_are_read() {
        let kind = |v: serde_json::Value| serde_json::from_value::<EventKind>(v).unwrap();
        let id = "0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
        let asked = kind(json!({"type": "approval.requested", "request_id": "r", "tool": "core.edit", "summary": "s", "input": {}, "reason": "r", "timeout_ms": 1, "leader": "ann"}));
        assert!(matches!(asked, EventKind::ApprovalRequested { lead: Some(l), .. } if l == "ann"));
        let started = kind(json!({"type": "subagent.started", "child": id, "name": "n", "task": "t"}));
        assert!(matches!(started, EventKind::SubagentStarted { subagent, .. } if subagent.0 == id));
        let finished = kind(json!({"type": "subagent.finished", "child": id, "summary": "r", "ok": true}));
        assert!(matches!(finished, EventKind::SubagentFinished { subagent, .. } if subagent.0 == id));
    }

    #[test]
    fn round_trip_and_unknown_fields() {
        let e = Event {
            epoch: 1,
            cause: None,
            session_id: SessionId("0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b".into()),
            seq: 3,
            ts: "2026-12-24T10:00:00.000Z".into(),
            turn_id: Some("t1".into()),
            call_id: None,
            provenance: Provenance::User,
            client_id: None,
            trace_id: None,
            span_id: None,
            ephemeral: false,
            hash: None,
            kind: EventKind::TurnStarted { text: "hi".into(), output_schema: None, idempotency_key: None, attachments: vec![] },
        };
        let mut v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["type"], "turn.started");
        v["future_field"] = json!(42);
        let back = decode_event(v).unwrap().unwrap();
        assert_eq!(back, e);
    }

    #[test]
    fn unknown_type_is_skipped() {
        let v = json!({"session_id": "x", "seq": 1, "ts": "t", "provenance": "user", "type": "from.the.future"});
        assert!(decode_event(v).unwrap().is_none());
    }

    #[test]
    fn type_names_match_serde() {
        let k = EventKind::SessionClosed {};
        assert_eq!(serde_json::to_value(&k).unwrap()["type"], k.type_name());
        assert!(KNOWN_EVENT_TYPES.contains(&k.type_name()));
    }
}
