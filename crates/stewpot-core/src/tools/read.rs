use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_protocol::{CapabilityDecl, Effect, ToolKind, ToolRole, ToolSpec};

use super::{str_arg, u64_arg};
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// `core.read`: read a text file with line numbers.
pub struct ReadTool;

const DEFAULT_LIMIT: u64 = 2000;
const MAX_LINE: usize = 2000;

#[async_trait]
impl Tool for ReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "core.read".into(),
            description: "Read a text file. Returns numbered lines. Paths are relative to the workspace; \
                          prefix with scratch: for the session scratchpad. Use offset and limit for large files."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "File path"},
                    "offset": {"type": "integer", "minimum": 1, "description": "First line, from 1"},
                    "limit": {"type": "integer", "minimum": 1, "description": "Most lines to return"}
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl {
                fs_read: vec!["/".into()],
                timeout_ms: Some(30_000),
                max_output: Some(256 * 1024),
                ..CapabilityDecl::read_only()
            },
            role: Some(ToolRole::Read),
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let path = str_arg(input, "path").ok_or_else(|| ToolError::InvalidInput("path is required".into()))?;
        let p = env.resolve(path);
        Ok(CallPlan {
            summary: format!("read {}", p.display()),
            reads: vec![p],
            effect: Some(Effect::ReadOnly),
            ..Default::default()
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let path = ctx.env.resolve(str_arg(&input, "path").unwrap_or_default());
        let meta = tokio::fs::metadata(&path).await.map_err(|e| ToolError::Failed(format!("{}: {e}", path.display())))?;
        if meta.is_dir() {
            return Ok(ToolResult::error(format!("{} is a directory; use core.search or core.shell ls", path.display())));
        }
        let bytes = ctx.read_file(&path).await?;
        if bytes.iter().take(8192).any(|b| *b == 0) {
            return Ok(ToolResult::error(format!("{} looks like a binary file ({} bytes)", path.display(), bytes.len())));
        }
        let text = String::from_utf8_lossy(&bytes);
        let offset = u64_arg(&input, "offset").unwrap_or(1).max(1) as usize;
        let limit = u64_arg(&input, "limit").unwrap_or(DEFAULT_LIMIT) as usize;
        let total = text.lines().count();
        let mut out = String::new();
        for (i, line) in text.lines().enumerate().skip(offset - 1).take(limit) {
            let shown: String = if line.chars().count() > MAX_LINE {
                line.chars().take(MAX_LINE).collect::<String>() + "…"
            } else {
                line.to_string()
            };
            out.push_str(&format!("{:>6}\t{}\n", i + 1, shown));
        }
        if offset - 1 + limit < total {
            out.push_str(&format!("… {} more lines; continue with offset {}\n", total - (offset - 1 + limit), offset + limit));
        }
        if out.is_empty() {
            out = if total == 0 { "(empty file)".into() } else { format!("(no lines at offset {offset}; file has {total})") };
        }
        Ok(ToolResult::ok(out))
    }
}
