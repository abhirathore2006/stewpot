//! What a sandbox program of the user is told (SDK-8).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The environment variable that holds a [`SandboxRequest`] as JSON.
pub const SANDBOX_ENV: &str = "STEWPOT_SANDBOX_REQUEST";

/// One command, and what it may touch. The program runs the command so that it can do no more, with its own standard
/// input and output, and ends as the command does. For a path, the longest listed path that it is or lies in decides.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SandboxRequest {
    /// Always 1 for now. A program refuses another one.
    pub version: u32,
    /// The command and its arguments.
    pub command: Vec<String>,
    /// The folder it runs in.
    pub cwd: String,
    /// All of its environment. That of the program itself is not for it.
    pub env: BTreeMap<String, String>,
    /// What it may read, besides what programs of the system need. Without it, everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<Vec<String>>,
    /// What it may read and write.
    pub write: Vec<String>,
    /// What it may neither read nor write. Some of it may not exist.
    pub closed: Vec<String>,
    /// What it may only read, inside of what it may write.
    pub read_only: Vec<String>,
    /// What is open after all, inside of what is closed.
    pub open: Vec<SandboxOpen>,
    /// The network.
    pub network: SandboxNetwork,
    /// Processor seconds of the command and all it starts. Stewpot looks at its own processes only, so a program that
    /// runs the command elsewhere holds it to these three.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_secs: Option<u64>,
    /// Bytes of memory of the command and all it starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    /// Processes at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processes: Option<u64>,
}

/// A place inside of what is closed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SandboxOpen {
    /// Where.
    pub path: String,
    /// For writing too.
    pub write: bool,
}

/// What a command may reach.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SandboxNetwork {
    /// Nothing, not even this computer.
    None,
    /// Only Stewpot's proxy on this computer, which decides about each host. Its address is in `env` as well.
    Proxy {
        /// The port on 127.0.0.1.
        port: u16,
    },
    /// Everything.
    Any,
}
