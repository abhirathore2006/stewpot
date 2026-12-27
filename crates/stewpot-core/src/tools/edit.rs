use async_trait::async_trait;
use serde_json::{json, Value};
use similar::TextDiff;
use stewpot_protocol::{CapabilityDecl, Effect, FileChange, ToolKind, ToolRole, ToolSpec};

use super::str_arg;
use crate::ids::sha256_hex;
use crate::paths::to_policy_path;
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// `core.edit`: replace text in a file, or create a file.
pub struct EditTool;

/// The lock for edits of `path`. A few paths may share one, which only makes them wait.
pub(crate) fn path_lock(path: &std::path::Path) -> &'static tokio::sync::Mutex<()> {
    use std::hash::{Hash, Hasher};
    static LOCKS: [tokio::sync::Mutex<()>; 64] = [const { tokio::sync::Mutex::const_new(()) }; 64];
    let mut h = std::hash::DefaultHasher::new();
    path.hash(&mut h);
    &LOCKS[h.finish() as usize % LOCKS.len()]
}

/// What writing `after` to a file changed.
pub(crate) fn change(path: &std::path::Path, before: Option<&str>, after: &str) -> FileChange {
    let display = to_policy_path(path);
    let diff = TextDiff::from_lines(before.unwrap_or(""), after)
        .unified_diff()
        .context_radius(3)
        .header(&format!("a{display}"), &format!("b{display}"))
        .to_string();
    FileChange { path: display, hash_before: before.map(|b| sha256_hex(b.as_bytes())), hash_after: Some(sha256_hex(after.as_bytes())), diff }
}

#[async_trait]
impl Tool for EditTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "core.edit".into(),
            description: "Edit a file by replacing old_string with new_string. old_string must match exactly once \
                          unless replace_all is true. Omit old_string to create a new file (or overwrite an empty one) \
                          with new_string as its content."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "old_string": {"type": "string", "description": "Exact text to replace"},
                    "new_string": {"type": "string", "description": "Replacement text, or the content of a new file"},
                    "replace_all": {"type": "boolean"}
                },
                "required": ["path", "new_string"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl {
                fs_read: vec!["workspace".into(), "scratch".into()],
                fs_write: vec!["workspace".into(), "scratch".into()],
                effect: Effect::Mutating,
                idempotent: false,
                parallel: false,
                timeout_ms: Some(30_000),
                ..CapabilityDecl::read_only()
            },
            role: Some(ToolRole::Edit),
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let path = str_arg(input, "path").ok_or_else(|| ToolError::InvalidInput("path is required".into()))?;
        if str_arg(input, "new_string").is_none() {
            return Err(ToolError::InvalidInput("new_string is required".into()));
        }
        let p = env.resolve(path);
        let verb = if input.get("old_string").is_some() { "edit" } else { "write" };
        Ok(CallPlan {
            summary: format!("{verb} {}", p.display()),
            reads: vec![p.clone()],
            writes: vec![p],
            effect: Some(Effect::Mutating),
            ..Default::default()
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let path = ctx.env.resolve(str_arg(&input, "path").unwrap_or_default());
        // From reading to writing: subagents edit side by side, and no change may be lost.
        let _one_at_a_time = path_lock(&path).lock().await;
        let new_string = str_arg(&input, "new_string").unwrap_or_default();
        let replace_all = input.get("replace_all").and_then(|v| v.as_bool()).unwrap_or(false);
        let before: Option<String> = match tokio::fs::try_exists(&path).await {
            Ok(true) => Some(String::from_utf8_lossy(&ctx.read_file(&path).await?).into_owned()),
            _ => None,
        };
        // The model may have seen marks in place of values. Those are not written (MSK-4).
        let old_string = str_arg(&input, "old_string");
        let restored = match &ctx.mask {
            Some(m) => m.edited(before.as_deref().unwrap_or_default(), old_string, new_string, replace_all),
            None => Ok(None),
        };
        let restored = match restored {
            Ok(r) => r,
            Err(why) => return Ok(ToolResult::error(why)),
        };
        let after = match (old_string, &before) {
            _ if restored.is_some() => restored.unwrap_or_default(),
            (None, None) => new_string.to_string(),
            (None, Some(b)) if b.is_empty() => new_string.to_string(),
            (None, Some(_)) => {
                return Ok(ToolResult::error(format!(
                    "{} already exists; give old_string to edit it",
                    path.display()
                )))
            }
            (Some(_), None) => return Ok(ToolResult::error(format!("{} does not exist", path.display()))),
            (Some(old), Some(b)) => {
                if old.is_empty() {
                    return Ok(ToolResult::error("old_string is empty"));
                }
                let n = b.matches(old).count();
                if n == 0 {
                    return Ok(ToolResult::error("old_string was not found in the file"));
                }
                if n > 1 && !replace_all {
                    return Ok(ToolResult::error(format!(
                        "old_string matches {n} times; add surrounding context or set replace_all"
                    )));
                }
                if replace_all {
                    b.replace(old, new_string)
                } else {
                    b.replacen(old, new_string, 1)
                }
            }
        };
        if before.as_deref() == Some(after.as_str()) {
            return Ok(ToolResult::ok("no change"));
        }
        ctx.write_file(&path, after.as_bytes()).await?;
        let change = change(&path, before.as_deref(), &after);
        let (display, diff) = (&change.path, &change.diff);
        let verb = if before.is_some() { "edited" } else { "created" };
        let shown: String = diff.lines().take(60).collect::<Vec<_>>().join("\n");
        let output = format!("{verb} {display}\n{shown}");
        Ok(ToolResult { output, changes: vec![change], ..Default::default() })
    }
}
