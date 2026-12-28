//! Tool definitions and capability declarations (TOOL-1, capability table).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::types::Effect;

/// The four roles a built-in tool fills. A custom tool may claim one and replace
/// the built-in for it (TOOL-2, TOOL-3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolRole {
    /// Read a file.
    Read,
    /// Search files.
    Search,
    /// Edit files; must return a list of file changes (TOOL-4).
    Edit,
    /// Run shell commands.
    Shell,
}

/// What a tool may run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExecDecl {
    /// Whether the tool may start processes at all.
    #[serde(default)]
    pub allowed: bool,
    /// Binaries it may start. Empty with `allowed` means any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub binaries: Vec<String>,
}

/// A tool's capability declaration. The core and the sandbox enforce it (P-7).
///
/// Path scopes are strings: `workspace`, `scratch`, `workspace/<glob>`, an absolute
/// path, an absolute glob, or `~/<path>`. Host scopes are a host name, `*.domain`,
/// or `*` for any host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CapabilityDecl {
    /// Path scopes it may read.
    #[serde(default)]
    pub fs_read: Vec<String>,
    /// Path scopes it may write.
    #[serde(default)]
    pub fs_write: Vec<String>,
    /// Hosts it may contact. Empty means none.
    #[serde(default)]
    pub network: Vec<String>,
    /// Process execution.
    #[serde(default)]
    pub exec: ExecDecl,
    /// Most severe effect.
    pub effect: Effect,
    /// Safe to retry after a failure.
    #[serde(default)]
    pub idempotent: bool,
    /// Safe to run alongside other calls.
    #[serde(default)]
    pub parallel: bool,
    /// Returns a task handle instead of blocking the turn.
    #[serde(default)]
    pub long_running: bool,
    /// Named credentials it needs from the secrets broker.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<String>,
    /// Timeout in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Largest output in bytes before truncation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output: Option<u64>,
}

impl CapabilityDecl {
    /// A declaration that permits nothing but reading nothing.
    pub fn read_only() -> Self {
        CapabilityDecl {
            fs_read: vec![],
            fs_write: vec![],
            network: vec![],
            exec: ExecDecl::default(),
            effect: Effect::ReadOnly,
            idempotent: true,
            parallel: true,
            long_running: false,
            secrets: vec![],
            timeout_ms: None,
            max_output: None,
        }
    }
}

/// Where a tool runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    /// Built into the core.
    Builtin,
    /// Implemented by a client and called back over the protocol (SDK-4).
    Client,
    /// A declarative command template run in a sandboxed subprocess.
    Command,
    /// Provided by an MCP server.
    Mcp,
    /// Served by the program of a plugin, which runs beside Stewpot (PLG-15).
    Program,
    /// A WASM component.
    Wasm,
}

/// A tool as clients and the model see it (TOOL-1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ToolSpec {
    /// Namespaced name, such as `core.read` or `mcp.github.create_issue`.
    pub name: String,
    /// Description shown to the model.
    pub description: String,
    /// JSON Schema for the input.
    pub input_schema: serde_json::Value,
    /// JSON Schema for the output, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<serde_json::Value>,
    /// Capability declaration.
    pub capabilities: CapabilityDecl,
    /// Role it fills, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<ToolRole>,
    /// Where it runs.
    pub kind: ToolKind,
}

/// One file a tool changed (TOOL-4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileChange {
    /// Absolute path.
    pub path: String,
    /// SHA-256 of the content before, or absent for a new file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash_before: Option<String>,
    /// SHA-256 of the content after, or absent for a deleted file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash_after: Option<String>,
    /// Unified diff.
    pub diff: String,
}

/// How a tool call ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolOutcome {
    /// Finished.
    Ok,
    /// The tool reported an error.
    Error,
    /// The timeout passed; the process tree was killed (TMR-2).
    Timeout,
    /// Policy rejected the call.
    Rejected,
    /// Cancelled by an interrupt.
    Cancelled,
    /// A crash interrupted it; it may or may not have run (STB-2).
    Unknown,
    /// Long-running: a task handle was returned.
    Task,
}
