//! Stewpot core library.
//!
//! The core is an embeddable crate (P-1). The CLI, the server and every SDK use
//! only [`Engine`]'s public API. Built-in tools, sandboxes and providers implement
//! the same interfaces third parties use (P-3).

#![warn(missing_docs)]

pub mod admin;
pub mod agent;
pub mod agent_plugins;
pub mod agents;
mod approvals;
mod aside;
pub mod artifacts;
pub mod attachments;
mod attempts;
pub mod backup;
pub mod shared_tasks;
pub(crate) mod board;
pub mod checkpoint;
pub mod client_hooks;
mod client_parts;
mod changes;
mod commands;
pub mod checks;
pub mod config;
pub mod confine;
pub mod context;
mod copies;
mod review;
mod files;
mod models;
pub mod declarative;
pub mod denied;
pub mod dictation;
#[cfg(unix)]
pub mod door;
pub mod detect;
pub mod effective;
pub mod engine;
pub mod evaluation;
pub mod eventlog;
pub mod history;
pub mod hooks;
mod idle;
pub mod ids;
pub mod import;
mod instructions;
pub mod interfaces;
pub mod guardrails;
pub mod masking;
pub(crate) mod mcp_pages;
pub mod memory;
mod memory_meaning;
pub mod limits;
mod leads;
pub mod left_over;
pub mod lsp;
pub mod panels;
pub mod path_rules;
pub mod paths;
pub mod patterns;
mod places;
pub mod plugin_memory;
pub mod plugin_models;
pub mod plugin_sources;
pub mod plugins;
pub mod programs;
mod plugin_manifest;
pub mod provider;
pub mod reach;
pub mod reviewer;
pub mod reviewer_eval;
pub mod sandbox;
pub mod scratch;
pub mod credentials;
pub mod secrets;
pub mod server_skills;
pub mod session;
pub mod store;
pub mod shellparse;
pub mod skills;
pub mod themes;
pub mod tool;
pub mod tools;
pub mod user_config;
pub mod cursor_hooks;
pub mod wasm;
pub mod webhooks;

mod code;
mod difference;
mod dispatch;
mod retention;
mod inbox;
mod extras;
mod loops;
mod messaging;
mod notifications;
mod untrusted;
pub mod external_agents;
pub use notifications::retry_wait;
pub mod questions;
mod renamed;
mod repeat;
pub mod replay;
mod runtime;
mod schedule;
mod servers;
pub mod settings;
pub mod setup;
pub use schedule::parse_duration;
mod shared;
mod simulate;
mod subagent;
pub mod tasks;
mod usage;
mod team;
mod tree;
mod timers;
mod toolsearch;

/// A number of things in words: `1 file`, `2 files`.
pub fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

pub use engine::{ClientCtx, Engine, EngineConfig};
pub use review::{Check, CheckState, ChecksSendParams, ChecksSent, CommitDone, CommitParams, CommitPreview, PullRequest, PullState, PushCommit, PushDone, PushParams, PushPreview};
pub use stewpot_policy as policy;
pub use stewpot_protocol as protocol;
