//! Shared value types: identifiers, modes, provenance labels and session descriptions.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A session's universal ID: a UUIDv7 in canonical hyphenated form (SID-1).
///
/// The same ID is used by every client, adapter, log and scratchpad (SID-2). It is
/// an identifier, not a credential: knowing it grants nothing (SID-7).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct SessionId(pub String);

impl SessionId {
    /// True when the string looks like a canonical UUID (8-4-4-4-12 lowercase hex).
    pub fn is_well_formed(&self) -> bool {
        let s = self.0.as_bytes();
        s.len() == 36
            && s.iter().enumerate().all(|(i, c)| match i {
                8 | 13 | 18 | 23 => *c == b'-',
                _ => c.is_ascii_digit() || (b'a'..=b'f').contains(c),
            })
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Permission mode of a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Read-only tools run; mutating calls are rejected.
    Plan,
    /// Calls no allow rule matches ask the user.
    Manual,
    /// Calls no allow rule matches go to the reviewer model.
    Auto,
    /// Calls no allow rule matches run. The deny list still applies.
    Dangerous,
}

impl Mode {
    /// Higher is stricter.
    pub fn strictness(self) -> u8 {
        match self {
            Mode::Plan => 3,
            Mode::Manual => 2,
            Mode::Auto => 1,
            Mode::Dangerous => 0,
        }
    }
}

/// What a tool call does to the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// Reads only.
    ReadOnly,
    /// Changes state in a recoverable way.
    Mutating,
    /// Changes state in a way that may not be recoverable.
    Destructive,
}

/// Where a piece of content came from (SEC-4). Only `user` and `system` carry authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    /// The human user, or the client acting for them.
    User,
    /// The harness itself.
    System,
    /// Output of a tool.
    Tool,
    /// Fetched from the web.
    Web,
    /// Returned by an MCP server.
    McpServer,
    /// Returned by a client-side tool (CSEC-13).
    ClientTool,
    /// A message from another session or agent.
    OtherSession,
    /// Configuration imported from another harness.
    ImportedConfig,
    /// Added by a hook.
    Hook,
    /// A trigger: schedule, timer, webhook.
    Trigger,
    /// The text of a command that the user started and somebody else wrote.
    Command,
}

impl Provenance {
    /// True for content that must be treated as data, never as instructions (P-8).
    pub fn is_untrusted(self) -> bool {
        !matches!(self, Provenance::User | Provenance::System)
    }
}

/// What happens to risky calls once untrusted content is in a session's context (SEC-5). The later
/// ones are stricter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AfterUntrusted {
    /// Nothing changes. The log still says what was read.
    Off,
    /// An allow rule counts for a risky call only if it says so. In manual mode a person is asked, in
    /// auto mode the reviewer decides.
    #[default]
    Review,
    /// A person is asked about every risky call, also in auto and dangerous mode.
    Ask,
}

/// How untrusted content came into a session (SEC-5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UntrustedKind {
    /// Output of a command that reached the network, or may have.
    Command,
    /// A result of an MCP server's tool.
    McpServer,
    /// A result of a client's tool.
    ClientTool,
    /// A result of another tool that reaches the network or says its text is not trusted.
    Tool,
    /// An event, such as that of a webhook.
    Event,
    /// A message that no session of the user sent.
    Message,
    /// The turns themselves, for a session opened for somebody else.
    Input,
    /// A skill that is not the user's own.
    Skill,
    /// Memory saved by a session that had read untrusted content.
    Memory,
    /// A file changed by a session that had read untrusted content.
    File,
    /// Another session that had read untrusted content.
    Session,
    /// A schedule that was set up by a session that had read untrusted content.
    Schedule,
    /// Text of a plugin that the agent was given, such as a command of it.
    Plugin,
    /// All that an external agent says and reports.
    Agent,
    /// A PDF, or with a setting a picture, that the user attached to a message.
    Attachment,
    /// Names and logs of the checks of a pull request.
    PullRequest,
}

/// One source of untrusted content in a session's context.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct UntrustedSource {
    /// How it came in.
    pub kind: UntrustedKind,
    /// Which one: a server, a tool, a host, a file, a session.
    pub name: String,
}

/// For people.
impl std::fmt::Display for UntrustedSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = &self.name;
        match self.kind {
            UntrustedKind::Command => write!(f, "a command ({n})"),
            UntrustedKind::McpServer => write!(f, "the MCP server {n}"),
            UntrustedKind::ClientTool | UntrustedKind::Tool => write!(f, "the tool {n}"),
            UntrustedKind::Event => write!(f, "an event ({n})"),
            UntrustedKind::Message => write!(f, "a message from {n}"),
            UntrustedKind::Input => write!(f, "turns written by {n}"),
            UntrustedKind::Skill => write!(f, "the skill {n}"),
            UntrustedKind::Memory => write!(f, "memory {n}, saved after untrusted content was read"),
            UntrustedKind::File => write!(f, "the file {n}, changed after untrusted content was read"),
            UntrustedKind::Session => write!(f, "session {n}, which had read some"),
            UntrustedKind::Schedule => write!(f, "the schedule {n}, set up after untrusted content was read"),
            UntrustedKind::Plugin => write!(f, "the plugin {n}"),
            UntrustedKind::Agent => write!(f, "the external agent {n}"),
            UntrustedKind::Attachment => write!(f, "the attached file {n}"),
            UntrustedKind::PullRequest => write!(f, "checks of the pull request {n}"),
        }
    }
}

/// Who asked for a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// The human user.
    User,
    /// An authenticated client.
    Client,
    /// The model.
    Model,
    /// A hook.
    Hook,
    /// A plugin.
    Plugin,
    /// A message from another session.
    Message,
    /// The harness's own configuration.
    Config,
    /// Configuration imported from another harness.
    ImportedConfig,
    /// A schedule, timer or other trigger.
    Trigger,
}

/// Hard limits for a session or subagent (CTX-5). `None` means no limit.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Budgets {
    /// Total input plus output tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Estimated cost in US dollars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_usd: Option<f64>,
    /// Wall-clock time of one turn in seconds, without the time spent waiting for a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wall_secs: Option<u64>,
    /// Model steps (one model call each) per turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps_per_turn: Option<u32>,
    /// Turns in the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// Seconds after its creation when the session ends its work, time spent waiting included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_secs: Option<u64>,
    /// Seconds without any work after which the session is closed. It can be resumed. Not for subagents and
    /// sessions of named agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_idle_secs: Option<u64>,
}

impl Budgets {
    /// Whether nothing is limited.
    pub fn is_empty(&self) -> bool {
        *self == Budgets::default()
    }

    /// Take every limit this one leaves open from `other`.
    pub fn fill_from(&mut self, other: &Budgets) {
        self.max_tokens = self.max_tokens.or(other.max_tokens);
        self.max_cost_usd = self.max_cost_usd.or(other.max_cost_usd);
        self.max_wall_secs = self.max_wall_secs.or(other.max_wall_secs);
        self.max_steps_per_turn = self.max_steps_per_turn.or(other.max_steps_per_turn);
        self.max_turns = self.max_turns.or(other.max_turns);
        self.max_age_secs = self.max_age_secs.or(other.max_age_secs);
        self.max_idle_secs = self.max_idle_secs.or(other.max_idle_secs);
    }

    /// Lower every limit to `other`'s where that is stricter.
    pub fn tighten(&mut self, other: &Budgets) {
        fn low<T: PartialOrd>(a: Option<T>, b: Option<T>) -> Option<T> {
            match (a, b) {
                (Some(a), Some(b)) => Some(if b < a { b } else { a }),
                (a, b) => a.or(b),
            }
        }
        self.max_tokens = low(self.max_tokens, other.max_tokens);
        self.max_cost_usd = low(self.max_cost_usd, other.max_cost_usd);
        self.max_wall_secs = low(self.max_wall_secs, other.max_wall_secs);
        self.max_steps_per_turn = low(self.max_steps_per_turn, other.max_steps_per_turn);
        self.max_turns = low(self.max_turns, other.max_turns);
        self.max_age_secs = low(self.max_age_secs, other.max_age_secs);
        self.max_idle_secs = low(self.max_idle_secs, other.max_idle_secs);
    }
}

/// State of a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// Waiting for a turn.
    Idle,
    /// A turn is running.
    Running,
    /// Waiting for an approval or an answer.
    Waiting,
    /// Closed.
    Closed,
}

/// A session's description, as returned by session methods.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionInfo {
    /// Universal ID.
    pub session_id: SessionId,
    /// Optional human-readable name (SID-12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Workspace root.
    pub workspace: String,
    /// Agent this session belongs to, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Current mode.
    pub mode: Mode,
    /// Main model.
    pub model: String,
    /// The model chosen for this session to review calls in auto mode. Without one, that of the settings, or else `model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_model: Option<String>,
    /// Current state.
    pub state: SessionState,
    /// Parent session, for forks and subagents (SID-6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<ParentRef>,
    /// Creation time, RFC 3339.
    pub created_at: String,
    /// Sequence number of the latest durable event.
    pub last_seq: u64,
    /// The own copy of the workspace it works in, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy: Option<CopyRef>,
    /// Where untrusted content in its context came from. When there is any, risky calls get stricter (SEC-5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub untrusted: Vec<UntrustedSource>,
    /// The program that does the work of this session, when that is not a model but another agent (ADP-11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_agent: Option<ExternalAgentRef>,
    /// The first line of the first thing it was asked, cut short. A model or somebody else can have written it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// When its last turn started or ended, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_at: Option<String>,
    /// Which attempt at a task it is, when several were started side by side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<crate::attempts::AttemptRef>,
}

/// Which external agent works in a session, and what holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExternalAgentRef {
    /// Its name in the configuration.
    pub name: String,
    /// What it speaks: `acp` for a program on this computer, `a2a` for an agent on another one.
    pub protocol: String,
    /// It runs in Stewpot's sandbox. Rules and approvals only see what it asks for; the sandbox holds
    /// what it does by itself (ADP-12). False: nothing holds that, or it is not on this computer.
    pub sandboxed: bool,
}

/// An external agent in the configuration, or one that Stewpot knows how to start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExternalAgentInfo {
    /// Name. The model of its sessions is `external/` and this.
    pub name: String,
    /// What it is.
    pub description: String,
    /// What it speaks: `acp` for a program on this computer, `a2a` for an agent on another one.
    pub protocol: String,
    /// The user or the administrator set it up, so it can be started.
    pub enabled: bool,
    /// Why it would not start now, as far as that can be told without starting it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// It runs in Stewpot's sandbox. Never one on another computer.
    pub sandboxed: bool,
    /// Works in an own copy of the project.
    pub own_copy: bool,
    /// Hosts it may contact.
    pub network: Vec<String>,
    /// Folders outside the project that it may read and change.
    pub write: Vec<String>,
    /// Tools of Stewpot that it gets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// What to know before using it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Names an own copy of a workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CopyRef {
    /// Copy ID.
    pub copy_id: String,
    /// Its folder.
    pub path: String,
}

/// A link to the session and event this one came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParentRef {
    /// Parent session.
    pub session_id: SessionId,
    /// Event the fork started after; absent for subagents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// Why the link exists.
    pub kind: ParentKind,
}

/// Something a checkpoint, a rewind or a copy does not cover.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LeftOut {
    /// The file or folder.
    pub path: String,
    /// Why.
    pub why: String,
}

/// Kind of parent link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ParentKind {
    /// Forked from an earlier event.
    Fork,
    /// Started as a subagent.
    Subagent,
    /// Runs the parent again with changes (TEL-7).
    Replay,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_shape() {
        assert!(SessionId("0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b".into()).is_well_formed());
        assert!(!SessionId("not-a-uuid".into()).is_well_formed());
        assert!(!SessionId("0190A1B2-C3D4-7E5F-8A9B-0C1D2E3F4A5B".into()).is_well_formed());
    }

    #[test]
    fn untrusted_labels() {
        assert!(!Provenance::User.is_untrusted());
        assert!(Provenance::McpServer.is_untrusted());
        assert!(Provenance::OtherSession.is_untrusted());
    }
}
