//! Methods: parameters, results, required scopes and flags.
//!
//! Each method is a type implementing [`Method`], and [`METHODS`] lists them all
//! so transports can check scopes and flags before dispatch, and the schema
//! generator can describe them.

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::attachments::{AttachmentInput, AttachmentReadParams, AttachmentReadResult};
use crate::evaluations::*;
use crate::attempts::{AttemptDiffParams, AttemptDiffResult, AttemptGetParams, AttemptListParams, AttemptListResult, AttemptStartParams, AttemptsInfo};
use crate::changes::{ChangeListParams, ChangeListResult};
use crate::commands::{CommandListParams, CommandListResult};
use crate::plugins::PluginListResult;
use crate::panels::{PanelActParams, PanelListParams, PanelListResult, PanelPageResult, PanelShowParams, PanelView};
use crate::programs::{ProgramAnswerParams, ProgramNotifyParams, ProgramServeParams, ProgramStreamParams};
use crate::content::Usage;
use crate::dictation::{DictationGetResult, DictationTranscribeParams, DictationTranscribeResult};
use crate::events::{ApprovalDecision, DecisionKind, DecisionSource, Event, TaskInfo};
use crate::flags::{FlagDef, FlagSetting, FlagState};
use crate::scope::Scope;
use crate::themes::{ThemeGetParams, ThemeGetResult, ThemeListResult};
use crate::tools::ToolSpec;
use crate::review::{ReviewComment, ReviewCommentParams, ReviewParams, ReviewResult, ReviewSendParams, ReviewSendResult, ReviewUncommentParams};
use crate::types::{AfterUntrusted, Budgets, Effect, LeftOut, Mode, UntrustedSource, SessionId, SessionInfo};

/// A protocol method.
pub trait Method {
    /// Wire name.
    const NAME: &'static str;
    /// Scope a client needs to call it.
    const SCOPE: Option<Scope>;
    /// Parameters.
    type Params: Serialize + DeserializeOwned + JsonSchema;
    /// Result.
    type Result: Serialize + DeserializeOwned + JsonSchema;
}

/// An empty result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Empty {}

macro_rules! methods {
    ($( $ty:ident = $name:literal, $scope:expr, $params:ty => $result:ty; )*) => {
        $(
            #[doc = concat!("The `", $name, "` method.")]
            pub struct $ty;
            impl Method for $ty {
                const NAME: &'static str = $name;
                const SCOPE: Option<Scope> = $scope;
                type Params = $params;
                type Result = $result;
            }
        )*

        /// Static description of a method.
        #[derive(Clone, Copy, Debug)]
        pub struct MethodInfo {
            /// Wire name.
            pub name: &'static str,
            /// Required scope; `None` for methods callable before authentication.
            pub scope: Option<Scope>,
            /// Rust name of the parameter type.
            pub params: &'static str,
            /// Rust name of the result type.
            pub result: &'static str,
        }

        /// Every method.
        pub const METHODS: &[MethodInfo] = &[
            $( MethodInfo { name: $name, scope: $scope, params: stringify!($params), result: stringify!($result) }, )*
        ];

        /// Add every method's parameter and result schema to a generator, keyed by method name.
        pub fn method_schemas(gen: &mut schemars::SchemaGenerator) -> serde_json::Map<String, serde_json::Value> {
            let mut out = serde_json::Map::new();
            $(
                out.insert($name.into(), serde_json::json!({
                    "params": gen.subschema_for::<$params>(),
                    "result": gen.subschema_for::<$result>(),
                    "scope": $scope.map(|s: Scope| s.as_str()),
                    "keyed": KEYED.contains(&$name),
                    "about": crate::about::about($name),
                    "flag": crate::flags::of_method($name),
                }));
            )*
            out
        }
    };
}

/// Methods that take an `idempotency_key` next to their parameters: the same call under the same
/// key happens once (PROTO-12). `turn/send` and `session/create` have it among their parameters.
pub const KEYED: &[&str] = &[
    "session/fork", "session/replay", "session/delete", "session/rewind", "turn/steer", "approval/respond", "question/respond", "tool/result",
    "message/send", "task/start_team", "task/cancel", "timer/cancel", "schedule/create", "schedule/update", "schedule/delete", "schedule/pause", "schedule/resume", "schedule/run", "agent/create", "agent/delete",
    "artifact/publish", "artifact/delete", "memory/add", "memory/erase", "memory/undo", "shared_task/add", "shared_task/release", "shared_task/remove", "board/set", "board/move_task", "board/edit_task",
    "copy/apply", "copy/discard", "snapshot/create", "snapshot/restore", "snapshot/delete", "untrusted/forget", "review/comment", "review/send", "attempt/start",
    "evaluation/start", "evaluation/add_task", "evaluation/delete",
];

/// Look up a method by name.
pub fn method_info(name: &str) -> Option<&'static MethodInfo> {
    METHODS.iter().find(|m| m.name == name)
}

// ------------------------------------------------------------------ connect

/// What a client can do.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClientCapabilities {
    /// UI payload formats the client can render (`a2ui`, `mcp-apps`).
    #[serde(default)]
    pub ui_formats: Vec<String>,
    /// True when the client will answer approval requests.
    #[serde(default)]
    pub approvals: bool,
    /// True when the client may register client-side tools.
    #[serde(default)]
    pub client_tools: bool,
}

/// Client name and version.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClientInfo {
    /// Name.
    pub name: String,
    /// Version.
    pub version: String,
}

/// `initialize` parameters (PROTO-3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InitializeParams {
    /// Protocol version the client speaks.
    pub protocol_version: String,
    /// Client identity.
    pub client: ClientInfo,
    /// Client capabilities.
    #[serde(default)]
    pub capabilities: ClientCapabilities,
    /// Bearer token, for transports that do not carry one in a header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// Server identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ServerInfo {
    /// Name: `stewpot`.
    pub name: String,
    /// Version.
    pub version: String,
    /// Release channel: `stable`, `beta` or `nightly` (FLG-11).
    pub channel: String,
}

/// `initialize` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InitializeResult {
    /// Negotiated protocol version.
    pub protocol_version: String,
    /// Server identity.
    pub server: ServerInfo,
    /// Scopes this client holds.
    pub scopes: Vec<Scope>,
    /// Feature flags and their default values (FLG-8).
    pub flags: Vec<FlagState>,
    /// Methods available to this client.
    pub methods: Vec<String>,
    /// Client ID assigned to this connection.
    pub client_id: String,
    /// Methods that take an `idempotency_key` next to their parameters. Sent again with the same
    /// key and parameters, such a call is not done twice, for 24 hours and through restarts.
    #[serde(default)]
    pub keyed_methods: Vec<String>,
    /// Model of sessions for which nobody names one, as `provider/model`. Absent when no model is set
    /// up on the computer that runs this service, so that no session could answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
}

// ------------------------------------------------------------------ sessions

/// A configuration source a session may load. SDK sessions load none unless
/// named (SDK-15).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConfigSource {
    /// The user's config file.
    User,
    /// Only what restricts in the computer's and the user's config files: their deny rules, the user's budgets, and
    /// having every call reviewed. For sessions nobody asked to load the rest into.
    UserLimits,
    /// The workspace's `.stewpot/` config, subject to project trust.
    Project,
    /// A named folder or repository: its config, MCP server file and skills.
    Folder {
        /// Absolute path.
        path: String,
    },
    /// Another harness's files found in the workspace (XH-1).
    Import {
        /// Ecosystem: `agents`, `claude`, `codex` or `cursor`.
        ecosystem: String,
    },
    /// An installed plugin, also without the rest of the user's configuration. One that the user turned
    /// off, or a project does, stays off (PLG-4).
    Plugin {
        /// Its name.
        name: String,
    },
    /// Not this plugin, although it is on for the user.
    WithoutPlugin {
        /// Its name.
        name: String,
    },
}

/// A rule as clients write it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RuleSpec {
    /// Rule ID.
    pub id: String,
    /// For an allow rule: it also counts for risky calls after untrusted content was read, unless the
    /// setting is `ask` (SEC-5). A project's rule cannot say this.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub after_untrusted: bool,
    /// What it matches.
    #[serde(flatten)]
    pub matcher: MatcherSpec,
}

/// A rule's condition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "match", rename_all = "snake_case")]
pub enum MatcherSpec {
    /// Tool name glob.
    Tool {
        /// Glob.
        tool: String,
    },
    /// A command, after shell parsing.
    Command {
        /// Program glob.
        program: String,
        /// Argument globs that must each match some argument.
        #[serde(default)]
        args: Vec<String>,
    },
    /// A path read or written. Globs; `workspace/` and `~/` prefixes are expanded.
    Path {
        /// Glob.
        path: String,
    },
    /// A path read.
    Read {
        /// Glob.
        path: String,
    },
    /// A path written.
    Write {
        /// Glob.
        path: String,
    },
    /// A host; `*.domain` matches subdomains.
    Host {
        /// Host pattern.
        host: String,
    },
    /// An MCP server and tool.
    Mcp {
        /// Server glob.
        server: String,
        /// Tool glob.
        #[serde(default = "star")]
        tool: String,
    },
}

impl MatcherSpec {
    /// Why this can never match: a path that says no folder is compared with full ones, and a deny rule with it would
    /// protect nothing.
    pub fn problem(&self) -> Option<String> {
        let (MatcherSpec::Path { path: p } | MatcherSpec::Read { path: p } | MatcherSpec::Write { path: p }) = self else { return None };
        let drive = matches!(p.as_bytes(), [d, b':', b'/' | b'\\', ..] if d.is_ascii_alphabetic());
        let begins = ["workspace/", "scratch/", "shared:", "~/", "/", "\\", "*"].iter().any(|b| p.starts_with(b));
        (!drive && !begins && p != "workspace" && p != "scratch")
            .then(|| format!("{p:?} does not say which folder it is in; begin it with workspace/, scratch/, ~/, a full path or *"))
    }
}

fn star() -> String {
    "*".into()
}

/// `session/create` parameters.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionCreateParams {
    /// Workspace root, absolute.
    pub workspace: String,
    /// Mode. Defaults to `manual`. `dangerous` needs the change_mode scope (POL-16).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// Model, as `provider/model` or a bare model name for the default provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Model that reviews calls in auto mode (MDL-2). Defaults to the configured reviewer, then
    /// to the session's model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_model: Option<String>,
    /// A reviewer that a connected program serves with `program/serve`, by its name. It is asked instead of a model.
    /// Needs the change_mode scope (SDK-8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    /// Memory that a connected program serves with `program/serve`, by its name, instead of the usual one (SDK-8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    /// Who sums up a long conversation: a part that a connected program serves with `program/serve`, by its name. If it does
    /// not, the model does (CTX-2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summarizer: Option<String>,
    /// In auto mode, send every call to the reviewer, including read-only calls and calls an
    /// allow rule matches. Configuration can also turn this on; a session cannot turn that off.
    #[serde(default)]
    pub review_all: bool,
    /// What happens to risky calls after untrusted content is read (SEC-5). Defaults to the configured
    /// one. Anything but `ask` needs the change_mode scope, and nothing goes below what the
    /// administrator set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_untrusted: Option<AfterUntrusted>,
    /// What is hidden of sensitive information (MSK-4), instead of what the configuration says.
    /// Nothing goes below what the administrator set, and hiding less than the defaults needs the
    /// change_mode scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub masking: Option<crate::masking::MaskingSpec>,
    /// Guardrails for this session, besides those of the configuration (GRD-1). It cannot name programs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guardrails: Option<crate::guardrails::GuardrailsSpec>,
    /// Names of the project's checks that this session does without, or `*` for all (CHK-1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skip_checks: Vec<String>,
    /// Names of scratchpads that this session shares with others of the user: letters, digits, `-` and `_`. One that is
    /// not there yet is made. Needs the answer_approvals scope (SCR-8).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_scratch: Vec<String>,
    /// Somebody other than the user writes the turns, such as another company's agent. The session
    /// then counts as having read untrusted content from its start.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub untrusted_input: bool,
    /// How many agents called each other before this session. Counts like nesting of subagents, so
    /// that agents cannot start each other without an end.
    #[serde(default, skip_serializing_if = "no_depth")]
    pub depth: u32,
    /// The user's own guidance for the reviewer, added to any from configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_guidance: Option<String>,
    /// Extra system prompt text appended to the built-in one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    /// Built-in tools to enable, by name. Defaults to all four roles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    /// Configuration sources to load. Empty means none (SDK-15).
    #[serde(default)]
    pub config_sources: Vec<ConfigSource>,
    /// Extra deny rules.
    #[serde(default)]
    pub deny: Vec<RuleSpec>,
    /// Extra allow rules. They need the answer_approvals scope.
    #[serde(default)]
    pub allow: Vec<RuleSpec>,
    /// Flag settings (SDK session option).
    #[serde(default)]
    pub flags: Vec<FlagSetting>,
    /// Budgets.
    #[serde(default)]
    pub budgets: Budgets,
    /// Human-readable name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Agent this session belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// MCP servers to connect besides those of the loaded configuration. Needs the administer scope:
    /// one with a command is a program on this computer, and its entry says what the sandbox lets it do.
    #[serde(default)]
    pub mcp_servers: Vec<McpServerSpec>,
    /// Names of credentials the user stored that shell commands of this session may use without
    /// having them. Needs the administer scope and a sandbox. None by default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<String>,
    /// Sessions and agents it may write to or give tasks to, by name or session ID; `*` stands for all. Absent: all of its owner's.
    /// Its subagents keep to the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peers: Option<Vec<String>>,
    /// Sessions and agents it takes messages and tasks from, by name or session ID; `*` stands for all. Absent: all of its owner's.
    /// The user can always write to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hears: Option<Vec<String>>,
    /// Acknowledge that no sandbox backend is available (SBX-7).
    #[serde(default)]
    pub acknowledge_no_sandbox: bool,
    /// Work in an own copy of the workspace, which `copy/apply` brings back. Without it the
    /// configuration decides, and by default the session works in the workspace itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_copy: Option<bool>,
    /// Idempotency key (PROTO-12): creating again with the same key returns the first session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// `session/trace` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionTraceResult {
    /// The turns, model calls and tool calls of the session and its subagents, as one OTLP request in JSON,
    /// which Jaeger and others can read. It has names, times, counts and cost, and no content (WEB-3).
    pub trace: serde_json::Value,
}

/// An MCP server definition (MCP-10).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpServerSpec {
    /// Name used in tool names and rules.
    pub name: String,
    /// Command for stdio servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Arguments for stdio servers.
    #[serde(default)]
    pub args: Vec<String>,
    /// Environment variables passed to a stdio server.
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    /// Working folder of a stdio server. By default a folder of its own, for a project's server the
    /// project; without a sandbox the one Stewpot runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// URL for Streamable HTTP servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Headers sent to `url`. Those that HTTP and MCP need win over them.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub headers: std::collections::BTreeMap<String, String>,
    /// Tools to expose; empty means all.
    #[serde(default)]
    pub enabled_tools: Vec<String>,
    /// Trust level: `untrusted` (default) or `trusted`.
    #[serde(default = "untrusted")]
    pub trust: String,
    /// `shared` or `per_session` (MCP-22).
    #[serde(default = "shared")]
    pub instance: String,
    /// Offer the skills that the server publishes to the agent. The user is asked before one is first used,
    /// and again when it changed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skills: bool,
    /// What a stdio server may use besides its own folder (TOOL-6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxGrant>,
}

/// What a program that runs beside the agent, such as a local MCP server, may use besides what the
/// sandbox gives it anyway.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SandboxGrant {
    /// Hosts it may reach, such as `api.example.com` or `*.example.com`; `*` means the whole network.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub network: Vec<String>,
    /// Files and folders it may read: absolute, or starting with `~/`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<String>,
    /// Files and folders it may read and change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write: Vec<String>,
    /// Run it outside the sandbox, with everything the user can do.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
}

fn untrusted() -> String {
    "untrusted".into()
}
fn shared() -> String {
    "shared".into()
}

/// Parameters naming one session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionRef {
    /// Session ID.
    pub session_id: SessionId,
}

/// `session/resume` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionResumeParams {
    /// Session ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// Or a name that resolves to it (SID-12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Confirm dangerous mode again (SID-11). Needs the change_mode scope.
    #[serde(default)]
    pub confirm_dangerous: bool,
}

/// `session/fork` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionForkParams {
    /// Session to fork.
    pub session_id: SessionId,
    /// Fork after this event; defaults to the latest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_seq: Option<u64>,
    /// Fork a session whose log is damaged, from the events before the damage. The damaged log
    /// is left as it is.
    #[serde(default)]
    pub salvage: bool,
    /// Give the fork an own copy of the folder the session works in. Without it both work in the
    /// same one.
    #[serde(default)]
    pub own_copy: bool,
    /// The shared scratchpads of the fork, as in `session/create`. It has none of those of the session unless they are
    /// named here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_scratch: Vec<String>,
}

/// `session/list` parameters (SID-12).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionListParams {
    /// Only sessions in this workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Only sessions of this agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Created at or after this time, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// Created before this time, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}

/// `session/list` result.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionListResult {
    /// Matching sessions the client may see.
    pub sessions: Vec<SessionInfo>,
}

/// `session/set_model` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionSetModelParams {
    /// Session.
    pub session_id: SessionId,
    /// Model for the next turn on, as `provider/model`. A running turn keeps the one it has.
    pub model: String,
}

/// `session/set_reviewer` parameters (CLD-52).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionSetReviewerParams {
    /// Session.
    pub session_id: SessionId,
    /// Model that reviews calls in auto mode from the next call on, as `provider/model`. Without one, that of the settings,
    /// or else the session's own.
    #[serde(default)]
    pub model: Option<String>,
}

/// `session/set_limits` parameters: other budgets and rules for a session that exists (PROTO-10). What is
/// given replaces all the session has of it; what is left out stays. Those of the settings and of the
/// administrator stay too.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionSetLimitsParams {
    /// Session. Not a subagent: it has what the session that started it has.
    pub session_id: SessionId,
    /// Budgets. A running turn heeds them from its next step on, its time from the next turn on. Raising or
    /// lifting one needs the change_mode scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budgets: Option<Budgets>,
    /// Deny rules of the session. They count from the next call on, also for its subagents. Taking one away
    /// needs the change_mode scope, and running subagents keep it. Programs that run already, such as MCP
    /// servers, keep the sandbox they started with until the session is opened again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<Vec<RuleSpec>>,
    /// Allow rules of the session. A new one needs the answer_approvals scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<RuleSpec>>,
    /// Whom it may write to, see [`SessionCreateParams::peers`]. `*` alone lifts the limit. Naming more needs the change_mode scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peers: Option<Vec<String>>,
    /// Whom it takes messages from, see [`SessionCreateParams::hears`]. `*` alone lifts the limit. Naming more needs the change_mode scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hears: Option<Vec<String>>,
}

/// `session/ask` parameters: a side question (SID-13).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionAskParams {
    /// Session.
    pub session_id: SessionId,
    /// What to ask. The session's model answers from what the session knows, without tools. A running
    /// turn goes on meanwhile, and the agent sees neither the question nor the answer.
    pub question: String,
}

/// `session/ask` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionAskResult {
    /// The answer, as Markdown.
    pub answer: String,
}

/// `session/rewind` parameters (STB-3).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionRewindParams {
    /// Session.
    pub session_id: SessionId,
    /// Checkpoint to restore: one of this session, or of a session it was forked from.
    pub checkpoint_id: String,
    /// Only say what would happen. Changes no file and starts no session.
    #[serde(default)]
    pub preview: bool,
    /// Files to restore although someone else changed them after the agent did. Each has to be
    /// named; their present content is kept in the `undo` checkpoint.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overwrite: Vec<String>,
}

/// `session/rewind` result: files are restored in place and the conversation
/// continues in a fork taken just before the checkpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionRewindResult {
    /// Files restored. Empty for a preview.
    pub files: Vec<String>,
    /// The fork holding the rewound conversation; for a preview, the session itself.
    pub session: SessionInfo,
    /// What was done with each file, or would be.
    #[serde(default)]
    pub changes: Vec<RewindChange>,
    /// What a rewind does not cover: changes that were not kept, and parts of the folder nobody
    /// looks into. When this is not empty, the folder may differ from how it was.
    #[serde(default)]
    pub left_out: Vec<LeftOut>,
    /// Checkpoint that undoes this rewind, when it changed a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<String>,
}

/// One file in a rewind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RewindChange {
    /// The file or folder.
    pub path: String,
    /// What brings it back to the checkpoint.
    pub action: RewindAction,
    /// Why it is left as it is, if it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
}

/// What a rewind does with a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RewindAction {
    /// Was deleted, and comes back.
    Create,
    /// Gets its earlier content, link target or permissions back.
    Replace,
    /// Was not there, and goes away.
    Remove,
}

// ------------------------------------------------------------------ replay

/// Where a replay gets the results of tool calls from (TEL-7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReplayTools {
    /// Reading, searching, editing and commands run again, in an own copy of the project and without
    /// network. Everything else is answered from the record. Needs a sandbox.
    #[default]
    Copy,
    /// Nothing runs: every call is answered from the record.
    Record,
}

/// `session/replay` parameters (TEL-7). What is left out stays as it was recorded.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionReplayParams {
    /// The recorded session. It is only read.
    pub session_id: SessionId,
    /// Another model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Another mode. `auto` needs the change_mode scope; `dangerous` is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// Text to add at the end of the system prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Build the system prompt from the instructions, skills and memory of now, not from the record.
    #[serde(default)]
    pub current_prompt: bool,
    /// Another first request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    /// More deny rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<RuleSpec>,
    /// Where tool results come from.
    #[serde(default)]
    pub tools: ReplayTools,
    /// Budgets of the whole replay. There is always one for tokens and one for cost.
    #[serde(default)]
    pub budgets: Budgets,
    /// Only say what it would do and may cost. Starts nothing.
    #[serde(default)]
    pub preview: bool,
    /// Make the session and its copy of the project, but send it nothing.
    #[serde(default)]
    pub hold: bool,
}

/// `session/replay` result. The replay goes on in the background and ends with `replay.finished`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionReplayResult {
    /// The new session; for a preview, the recorded one.
    pub session: SessionInfo,
    /// Turns it will send.
    pub turns: u32,
    /// The recorded run.
    pub recorded: RunFigures,
    /// The limits. A model call that has begun when one is reached still counts, so the last one can go over.
    pub budgets: Budgets,
    /// Files put back in the copy to how they were before the recorded session changed them.
    #[serde(default)]
    pub put_back: Vec<String>,
    /// Files that could not be put back: the replay starts with what is there now.
    #[serde(default)]
    pub left_out: Vec<LeftOut>,
}

/// What a run took and came to.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunFigures {
    /// Model it ended with.
    pub model: String,
    /// Turns.
    pub turns: u32,
    /// Answers of the model.
    pub steps: u32,
    /// Tool calls.
    pub calls: u32,
    /// Calls that were refused.
    pub refused: u32,
    /// Calls that failed.
    pub failed: u32,
    /// Tokens, and cost when the price is known.
    pub usage: Usage,
    /// Time its turns took, with waiting for a person.
    pub duration_ms: u64,
    /// Its last answer, cut when it is long.
    pub answer: String,
}

/// How a replay differs from its record.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReplayReport {
    /// The recorded session.
    pub of: SessionId,
    /// `finished`, or why it stopped before the end: `budget`, `interrupted`, `error`, `rejected`, `paused` or `stuck`.
    pub reason: String,
    /// Recorded turns that were not sent.
    pub turns_left: u32,
    /// The recorded run.
    pub recorded: RunFigures,
    /// This run.
    pub replayed: RunFigures,
    /// Calls both runs made, with the same input.
    pub same_calls: u32,
    /// Where the calls of the two runs part for the first time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_difference: Option<ReplayDifference>,
    /// Calls answered from the record.
    pub from_record: u32,
    /// Calls that ran in the copy.
    pub ran: u32,
    /// Calls that were not made, because the record has no answer to them. Tool names, once per call.
    #[serde(default)]
    pub not_in_record: Vec<String>,
    /// Calls a person would have had to decide, and which were refused.
    pub needed_person: u32,
}

/// Where two runs part.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReplayDifference {
    /// Which call, from 1.
    pub call: u32,
    /// The recorded call, cut when it is long. Without one, the recorded run had ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded: Option<String>,
    /// The call of this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replayed: Option<String>,
}

// ------------------------------------------------------------------ copies

/// `copy/list` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CopyListParams {
    /// Only copies of this folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// An own copy of a workspace, in which a session or subagent works.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CopyInfo {
    /// Copy ID.
    pub copy_id: String,
    /// The folder of the copy.
    pub path: String,
    /// The folder it is a copy of, to which its changes go. For a subagent of a session that works
    /// in a copy, that copy.
    pub source: String,
    /// The session it was made for.
    pub session_id: SessionId,
    /// Creation time, RFC 3339.
    pub created_at: String,
    /// Files that differ and are not in the source.
    pub changed: u64,
    /// Discarding it would lose something: such files, commits, or parts nobody can look into.
    pub unmerged: bool,
    /// Commits were made in it. They are not brought back, only files are.
    pub commits: bool,
    /// Why nobody can tell what changed, if so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// `copy/list` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CopyListResult {
    /// Copies, oldest first.
    pub copies: Vec<CopyInfo>,
}

/// `copy/diff` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CopyDiffParams {
    /// Copy ID.
    pub copy_id: String,
    /// Only these files. Empty means all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

/// One file that differs between a copy and its source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CopyChange {
    /// The file, relative to the folder.
    pub path: String,
    /// What happens to it in the source when it is brought back.
    pub action: RewindAction,
    /// Why it is left as it is, if it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
    /// The commands that prepared the copy changed this file as well. That part comes along when it is
    /// brought back, and the diff has it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_setup: bool,
    /// From the source as it is now to the copy, as a unified diff; or what kind of change it is,
    /// when there is no text to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
}

/// `copy/diff` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CopyDiffResult {
    /// The copy.
    pub copy: CopyInfo,
    /// Files that differ.
    pub changes: Vec<CopyChange>,
    /// What is not covered: it is not in the copy, or is not brought back.
    #[serde(default)]
    pub left_out: Vec<LeftOut>,
}

/// `copy/apply` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CopyApplyParams {
    /// Copy ID.
    pub copy_id: String,
    /// Only these files. Empty means all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Files to replace although they were changed in the source since the copy was made. Each has
    /// to be named.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overwrite: Vec<String>,
    /// Only say what would happen.
    #[serde(default)]
    pub preview: bool,
}

/// `copy/apply` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CopyApplyResult {
    /// Files brought back. Empty for a preview.
    pub files: Vec<String>,
    /// What was done with each file, or would be.
    pub changes: Vec<CopyChange>,
    /// What is not covered.
    #[serde(default)]
    pub left_out: Vec<LeftOut>,
    /// Folder with the files of the source as they were before, when any was replaced or removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced: Option<String>,
}

/// `copy/discard` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CopyDiscardParams {
    /// Copy ID.
    pub copy_id: String,
    /// Also when it holds work that was not brought back, which is then gone.
    #[serde(default)]
    pub unmerged: bool,
}

/// `snapshot/create` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotCreateParams {
    /// The folder, as an absolute path.
    pub workspace: String,
    /// What to call it, such as `before the move`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// A snapshot of a folder: its files as they were at one moment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotInfo {
    /// Snapshot ID.
    pub snapshot_id: String,
    /// What somebody called it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The folder.
    pub workspace: String,
    /// When it was taken, RFC 3339.
    pub created_at: String,
    /// It was taken by itself before somebody went back to the one with this name. Only the newest of these stay.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub before_restore: bool,
    /// Files and links in it.
    pub files: u64,
    /// Size of its files together. Where the disk can share space between files, it takes much less.
    pub bytes: u64,
}

/// `snapshot/list` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotListParams {
    /// Only snapshots of this folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// `snapshot/list` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotListResult {
    /// Snapshots, oldest first.
    pub snapshots: Vec<SnapshotInfo>,
}

/// `snapshot/diff` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotDiffParams {
    /// Snapshot ID.
    pub snapshot_id: String,
    /// Only these files. Empty means all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

/// `snapshot/diff` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotDiffResult {
    /// The snapshot.
    pub snapshot: SnapshotInfo,
    /// Names how all files are in the snapshot and in the folder now. Give it back as `seen` when going back.
    pub state: String,
    /// What going back to it would change in the folder, with diffs from now to the snapshot.
    pub changes: Vec<CopyChange>,
    /// What stays as it is, as snapshots do not have it.
    #[serde(default)]
    pub left_out: Vec<LeftOut>,
}

/// `snapshot/restore` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotRestoreParams {
    /// Snapshot ID.
    pub snapshot_id: String,
    /// Only these files. Empty means all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// The `state` of the diff that somebody looked at. If a file changed since, nothing is done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<String>,
}

/// `snapshot/restore` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotRestoreResult {
    /// Files that are as in the snapshot now.
    pub files: Vec<String>,
    /// What became of each file that differed.
    pub changes: Vec<CopyChange>,
    /// What stays as it is, as snapshots do not have it.
    #[serde(default)]
    pub left_out: Vec<LeftOut>,
    /// The snapshot of the folder as it was before. Going back to that one undoes this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<String>,
}

/// Parameters naming one snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotRef {
    /// Snapshot ID.
    pub snapshot_id: String,
}

/// `untrusted/list` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UntrustedListParams {
    /// Only files in this folder. All when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// `untrusted/forget` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UntrustedForgetParams {
    /// Folder the files are in.
    pub workspace: String,
    /// Files or folders in it that the user has looked at. Empty means all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

/// `untrusted/list` and `untrusted/forget` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UntrustedListResult {
    /// Files, and folders as a whole, last changed by a session that had read untrusted content: those
    /// there are, or those that no longer count as such. A session that reads one counts as having
    /// read untrusted content too (SEC-5).
    pub files: Vec<String>,
}

// ------------------------------------------------------------------ turns

/// `turn/send` parameters.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TurnSendParams {
    /// Session.
    pub session_id: SessionId,
    /// User message.
    pub text: String,
    /// JSON Schema the final answer must match (SDK-7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<serde_json::Value>,
    /// Idempotency key (PROTO-12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Pictures and PDFs that go with it (ATT-1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentInput>,
    /// Start this command of `command/list` (PLG-13). `text` is then what goes after its name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// `turn/send` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnSendResult {
    /// Turn ID.
    pub turn_id: String,
}

/// `turn/steer` parameters (PROTO-6).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnSteerParams {
    /// Session.
    pub session_id: SessionId,
    /// Message queued for the next step boundary. If the turn ends before it is read, or none is
    /// running, it starts the next turn.
    pub text: String,
    /// Pictures and PDFs that go with it (ATT-1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentInput>,
}

// ------------------------------------------------------------------ events

/// `events/subscribe` parameters (PROTO-7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventsSubscribeParams {
    /// Session.
    pub session_id: SessionId,
    /// First sequence number to send; 1 replays everything.
    #[serde(default = "one")]
    pub from_seq: u64,
}

fn no_depth(d: &u32) -> bool {
    *d == 0
}

fn one() -> u64 {
    1
}

/// `events/subscribe` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventsSubscribeResult {
    /// Subscription ID carried by each `event` notification.
    pub subscription: String,
}

/// `events/read` parameters: fetch stored events without subscribing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventsReadParams {
    /// Session.
    pub session_id: SessionId,
    /// First sequence number.
    #[serde(default = "one")]
    pub from_seq: u64,
    /// Most events to return.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

/// `events/read` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventsReadResult {
    /// Events, in order.
    pub events: Vec<Event>,
}

// ------------------------------------------------------------------ approvals

/// `approval/respond` parameters (CSEC-8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalRespondParams {
    /// Session.
    pub session_id: SessionId,
    /// Request being answered.
    pub request_id: String,
    /// Answer.
    pub decision: ApprovalDecision,
    /// `state` of the `approval/preview` that the user saw. When the file has changed since, the
    /// answer is refused with `conflict` and the request stays open. When it changes after that and
    /// before the call, the call fails and writes nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<String>,
    /// Only with `reject`: why, or what to do instead. The agent reads it. At most 2,000 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Only with `reject`, for a program that has nobody to ask: the agent is told that nobody answered, and not that the user said no.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unanswered: bool,
}

/// `question/respond` parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QuestionRespondParams {
    /// Session.
    pub session_id: SessionId,
    /// Request being answered.
    pub request_id: String,
    /// What the user chose.
    pub action: QuestionAction,
    /// With `accept`: the values of the form, by field name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<serde_json::Map<String, serde_json::Value>>,
}

/// How the user answers a question.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuestionAction {
    /// Agree, and send what was filled in.
    Accept,
    /// Say no.
    Decline,
    /// Close the question without a choice.
    Cancel,
}

/// One thing to fill in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FormField {
    /// Key in the answer.
    pub name: String,
    /// Name to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Explanation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Kind of value.
    pub kind: FieldKind,
    /// Whether it may not be left out.
    #[serde(default)]
    pub required: bool,
    /// For text: `email`, `uri`, `date` or `date-time`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// Smallest number, shortest text or fewest choices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    /// Largest number, longest text or most choices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    /// The choices.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<FormOption>,
    /// Value to start with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<serde_json::Value>,
}

/// Kinds of [`FormField`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    /// Text.
    Text,
    /// A number.
    Number,
    /// A whole number.
    Integer,
    /// Yes or no.
    Boolean,
    /// One of `options`.
    Choice,
    /// Any of `options`, as a list.
    Choices,
}

/// A choice in a [`FormField`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FormOption {
    /// Value to answer with.
    pub value: String,
    /// Name to show, when it differs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

// ------------------------------------------------------------------ tools

/// `tool/register` parameters: a client-side tool (SDK-4).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ToolRegisterParams {
    /// Session the tool belongs to.
    pub session_id: SessionId,
    /// The tool. Its `kind` is forced to `client`.
    pub spec: ToolSpec,
}

/// `tool/list` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ToolListResult {
    /// Tools active in the session.
    pub tools: Vec<ToolSpec>,
}

/// `tool/result` parameters: the result of a client-side tool call.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ToolResultParams {
    /// Session.
    pub session_id: SessionId,
    /// Call ID from `tool.requested`.
    pub call_id: String,
    /// Output text.
    pub output: String,
    /// True when the call failed.
    #[serde(default)]
    pub is_error: bool,
    /// What people see with it. The model gets only `output`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ui: Vec<UiContent>,
}

/// Something to show with the result of a tool (ADP-7). Clients get it as `ui.block`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UiContent {
    /// What `payload` is: `stewpot.blocks` for `{"blocks": [...]}` with the parts of a panel, except buttons and forms, or
    /// another format that some client knows, such as `a2ui`.
    pub format: String,
    /// The payload.
    pub payload: serde_json::Value,
    /// Text for clients that do not know the format. `stewpot.blocks` has one without it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fallback_text: String,
}

// ------------------------------------------------------------------ hooks

/// When a hook of a client is told of a tool call (SDK-5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookMoment {
    /// Before it is decided on. The call waits for `hook/result`.
    PreTool,
    /// After it ended. Nobody waits for an answer.
    PostTool,
}

/// `hook/register` parameters: a hook that runs in a client (SDK-5). It stays with the session, also when
/// the client is gone: calls it wants to see are then refused.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HookRegisterParams {
    /// Session it is for, with its subagents.
    pub session_id: SessionId,
    /// Its name, for the log and for people. One with the same name takes the place of the first.
    pub name: String,
    /// When it wants to be told.
    pub at: Vec<HookMoment>,
    /// Which tools, as names with `*`. All when empty.
    #[serde(default)]
    pub tools: Vec<String>,
    /// How long it may take to answer, in milliseconds: 60000 when absent, and at most 600000. The call is
    /// refused after that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// `hook/register` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HookRegisterResult {
    /// ID of this registration, another one each time. Questions with another ID are for a hook of the same
    /// name that another program registered: leave them alone.
    pub registration: String,
}

/// `hook/unregister` parameters.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HookUnregisterParams {
    /// Session.
    pub session_id: SessionId,
    /// Name of the hook.
    pub name: String,
}

/// What a hook says to a tool call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookDecision {
    /// It has nothing against it. The policy decides as it would without the hook.
    Continue,
    /// The call is not to run.
    Reject,
    /// The user decides, even if a rule allows the call.
    Ask,
}

/// `hook/result` parameters: the answer to a `hook.requested` event from before a call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HookResultParams {
    /// Session the hook is registered in.
    pub session_id: SessionId,
    /// ID from `hook.requested`.
    pub request_id: String,
    /// What it says.
    pub decision: HookDecision,
    /// Why, for the model, the user and the log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The whole input the tool should get instead, with `continue`. It is checked like the first one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<serde_json::Value>,
}

// ------------------------------------------------------------------ policy

/// `mode/set` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModeSetParams {
    /// Session.
    pub session_id: SessionId,
    /// New mode.
    pub mode: Mode,
}

/// `policy/get` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PolicyGetResult {
    /// Mode.
    pub mode: Mode,
    /// Deny rule IDs, with their layer.
    pub deny: Vec<String>,
    /// Allow rule IDs, with their layer.
    pub allow: Vec<String>,
    /// Active sandbox backend.
    pub sandbox: String,
    /// What happens to risky calls after untrusted content was read.
    #[serde(default)]
    pub after_untrusted: AfterUntrusted,
}

/// A hypothetical call for `policy/explain` (POL-20).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PolicyExplainParams {
    /// Session whose policy to use.
    pub session_id: SessionId,
    /// Tool name.
    pub tool: String,
    /// Tool input.
    pub input: serde_json::Value,
}

/// `policy/explain` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PolicyExplainResult {
    /// What would happen.
    pub decision: DecisionKind,
    /// What would decide it.
    pub source: DecisionSource,
    /// Deciding rule, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// Reason.
    pub reason: String,
    /// The effect the call was planned with.
    pub effect: Effect,
}

/// `policy/simulate` parameters (CLD-59): what calls of earlier sessions would have met with other rules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PolicySimulateParams {
    /// Session whose rules, tools and folder are used. They stay as they are.
    pub session_id: SessionId,
    /// Deny rules to add.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<RuleSpec>,
    /// Allow rules to add.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<RuleSpec>,
    /// IDs of rules to leave out. Not of built-in rules or those of the administrator, which nobody can take away.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without: Vec<String>,
    /// Another mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// How many sessions of the same folder to look at, the newest first: 20 if absent, at most 200.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<u32>,
}

/// `policy/simulate` result. Hooks, guardrails, what a reviewer or a person said and the care after untrusted content are left out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PolicySimulateResult {
    /// Sessions looked at.
    pub sessions: u32,
    /// Calls judged.
    pub calls: u64,
    /// Calls left out, as their tool is gone or does not take them any more.
    pub skipped: u64,
    /// What the rules make of them now.
    pub before: DecisionCounts,
    /// What the changed rules would make of them.
    pub after: DecisionCounts,
    /// Calls that would end differently.
    pub changed: u64,
    /// The first of those, from the newest session on.
    pub items: Vec<SimulatedCall>,
}

/// How many calls end how.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionCounts {
    /// They run.
    pub approved: u64,
    /// They are refused.
    pub rejected: u64,
    /// The user is asked.
    pub needs_user: u64,
    /// The reviewer model is asked.
    pub needs_review: u64,
}

/// A call that other rules would treat differently.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SimulatedCall {
    /// Its session.
    pub session_id: SessionId,
    /// Its place in the log of that session.
    pub seq: u64,
    /// Tool.
    pub tool: String,
    /// Its command, path or address, or else the start of the input as JSON.
    pub call: String,
    /// With the rules as they are.
    pub was: DecisionKind,
    /// With the changed rules.
    pub now: DecisionKind,
    /// The rule that would decide, if one does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// Why.
    pub reason: String,
}

// ------------------------------------------------------------------ config

/// `config/explain` result (TOOL-14, XH-12).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigExplainResult {
    /// Each loaded item and its origin.
    pub items: Vec<ConfigItem>,
    /// Each skipped item and why.
    pub skipped: Vec<ConfigItem>,
}

/// `settings/list` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SettingsListParams {
    /// Folder whose configuration counts too, if the user trusted it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// `settings/list` result (CFG-10). It holds names of rules and never words, patterns, commands or keys.
///
/// No method changes a setting: the web app has an address of its own for that, which a person opens
/// with a code from the computer that runs Stewpot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SettingsListResult {
    /// Stands for the user's file as it was read. A change names it, so that it is not made to another one.
    pub version: String,
    /// The user's file.
    pub file: String,
    /// The administrator's file, if there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub administrator: Option<String>,
    /// Why the files cannot be used. No session starts then, and the lists are empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Every setting that somebody set or locked.
    pub settings: Vec<SettingShown>,
    /// Those that a person can change in the web app, also when nobody set them.
    pub changeable: Vec<SettingChoice>,
    /// What does not count, and why.
    pub left_out: Vec<String>,
}

/// One setting that counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SettingShown {
    /// Its name, as in the file.
    pub key: String,
    /// Its value, or the names of what is in it.
    pub value: String,
    /// `administrator`, `user`, `project` or `built-in`.
    pub from: String,
    /// `locked`, `limited`, or empty.
    pub held: String,
}

/// One setting that can be changed in the web app.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SettingChoice {
    /// Its name.
    pub key: String,
    /// What can be chosen.
    pub kind: SettingKind,
    /// For a choice: the values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// What counts, without that of a project. Null: nobody set it. For masking, `mixed` when not the
    /// same thing happens everywhere.
    pub now: serde_json::Value,
    /// Whether the user's file sets it.
    pub own: bool,
    /// Whose value it is: `administrator`, `user` or `built-in`.
    pub from: String,
    /// `locked`: it cannot be changed. `limited`: it can only be made stricter than what the
    /// administrator set.
    pub held: String,
    /// What it is about, for guardrails and external agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// When a change counts.
    pub counts: SettingCounts,
}

/// What can be chosen for a setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SettingKind {
    /// A model, as `provider/model`.
    Model,
    /// One of the options.
    Choice,
    /// On or off.
    Switch,
    /// A list of hosts.
    Hosts,
}

/// When a change of a setting counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SettingCounts {
    /// For sessions that are new.
    NewSessions,
    /// For sessions that start or are opened again. Those that are open keep what they have.
    OpenedSessions,
    /// At once, for everything this service connects to and each command it starts.
    AtOnce,
}

/// One configuration item.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigItem {
    /// Kind: `rule`, `tool`, `hook`, `mcp_server`, `skill`, `instructions`, `flag`.
    pub kind: String,
    /// Name.
    pub name: String,
    /// Where it came from.
    pub origin: String,
    /// Why it was skipped or which one won.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `config/get` result: the caller's own configuration only (SDK-17).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigGetResult {
    /// Sources the session loaded.
    pub sources: Vec<ConfigSource>,
    /// Mode.
    pub mode: Option<Mode>,
    /// Model.
    pub model: Option<String>,
    /// Flags.
    pub flags: Vec<FlagState>,
    /// Budgets.
    pub budgets: Budgets,
    /// Deny rules of the session itself. `policy/get` names all that count.
    #[serde(default)]
    pub deny: Vec<RuleSpec>,
    /// Allow rules of the session itself.
    #[serde(default)]
    pub allow: Vec<RuleSpec>,
    /// Whom it may write to, if that is limited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peers: Option<Vec<String>>,
    /// Whom it takes messages from, if that is limited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hears: Option<Vec<String>>,
}

/// `flags/list` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FlagsListResult {
    /// Registry.
    pub flags: Vec<FlagDef>,
}

// ------------------------------------------------------------------ tasks

/// Parameters naming one task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskRef {
    /// Session.
    pub session_id: SessionId,
    /// Task.
    pub task_id: String,
}

/// A ready-made way to split work over subagents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TeamPattern {
    /// All tasks at the same time.
    FanOut,
    /// One after the other, each with the result of the one before.
    Pipeline,
    /// One does the only task, another one checks it, until it is approved.
    Review,
}

/// `task/start_team` parameters. The same as the tool `core.team` takes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskStartTeamParams {
    /// Session whose rules, limits and folder the subagents get.
    pub session_id: SessionId,
    /// How the work is split.
    pub pattern: TeamPattern,
    /// The tasks, each complete in itself: up to 16. For `review` exactly one.
    pub tasks: Vec<String>,
    /// Configured subagent that does the tasks. A general one if absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// For `fan_out`: how one more subagent merges the results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub combine: Option<String>,
    /// For `review`: what the result must meet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<String>,
    /// For `review`: configured subagent that checks. A general one if absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    /// For `review`: most attempts, from 1 to 5. 2 if absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounds: Option<u32>,
    /// Work in own copies of the project instead of its folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_copy: Option<bool>,
}

/// `task/list` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskListResult {
    /// Tasks.
    pub tasks: Vec<TaskInfo>,
}

// ------------------------------------------------------------------ messaging

/// `message/send` parameters (MSG-1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageSendParams {
    /// Sending session, or absent for a message from the client itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<SessionId>,
    /// Recipient session.
    pub to: SessionId,
    /// Text.
    pub text: String,
    /// Message ID for de-duplication; generated when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
}

/// `message/send` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageSendResult {
    /// Message ID.
    pub message_id: String,
}

// ------------------------------------------------------------------ scratch

/// `scratch/list` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScratchListResult {
    /// Absolute path of the scratch root.
    pub root: String,
    /// Files, relative to the root.
    pub files: Vec<String>,
    /// What it holds, and the limits. Not from servers before this was added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ScratchUsage>,
    /// The scratchpads it shares with other sessions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared: Vec<SharedScratch>,
}

/// A scratchpad that several sessions share (SCR-8).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SharedScratch {
    /// Its name. Tools and `scratch/read` find a file in it as `shared:NAME/PATH`.
    pub name: String,
    /// Its folder.
    pub root: String,
    /// Files, relative to the folder.
    pub files: Vec<String>,
    /// Bytes on the disk. The limits are those of any scratchpad.
    pub bytes: u64,
}

/// What a scratchpad holds, and the most it may hold. A limit that is not there is off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScratchUsage {
    /// Bytes on the disk.
    pub bytes: u64,
    /// Files, folders and links.
    pub files: u64,
    /// The most bytes in one scratchpad.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    /// The most files in one scratchpad.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_files: Option<u64>,
    /// Bytes in the scratchpads of all sessions. Can be some minutes old.
    pub total_bytes: u64,
    /// The most bytes in all of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_bytes: Option<u64>,
}

/// `scratch/read` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScratchReadParams {
    /// Session.
    pub session_id: SessionId,
    /// Path relative to the scratch root, or `shared:NAME/PATH` in a scratchpad it shares.
    pub path: String,
}

/// A file or folder of the project, for `file/list` and `file/read`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileRef {
    /// Session. Its copy is looked at when it works in one.
    pub session_id: SessionId,
    /// Path relative to the folder of the session, with `/` between names. Empty for the folder itself.
    #[serde(default)]
    pub path: String,
}

/// What an entry of a folder is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    /// A file.
    File,
    /// A folder.
    Folder,
    /// A link. It is not followed.
    Link,
    /// Something else, such as a socket.
    Other,
}

/// An entry of a folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileEntry {
    /// Name, without the folder.
    pub name: String,
    /// What it is.
    pub kind: FileKind,
    /// Bytes of a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// `file/list` result. What a deny rule closes is not in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileListResult {
    /// Absolute path of the folder of the session.
    pub folder: String,
    /// Folders first, then the rest, by name.
    pub entries: Vec<FileEntry>,
    /// Entries that did not fit.
    pub more: u64,
}

/// `file/read` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileReadResult {
    /// The text. Not there when it cannot be shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Bytes of the file.
    pub size: u64,
    /// Something in it is hidden.
    pub hidden: bool,
    /// Why there is no text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// `file/find` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileFindParams {
    /// Session.
    pub session_id: SessionId,
    /// Letters of the path, in order.
    pub query: String,
}

/// `file/find` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileFindResult {
    /// Paths of files, the best first.
    pub paths: Vec<String>,
    /// All folders were looked at. Not so in very large projects.
    pub complete: bool,
}

/// `model/list` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ModelListResult {
    /// The model used when none is named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// What the providers say they have.
    pub models: Vec<ModelInfo>,
    /// Providers that gave no list, and why. Their models still work by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unlisted: Vec<UnlistedProvider>,
}

/// A model that can be chosen.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ModelInfo {
    /// As `provider/model`, for `session/set_model`.
    pub model: String,
    /// Name for people, as the provider says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Tokens its context holds, if the provider says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
}

/// A provider without a list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnlistedProvider {
    /// Provider.
    pub provider: String,
    /// Why.
    pub why: String,
}

/// `scratch/read` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScratchReadResult {
    /// File content as UTF-8, lossily decoded.
    pub content: String,
}

// ------------------------------------------------------------------ timers and schedules

/// `timer/list` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TimerListResult {
    /// Timers.
    pub timers: Vec<TimerInfo>,
}

/// A timer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TimerInfo {
    /// Timer ID.
    pub timer_id: String,
    /// When it fires, RFC 3339.
    pub fires_at: String,
    /// Note.
    pub note: String,
}

/// `timer/cancel` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TimerCancelParams {
    /// Session.
    pub session_id: SessionId,
    /// Timer.
    pub timer_id: String,
}

/// A schedule (SCH-1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleSpec {
    /// Name.
    pub name: String,
    /// `once:<RFC 3339>`, `every:<seconds>` or `cron:<expression>`.
    pub when: String,
    /// Time zone of a cron expression: an IANA name such as `Europe/Berlin`, `UTC`, or an offset
    /// such as `+05:30`. A time the clock skips runs right after; one that comes twice runs once,
    /// unless the hour field starts with `*`.
    #[serde(default = "utc")]
    pub time_zone: String,
    /// Complete instruction sent as the turn (SCH-4).
    pub prompt: String,
    /// Workspace for new sessions.
    pub workspace: String,
    /// Resume this named session instead of starting a fresh one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<String>,
    /// Mode for runs; never looser than its creator's (SCH-7).
    #[serde(default = "manual")]
    pub mode: Mode,
    /// Missed-run policy: `skip`, `run_once` or `run_all` (SCH-3).
    #[serde(default = "run_once")]
    pub missed: String,
    /// Overlap policy: `skip`, `queue` or `replace`.
    #[serde(default = "skip")]
    pub overlap: String,
    /// Model for runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Built-in tools runs may use; all when absent (SCH-7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    /// Allow rules for runs. Storing them needs the `answer_approvals` scope: they answer approvals
    /// in advance. What the administrator and the user deny when a run starts still wins.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<RuleSpec>,
    /// Deny rules for runs, besides those of the administrator and the user.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<RuleSpec>,
    /// In auto mode, send every call to the reviewer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review_all: bool,
    /// How strict runs are after untrusted content (SEC-5); what the user set when absent. Anything but
    /// `ask` needs the `change_mode` scope. An update cannot lower it; without it, it stays as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_untrusted: Option<AfterUntrusted>,
    /// What one run may use, instead of the user's own budgets. With `resume` only limits of one turn, as the
    /// others add up over all runs of a session.
    #[serde(default, skip_serializing_if = "Budgets::is_empty")]
    pub budgets: Budgets,
}

fn utc() -> String {
    "UTC".into()
}
fn manual() -> Mode {
    Mode::Manual
}
fn run_once() -> String {
    "run_once".into()
}
fn skip() -> String {
    "skip".into()
}

/// What a schedule is when only its name, time, prompt and folder are given.
impl Default for ScheduleSpec {
    fn default() -> Self {
        ScheduleSpec {
            name: String::new(), when: String::new(), time_zone: utc(), prompt: String::new(), workspace: String::new(), resume: None, mode: manual(), missed: run_once(), overlap: skip(),
            model: None, tools: None, allow: vec![], deny: vec![], review_all: false, after_untrusted: None, budgets: Budgets::default(),
        }
    }
}

/// A schedule and its state (SCH-9).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleInfo {
    /// Definition.
    pub spec: ScheduleSpec,
    /// Next fire time. None while it is paused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_fire: Option<String>,
    /// Since when it is paused. Then it runs only when asked to with `schedule/run`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_at: Option<String>,
    /// Recent runs, newest first.
    #[serde(default)]
    pub history: Vec<ScheduleRun>,
    /// Who created it.
    pub created_by: String,
    /// The untrusted content that the session which proposed it had read, and that may be behind its
    /// words. Its runs count as having read untrusted content from the start. An update keeps this.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub untrusted: Vec<UntrustedSource>,
}

/// One run of a schedule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleRun {
    /// When it fired.
    pub at: String,
    /// Session that ran it.
    pub session_id: SessionId,
    /// `ok`, `failed` or `skipped`.
    pub outcome: String,
}

/// Parameters naming one schedule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleRef {
    /// Name.
    pub name: String,
}

/// `schedule/preview` parameters: a time as a schedule has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SchedulePreviewParams {
    /// `once:`, `every:` or `cron:`, as in a schedule.
    pub when: String,
    /// Time zone, as in a schedule.
    pub time_zone: String,
}

/// `schedule/preview` result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SchedulePreviewResult {
    /// The next times, RFC 3339, if it was saved now. At most five; none when it would never run.
    pub next: Vec<String>,
}

/// `telemetry/get` result: where telemetry of this Stewpot goes. Only names of hosts: the rest of an
/// address and the headers can hold a key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TelemetryGetResult {
    /// Each receiver. None: nothing is sent.
    pub to: Vec<TelemetryTarget>,
}

/// One receiver of telemetry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TelemetryTarget {
    /// Host, with its port if it has one of its own.
    pub host: String,
    /// The administrator set it, so the user cannot turn it off.
    pub managed: bool,
    /// Prompts, answers, and what tools read and write are sent as well.
    pub content: bool,
    /// What is sent: `traces`, `metrics`, `logs`.
    pub signals: Vec<String>,
}

/// `schedule/list` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScheduleListResult {
    /// Schedules.
    pub schedules: Vec<ScheduleInfo>,
}

// ------------------------------------------------------------------ notifications

/// What a notification is about. `permission_prompt`, `agent_needs_input` and `agent_completed` are Claude
/// Code's names; the others are Stewpot's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotificationType {
    /// An approval request has waited for some seconds.
    PermissionPrompt,
    /// A question has waited for some seconds.
    AgentNeedsInput,
    /// A scheduled run could not start or did not end well.
    ScheduledRunFailed,
    /// A budget or daily limit stopped an agent.
    BudgetExceeded,
    /// Work the user asked for is over, done or not, and it took a while.
    AgentCompleted,
    /// The program of a plugin has something to say.
    PluginMessage,
    /// The queue of a work board stopped, or one of its tasks did not work.
    BoardStopped,
    /// Sent by `notification/test`.
    Test,
}

impl NotificationType {
    /// Every kind the user can choose.
    pub const CHOICES: [NotificationType; 7] =
        [NotificationType::PermissionPrompt, NotificationType::AgentNeedsInput, NotificationType::ScheduledRunFailed, NotificationType::BudgetExceeded, NotificationType::AgentCompleted, NotificationType::PluginMessage, NotificationType::BoardStopped];

    /// The kinds sent unless the user chose others: all but finished work.
    pub fn usual() -> Vec<NotificationType> {
        Self::CHOICES.into_iter().filter(|k| *k != NotificationType::AgentCompleted).collect()
    }

    /// Name in the protocol and in hooks.
    pub fn as_str(self) -> &'static str {
        match self {
            NotificationType::PermissionPrompt => "permission_prompt",
            NotificationType::AgentNeedsInput => "agent_needs_input",
            NotificationType::ScheduledRunFailed => "scheduled_run_failed",
            NotificationType::BudgetExceeded => "budget_exceeded",
            NotificationType::AgentCompleted => "agent_completed",
            NotificationType::PluginMessage => "plugin_message",
            NotificationType::BoardStopped => "board_stopped",
            NotificationType::Test => "test",
        }
    }

    /// `type` of the webhook: parts with dots between them, as Standard Webhooks recommends.
    pub fn webhook_type(self) -> &'static str {
        match self {
            NotificationType::PermissionPrompt => "notification.permission_prompt",
            NotificationType::AgentNeedsInput => "notification.agent_needs_input",
            NotificationType::ScheduledRunFailed => "notification.scheduled_run_failed",
            NotificationType::BudgetExceeded => "notification.budget_exceeded",
            NotificationType::AgentCompleted => "notification.agent_completed",
            NotificationType::PluginMessage => "notification.plugin_message",
            NotificationType::BoardStopped => "notification.board_stopped",
            NotificationType::Test => "notification.test",
        }
    }
}

/// Something the user should know. It says who and what kind, never what an agent did.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NotificationInfo {
    /// ID, also sent as `webhook-id`.
    pub id: String,
    /// Kind.
    pub notification_type: NotificationType,
    /// One sentence.
    pub message: String,
    /// Agent, or `schedule:<name>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// When, RFC 3339.
    pub created_at: String,
    /// How the webhook went; absent when none was to be sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<NotificationDelivery>,
}

/// How far a webhook is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    /// Not sent yet, or to be tried again.
    Pending,
    /// The receiver took it.
    Delivered,
    /// Given up.
    Failed,
}

/// The delivery of one notification.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NotificationDelivery {
    /// State.
    pub state: DeliveryState,
    /// Times tried.
    pub tries: u32,
    /// What went wrong last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The webhook address that is set, without the parts that may be secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WebhookInfo {
    /// Host and port.
    pub host: String,
    /// It may be inside the network.
    pub allow_internal: bool,
    /// Turned off because the receiver answered 410 Gone.
    pub disabled: bool,
}

/// A browser that gets notifications while the web app is closed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PushDevice {
    /// ID of the signed-in device.
    pub id: String,
    /// The name its user gave it.
    pub label: String,
    /// Host of the push service that passes the messages on. The rest of the address is a secret.
    pub service: String,
    /// Kinds of notifications it gets.
    pub kinds: Vec<NotificationType>,
    /// Its messages name agents and schedules.
    pub names: bool,
    /// Since when, RFC 3339.
    pub since: String,
    /// Why the latest notification did not get there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// `notification/watching` parameters: what the user has before them now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotificationWatchingParams {
    /// The session on the screen. Absent: none any more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

/// `notification/list` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NotificationListResult {
    /// The web app shows notifications.
    pub web: bool,
    /// Kinds the web app shows and the webhook gets.
    #[serde(default)]
    pub kinds: Vec<NotificationType>,
    /// Browsers that get notifications while the web app is closed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub push: Vec<PushDevice>,
    /// Where webhooks go, if anywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook: Option<WebhookInfo>,
    /// Channels of plugins, on or not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<NotificationChannel>,
    /// The latest notifications, newest first.
    pub notifications: Vec<NotificationInfo>,
}

/// A way to be notified that a plugin brings (PLG-16).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotificationChannel {
    /// `PLUGIN.NAME`.
    pub name: String,
    /// What the plugin says about it.
    #[serde(default)]
    pub about: String,
    /// It gets notifications.
    pub on: bool,
    /// Why the latest did not get there, or why none can.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// A webhook address to set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WebhookSpec {
    /// `https` address, or `http` for one inside the network.
    pub url: String,
    /// Allow an address inside the network or on this computer.
    #[serde(default)]
    pub allow_internal: bool,
}

/// `notification/set` parameters. What is absent stays as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotificationSetParams {
    /// Show notifications in the web app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<bool>,
    /// Send them to this address too, signed with a new secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook: Option<WebhookSpec>,
    /// Forget the address.
    #[serde(default)]
    pub webhook_off: bool,
    /// Kinds the web app shows and the webhook gets. Each browser with Web Push has its own choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<NotificationType>>,
    /// All channels of plugins that are to get them, as `PLUGIN.NAME`. The others get none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<Vec<String>>,
    /// Stop Web Push to the devices with these IDs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub push_off: Vec<String>,
}

/// `notification/set` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotificationSetResult {
    /// The web app shows notifications.
    pub web: bool,
    /// Kinds the web app shows and the webhook gets.
    #[serde(default)]
    pub kinds: Vec<NotificationType>,
    /// Where webhooks go, if anywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook: Option<WebhookInfo>,
    /// Channels of plugins, on or not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<NotificationChannel>,
    /// The new signing secret (`whsec_…`), shown only now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

// ------------------------------------------------------------------ open approvals

/// An approval request nobody has answered yet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalInfo {
    /// Session to answer in.
    pub session_id: SessionId,
    /// Its agent, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Request ID to answer with approval/respond.
    pub request_id: String,
    /// Tool name.
    pub tool: String,
    /// One-line summary of the call.
    pub summary: String,
    /// Tool input.
    pub input: serde_json::Value,
    /// Why approval is needed.
    pub reason: String,
    /// When it was asked, RFC 3339. After a restart, when it was asked again.
    pub requested_at: String,
    /// Time it had left then. Unanswered requests are rejected.
    pub timeout_ms: u64,
    /// The lead agent that was asked too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
}

/// `approval/list` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalListResult {
    /// Open requests of every session the client may see, oldest first.
    pub approvals: Vec<ApprovalInfo>,
}

/// `approval/preview` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalPreviewParams {
    /// Session.
    pub session_id: SessionId,
    /// The open request.
    pub request_id: String,
}

/// `approval/preview` result: what a call that waits for an answer would do to the file as it is now.
/// Only for a call that writes one file from its input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalPreviewResult {
    /// The file, as an absolute path.
    pub path: String,
    /// Whether it is there now.
    pub exists: bool,
    /// Unified diff from the file to what would be in it. It has every line that would change. Lines
    /// end in a line feed only, so a carriage return is part of one. Empty when nothing would change.
    pub diff: String,
    /// Why the call would fail, if it would.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Masking hides values in the diff. What is written has the values.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// The file has bytes that are not UTF-8. The call replaces them, also in lines the diff does not show.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub not_text: bool,
    /// Names the file and what is in it now. Give it back as `seen` with the answer.
    pub state: String,
}

// ------------------------------------------------------------------ named agents

/// A long-running agent with a name.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentSpec {
    /// Name: letters, digits, `-` and `_`. Its session has the same name.
    pub name: String,
    /// What it is for. The agent sees this too.
    #[serde(default)]
    pub description: String,
    /// How its session is set up: workspace, mode, model, rules and budgets. `name` and `agent`
    /// are filled in.
    pub session: SessionCreateParams,
    /// The agent that may decide on its approval requests, besides the user.
    #[serde(default, alias = "leader", skip_serializing_if = "Option::is_none")]
    pub lead: Option<AgentLead>,
    /// Agents and sessions it may write to or give tasks to, by name. Absent: all of its owner's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peers: Option<Vec<String>>,
    /// Agents and sessions it takes messages and tasks from, by name. Absent: all of its owner's. The user can always write to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hears: Option<Vec<String>>,
    /// Limits per day, shared with its subagents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily: Option<DailyBudget>,
    /// Limits per day for it and every agent it leads, directly or through others, all together. When one is reached, none of them works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_daily: Option<DailyBudget>,
}

/// Limits per UTC day.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DailyBudget {
    /// Tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Estimated cost in US dollars. An agent whose model has no known price stops at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_usd: Option<f64>,
    /// Tool calls. They are counted while this is set, and looked at between two steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_actions: Option<u64>,
}

/// `agent/set_limits` parameters. All settings are replaced.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentSetLimitsParams {
    /// Agent to change.
    pub name: String,
    /// See [`AgentSpec::peers`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peers: Option<Vec<String>>,
    /// See [`AgentSpec::hears`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hears: Option<Vec<String>>,
    /// See [`AgentSpec::daily`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily: Option<DailyBudget>,
    /// See [`AgentSpec::team_daily`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_daily: Option<DailyBudget>,
}

/// `agent/update` parameters. What is absent stays. Its session is opened again for it, so the agent must not be working, and
/// what it left running in the background ends.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentUpdateParams {
    /// Agent to change.
    pub name: String,
    /// What it is for. The agent sees this too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Its own instructions, in place of the earlier ones. Empty: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// All credentials its shell commands may use, by name, in place of the earlier ones. Naming one it did not have needs the
    /// administer scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials: Option<Vec<String>>,
    /// Go back to this version, see `agent/versions` (CLD-24). What is given besides counts instead of what the version says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
}

/// `agent/versions` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentVersionsParams {
    /// Agent.
    pub name: String,
}

/// `agent/versions` result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentVersionsResult {
    /// What the agent was told at different times, the oldest first. The last one counts now. At most 50 are kept.
    pub versions: Vec<AgentVersion>,
}

/// What an agent was for, from one change to the next. Going back to one makes a new version.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentVersion {
    /// Its number, from 1 on.
    pub version: u32,
    /// Since when it counted.
    pub created_at: String,
    /// What the agent was for.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Its own instructions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Credentials it could use, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<String>,
}

/// Who leads an agent, and how far that goes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentLead {
    /// Name of the lead agent.
    pub agent: String,
    /// Let it approve destructive actions and publishing too. Otherwise those go to the user only.
    #[serde(default)]
    pub destructive: bool,
}

/// Whether an agent may work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    /// It works when it is given something to do.
    Active,
    /// It does nothing until it is resumed. Messages to it are kept.
    Paused,
    /// Like paused, and its session is closed.
    Stopped,
}

/// A named agent and what it is doing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentInfo {
    /// Its settings.
    pub spec: AgentSpec,
    /// State.
    pub state: AgentState,
    /// Its session.
    pub session_id: SessionId,
    /// A turn is running in this process.
    pub working: bool,
    /// Tokens and cost so far.
    pub usage: crate::Usage,
    /// The part of it used today (UTC), subagents included.
    pub today: crate::Usage,
    /// What it and the agents it leads used today (UTC). Each agent counts for whoever led it at the time.
    #[serde(default)]
    pub team_today: crate::Usage,
    /// Creation time, RFC 3339.
    pub created_at: String,
}

/// Parameters naming one agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentRef {
    /// Name.
    pub name: String,
}

/// `agent/pause`, `agent/resume` and `agent/stop` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentStateParams {
    /// Name.
    pub name: String,
    /// Also every agent it leads, directly or through others.
    #[serde(default)]
    pub team: bool,
}

/// What a session is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    /// No turn is running.
    #[default]
    Idle,
    /// A turn is running, or was when the process running it was killed: see when its last event was.
    Working,
    /// Its turn waits for an approval, an answer or another agent.
    Waiting,
}

/// A subagent that has not finished.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TeamSubagent {
    /// Name.
    pub name: String,
    /// Its session.
    pub session_id: SessionId,
    /// Its task, shortened.
    pub task: String,
    /// What it is doing.
    pub activity: Activity,
    /// The call it is making or what it asks, shortened.
    pub detail: String,
    /// Who it waits for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<String>,
    /// Its own subagents.
    pub subagents: Vec<TeamSubagent>,
}

/// A named agent, seen as part of the team.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TeamMember {
    /// Name.
    pub name: String,
    /// Its session.
    pub session_id: SessionId,
    /// State.
    pub state: AgentState,
    /// Its lead agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    /// What it is doing, in whichever process it runs.
    pub activity: Activity,
    /// The call it is making or what it asks, shortened.
    pub detail: String,
    /// Who it waits for: an agent, or `you`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<String>,
    /// When that began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// Time of the last event in its log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event_at: Option<String>,
    /// Tasks it has claimed on the shared list.
    pub tasks: Vec<String>,
    /// Subagents that have not finished.
    pub subagents: Vec<TeamSubagent>,
    /// Tokens and cost so far.
    pub usage: crate::Usage,
    /// The part of it used today (UTC), subagents included.
    pub today: crate::Usage,
}

/// `agent/team` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TeamListResult {
    /// Every named agent, oldest first.
    pub members: Vec<TeamMember>,
}

/// `agent/set_lead` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentSetLeadParams {
    /// Agent to change.
    pub name: String,
    /// Its new lead. Absent: only the user decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<AgentLead>,
}

/// `agent/list` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentListResult {
    /// Agents the client may see.
    pub agents: Vec<AgentInfo>,
}

// ------------------------------------------------------------------ shared task list

/// State of a task on the shared list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SharedTaskState {
    /// Nobody is working on it.
    Open,
    /// An agent is working on it.
    Claimed,
    /// Finished.
    Done,
}

/// Where a task stands on the work board (WBD-1). Except for ideas, the queue and done, it follows from what its session
/// or agent does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskColumn {
    /// Suggested, or not ready. Nothing starts it.
    #[default]
    Ideas,
    /// It starts when there is room.
    Queue,
    /// Something works on it now.
    Working,
    /// It waits for an answer, or did not work.
    NeedsYou,
    /// Finished, and nobody accepted it yet.
    Review,
    /// A person accepted it or put it away, or it was finished where there is no board.
    Done,
}

/// A task on the list that named agents in one workspace share.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SharedTask {
    /// ID, such as `t7`.
    pub id: String,
    /// Title.
    pub title: String,
    /// What the agent needs to know.
    #[serde(default)]
    pub details: String,
    /// Workspace.
    pub workspace: String,
    /// State.
    pub state: SharedTaskState,
    /// Tasks that must be done first.
    #[serde(default)]
    pub after: Vec<String>,
    /// Agent it is meant for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// Agent working on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
    /// Its result, once done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// Agent that added it, or `user`.
    pub created_by: String,
    /// Creation time, RFC 3339.
    pub created_at: String,
    /// Where it stands on the board.
    #[serde(default)]
    pub column: TaskColumn,
    /// Why it is there: what it waits for, or what went wrong.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// Somebody other than the user wrote some of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub untrusted: bool,
    /// Files and folders it is about, from the project's root. Tasks about the same ones do not work at the same time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Model or `external/NAME` that does it, instead of the board's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A mode stricter than the board's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// Limits of its own, instead of the board's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budgets: Option<Budgets>,
    /// The session that the queue started for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// Files that its session changed and that are not in the project yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
    /// Other tasks whose sessions changed some of the same files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlaps: Vec<String>,
    /// Checks that ran at the end, and whether each passed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<TaskCheck>,
    /// It says so little that the result is often not what was meant.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub short: bool,
}

/// A check that ran when a task was finished.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TaskCheck {
    /// Its name.
    pub name: String,
    /// It passed.
    pub passed: bool,
}

/// `shared_task/add` parameters.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SharedTaskAddParams {
    /// Workspace, absolute.
    pub workspace: String,
    /// Title.
    pub title: String,
    /// What the agent needs to know.
    #[serde(default)]
    pub details: String,
    /// Tasks that must be done first.
    #[serde(default)]
    pub after: Vec<String>,
    /// Agent it is meant for. It is told when the task is ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// A program wrote it, not the user. Agents then treat it as untrusted content.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_program: bool,
    /// Files and folders it is about, from the project's root.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Model or `external/NAME` that does it, instead of the board's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A mode stricter than the board's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// Limits of its own, instead of the board's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budgets: Option<Budgets>,
    /// Put it at the end of the queue. Not together with `from_program`: only a person decides that.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queue: bool,
}

/// `shared_task/list` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SharedTaskListParams {
    /// Only this workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// `shared_task/list` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SharedTaskListResult {
    /// Tasks, oldest first.
    pub tasks: Vec<SharedTask>,
}

/// Parameters naming one task on the list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SharedTaskRef {
    /// Task ID.
    pub id: String,
}

// ------------------------------------------------------------------ work board

/// The work board of a project (WBD-1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BoardInfo {
    /// Workspace.
    pub workspace: String,
    /// The next task starts by itself when there is room.
    pub on: bool,
    /// Why Stewpot stopped that until a person turns it on again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<String>,
    /// Why nothing starts at the moment, whatever is in the queue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waits: Option<String>,
    /// A service runs that can start tasks.
    pub service: bool,
    /// Most tasks that work at once.
    pub slots: u32,
    /// Most tasks that wait for review before nothing new starts.
    pub review_limit: u32,
    /// Model or `external/NAME`. None: what the configuration says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Mode of its sessions.
    pub mode: Mode,
    /// Limits of each task.
    pub budgets: Budgets,
    /// Most tokens that all tasks may use in a day.
    pub day_tokens: u64,
    /// Most US dollars that all tasks may cost in a day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day_cost_usd: Option<f64>,
    /// What its tasks used since midnight.
    pub used: Usage,
    /// Model calls since midnight whose cost is not known.
    #[serde(default)]
    pub unpriced: u32,
    /// Tasks: the queue in its order, and the others oldest first.
    pub tasks: Vec<SharedTask>,
}

/// `board/get` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardGetParams {
    /// Workspace, absolute.
    pub workspace: String,
}

/// How many tasks a project has in each column.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardSummary {
    /// Workspace.
    pub workspace: String,
    /// The next task starts by itself when there is room.
    pub on: bool,
    /// Why Stewpot stopped that until a person turns it on again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<String>,
    /// Ideas.
    pub ideas: u32,
    /// In the queue.
    pub queue: u32,
    /// Working.
    pub working: u32,
    /// Needing the user.
    pub needs_you: u32,
    /// Waiting for review.
    pub review: u32,
    /// Done.
    pub done: u32,
}

/// `board/list` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardListResult {
    /// Projects with tasks or a board, by path.
    pub boards: Vec<BoardSummary>,
}

/// `board/set` parameters. What is absent stays as it is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BoardSetParams {
    /// Workspace, absolute.
    pub workspace: String,
    /// Start the next task by itself when there is room. Turning it on also ends a pause, and says that the person
    /// knows the project's settings as they are now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<bool>,
    /// Most tasks that work at once, 1 to 16.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slots: Option<u32>,
    /// Most tasks that wait for review, 1 to 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_limit: Option<u32>,
    /// Model or `external/NAME`. Empty: what the configuration says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Mode of its sessions. Not `dangerous`, and `auto` needs the change_mode scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// Limits of each task. A limit that is left out gets the usual one or none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budgets: Option<Budgets>,
    /// Most tokens that all tasks may use in a day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day_tokens: Option<u64>,
    /// Most US dollars in a day. 0 for no such limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day_cost_usd: Option<f64>,
}

/// `board/move_task` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardMoveParams {
    /// Task ID.
    pub id: String,
    /// `ideas`, `queue` or `done`. A task gets to the others by itself. One that a session already worked on starts
    /// over from the queue, with a new session.
    pub to: TaskColumn,
    /// In the queue: the task that it comes before. Otherwise it is the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// To done: also when its session changed files that are not in the project.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unmerged: bool,
}

/// `board/edit_task` parameters: change a task that nobody works on. What is absent stays as it is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BoardEditParams {
    /// Task ID.
    pub id: String,
    /// Title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What the agent needs to know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    /// Tasks that must be done first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Vec<String>>,
    /// Files and folders it is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<String>>,
    /// Model or `external/NAME`. Empty: the board's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A mode stricter than the board's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// Limits of its own. Empty ones: the board's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budgets: Option<Budgets>,
}

// ------------------------------------------------------------------ artifacts

/// One version of an artifact. Versions never change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactVersion {
    /// Number, from 1.
    pub version: u32,
    /// Size in bytes.
    pub size: u64,
    /// SHA-256 of the content, in hex.
    pub sha256: String,
    /// When it was saved, RFC 3339.
    pub created_at: String,
    /// Session that saved it.
    pub session_id: SessionId,
    /// Agent that saved it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// How an artifact is published.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactPublished {
    /// The version visitors see. It changes only when the user publishes again.
    pub version: u32,
    /// Listed for everyone. Otherwise only people with the link can see it.
    pub public: bool,
    /// Path on the artifact address.
    pub path: String,
    /// Full link, once a service with an artifact address has run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// When, RFC 3339.
    pub at: String,
}

/// Work an agent kept: a page, document, image or other file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactInfo {
    /// ID.
    pub id: String,
    /// Title.
    pub title: String,
    /// File name of the latest version.
    pub name: String,
    /// Media type of the latest version.
    pub media_type: String,
    /// Workspace of the sessions that can use it.
    pub workspace: String,
    /// Versions kept, oldest first.
    pub versions: Vec<ArtifactVersion>,
    /// How it is published. Absent: private.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<ArtifactPublished>,
    /// When the latest version was saved, RFC 3339.
    pub updated_at: String,
}

/// `artifact/list` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactListParams {
    /// Only this workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// `artifact/list` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactListResult {
    /// Artifacts, latest first.
    pub artifacts: Vec<ArtifactInfo>,
}

/// `artifact/read` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactReadParams {
    /// Artifact.
    pub id: String,
    /// Version; the latest when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
}

/// `artifact/read` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactReadResult {
    /// The artifact.
    pub info: ArtifactInfo,
    /// The version read.
    pub version: u32,
    /// Its content, in base64.
    pub content: String,
}

/// `artifact/publish` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactPublishParams {
    /// Artifact.
    pub id: String,
    /// Version; the latest when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    /// List it for everyone, instead of only people with the link.
    #[serde(default)]
    pub public: bool,
}

/// Parameters naming one artifact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactRef {
    /// Artifact ID.
    pub id: String,
}

// ------------------------------------------------------------------ memory

/// Something the agents remember across sessions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryItem {
    /// ID.
    pub id: String,
    /// `user`, `project` or `agent`.
    pub scope: String,
    /// Text.
    pub text: String,
    /// Who wrote it, and which untrusted content was in the context then.
    pub origin: String,
    /// Creation time, RFC 3339.
    pub created_at: String,
    /// From when on it is no longer there, RFC 3339. Without it, it stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

/// `memory/list` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryListParams {
    /// Workspace whose `project` memory is meant.
    pub workspace: String,
    /// Agent whose `agent` memory is meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Only entries with these words, best first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

/// `memory/list` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryListResult {
    /// Entries.
    pub entries: Vec<MemoryItem>,
    /// The plugin whose program keeps them, as `PLUGIN.NAME`. Without it, they are files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    /// Why a search was by words only, though a model is named that searches by meaning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `memory/add` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryAddParams {
    /// Workspace whose `project` memory is meant.
    pub workspace: String,
    /// Agent whose `agent` memory is meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// `user`, `project` or `agent`. Without it, `project`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// What is to be remembered. Secrets are taken out.
    pub text: String,
    /// Forget it after so many days, up to 3650. Without it, it stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<u32>,
}

/// Parameters naming one memory entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryRef {
    /// Workspace whose `project` memory is meant.
    pub workspace: String,
    /// Agent whose `agent` memory is meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// `user`, `project` or `agent`.
    pub scope: String,
    /// ID.
    pub id: String,
}

// ------------------------------------------------------------------ MCP servers

/// One MCP server, as `mcp/list` shows it (MCP-33).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpServerInfo {
    /// Name.
    pub name: String,
    /// Scope it was defined at.
    pub scope: String,
    /// `shared` or `per_session`.
    pub instance: String,
    /// `running`, `stopped`, `failed`.
    pub state: String,
    /// Sessions attached.
    pub sessions: u32,
}

/// `masking/try` parameters (MSK-6). Without a text and a session it only says what the rules are.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MaskingTryParams {
    /// A text to look at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// A session to look at, as it is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// Folder whose configuration counts too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Rules to try instead of the configured ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub masking: Option<crate::masking::MaskingSpec>,
}

/// Something sensitive in one event of a session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MaskingPlace {
    /// The event.
    pub seq: u64,
    /// Its type.
    pub event: String,
    /// What it holds.
    pub found: Vec<crate::masking::MaskCount>,
}

/// `masking/try` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MaskingTryResult {
    /// What holds for each form.
    pub rules: Vec<crate::masking::MaskEffective>,
    /// The text as it would be stored and shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// What was found, and how often.
    pub found: Vec<crate::masking::MaskCount>,
    /// Where in the session, the first 200 places.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub places: Vec<MaskingPlace>,
}

/// `guardrails/try` parameters (GRD-5). Without a text and a session it only lists the guardrails.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GuardrailsTryParams {
    /// A text to look at. For a call it can be the JSON of the input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The moment the text is for; `request` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<crate::guardrails::GuardMoment>,
    /// The tool, for a call and a result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// A session to look at, as it is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// Folder whose configuration counts too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// More guardrails to try.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guardrails: Option<crate::guardrails::GuardrailsSpec>,
}

/// `guardrails/try` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GuardrailsTryResult {
    /// The guardrails that hold.
    pub guardrails: Vec<crate::guardrails::GuardInfo>,
    /// What they would decide. For a session, the first 500 places where one finds or skips something.
    pub tried: Vec<crate::guardrails::GuardTried>,
}

/// `mcp/list` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct McpListResult {
    /// Servers the client may see.
    pub servers: Vec<McpServerInfo>,
}

/// `mcp/page` parameters: a tool call whose result comes with a page of its MCP server (MCP Apps).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct McpPageParams {
    /// Session.
    pub session_id: SessionId,
    /// The call. Its `tool.finished` has `page`.
    pub call_id: String,
}

/// `mcp/page` result. All of it is from the server or made for it. Show the page only in a frame with an origin of
/// its own and without network.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct McpPageResult {
    /// The page.
    pub html: String,
    /// Name of the server.
    pub server: String,
    /// The tool, by the server's name for it.
    pub tool: String,
    /// What to call it.
    pub title: String,
    /// The arguments of the call, for `ui/notifications/tool-input`.
    pub arguments: serde_json::Value,
    /// Its result, for `ui/notifications/tool-result`: `content`, `structuredContent` if it was kept, `isError`.
    pub result: serde_json::Value,
}

/// `mcp/page_call` parameters: a page calls a tool of its own server. The call goes through the policy of the session,
/// so it can wait for the user. The model does not see it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct McpPageCallParams {
    /// Session.
    pub session_id: SessionId,
    /// The call that the page is for.
    pub call_id: String,
    /// The tool, by the server's name for it. The server must offer it to pages.
    pub name: String,
    /// Arguments: an object.
    #[serde(default)]
    pub arguments: serde_json::Value,
}

/// `mcp/page_call` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct McpPageCallResult {
    /// `content`, `structuredContent` and `isError`, as a page expects them. A refusal is an error in here.
    pub result: serde_json::Value,
}

/// `external_agent/list` result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExternalListResult {
    /// Those in the user's and the administrator's configuration first, then the others Stewpot knows.
    pub agents: Vec<crate::ExternalAgentInfo>,
}

/// `usage/get` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UsageGetParams {
    /// From this moment on, RFC 3339. Without it, the last 30 days.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// Before this moment, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// Only sessions of this workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Minutes the reader's clock is ahead of UTC, which decides where a day begins. 0 when absent.
    #[serde(default)]
    pub utc_offset_minutes: i32,
}

/// `usage/get` result. Every model call counts once: what a subagent used is in its own rows, not again
/// with the session that started it, and what a fork took over from its parent is not in the fork's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsageGetResult {
    /// Use by day, workspace, agent, model and purpose, newest day first.
    pub rows: Vec<UsageRow>,
    /// The sessions that used most, at most 50. Subagents are listed by themselves.
    pub sessions: Vec<UsageSession>,
    /// Sessions whose log could not be read. Their use is missing here.
    pub unreadable: u32,
}

/// Use of one model on one day, for one kind of work.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsageRow {
    /// The day, as YYYY-MM-DD in the reader's time.
    pub day: String,
    /// Workspace of the sessions.
    pub workspace: String,
    /// The agent that worked, if it has a name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Model, as `provider/model`. An external agent that does not name its model is `external/NAME`.
    pub model: String,
    /// What the calls were for. Absent in older logs and for external agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<crate::ModelCallPurpose>,
    /// Tokens, and the cost of the calls whose price is known.
    pub usage: Usage,
    /// Number of calls. An external agent reports a whole turn as one.
    pub calls: u32,
    /// Calls whose price is not known. The cost does not have them.
    pub unpriced: u32,
}

/// What one session used in the time asked for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsageSession {
    /// Session.
    pub session_id: SessionId,
    /// Name or title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Workspace.
    pub workspace: String,
    /// Tokens and known cost.
    pub usage: Usage,
    /// Number of calls.
    pub calls: u32,
    /// Calls whose price is not known.
    pub unpriced: u32,
}

/// `context/get` result: what the next request to the model would hold, by size. Contents are not in it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContextGetResult {
    /// The parts, in the order they are sent.
    pub parts: Vec<ContextPart>,
    /// All parts together, in estimated tokens (four characters each).
    pub tokens: u64,
    /// From this estimate on the conversation is summarised, if that is on. Tools do not count for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<u64>,
    /// What the provider counted for the last call: everything that went in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_call: Option<u64>,
    /// False when the session is not open. Then its tools are not known, and not in the parts.
    pub open: bool,
}

/// One part of a context.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextPart {
    /// What it is.
    pub kind: ContextPartKind,
    /// Which one: the file of instructions, the tool, or the MCP server of the tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Estimated tokens.
    pub tokens: u64,
    /// How many there are, such as tools of a server or results of a tool.
    pub count: u32,
}

/// `context/read` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextReadParams {
    /// Session.
    pub session_id: SessionId,
    /// Only this part, with its whole text. Without it, all parts, each with the beginning of its text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// The context as it was after this event, which is what a request made then held. Without it, the next request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
}

/// `context/read` result: what the next request to the model would hold, part by part. The descriptions of tools are not in it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContextReadResult {
    /// The parts, in the order they are sent.
    pub items: Vec<ContextItem>,
    /// Older parts that are not listed, because there are too many.
    #[serde(default)]
    pub earlier: u64,
}

/// One part of a context, with its text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextItem {
    /// The event that brought it. Zero for the system prompt, and for what Stewpot adds to make the request whole.
    pub seq: u64,
    /// What it is. Of an answer with calls, the answer.
    pub kind: ContextPartKind,
    /// Which one, such as the tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Its text, as the model gets it. Of a part that is left out, what it would be.
    pub text: String,
    /// The text goes on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
    /// Estimated tokens, also of pictures and thinking, which are not in the text.
    pub tokens: u64,
    /// Whether it is pinned or left out.
    pub state: ContextItemState,
}

/// What the user decided about a part of a context.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContextItemState {
    /// Nothing.
    #[default]
    Normal,
    /// It stays word for word when the conversation is summarised.
    Pinned,
    /// The model does not get it, only that something was left out.
    LeftOut,
}

/// `context/set` parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextSetParams {
    /// Session.
    pub session_id: SessionId,
    /// The parts, by the events that brought them.
    pub seqs: Vec<u64>,
    /// What holds for them from now on.
    pub state: ContextItemState,
}

/// Kinds of parts of a context.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContextPartKind {
    /// Stewpot's own words, skills, memory, and what the caller added.
    System,
    /// A file of instructions.
    Instructions,
    /// Descriptions of tools.
    Tools,
    /// What was said to the agent, and summaries of earlier turns.
    Messages,
    /// Pictures and PDFs.
    Files,
    /// What the model said.
    Answers,
    /// What it thought.
    Thinking,
    /// The calls it made.
    Calls,
    /// What tools gave back.
    Results,
}

/// `inbox/list` result: what is waiting for the user, in one list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InboxListResult {
    /// Sessions that wait for an answer first, then what failed, then what is finished. Newest first.
    pub items: Vec<InboxItem>,
}

/// One session that has something for the user.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InboxItem {
    /// Why it is here.
    pub kind: InboxKind,
    /// The session.
    pub session: crate::SessionInfo,
    /// Requests that wait for permission.
    #[serde(default)]
    pub approvals: u32,
    /// Questions that wait for an answer.
    #[serde(default)]
    pub questions: u32,
    /// How its last turn ended, such as `end_turn`, `budget` or `error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Since when, RFC 3339.
    pub at: String,
}

/// Why a session is in the inbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InboxKind {
    /// It waits for permission or an answer.
    Waiting,
    /// Its last turn did not end well, and nobody has looked at it.
    Failed,
    /// Its last turn is over, and nobody has looked at it.
    Finished,
}

/// `inbox/seen` parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InboxSeenParams {
    /// The sessions that were looked at. What waits for an answer stays until it has one.
    pub sessions: Vec<SessionId>,
}

methods! {
    Initialize = "initialize", None, InitializeParams => InitializeResult;
    SessionCreate = "session/create", Some(Scope::SendTurns), SessionCreateParams => SessionInfo;
    SessionResume = "session/resume", Some(Scope::SendTurns), SessionResumeParams => SessionInfo;
    SessionFork = "session/fork", Some(Scope::SendTurns), SessionForkParams => SessionInfo;
    SessionList = "session/list", Some(Scope::ReadEvents), SessionListParams => SessionListResult;
    SessionGet = "session/get", Some(Scope::ReadEvents), SessionRef => SessionInfo;
    SessionClose = "session/close", Some(Scope::SendTurns), SessionRef => Empty;
    SessionDelete = "session/delete", Some(Scope::ManageConfig), SessionRef => Empty;
    SessionSetModel = "session/set_model", Some(Scope::SendTurns), SessionSetModelParams => SessionInfo;
    SessionSetReviewer = "session/set_reviewer", Some(Scope::ChangeMode), SessionSetReviewerParams => SessionInfo;
    SessionSetLimits = "session/set_limits", Some(Scope::SendTurns), SessionSetLimitsParams => SessionInfo;
    SessionAsk = "session/ask", Some(Scope::SendTurns), SessionAskParams => SessionAskResult;
    SessionRewind = "session/rewind", Some(Scope::SendTurns), SessionRewindParams => SessionRewindResult;
    SessionReplay = "session/replay", Some(Scope::SendTurns), SessionReplayParams => SessionReplayResult;
    SessionTrace = "session/trace", Some(Scope::ReadEvents), SessionRef => SessionTraceResult;
    EvaluationStart = "evaluation/start", Some(Scope::AnswerApprovals), EvaluationStartParams => EvaluationStartResult;
    EvaluationList = "evaluation/list", Some(Scope::ReadEvents), EvaluationListParams => EvaluationListResult;
    EvaluationGet = "evaluation/get", Some(Scope::ReadEvents), EvaluationRef => EvaluationResults;
    EvaluationStop = "evaluation/stop", Some(Scope::SendTurns), EvaluationRef => Empty;
    EvaluationAddTask = "evaluation/add_task", Some(Scope::AnswerApprovals), EvaluationAddTaskParams => EvaluationAddTaskResult;
    EvaluationDelete = "evaluation/delete", Some(Scope::ManageConfig), EvaluationDeleteParams => Empty;
    CopyList = "copy/list", Some(Scope::ReadEvents), CopyListParams => CopyListResult;
    CopyDiff = "copy/diff", Some(Scope::ReadEvents), CopyDiffParams => CopyDiffResult;
    CopyApply = "copy/apply", Some(Scope::AnswerApprovals), CopyApplyParams => CopyApplyResult;
    CopyDiscard = "copy/discard", Some(Scope::ManageConfig), CopyDiscardParams => Empty;
    SnapshotCreate = "snapshot/create", Some(Scope::SendTurns), SnapshotCreateParams => SnapshotInfo;
    SnapshotList = "snapshot/list", Some(Scope::ReadEvents), SnapshotListParams => SnapshotListResult;
    SnapshotDiff = "snapshot/diff", Some(Scope::ReadEvents), SnapshotDiffParams => SnapshotDiffResult;
    SnapshotRestore = "snapshot/restore", Some(Scope::AnswerApprovals), SnapshotRestoreParams => SnapshotRestoreResult;
    SnapshotDelete = "snapshot/delete", Some(Scope::ManageConfig), SnapshotRef => Empty;
    AttemptStart = "attempt/start", Some(Scope::SendTurns), AttemptStartParams => AttemptsInfo;
    AttemptList = "attempt/list", Some(Scope::ReadEvents), AttemptListParams => AttemptListResult;
    AttemptGet = "attempt/get", Some(Scope::ReadEvents), AttemptGetParams => AttemptsInfo;
    AttemptDiff = "attempt/diff", Some(Scope::ReadEvents), AttemptDiffParams => AttemptDiffResult;
    ReviewGet = "review/get", Some(Scope::ReadEvents), ReviewParams => ReviewResult;
    ReviewAdd = "review/comment", Some(Scope::SendTurns), ReviewCommentParams => ReviewComment;
    ReviewRemove = "review/uncomment", Some(Scope::SendTurns), ReviewUncommentParams => Empty;
    ReviewSend = "review/send", Some(Scope::SendTurns), ReviewSendParams => ReviewSendResult;
    TurnSend = "turn/send", Some(Scope::SendTurns), TurnSendParams => TurnSendResult;
    TurnInterrupt = "turn/interrupt", Some(Scope::SendTurns), SessionRef => Empty;
    TurnSteer = "turn/steer", Some(Scope::SendTurns), TurnSteerParams => Empty;
    EventsSubscribe = "events/subscribe", Some(Scope::ReadEvents), EventsSubscribeParams => EventsSubscribeResult;
    EventsRead = "events/read", Some(Scope::ReadEvents), EventsReadParams => EventsReadResult;
    ApprovalRespond = "approval/respond", Some(Scope::AnswerApprovals), ApprovalRespondParams => Empty;
    ApprovalList = "approval/list", Some(Scope::ReadEvents), Empty => ApprovalListResult;
    ApprovalPreview = "approval/preview", Some(Scope::AnswerApprovals), ApprovalPreviewParams => ApprovalPreviewResult;
    QuestionRespond = "question/respond", Some(Scope::AnswerApprovals), QuestionRespondParams => Empty;
    ToolRegister = "tool/register", Some(Scope::ManageConfig), ToolRegisterParams => Empty;
    ToolList = "tool/list", Some(Scope::ReadEvents), SessionRef => ToolListResult;
    ToolResult = "tool/result", Some(Scope::SendTurns), ToolResultParams => Empty;
    HookRegister = "hook/register", Some(Scope::ManageConfig), HookRegisterParams => HookRegisterResult;
    HookUnregister = "hook/unregister", Some(Scope::ManageConfig), HookUnregisterParams => Empty;
    HookResult = "hook/result", Some(Scope::ManageConfig), HookResultParams => Empty;
    ModeSet = "mode/set", Some(Scope::SendTurns), ModeSetParams => SessionInfo;
    PolicyGet = "policy/get", Some(Scope::ReadEvents), SessionRef => PolicyGetResult;
    PolicyExplain = "policy/explain", Some(Scope::ReadEvents), PolicyExplainParams => PolicyExplainResult;
    PolicySimulate = "policy/simulate", Some(Scope::ReadEvents), PolicySimulateParams => PolicySimulateResult;
    ConfigGet = "config/get", Some(Scope::ManageConfig), SessionRef => ConfigGetResult;
    ConfigExplain = "config/explain", Some(Scope::ManageConfig), SessionRef => ConfigExplainResult;
    SettingsList = "settings/list", Some(Scope::ManageConfig), SettingsListParams => SettingsListResult;
    ChangeList = "change/list", Some(Scope::ManageConfig), ChangeListParams => ChangeListResult;
    PluginList = "plugin/list", Some(Scope::ManageConfig), Empty => PluginListResult;
    TelemetryGet = "telemetry/get", Some(Scope::ManageConfig), Empty => TelemetryGetResult;
    FlagsList = "flags/list", Some(Scope::ReadEvents), Empty => FlagsListResult;
    CommandList = "command/list", Some(Scope::ReadEvents), CommandListParams => CommandListResult;
    ThemeList = "theme/list", Some(Scope::ReadEvents), Empty => ThemeListResult;
    ThemeGet = "theme/get", Some(Scope::ReadEvents), ThemeGetParams => ThemeGetResult;
    TaskList = "task/list", Some(Scope::ReadEvents), SessionRef => TaskListResult;
    TaskGet = "task/get", Some(Scope::ReadEvents), TaskRef => TaskInfo;
    TaskStartTeam = "task/start_team", Some(Scope::SendTurns), TaskStartTeamParams => TaskInfo;
    TaskCancel = "task/cancel", Some(Scope::SendTurns), TaskRef => Empty;
    MessageSend = "message/send", Some(Scope::SendTurns), MessageSendParams => MessageSendResult;
    FileList = "file/list", Some(Scope::SendTurns), FileRef => FileListResult;
    FileRead = "file/read", Some(Scope::SendTurns), FileRef => FileReadResult;
    FileFind = "file/find", Some(Scope::SendTurns), FileFindParams => FileFindResult;
    ModelList = "model/list", Some(Scope::SendTurns), Empty => ModelListResult;
    ScratchList = "scratch/list", Some(Scope::ReadEvents), SessionRef => ScratchListResult;
    ScratchRead = "scratch/read", Some(Scope::ReadEvents), ScratchReadParams => ScratchReadResult;
    TimerList = "timer/list", Some(Scope::ReadEvents), SessionRef => TimerListResult;
    TimerCancel = "timer/cancel", Some(Scope::ManageSchedules), TimerCancelParams => Empty;
    ScheduleCreate = "schedule/create", Some(Scope::ManageSchedules), ScheduleSpec => ScheduleInfo;
    ScheduleList = "schedule/list", Some(Scope::ReadEvents), Empty => ScheduleListResult;
    ScheduleUpdate = "schedule/update", Some(Scope::ManageSchedules), ScheduleSpec => ScheduleInfo;
    ScheduleDelete = "schedule/delete", Some(Scope::ManageSchedules), ScheduleRef => Empty;
    SchedulePause = "schedule/pause", Some(Scope::ManageSchedules), ScheduleRef => ScheduleInfo;
    ScheduleResume = "schedule/resume", Some(Scope::ManageSchedules), ScheduleRef => ScheduleInfo;
    ScheduleRunNow = "schedule/run", Some(Scope::ManageSchedules), ScheduleRef => SessionInfo;
    SchedulePreview = "schedule/preview", Some(Scope::ReadEvents), SchedulePreviewParams => SchedulePreviewResult;
    NotificationList = "notification/list", Some(Scope::ReadEvents), Empty => NotificationListResult;
    NotificationSet = "notification/set", Some(Scope::Administer), NotificationSetParams => NotificationSetResult;
    NotificationTest = "notification/test", Some(Scope::Administer), Empty => Empty;
    NotificationWatching = "notification/watching", Some(Scope::ReadEvents), NotificationWatchingParams => Empty;
    AgentCreate = "agent/create", Some(Scope::ManageConfig), AgentSpec => AgentInfo;
    AgentList = "agent/list", Some(Scope::ReadEvents), Empty => AgentListResult;
    AgentGet = "agent/get", Some(Scope::ReadEvents), AgentRef => AgentInfo;
    AgentSetLead = "agent/set_lead", Some(Scope::ManageConfig), AgentSetLeadParams => AgentInfo;
    AgentSetLimits = "agent/set_limits", Some(Scope::ManageConfig), AgentSetLimitsParams => AgentInfo;
    AgentVersions = "agent/versions", Some(Scope::ReadEvents), AgentVersionsParams => AgentVersionsResult;
    AgentUpdate = "agent/update", Some(Scope::ManageConfig), AgentUpdateParams => AgentInfo;
    AttachmentRead = "attachment/read", Some(Scope::ReadEvents), AttachmentReadParams => AttachmentReadResult;
    DictationGet = "dictation/get", Some(Scope::SendTurns), Empty => DictationGetResult;
    DictationTranscribe = "dictation/transcribe", Some(Scope::SendTurns), DictationTranscribeParams => DictationTranscribeResult;
    ArtifactList = "artifact/list", Some(Scope::ReadEvents), ArtifactListParams => ArtifactListResult;
    ArtifactRead = "artifact/read", Some(Scope::ReadEvents), ArtifactReadParams => ArtifactReadResult;
    ArtifactPublish = "artifact/publish", Some(Scope::ManageConfig), ArtifactPublishParams => ArtifactInfo;
    ArtifactUnpublish = "artifact/unpublish", Some(Scope::ManageConfig), ArtifactRef => ArtifactInfo;
    ArtifactDelete = "artifact/delete", Some(Scope::ManageConfig), ArtifactRef => Empty;
    MemoryList = "memory/list", Some(Scope::ReadEvents), MemoryListParams => MemoryListResult;
    MemoryAdd = "memory/add", Some(Scope::ManageConfig), MemoryAddParams => MemoryItem;
    MemoryErase = "memory/erase", Some(Scope::ManageConfig), MemoryRef => Empty;
    MemoryUndo = "memory/undo", Some(Scope::ManageConfig), MemoryRef => Empty;
    UntrustedList = "untrusted/list", Some(Scope::ReadEvents), UntrustedListParams => UntrustedListResult;
    UntrustedForget = "untrusted/forget", Some(Scope::ManageConfig), UntrustedForgetParams => UntrustedListResult;
    GuardrailsTry = "guardrails/try", Some(Scope::ReadEvents), GuardrailsTryParams => GuardrailsTryResult;
    MaskingTry = "masking/try", Some(Scope::ReadEvents), MaskingTryParams => MaskingTryResult;
    SharedTaskList = "shared_task/list", Some(Scope::ReadEvents), SharedTaskListParams => SharedTaskListResult;
    SharedTaskAdd = "shared_task/add", Some(Scope::SendTurns), SharedTaskAddParams => SharedTask;
    SharedTaskRelease = "shared_task/release", Some(Scope::SendTurns), SharedTaskRef => SharedTask;
    SharedTaskRemove = "shared_task/remove", Some(Scope::SendTurns), SharedTaskRef => Empty;
    BoardList = "board/list", Some(Scope::ReadEvents), Empty => BoardListResult;
    BoardGet = "board/get", Some(Scope::ReadEvents), BoardGetParams => BoardInfo;
    BoardSet = "board/set", Some(Scope::ManageSchedules), BoardSetParams => BoardInfo;
    BoardMove = "board/move_task", Some(Scope::SendTurns), BoardMoveParams => SharedTask;
    BoardEdit = "board/edit_task", Some(Scope::SendTurns), BoardEditParams => SharedTask;
    AgentTeam = "agent/team", Some(Scope::ReadEvents), Empty => TeamListResult;
    AgentPause = "agent/pause", Some(Scope::SendTurns), AgentStateParams => AgentInfo;
    AgentResume = "agent/resume", Some(Scope::SendTurns), AgentStateParams => AgentInfo;
    AgentStop = "agent/stop", Some(Scope::SendTurns), AgentStateParams => AgentInfo;
    AgentPauseAll = "agent/pause_all", Some(Scope::SendTurns), Empty => AgentListResult;
    AgentDelete = "agent/delete", Some(Scope::ManageConfig), AgentRef => Empty;
    McpList = "mcp/list", Some(Scope::ReadEvents), Empty => McpListResult;
    McpPage = "mcp/page", Some(Scope::ReadEvents), McpPageParams => McpPageResult;
    McpPageCall = "mcp/page_call", Some(Scope::SendTurns), McpPageCallParams => McpPageCallResult;
    ExternalList = "external_agent/list", Some(Scope::ReadEvents), Empty => ExternalListResult;
    UsageGet = "usage/get", Some(Scope::ReadEvents), UsageGetParams => UsageGetResult;
    ContextGet = "context/get", Some(Scope::ReadEvents), SessionRef => ContextGetResult;
    ContextRead = "context/read", Some(Scope::ReadEvents), ContextReadParams => ContextReadResult;
    ContextSet = "context/set", Some(Scope::SendTurns), ContextSetParams => ContextGetResult;
    InboxList = "inbox/list", Some(Scope::ReadEvents), Empty => InboxListResult;
    InboxSeen = "inbox/seen", Some(Scope::SendTurns), InboxSeenParams => Empty;
    PanelList = "panel/list", Some(Scope::ReadEvents), PanelListParams => PanelListResult;
    PanelShow = "panel/show", Some(Scope::ReadEvents), PanelShowParams => PanelView;
    PanelPage = "panel/page", Some(Scope::ReadEvents), PanelShowParams => PanelPageResult;
    PanelAct = "panel/act", Some(Scope::SendTurns), PanelActParams => PanelView;
    ProgramAnswer = "program/answer", Some(Scope::Administer), ProgramAnswerParams => Empty;
    ProgramServe = "program/serve", Some(Scope::Administer), ProgramServeParams => Empty;
    ProgramStream = "program/stream", Some(Scope::Administer), ProgramStreamParams => Empty;
    ProgramNotify = "program/notify", Some(Scope::Administer), ProgramNotifyParams => Empty;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_of_a_rule_says_its_folder() {
        let wrong = |p: &str| [MatcherSpec::Path { path: p.into() }, MatcherSpec::Read { path: p.into() }, MatcherSpec::Write { path: p.into() }].iter().all(|m| m.problem().is_some());
        for p in ["docs/*", "docs", "./docs", "../docs", ".env", "~", "", "?/a", "workspaces/a", "c:", "cd:/a"] {
            assert!(wrong(p), "{p}");
        }
        for p in ["workspace", "workspace/docs/*", "scratch", "scratch/a", "shared:plans/a", "~/notes", "/etc", "*", "*/.env", "**/a", "C:/a", "d:\\a", "\\\\host\\a"] {
            assert!(!wrong(p), "{p}");
        }
        assert!(MatcherSpec::Tool { tool: "docs".into() }.problem().is_none());
    }

    #[test]
    fn names_are_unique_and_only_initialize_is_open() {
        let mut names: Vec<_> = METHODS.iter().map(|m| m.name).collect();
        names.sort();
        let len = names.len();
        names.dedup();
        assert_eq!(names.len(), len);
        for m in METHODS {
            assert_eq!(m.scope.is_none(), m.name == "initialize", "{}", m.name);
        }
    }

    #[test]
    fn rule_spec_wire_form() {
        let r: RuleSpec = serde_json::from_value(serde_json::json!({
            "id": "no-curl", "match": "command", "program": "curl"
        }))
        .unwrap();
        assert_eq!(r.matcher, MatcherSpec::Command { program: "curl".into(), args: vec![] });
    }
}
