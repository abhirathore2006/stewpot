use std::path::PathBuf;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_protocol::{CapabilityDecl, Effect, ExecDecl, ToolKind, ToolRole, ToolSpec};

use super::{str_arg, u64_arg};
use crate::sandbox::CommandSpec;
use crate::shellparse::{parse, ParsedCommand};
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// `core.shell`: run a shell command in the workspace, inside the sandbox.
pub struct ShellTool;

/// Programs that only read, when used without writing redirections.
const READ_ONLY: &[&str] = &[
    "ls", "cat", "head", "tail", "less", "more", "wc", "grep", "rg", "egrep", "fgrep", "ag", "pwd", "echo", "printf",
    "which", "whereis", "type", "stat", "file", "tree", "du", "df", "uname", "date", "whoami", "id", "env", "printenv",
    "true", "false", "test", "[", "basename", "dirname", "realpath", "readlink", "sort", "uniq", "cut", "tr", "diff",
    "cmp", "comm", "jq", "md5sum", "sha256sum", "shasum", "nl", "column", "fold", "seq", "sleep", "hostname", "cd",
];
const GIT_READ_ONLY: &[&str] = &["status", "log", "diff", "show", "branch", "rev-parse", "ls-files", "blame", "describe", "remote", "tag"];
/// Programs whose non-flag arguments are paths they write.
const WRITERS: &[&str] = &["rm", "rmdir", "mv", "cp", "touch", "mkdir", "tee", "chmod", "chown", "chgrp", "ln", "truncate", "dd", "install", "shred", "unlink"];

/// Classify a parsed command: its effect, and the paths it appears to read and write.
pub fn classify_command(p: &ParsedCommand) -> (Effect, Vec<String>, Vec<String>) {
    let mut reads = p.redirect_reads.clone();
    let mut writes = p.redirect_writes.clone();
    let mut read_only = !p.opaque && writes.is_empty();
    let mut destructive = false;
    for argv in p.pipelines.iter().flatten() {
        let Some(prog) = argv.first() else { continue };
        let name = prog.rsplit('/').next().unwrap_or(prog);
        let args: Vec<&String> = argv.iter().skip(1).filter(|a| !a.starts_with('-')).collect();
        let ro = if name == "git" {
            argv.get(1).is_some_and(|sub| GIT_READ_ONLY.contains(&sub.as_str()))
        } else if name == "find" {
            !argv.iter().any(|a| a == "-delete" || a.starts_with("-exec") || a.starts_with("-ok") || a == "-fprint")
        } else if name == "sed" {
            !argv.iter().any(|a| a.starts_with("-i") || a == "--in-place")
        } else {
            READ_ONLY.contains(&name)
        };
        if !ro {
            read_only = false;
        }
        if WRITERS.contains(&name) {
            let targets: Vec<String> = match name {
                "cp" | "install" | "ln" => args.last().map(|s| vec![(*s).clone()]).unwrap_or_default(),
                "dd" => argv.iter().filter_map(|a| a.strip_prefix("of=").map(String::from)).collect(),
                _ => args.iter().map(|s| (*s).clone()).collect(),
            };
            writes.extend(targets);
            if name == "cp" || name == "install" {
                reads.extend(args.iter().take(args.len().saturating_sub(1)).map(|s| (*s).clone()));
            }
        } else if name == "sed" && !ro {
            writes.extend(args.iter().skip(1).map(|s| (*s).clone()));
        } else {
            // Arguments that look like paths are reads, so deny rules on paths apply (POL-4).
            reads.extend(args.iter().filter(|a| looks_like_path(a)).map(|s| (*s).clone()));
        }
        if name == "rm" && argv.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && (a.contains('r') || a.contains('R') || a.contains('f')))
            || matches!(name, "shred" | "mkfs" | "dd")
            || (name == "git" && argv.iter().any(|a| a == "--force" || a == "-f" || a == "reset" && argv.iter().any(|b| b == "--hard")))
        {
            destructive = true;
        }
    }
    let effect = if destructive || p.opaque {
        Effect::Destructive
    } else if read_only {
        Effect::ReadOnly
    } else {
        Effect::Mutating
    };
    (effect, reads, writes)
}

fn looks_like_path(a: &str) -> bool {
    (a.contains('/') || a.starts_with('.') || a.starts_with('~')) && !a.contains("://") && !a.starts_with('@')
}

fn expand(env: &PlanEnv, cwd: &std::path::Path, p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        crate::paths::normalize(&env.home.join(rest))
    } else if p == "~" {
        env.home.clone()
    } else {
        let pb = PathBuf::from(p);
        crate::paths::normalize(&if pb.is_absolute() { pb } else { cwd.join(pb) })
    }
}

#[async_trait]
impl Tool for ShellTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "core.shell".into(),
            description: "Run a shell command in the workspace inside the sandbox. Returns combined stdout and \
                          stderr and the exit code. Use the scratchpad (scratch: paths) for temporary files."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "timeout_ms": {"type": "integer", "minimum": 100, "description": "Override the default timeout, up to the maximum"},
                    "background": {"type": "boolean", "description": "Run as a background task: returns a task ID at once and you are told when it finishes"}
                },
                "required": ["command"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl {
                fs_read: vec!["/".into()],
                fs_write: vec!["workspace".into(), "scratch".into()],
                network: vec![],
                exec: ExecDecl { allowed: true, binaries: vec![] },
                effect: Effect::Destructive,
                idempotent: false,
                parallel: false,
                long_running: false,
                secrets: vec![],
                timeout_ms: Some(120_000),
                max_output: Some(64 * 1024),
            },
            role: Some(ToolRole::Shell),
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let command = str_arg(input, "command").ok_or_else(|| ToolError::InvalidInput("command is required".into()))?;
        if command.trim().is_empty() {
            return Err(ToolError::InvalidInput("command is empty".into()));
        }
        let parsed = parse(command);
        let (effect, reads, writes) = classify_command(&parsed);
        let mut pipelines = parsed.pipelines.clone();
        if pipelines.is_empty() {
            pipelines.push(vec![vec!["sh".into()]]);
        }
        let cwd = env.workspace.clone();
        let short: String = command.chars().take(120).collect();
        let background = if input.get("background").and_then(Value::as_bool) == Some(true) { "[background] " } else { "" };
        Ok(CallPlan {
            summary: format!("{background}$ {short}"),
            reads: reads.iter().map(|r| expand(env, &cwd, r)).collect(),
            writes: writes.iter().map(|w| expand(env, &cwd, w)).collect(),
            pipelines,
            effect: Some(effect),
            ..Default::default()
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let command = str_arg(&input, "command").unwrap_or_default().to_string();
        let mut ctx = ctx;
        if let Some(ms) = u64_arg(&input, "timeout_ms") {
            let max = std::time::Duration::from_secs(600);
            ctx.profile.limits.wall = std::time::Duration::from_millis(ms).min(max);
        }
        let (program, args) = if cfg!(windows) {
            ("cmd".to_string(), vec!["/C".to_string(), command.clone()])
        } else {
            ("/bin/sh".to_string(), vec!["-c".to_string(), command.clone()])
        };
        let spec = CommandSpec { program, args, cwd: ctx.env.workspace.clone(), env: Default::default(), stdin: None };
        if input.get("background").and_then(Value::as_bool) == Some(true) {
            return crate::tasks::spawn_shell(ctx, spec, &command, u64_arg(&input, "timeout_ms"));
        }
        let out = ctx.run(spec).await?;
        let mut text = out.output.clone();
        if out.truncated {
            text.push_str(&format!("\n… output truncated ({} bytes total)", out.total_bytes));
        }
        if out.timed_out {
            return Err(ToolError::Timeout);
        }
        if out.cancelled {
            return Err(ToolError::Cancelled);
        }
        let code = out.status.map(|c| c.to_string()).unwrap_or_else(|| "killed".into());
        let body = if text.trim().is_empty() { "(no output)".to_string() } else { text };
        Ok(ToolResult { output: format!("{body}\n[exit {code}]"), is_error: out.status != Some(0), ..Default::default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classify(s: &str) -> (Effect, Vec<String>, Vec<String>) {
        classify_command(&parse(s))
    }

    #[test]
    fn effects() {
        assert_eq!(classify("ls -la src").0, Effect::ReadOnly);
        assert_eq!(classify("git status && git diff").0, Effect::ReadOnly);
        assert_eq!(classify("cat a > b").0, Effect::Mutating);
        assert_eq!(classify("cargo test").0, Effect::Mutating);
        assert_eq!(classify("rm -rf build").0, Effect::Destructive);
        assert_eq!(classify("git push --force").0, Effect::Destructive);
        assert_eq!(classify("echo $(id)").0, Effect::Destructive);
        assert_eq!(classify("find . -name x -delete").0, Effect::Mutating);
        assert_eq!(classify("sed -n 1p f").0, Effect::ReadOnly);
    }

    #[test]
    fn paths() {
        let (_, reads, _) = classify("cat ~/.ssh/id_rsa");
        assert_eq!(reads, vec!["~/.ssh/id_rsa"]);
        let (_, _, writes) = classify("rm -rf /var/x build");
        assert_eq!(writes, vec!["/var/x", "build"]);
        let (_, reads, writes) = classify("cp ./a ./b /out/dir");
        assert_eq!(writes, vec!["/out/dir"]);
        assert_eq!(reads, vec!["./a", "./b"]);
        let (_, _, writes) = classify("echo x >> ~/.bashrc");
        assert_eq!(writes, vec!["~/.bashrc"]);
    }
}
