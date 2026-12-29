//! The remaining extension interfaces (Extension interfaces table).
//!
//! `ModelProvider`, `Tool`, `Sandbox`, `ActionReviewer` and `SecretsBroker` live in
//! their own modules. Built-in implementations use these same traits (P-3).

use std::sync::Arc;

use async_trait::async_trait;
use stewpot_protocol::{Event, McpServerInfo, McpServerSpec, Message, SessionId, StopReason, Usage};

use crate::tool::Tool;

/// One memory entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MemoryEntry {
    /// ID (file stem for the file store).
    pub id: String,
    /// `user`, `project`, `agent` or `session`.
    pub scope: String,
    /// Text.
    pub text: String,
    /// Where it came from, such as `user` or `tool:web` (MEM-5).
    pub origin: String,
    /// Creation time.
    pub created_at: String,
    /// From when on it is no longer there, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

impl MemoryEntry {
    /// Whether its time is over.
    pub fn is_over(&self) -> bool {
        self.expires_at.as_deref().is_some_and(crate::ids::is_past)
    }
}

/// Where cross-session memory is kept (MEM-1).
#[async_trait]
pub trait MemoryStore: Send + Sync {
    /// Add an entry.
    async fn write(&self, entry: MemoryEntry) -> anyhow::Result<()>;
    /// List entries in a scope.
    async fn list(&self, scope: &str) -> anyhow::Result<Vec<MemoryEntry>>;
    /// Search entries.
    async fn search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<MemoryEntry>>;
    /// Delete an entry.
    async fn delete(&self, scope: &str, id: &str) -> anyhow::Result<bool>;
    /// Take back the last update or deletion of an entry. False when there is nothing to take back.
    async fn undo(&self, _scope: &str, _id: &str) -> anyhow::Result<bool> {
        anyhow::bail!("this memory store cannot undo")
    }
    /// Delete an entry and every older version of it.
    async fn erase(&self, scope: &str, id: &str) -> anyhow::Result<bool> {
        self.delete(scope, id).await
    }
    /// What whoever searched last should know of it.
    fn note(&self) -> Option<String> {
        None
    }
    /// The plugin whose program keeps it, as `PLUGIN.NAME`, and why it did not answer the last time.
    fn kept_by(&self) -> Option<(String, Option<String>)> {
        None
    }
}

/// Who sums up a conversation, in place of the model (CTX-2).
#[async_trait]
pub trait ContextStrategy: Send + Sync {
    /// The summary, or why there is none. What the user said, the changed files and the notes are added to it.
    async fn summarize(&self, system: &str, messages: &[Message], instructions: &str) -> Result<String, String>;
}

/// Where traces, metrics and logs go (TEL-1).
///
/// Agents call these and wait for them, so they must return at once: a sink keeps what it gets and
/// sends it later.
#[async_trait]
pub trait TelemetrySink: Send + Sync {
    /// Record an event of the log. Sinks derive spans and metrics from the log (P-4). Streamed
    /// fragments are not given.
    fn record(&self, event: &Event);
    /// The engine is there, and with it the programs of plugins. Called once, before anything is recorded.
    fn started(&self, _programs: crate::programs::Asker) {}
    /// A plugin or hook was changed, outside of any session (TEL-5).
    fn change(&self, _change: &stewpot_protocol::Change) {}
    /// A model call ended. The log has its answer, but not when it started or who was asked.
    fn model_call(&self, _call: &ModelCall<'_>) {}
    /// The W3C `traceparent` of a running tool call, to hand on to what it calls.
    fn traceparent(&self, _session: &SessionId, _call_id: &str) -> Option<String> {
        None
    }
    /// Set when the administrator has this sent, so that people are told.
    fn managed(&self) -> Option<stewpot_protocol::ManagedTelemetry> {
        None
    }
    /// Where it goes, so that people can be told. Without what may hold a key.
    fn target(&self) -> Option<stewpot_protocol::TelemetryTarget> {
        None
    }
    /// Send what is waiting, before the process ends. Must give up soon when nobody takes it.
    async fn flush(&self) {}
}

/// What a model call was for.
pub use stewpot_protocol::ModelCallPurpose as CallPurpose;

/// A finished model call, including its retries.
#[derive(Clone, Debug)]
pub struct ModelCall<'a> {
    /// Session.
    pub session_id: &'a SessionId,
    /// Turn it was made in.
    pub turn_id: Option<&'a str>,
    /// Why it was made.
    pub purpose: CallPurpose,
    /// Provider that was asked last.
    pub provider: &'a str,
    /// Model that was asked last.
    pub model: &'a str,
    /// When it started.
    pub started: std::time::SystemTime,
    /// How long it took.
    pub took: std::time::Duration,
    /// Time to the first streamed fragment.
    pub first_chunk: Option<std::time::Duration>,
    /// Tokens, also of calls that failed when the provider says so.
    pub usage: Option<Usage>,
    /// Why the model stopped.
    pub stop_reason: Option<StopReason>,
    /// The model that answered, as it calls itself.
    pub answered_by: Option<&'a str>,
    /// A short name for what went wrong. Never the provider's message.
    pub error: Option<&'static str>,
}

/// A discovered skill (SKL-1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillInfo {
    /// Name from frontmatter.
    pub name: String,
    /// Description from frontmatter.
    pub description: String,
    /// Origin, such as `local:/path` or `mcp:server`.
    pub origin: String,
    /// Content hash of SKILL.md (SKL-6).
    pub hash: String,
    /// Absolute path of the skill folder, for local skills.
    pub path: Option<String>,
    /// Frontmatter fields this build does not know, preserved (SKL-4).
    pub extra_fields: Vec<String>,
}

/// Where skills are discovered (SKL-3).
#[async_trait]
pub trait SkillSource: Send + Sync {
    /// Source name.
    fn name(&self) -> &str;
    /// List skills.
    async fn list(&self) -> anyhow::Result<Vec<SkillInfo>>;
    /// Load a skill's body.
    async fn load(&self, name: &str) -> anyhow::Result<String>;
}

/// A skill as an MCP server announces it. Nothing of it is checked yet.
#[derive(Clone, Debug)]
pub struct PublishedSkill {
    /// Address of its `SKILL.md`.
    pub uri: String,
    /// What the head of the `SKILL.md` says.
    pub frontmatter: serde_json::Value,
    /// All its files. `None` when the server does not fix them.
    pub files: Option<Vec<PublishedFile>>,
}

/// A file of such a skill.
#[derive(Clone, Debug)]
pub struct PublishedFile {
    /// Its address.
    pub uri: String,
    /// `sha256:` and 64 hexadecimal digits.
    pub digest: String,
    /// Bytes.
    pub size: u64,
}

/// An MCP server that has skills (MCP-15).
#[async_trait]
pub trait SkillServer: Send + Sync {
    /// All it announces.
    async fn list(&self) -> Result<Vec<PublishedSkill>, String>;
    /// The content of a file for which `size` bytes were announced.
    async fn read(&self, uri: &str, size: usize) -> Result<Vec<u8>, String>;
}

/// What became of an MCP server that sessions use (MCP-30).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerNotice {
    /// It ended, cannot be reached or does not answer.
    Ended {
        /// Why. It can hold what the server printed.
        reason: String,
        /// It is started again. If not, the next use of it does that.
        restarting: bool,
    },
    /// It was started. The first time too.
    Runs,
}

/// Is told the sessions that use a server, its name and what became of it. It must not wait for anything.
pub type ServerWatch = Arc<dyn Fn(&[SessionId], &str, &ServerNotice) + Send + Sync>;

/// Connects MCP servers for a session and lists them (MCP-21 to MCP-33).
#[async_trait]
pub trait McpConnector: Send + Sync {
    /// Connect a server for a session and return its tools, already wrapped. `run` says how one on
    /// this computer is started.
    async fn connect(&self, spec: &McpServerSpec, run: &crate::confine::ServerRun, session: &SessionId, owner: &str) -> anyhow::Result<Vec<Arc<dyn Tool>>>;
    /// The skills of a server that the session is connected to, if it has any.
    /// `spec` and `run` are those it was connected with, as two can have one name.
    fn skills(&self, _spec: &McpServerSpec, _run: &crate::confine::ServerRun, _session: &SessionId, _owner: &str) -> Option<Arc<dyn SkillServer>> {
        None
    }
    /// Detach a session from all servers.
    async fn detach(&self, session: &SessionId);
    /// End every server on this computer, with all it started. Stewpot is about to end.
    async fn shutdown(&self) {}
    /// Servers visible to an owner.
    /// With `only`, those of these sessions, as if there were no others (MCP-33).
    fn list(&self, owner: &str, only: Option<&[SessionId]>) -> Vec<McpServerInfo>;
    /// Who to tell when a server ends and when it runs again. Set once, before anything connects.
    fn watch(&self, _watch: ServerWatch) {}
}

/// Extra policy checks that can only tighten (Extension interfaces: PermissionPolicy).
pub trait PermissionPolicy: Send + Sync {
    /// Return a reason to reject, or `None`.
    fn check(&self, action: &stewpot_policy::Action) -> Option<String>;
}

/// A webhook to send.
#[derive(Clone)]
pub struct Webhook {
    /// Where to.
    pub url: String,
    /// The user allowed an address inside the network.
    pub allow_internal: bool,
    /// The JSON body, sent as it is.
    pub body: String,
    /// How it is authenticated.
    pub format: WebhookFormat,
}

/// The headers of a webhook. They hold secrets, so there is no `Debug`.
#[derive(Clone)]
pub enum WebhookFormat {
    /// Signed as described by Standard Webhooks.
    Standard {
        /// `webhook-id`: the same on every try.
        id: String,
        /// `whsec_` and the signing key in base64.
        secret: String,
    },
    /// With headers of the protocol that uses it.
    Plain {
        /// `content-type`.
        content_type: &'static str,
        /// Other headers, by lower-case name.
        headers: Vec<(&'static str, String)>,
    },
}

/// Why a webhook did not arrive.
#[derive(Clone, Debug, thiserror::Error)]
pub enum WebhookError {
    /// Try again later.
    #[error("{reason}")]
    Failed {
        /// Why, for the user.
        reason: String,
        /// How long the receiver asked to wait.
        retry_after: Option<std::time::Duration>,
    },
    /// 410: the receiver wants no more.
    #[error("the receiver answered 410 Gone, so nothing more is sent there")]
    Gone,
}

/// Opens stores outside this computer. Opening one connects to nothing yet.
pub trait Backends: Send + Sync {
    /// A store in a Postgres database.
    fn postgres(&self, at: &crate::config::PostgresToml) -> Result<Arc<dyn crate::store::Store>, String>;
    /// A place for large things in an S3-compatible service.
    fn s3(&self, at: &crate::config::S3Toml) -> Result<Arc<dyn crate::store::Objects>, String>;
}

/// What a hook with a `url` is asked.
pub struct HookPost<'a> {
    /// Where.
    pub url: &'a str,
    /// It may be on this computer or in the user's network.
    pub allow_internal: bool,
    /// The token to show, if any.
    pub bearer: Option<&'a str>,
    /// What it gets, as JSON.
    pub body: &'a serde_json::Value,
    /// How long it has.
    pub timeout: std::time::Duration,
    /// Most bytes of the answer.
    pub most: usize,
}

/// Sends webhooks. The transport checks where a connection really goes.
#[async_trait]
pub trait WebhookSender: Send + Sync {
    /// Whether an address may be used. The error is for the user.
    async fn check(&self, url: &str, allow_internal: bool) -> Result<(), String>;
    /// Send once.
    async fn send(&self, hook: &Webhook) -> Result<(), WebhookError>;
    /// Ask a hook (HOOK-3), and give the text of its answer. The error does not repeat the address, which can hold a key.
    async fn ask(&self, _: &HookPost<'_>) -> Result<String, String> {
        Err("this program cannot ask an address".into())
    }
}

/// A recording on its way to a server that turns speech into text.
#[derive(Clone, Copy)]
pub struct Speech<'a> {
    /// Address of the API, as in the settings.
    pub base_url: &'a str,
    /// The model to ask for.
    pub model: &'a str,
    /// The language that is spoken, such as `en`.
    pub language: Option<&'a str>,
    /// What the server wants to have, if anything.
    pub key: Option<&'a str>,
    /// The recording.
    pub sound: &'a crate::dictation::sound::Sound,
    /// How long to wait.
    pub timeout: std::time::Duration,
}

/// Asks a server with the OpenAI API to turn speech into text (DIC-2).
#[async_trait]
pub trait SpeechToText: Send + Sync {
    /// The key for an address: that in the named variable, or the stored one. The error is for the user.
    fn key(&self, base_url: &str, variable: Option<&str>) -> Result<Option<String>, String>;
    /// The words in a recording. The error is for the user.
    async fn transcribe(&self, speech: Speech<'_>) -> Result<String, String>;
}

/// One Web Push message. The browser's maker passes it on without being able to read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushMessage {
    /// The same on every try, so that a notification is shown once.
    pub id: String,
    /// What the user reads.
    pub text: String,
    /// The page of the web app that a click opens, from its `#` on.
    pub page: String,
    /// Someone waits for the user.
    pub urgent: bool,
}

/// Reaches browsers that asked for it while the web app is closed (Web Push). It keeps their
/// addresses and secrets to itself. A device counts for as long as it is signed in.
#[async_trait]
pub trait PushSender: Send + Sync {
    /// The devices of an owner that want messages.
    fn devices(&self, owner: &str) -> Vec<stewpot_protocol::PushDevice>;
    /// Send once. After [`WebhookError::Gone`] the device is no longer among them.
    async fn send(&self, owner: &str, device: &str, message: &PushMessage) -> Result<(), WebhookError>;
    /// Forget a device. False when there is none with this ID.
    fn remove(&self, owner: &str, device: &str) -> Result<bool, String>;
}
