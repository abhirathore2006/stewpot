//! The four built-in tools: read, search, edit and shell (TOOL-2).
//!
//! They use only the public [`Tool`](crate::tool::Tool) interface and reach the
//! file system and processes only through [`ToolContext`](crate::tool::ToolContext) (P-3, TOOL-5).

pub(crate) mod edit;
mod git_quiet;
mod read;
mod search;
pub(crate) mod shell;

use std::sync::Arc;

use crate::tool::Tool;

pub use edit::EditTool;
pub use read::ReadTool;
pub use search::SearchTool;
pub use shell::{classify_command, ShellTool};

/// Every built-in tool.
pub fn builtins() -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(ReadTool), Arc::new(SearchTool), Arc::new(EditTool), Arc::new(ShellTool)]
}

pub(crate) fn str_arg<'a>(input: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    input.get(key).and_then(|v| v.as_str())
}

pub(crate) fn u64_arg(input: &serde_json::Value, key: &str) -> Option<u64> {
    input.get(key).and_then(|v| v.as_u64())
}
