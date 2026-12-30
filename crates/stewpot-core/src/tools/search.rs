use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_protocol::{CapabilityDecl, Effect, ToolKind, ToolRole, ToolSpec};

use super::{str_arg, u64_arg};
use crate::paths::to_policy_path;
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// `core.search`: regular-expression search over files.
pub struct SearchTool;

const SKIP_DIRS: &[&str] = &[".git", "node_modules", "target", ".venv", "__pycache__", "dist", "build", ".next"];
const MAX_FILE: u64 = 2 * 1024 * 1024;

#[async_trait]
impl Tool for SearchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "core.search".into(),
            description: "Search file contents with a regular expression. Returns path:line: text matches. \
                          Optional path (file or directory, default the workspace) and glob filter such as *.rs."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Regular expression (Rust syntax)"},
                    "path": {"type": "string", "description": "File or directory to search"},
                    "glob": {"type": "string", "description": "Only files whose path matches this glob"},
                    "max_results": {"type": "integer", "minimum": 1, "maximum": 1000}
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl {
                fs_read: vec!["/".into()],
                timeout_ms: Some(60_000),
                max_output: Some(256 * 1024),
                ..CapabilityDecl::read_only()
            },
            role: Some(ToolRole::Search),
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let pattern = str_arg(input, "pattern").ok_or_else(|| ToolError::InvalidInput("pattern is required".into()))?;
        regex::Regex::new(pattern).map_err(|e| ToolError::InvalidInput(format!("bad pattern: {e}")))?;
        let root = env.resolve(str_arg(input, "path").unwrap_or("."));
        Ok(CallPlan {
            summary: format!("search /{pattern}/ in {}", root.display()),
            reads: vec![root],
            effect: Some(Effect::ReadOnly),
            ..Default::default()
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let pattern = str_arg(&input, "pattern").unwrap_or_default().to_string();
        let re = regex::Regex::new(&pattern).map_err(|e| ToolError::InvalidInput(e.to_string()))?;
        let root = ctx.env.resolve(str_arg(&input, "path").unwrap_or("."));
        let glob = str_arg(&input, "glob").map(String::from);
        let max = u64_arg(&input, "max_results").unwrap_or(200) as usize;
        ctx.check_read(&root)?;
        let ctx2 = ctx.clone();
        let result = tokio::task::spawn_blocking(move || search(&ctx2, &root, &re, glob.as_deref(), max))
            .await
            .map_err(|e| ToolError::Failed(e.to_string()))?;
        Ok(ToolResult::ok(result))
    }
}

fn glob_ok(glob: Option<&str>, root: &Path, file: &Path) -> bool {
    let Some(g) = glob else { return true };
    let rel = file.strip_prefix(root).unwrap_or(file);
    let rel_s = to_policy_path(rel);
    let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    stewpot_policy::glob_match(g, &rel_s) || stewpot_policy::glob_match(g, &name)
}

fn search(ctx: &ToolContext, root: &Path, re: &regex::Regex, glob: Option<&str>, max: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    let mut skipped_denied = 0usize;
    while let Some(p) = stack.pop() {
        if ctx.cancel.is_cancelled() {
            out.push_str("(cancelled)\n");
            break;
        }
        let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
        if meta.is_dir() {
            if p != root && p.file_name().is_some_and(|n| SKIP_DIRS.contains(&n.to_string_lossy().as_ref())) {
                continue;
            }
            if let Ok(rd) = std::fs::read_dir(&p) {
                let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
                entries.sort();
                entries.reverse();
                stack.extend(entries);
            }
            continue;
        }
        if !meta.is_file() || meta.len() > MAX_FILE || !glob_ok(glob, root, &p) {
            continue;
        }
        if ctx.check_read(&p).is_err() {
            skipped_denied += 1;
            continue;
        }
        let Ok(bytes) = std::fs::read(&p) else { continue };
        if bytes.iter().take(8192).any(|b| *b == 0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        for (i, line) in text.lines().enumerate() {
            if re.is_match(line) {
                let shown: String = line.chars().take(300).collect();
                out.push_str(&format!("{}:{}: {}\n", p.display(), i + 1, shown));
                count += 1;
                if count >= max {
                    out.push_str(&format!("(stopped at {max} results)\n"));
                    return out;
                }
            }
        }
    }
    if skipped_denied > 0 {
        out.push_str(&format!("({} skipped by the deny list)\n", crate::plural(skipped_denied, "file")));
    }
    if out.is_empty() {
        "no matches".into()
    } else {
        out
    }
}
