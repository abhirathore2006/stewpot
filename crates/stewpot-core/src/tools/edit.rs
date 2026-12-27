use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_protocol::{CapabilityDecl, Effect, FileChange, ToolKind, ToolRole, ToolSpec};

use super::str_arg;
use crate::ids::sha256_hex;
use crate::masking::Masker;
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
    let diff = crate::difference::unified((&format!("a{display}"), &format!("b{display}")), before.unwrap_or(""), after);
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

    fn would_write(&self, input: &Value, before: Option<&str>, mask: Option<&Masker>) -> Option<Result<String, String>> {
        Some(edited(input, before, mask))
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let path = ctx.env.resolve(str_arg(&input, "path").unwrap_or_default());
        // From reading to writing: subagents edit side by side, and no change may be lost.
        let _one_at_a_time = path_lock(&path).lock().await;
        let before = ctx.read_before(&path).await?;
        let after = match edited(&input, before.as_deref(), ctx.mask.as_deref()) {
            Ok(a) => a,
            Err(why) => return Ok(ToolResult::error(why)),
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

/// Largest file that an edit makes.
const LARGEST: usize = 64 << 20;

/// The file after an edit, or why there is none.
fn edited(input: &Value, before: Option<&str>, mask: Option<&Masker>) -> Result<String, String> {
    let path = str_arg(input, "path").unwrap_or_default();
    let new_string = str_arg(input, "new_string").unwrap_or_default();
    let replace_all = input.get("replace_all").and_then(|v| v.as_bool()).unwrap_or(false);
    let old_string = str_arg(input, "old_string");
    // The model may have seen marks in place of values. Those are not written (MSK-4).
    if let Some(restored) = mask.map(|m| m.edited(before.unwrap_or_default(), old_string, new_string, replace_all)).transpose()?.flatten() {
        return Ok(restored);
    }
    match (old_string, before) {
        (None, None | Some("")) => Ok(new_string.to_string()),
        (None, Some(_)) => Err(format!("{path} already exists; give old_string to edit it")),
        (Some(_), None) => Err(format!("{path} does not exist")),
        (Some(""), Some(_)) => Err("old_string is empty".into()),
        (Some(old), Some(b)) => match b.matches(old).count() {
            0 => Err("old_string was not found in the file".into()),
            // Small inputs can make a file of any size, and this is also done before anybody allowed it.
            n if n.saturating_mul(new_string.len()).saturating_add(b.len()) > LARGEST => Err("the file would be larger than 64 MB".into()),
            1 => Ok(b.replacen(old, new_string, 1)),
            _ if replace_all => Ok(b.replace(old, new_string)),
            n => Err(format!("old_string matches {n} times; add surrounding context or set replace_all")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_edit_makes_no_huge_file() {
        let (b, new) = ("a".repeat(100_000), "b".repeat(10_000));
        let e = edited(&serde_json::json!({"path": "x", "old_string": "a", "new_string": new, "replace_all": true}), Some(&b), None);
        assert!(e.unwrap_err().contains("larger than"));
        let e = edited(&serde_json::json!({"path": "x", "old_string": "a", "new_string": "bc", "replace_all": true}), Some(&b), None);
        assert_eq!(e.unwrap().len(), 200_000);
    }
}
