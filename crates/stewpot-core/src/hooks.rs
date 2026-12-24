//! Command hooks (HOOK-1 to HOOK-6).
//!
//! A hook receives JSON on stdin. It may print JSON on stdout:
//! `{"decision": "continue" | "reject", "reason": "...", "add_context": "..."}`.
//! Exit code 2 rejects with stderr as the reason (the convention Claude Code and
//! Codex hooks share, HOOK-7). Any other failure, or a timeout, counts as
//! `failed`, which rejects a pre-tool call (HOOK-4). Hooks can never grant.

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;
use stewpot_policy::{HookOutcome, HookVerdict};
use tokio_util::sync::CancellationToken;

use crate::config::HookDef;
use crate::sandbox::{allowlisted_env, run_command, CommandSpec, ResourceLimits};

/// The result of running one hook.
#[derive(Clone, Debug, PartialEq)]
pub struct HookRun {
    /// Hook name.
    pub name: String,
    /// Policy verdict.
    pub verdict: HookOutcome,
    /// Context to add, labelled as hook-provided (HOOK-2).
    pub add_context: Option<String>,
    /// Duration.
    pub duration_ms: u64,
}

impl HookRun {
    /// Outcome label for the `hook.ran` event.
    pub fn label(&self) -> &'static str {
        match (&self.verdict, &self.add_context) {
            (HookOutcome::Reject(_), _) => "reject",
            (HookOutcome::Failed, _) => "failed",
            (HookOutcome::Continue, Some(_)) => "context",
            (HookOutcome::Continue, None) => "continue",
        }
    }

    /// The `hook.ran` event for this run (HOOK-5).
    pub fn event(&self, event: &str) -> stewpot_protocol::EventKind {
        stewpot_protocol::EventKind::HookRan {
            hook: self.name.clone(),
            event: event.into(),
            outcome: self.label().into(),
            duration_ms: self.duration_ms,
        }
    }

    /// As a policy hook verdict.
    pub fn as_verdict(&self) -> HookVerdict {
        HookVerdict { name: self.name.clone(), outcome: self.verdict.clone() }
    }
}

/// Hooks that fire for `event`, and for tool events whose matcher fits `tool`, in order.
pub fn matching<'a>(hooks: &'a [HookDef], event: &str, tool: Option<&str>) -> Vec<&'a HookDef> {
    hooks
        .iter()
        .filter(|h| h.event == event)
        .filter(|h| match (&h.matcher, tool) {
            (Some(m), Some(t)) => stewpot_policy::glob_match(m, t),
            (Some(_), None) => false,
            (None, _) => true,
        })
        .collect()
}

/// Run one hook.
pub async fn run_hook(hook: &HookDef, payload: &Value, cwd: &Path) -> HookRun {
    let start = Instant::now();
    let name = if hook.name.is_empty() { hook.command.chars().take(40).collect() } else { hook.name.clone() };
    let (program, args) = if cfg!(windows) {
        ("cmd".to_string(), vec!["/C".to_string(), hook.command.clone()])
    } else {
        ("/bin/sh".to_string(), vec!["-c".to_string(), hook.command.clone()])
    };
    let cmd = CommandSpec {
        program,
        args,
        cwd: cwd.to_path_buf(),
        env: allowlisted_env(&[]),
        stdin: Some(serde_json::to_vec(payload).unwrap_or_default()),
    };
    let limits = ResourceLimits {
        wall: Duration::from_millis(hook.timeout_ms.unwrap_or(10_000)),
        max_output: 64 * 1024,
        ..Default::default()
    };
    let result = run_command(&cmd, &limits, &CancellationToken::new(), None).await;
    let duration_ms = start.elapsed().as_millis() as u64;
    let (verdict, add_context) = match result {
        Err(_) => (HookOutcome::Failed, None),
        Ok(out) if out.timed_out => (HookOutcome::Failed, None),
        Ok(out) => match out.status {
            Some(0) => parse_output(&out.output),
            Some(2) => {
                let reason = out.output.trim().chars().take(500).collect::<String>();
                (HookOutcome::Reject(if reason.is_empty() { format!("rejected by hook {name}") } else { reason }), None)
            }
            _ => (HookOutcome::Failed, None),
        },
    };
    HookRun { name, verdict, add_context, duration_ms }
}

fn parse_output(stdout: &str) -> (HookOutcome, Option<String>) {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return (HookOutcome::Continue, None);
    }
    let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
        // Plain text output is context, like Claude Code's convention for some events.
        return (HookOutcome::Continue, None);
    };
    let ctx = v.get("add_context").and_then(|c| c.as_str()).map(String::from);
    match v.get("decision").and_then(|d| d.as_str()) {
        Some("reject") | Some("block") | Some("deny") => {
            let reason = v.get("reason").and_then(|r| r.as_str()).unwrap_or("rejected by hook").to_string();
            (HookOutcome::Reject(reason), ctx)
        }
        Some("continue") | Some("approve") | Some("allow") | None => (HookOutcome::Continue, ctx),
        // An unknown decision is malformed output: fail closed.
        Some(_) => (HookOutcome::Failed, None),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn hook(cmd: &str) -> HookDef {
        HookDef { name: "t".into(), event: "pre_tool".into(), command: cmd.into(), matcher: None, timeout_ms: Some(2000) }
    }

    #[tokio::test]
    async fn outcomes() {
        let cwd = std::env::temp_dir();
        let p = serde_json::json!({"tool": "core.shell"});
        assert_eq!(run_hook(&hook("cat >/dev/null"), &p, &cwd).await.verdict, HookOutcome::Continue);
        assert!(matches!(run_hook(&hook("echo nope >&2; exit 2"), &p, &cwd).await.verdict, HookOutcome::Reject(r) if r == "nope"));
        assert_eq!(run_hook(&hook("exit 1"), &p, &cwd).await.verdict, HookOutcome::Failed);
        assert!(matches!(
            run_hook(&hook(r#"echo '{"decision":"reject","reason":"no shell"}'"#), &p, &cwd).await.verdict,
            HookOutcome::Reject(r) if r == "no shell"
        ));
        let r = run_hook(&hook(r#"echo '{"add_context":"note"}'"#), &p, &cwd).await;
        assert_eq!(r.add_context.as_deref(), Some("note"));
        let slow = HookDef { timeout_ms: Some(200), ..hook("sleep 5") };
        assert_eq!(run_hook(&slow, &p, &cwd).await.verdict, HookOutcome::Failed);
        assert_eq!(run_hook(&hook(r#"echo '{"decision":"maybe"}'"#), &p, &cwd).await.verdict, HookOutcome::Failed);
    }

    #[test]
    fn matchers() {
        let hs = vec![
            HookDef { matcher: Some("core.*".into()), ..hook("x") },
            HookDef { matcher: Some("mcp.*".into()), ..hook("y") },
            HookDef { event: "stop".into(), ..hook("z") },
        ];
        assert_eq!(matching(&hs, "pre_tool", Some("core.shell")).len(), 1);
        assert_eq!(matching(&hs, "stop", None).len(), 1);
    }
}
