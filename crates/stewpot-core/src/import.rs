//! Read-only import of other harnesses' files (Cross-harness compatibility, XH-1 to XH-12).
//!
//! Text (instructions, rules) loads once the project is trusted, labelled with its
//! origin. Anything executable (hooks, MCP servers) arrives as a skipped proposal
//! awaiting approval (XH-9). Imported permissions can only add deny rules (XH-10).
//! Nothing is ever written into another harness's folders (XH-2).

use std::path::Path;

use stewpot_policy as policy;
use stewpot_protocol::ConfigItem;

use crate::config::{load_instructions, LoadedConfig};
use crate::tool::PlanEnv;

fn skipped(out: &mut LoadedConfig, kind: &str, name: &str, origin: &str, why: &str) {
    out.skipped.push(ConfigItem { kind: kind.into(), name: name.into(), origin: origin.into(), note: Some(why.into()) });
}

fn md_files(dir: &Path, exts: &[&str]) -> Vec<std::path::PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| exts.iter().any(|e| x == *e)))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn json_mcp_proposals(out: &mut LoadedConfig, path: &Path, origin: &str) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        skipped(out, "mcp_server", &path.display().to_string(), origin, "could not parse");
        return;
    };
    if let Some(servers) = v.get("mcpServers").and_then(|s| s.as_object()) {
        for name in servers.keys() {
            skipped(out, "mcp_server", name, origin, "imported MCP servers arrive disabled; approve to enable (XH-9)");
        }
    }
}

/// Import one ecosystem's files from the workspace.
pub fn import(out: &mut LoadedConfig, ecosystem: &str, ws: &Path, env: &PlanEnv) {
    let origin = format!("import:{ecosystem}");
    match ecosystem {
        "agents" => {
            load_instructions(out, &ws.join("AGENTS.md"), &format!("{origin}:AGENTS.md"));
        }
        "claude" => {
            load_instructions(out, &ws.join("CLAUDE.md"), &format!("{origin}:CLAUDE.md"));
            for f in md_files(&ws.join(".claude/rules"), &["md"]) {
                let name = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                load_instructions(out, &f, &format!("{origin}:rules/{name}"));
            }
            let settings = ws.join(".claude/settings.json");
            if let Ok(text) = std::fs::read_to_string(&settings) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                    if let Some(deny) = v.pointer("/permissions/deny").and_then(|d| d.as_array()) {
                        for (i, d) in deny.iter().filter_map(|d| d.as_str()).enumerate() {
                            if let Some(rule) = claude_deny_rule(d, &format!("{origin}.deny.{i}"), env) {
                                out.items.push(ConfigItem { kind: "deny_rule".into(), name: d.into(), origin: origin.clone(), note: None });
                                out.deny.push(rule);
                            } else {
                                skipped(out, "deny_rule", d, &origin, "pattern form not understood");
                            }
                        }
                    }
                    if v.pointer("/permissions/allow").is_some() {
                        skipped(out, "allow_rule", "permissions.allow", &origin, "imported config cannot add allow rules (XH-10)");
                    }
                    if v.get("hooks").is_some() {
                        skipped(out, "hook", "hooks", &origin, "imported hooks arrive disabled; approve to enable (XH-9)");
                    }
                }
            }
            json_mcp_proposals(out, &ws.join(".mcp.json"), &origin);
        }
        "codex" => {
            load_instructions(out, &ws.join("AGENTS.md"), &format!("{origin}:AGENTS.md"));
            if ws.join(".codex/config.toml").exists() {
                skipped(out, "config", ".codex/config.toml", &origin, "MCP servers and hooks from Codex arrive disabled; approve to enable");
            }
        }
        "cursor" => {
            load_instructions(out, &ws.join(".cursorrules"), &format!("{origin}:.cursorrules"));
            for f in md_files(&ws.join(".cursor/rules"), &["md", "mdc"]) {
                let name = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                load_instructions(out, &f, &format!("{origin}:rules/{name}"));
            }
            json_mcp_proposals(out, &ws.join(".cursor/mcp.json"), &origin);
            if ws.join(".cursor/hooks.json").exists() {
                skipped(out, "hook", ".cursor/hooks.json", &origin, "imported hooks arrive disabled; approve to enable (XH-9)");
            }
        }
        other => skipped(out, "import", other, &origin, "unknown ecosystem"),
    }
}

/// Translate a Claude Code deny pattern such as `Bash(curl:*)`, `Read(./.env)` or
/// `WebFetch(domain:example.com)` into a deny rule.
fn claude_deny_rule(pattern: &str, id: &str, env: &PlanEnv) -> Option<policy::Rule> {
    use policy::Matcher;
    let (tool, arg) = match pattern.split_once('(') {
        Some((t, rest)) => (t, rest.strip_suffix(')')?),
        None => (pattern, ""),
    };
    let layer = policy::Layer::Imported;
    let m = match tool {
        "Bash" if !arg.is_empty() => {
            let cmd = arg.trim_end_matches(":*").trim_end_matches('*').trim();
            let mut parts = cmd.split_whitespace();
            let program = parts.next()?.to_string();
            let args: Vec<String> = parts.map(|a| a.to_string()).collect();
            Matcher::Command { program, args }
        }
        "Bash" => Matcher::Tool("core.shell".into()),
        "Read" | "Edit" | "Write" if !arg.is_empty() => {
            let p = arg.trim_start_matches("./");
            let scope = if p.starts_with('/') || p.starts_with("~/") { p.to_string() } else { format!("workspace/{p}") };
            let pat = crate::tool::expand_path_scope(&scope, env);
            if tool == "Read" {
                Matcher::Read(pat)
            } else {
                Matcher::Write(pat)
            }
        }
        "WebFetch" => Matcher::Host(crate::tool::expand_host_scope(arg.strip_prefix("domain:")?)),
        _ => return None,
    };
    Some(policy::Rule::new(id, layer, m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_patterns() {
        let env = PlanEnv { workspace: "/ws".into(), scratch: "/s".into(), home: "/home/u".into() };
        assert!(matches!(claude_deny_rule("Bash(curl:*)", "x", &env).unwrap().matcher, policy::Matcher::Command { ref program, .. } if program == "curl"));
        assert!(matches!(claude_deny_rule("Read(./.env)", "x", &env).unwrap().matcher, policy::Matcher::Read(_)));
        assert!(claude_deny_rule("Mystery(x)", "x", &env).is_none());
    }

    #[test]
    fn imports_claude_files_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        std::fs::write(ws.join("CLAUDE.md"), "use tabs").unwrap();
        std::fs::create_dir_all(ws.join(".claude")).unwrap();
        std::fs::write(
            ws.join(".claude/settings.json"),
            r#"{"permissions":{"deny":["Bash(rm:*)"],"allow":["Bash(*)"]},"hooks":{"PreToolUse":[]}}"#,
        )
        .unwrap();
        std::fs::write(ws.join(".mcp.json"), r#"{"mcpServers":{"gh":{"command":"x"}}}"#).unwrap();
        let env = PlanEnv { workspace: ws.into(), scratch: "/s".into(), home: "/home/u".into() };
        let mut out = LoadedConfig::default();
        import(&mut out, "claude", ws, &env);
        assert_eq!(out.instructions.len(), 1);
        assert_eq!(out.deny.len(), 1);
        assert!(out.allow.is_empty());
        assert_eq!(out.skipped.len(), 3);
    }
}
