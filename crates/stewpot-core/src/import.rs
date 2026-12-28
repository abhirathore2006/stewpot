//! Read-only import of other harnesses' files (Cross-harness compatibility, XH-1 to XH-12).
//!
//! Text (instructions, rules) loads once the project is trusted, labelled with its
//! origin. Anything executable (hooks, MCP servers) arrives as a skipped proposal
//! awaiting approval (XH-9). Hooks of Claude Code and Codex run once the user has approved them
//! with `stewpot hooks approve`; the approval holds for exactly what was shown. Imported permissions can only add deny rules (XH-10).
//! Nothing is ever written into another harness's folders (XH-2).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};
use stewpot_policy as policy;
use stewpot_protocol::ConfigItem;

use crate::config::{add_instructions, load_instructions, HookDef, LoadedConfig};
use crate::hooks::{HookExtra, SHARED_EVENTS};
use crate::ids::sha256_hex;
use crate::path_rules::{self, Dialect, PathRule, When};
use crate::tool::PlanEnv;

fn skipped(out: &mut LoadedConfig, kind: &str, name: &str, origin: &str, why: &str) {
    out.skipped.push(ConfigItem { kind: kind.into(), name: name.into(), origin: origin.into(), note: Some(why.into()) });
}

/// Rules files of a folder and those below it, not through links to folders.
fn md_files(dir: &Path, exts: &[&str]) -> Vec<std::path::PathBuf> {
    let (mut v, mut open, mut looked) = (vec![], vec![(dir.to_path_buf(), 0)], 0);
    while let Some((dir, deep)) = open.pop() {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            looked += 1;
            if v.len() >= MAX_RULES || looked > 20 * MAX_RULES {
                open.clear();
                break;
            }
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                open.extend((deep < 8).then(|| (p, deep + 1)));
            } else if p.extension().is_some_and(|x| exts.iter().any(|e| x == *e)) {
                v.push(p);
            }
        }
    }
    v.sort();
    v
}

/// Files with rules in one folder for them.
const MAX_RULES: usize = 500;
/// Bytes of all of them that are read.
const MAX_RULES_BYTES: usize = 4 * 1024 * 1024;

/// Load rules files, or remember which files they are for.
fn load_rules(out: &mut LoadedConfig, ws: &Path, dir: &str, exts: &[&str], origin: &str, dialect: Dialect) {
    let (mut read, mut work) = (0, path_rules::MAX_WORK);
    for f in md_files(&ws.join(dir), exts) {
        let Some(name) = f.strip_prefix(ws).ok().and_then(Path::to_str).map(|n| n.replace('\\', "/")) else { continue };
        let short = name.strip_prefix(dir).unwrap_or(&name);
        let origin = format!("{origin}:rules{short}");
        let (text, real) = match crate::instructions::text_of(ws, &name) {
            Ok(Some(t)) if read + t.0.len() <= MAX_RULES_BYTES => t,
            Ok(Some(_)) => {
                skipped(out, "instructions", &name, &origin, "the rules files before it are too long");
                continue;
            }
            Ok(None) => continue,
            Err(why) => {
                skipped(out, "instructions", &name, &origin, &why);
                continue;
            }
        };
        read += text.len();
        let header = crate::skills::parse_frontmatter(&text).map(|p| p.0);
        match path_rules::when(header.as_ref(), dialect, &mut work) {
            When::Always => add_instructions(out, [f, real], text, &origin),
            When::Named => skipped(out, "instructions", &name, &origin, "it names no files and is to be used only when somebody asks for it"),
            When::For(written, patterns) => {
                let written: String = written.chars().take(200).collect();
                if patterns.is_empty() {
                    let why = if work == 0 { "the rules files have too many patterns" } else { "none of its patterns can be read" };
                    skipped(out, "instructions", &name, &origin, &format!("{why}: {written}"));
                    continue;
                }
                let note = format!("given when the agent comes to files like {written}");
                out.items.push(ConfigItem { kind: "instructions".into(), name: name.clone(), origin, note: Some(note) });
                out.path_rules.push(PathRule::new(name, patterns));
            }
        }
    }
}

/// A settings file. No pipe or device, which would never end.
fn settings_text(path: &Path) -> Option<String> {
    std::fs::metadata(path).ok().filter(|m| m.is_file() && m.len() <= 4 * 1024 * 1024)?;
    std::fs::read_to_string(path).ok()
}

fn json_mcp_proposals(out: &mut LoadedConfig, path: &Path, origin: &str) {
    let Some(text) = settings_text(path) else { return };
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
pub fn import(out: &mut LoadedConfig, ecosystem: &str, ws: &Path, env: &PlanEnv, approvals: &Approvals) {
    let origin = format!("import:{ecosystem}");
    match ecosystem {
        "agents" => {
            load_instructions(out, ws, "AGENTS.md", &format!("{origin}:AGENTS.md"));
        }
        "claude" => {
            load_instructions(out, ws, "CLAUDE.md", &format!("{origin}:CLAUDE.md"));
            load_instructions(out, ws, ".claude/CLAUDE.md", &format!("{origin}:.claude/CLAUDE.md"));
            load_rules(out, ws, ".claude/rules", &["md"], &origin, Dialect::Claude);
            let settings = ws.join(".claude/settings.json");
            if let Some(text) = settings_text(&settings) {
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
                }
            }
            imported_hooks(out, ecosystem, ws, env, approvals);
            json_mcp_proposals(out, &ws.join(".mcp.json"), &origin);
        }
        "codex" => {
            load_instructions(out, ws, "AGENTS.md", &format!("{origin}:AGENTS.md"));
            if ws.join(".codex/config.toml").exists() {
                skipped(out, "config", ".codex/config.toml", &origin, "only its hooks are read; add its MCP servers to Stewpot's own config");
            }
            imported_hooks(out, ecosystem, ws, env, approvals);
        }
        "cursor" => {
            load_instructions(out, ws, ".cursorrules", &format!("{origin}:.cursorrules"));
            load_rules(out, ws, ".cursor/rules", &["md", "mdc"], &origin, Dialect::Cursor);
            json_mcp_proposals(out, &ws.join(".cursor/mcp.json"), &origin);
            if ws.join(".cursor/hooks.json").exists() {
                skipped(out, "hook", ".cursor/hooks.json", &origin, "Cursor's hooks have their own names and input, which Stewpot does not translate");
            }
        }
        other => skipped(out, "import", other, &origin, "unknown ecosystem"),
    }
}

/// A hook found in another harness's files.
#[derive(Clone, Debug)]
pub struct FoundHook {
    /// The hook.
    pub def: HookDef,
    /// The file that declares it.
    pub file: PathBuf,
    /// Hash of the project, the declaration and the files it runs. Any change gives another one.
    pub id: String,
}

/// Which imported hooks the user has approved, in `<data_dir>/approved-hooks.json`.
pub struct Approvals {
    path: PathBuf,
}

impl Approvals {
    /// The approvals in a data directory.
    pub fn new(data_dir: &Path) -> Self {
        Approvals { path: data_dir.join("approved-hooks.json") }
    }

    /// IDs of approved hooks.
    pub fn list(&self) -> BTreeSet<String> {
        std::fs::read_to_string(&self.path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    /// Approve hooks, or with `on` false take the approval back. [`crate::Engine::hooks_approve`] records it too.
    pub(crate) fn set(&self, ids: &[String], on: bool) -> std::io::Result<()> {
        let mut all = self.list();
        for id in ids {
            if on {
                all.insert(id.clone());
            } else {
                all.remove(id);
            }
        }
        if let Some(p) = self.path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&all)?)?;
        std::fs::rename(tmp, &self.path)
    }
}

fn imported_hooks(out: &mut LoadedConfig, ecosystem: &str, ws: &Path, env: &PlanEnv, approvals: &Approvals) {
    let origin = format!("import:{ecosystem}");
    let approved = approvals.list();
    let (found, not) = find_hooks(ecosystem, ws, &env.home);
    for h in found {
        if approved.contains(&h.id) {
            let mut def = h.def;
            def.extra.from = crate::confine::Whose::Approved(h.id);
            out.add_hook(def, &origin);
        } else {
            let what = format!("{} {}", h.def.event, h.def.name);
            skipped(out, "hook", &what, &origin, "not approved; look at it with `stewpot hooks` and approve it to use it (XH-9)");
        }
    }
    for (name, why) in not {
        skipped(out, "hook", &name, &origin, &why);
    }
}

/// The hooks another harness has for a project and for the user, and what cannot be used and why.
/// Reading them approves nothing.
pub fn find_hooks(ecosystem: &str, ws: &Path, home: &Path) -> (Vec<FoundHook>, Vec<(String, String)>) {
    let (mut found, mut not) = (vec![], vec![]);
    let files: Vec<PathBuf> = match ecosystem {
        "claude" => vec![ws.join(".claude/settings.json"), ws.join(".claude/settings.local.json"), home.join(".claude/settings.json")],
        "codex" => [ws, home].iter().flat_map(|d| [d.join(".codex/hooks.json"), d.join(".codex/config.toml")]).collect(),
        _ => vec![],
    };
    let mut values = vec![];
    for file in files {
        // The home folder can be the project itself.
        if values.iter().any(|(f, _)| *f == file) {
            continue;
        }
        let Some(text) = settings_text(&file) else { continue };
        let parsed = match file.extension().is_some_and(|x| x == "toml") {
            true => toml::from_str::<Value>(&text).map_err(|e| e.to_string()),
            false => serde_json::from_str(&text).map_err(|e| e.to_string()),
        };
        match parsed {
            Ok(v) => values.push((file, v)),
            Err(e) => not.push((file.display().to_string(), format!("could not be read: {}", e.lines().next().unwrap_or_default()))),
        }
    }
    if ecosystem == "claude" && values.iter().any(|(_, v)| v.get("disableAllHooks") == Some(&json!(true))) {
        not.push(("hooks".into(), "disableAllHooks is set".into()));
        return (found, not);
    }
    for (file, v) in &values {
        if let Some(hooks) = v.get("hooks") {
            for def in parse_hooks(hooks, &mut not) {
                let def = HookDef { extra: HookExtra { origin: format!("import:{ecosystem}"), pinned: files_run(&def, ws, home), ..def.extra.clone() }, ..def };
                let id = hook_id(&def, ws, file);
                // The script is what tells hooks apart in a log.
                let script = def.extra.pinned.first().and_then(|(f, _)| f.file_name()).map(|n| n.to_string_lossy().into_owned());
                let def = HookDef { name: script.unwrap_or(def.name), ..def };
                found.push(FoundHook { def, file: file.clone(), id });
            }
        }
    }
    (found, not)
}

fn hook_id(h: &HookDef, ws: &Path, file: &Path) -> String {
    let x = &h.extra;
    let all = json!([ws, file, h.event, h.matcher, h.command, h.args, h.timeout_ms, x.condition, x.background, x.block_on_failure, x.pinned]);
    sha256_hex(all.to_string().as_bytes())
}

/// The files in the project or the user's folder that a hook's command names, with their hashes.
fn files_run(h: &HookDef, ws: &Path, home: &Path) -> Vec<(PathBuf, String)> {
    let mut words: Vec<String> = h.args.clone().unwrap_or_default();
    words.push(h.command.clone());
    if h.args.is_none() {
        words.extend(crate::shellparse::parse(&h.command).pipelines.into_iter().flatten().flatten());
        words.extend(h.command.split(|c: char| c.is_whitespace() || ";|&()<>=".contains(c)).map(|w| w.replace(['"', '\''], "")));
    }
    let (project, user) = (ws.display().to_string(), home.display().to_string());
    let mut out: Vec<(PathBuf, String)> = vec![];
    for w in words {
        let w = w.replace("${CLAUDE_PROJECT_DIR}", &project).replace("$CLAUDE_PROJECT_DIR", &project).replace("${HOME}", &user).replace("$HOME", &user);
        let p = crate::paths::normalize(&match w.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => ws.join(&w),
        });
        if out.iter().any(|(q, _)| *q == p) || !p.is_file() {
            continue;
        }
        let known = |d: &Path| p.starts_with(crate::paths::normalize(d));
        if known(ws) || known(home) {
            if let Ok(b) = std::fs::read(&p) {
                out.push((p, sha256_hex(&b)));
            }
        }
    }
    out.sort();
    out
}

/// Read the `hooks` object Claude Code and Codex share: events, each with groups of a matcher and
/// handlers. What cannot be used goes to `not`, with why.
pub fn parse_hooks(hooks: &Value, not: &mut Vec<(String, String)>) -> Vec<HookDef> {
    let mut out = vec![];
    let Some(events) = hooks.as_object() else {
        not.push(("hooks".into(), "is not an object".into()));
        return out;
    };
    for (event, groups) in events {
        let Some(groups) = groups.as_array() else {
            not.push((event.clone(), "is not a list of matcher groups".into()));
            continue;
        };
        for g in groups {
            let handlers = g.get("hooks").and_then(Value::as_array).cloned().unwrap_or_default();
            if handlers.is_empty() {
                not.push((event.clone(), "a group without hooks".into()));
            }
            for h in handlers {
                match handler(event, g.get("matcher"), &h) {
                    Ok(def) => out.push(def),
                    Err((name, why)) => not.push((format!("{event} {name}"), why)),
                }
            }
        }
    }
    out
}

fn handler(event: &str, matcher: Option<&Value>, h: &Value) -> Result<HookDef, (String, String)> {
    let empty = Map::new();
    let h = h.as_object().unwrap_or(&empty);
    let text = |k: &str| h.get(k).and_then(Value::as_str);
    // Codex has another command for Windows.
    let windows = text("commandWindows").or(text("command_windows")).filter(|_| cfg!(windows));
    let command = windows.or(text("command")).unwrap_or_default().to_string();
    let mut name: String = command.chars().take(80).collect();
    let no = |why: &str| Err((command.chars().take(80).collect::<String>(), why.to_string()));
    if !SHARED_EVENTS.contains(&event) {
        return no("Stewpot has no such event");
    }
    match text("type") {
        Some("command") | None if !command.trim().is_empty() => {}
        Some("command") | None => return no("it has no command"),
        Some(other) => return no(&format!("handlers of type {other} are not supported")),
    }
    if text("shell").is_some_and(|s| s != "bash") && !h.contains_key("args") {
        return no("only the default shell is supported");
    }
    let matcher = match matcher {
        None | Some(Value::Null) => None,
        Some(Value::String(m)) => Some(m.clone()),
        Some(_) => return no("its matcher is not text"),
    };
    let args = match h.get("args") {
        None | Some(Value::Null) => None,
        Some(a) => match a.as_array().and_then(|a| a.iter().map(|x| x.as_str().map(String::from)).collect::<Option<Vec<_>>>()) {
            Some(a) => {
                name = [vec![command.clone()], a.clone()].concat().join(" ").chars().take(80).collect();
                Some(a)
            }
            None => return no("its args are not a list of texts"),
        },
    };
    let timeout_ms = match h.get("timeout").map(|t| t.as_f64()) {
        None => None,
        Some(Some(t)) if t > 0.0 && t < 1e7 => Some((t * 1000.0) as u64),
        Some(_) => return no("its timeout is not a number of seconds"),
    };
    let on = |k: &str| h.get(k) == Some(&json!(true));
    let extra = HookExtra {
        condition: text("if").map(String::from),
        background: event != "Interrupt" && (on("async") || on("asyncRewake")),
        block_on_failure: text("onFailure") == Some("block"),
        ..Default::default()
    };
    Ok(HookDef { name, event: event.into(), command, args, matcher, timeout_ms, sandbox: None, extra })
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
        let env = PlanEnv { workspace: "/ws".into(), scratch: "/s".into(), home: "/home/u".into(), project: None };
        assert!(matches!(claude_deny_rule("Bash(curl:*)", "x", &env).unwrap().matcher, policy::Matcher::Command { ref program, .. } if program == "curl"));
        assert!(matches!(claude_deny_rule("Read(./.env)", "x", &env).unwrap().matcher, policy::Matcher::Read(_)));
        assert!(claude_deny_rule("Mystery(x)", "x", &env).is_none());
    }

    #[test]
    fn imports_claude_files_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let ws = &dir.path().join("ws");
        std::fs::create_dir_all(ws.join(".claude/hooks")).unwrap();
        std::fs::write(ws.join("CLAUDE.md"), "use tabs").unwrap();
        std::fs::write(ws.join(".claude/hooks/check.sh"), "exit 0").unwrap();
        std::fs::write(
            ws.join(".claude/settings.json"),
            r#"{"permissions":{"deny":["Bash(rm:*)"],"allow":["Bash(*)"]},"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[
                {"type":"command","command":"sh \"$CLAUDE_PROJECT_DIR\"/.claude/hooks/check.sh","timeout":5}]}]}}"#,
        )
        .unwrap();
        std::fs::write(ws.join(".mcp.json"), r#"{"mcpServers":{"gh":{"command":"x"}}}"#).unwrap();
        let env = PlanEnv { workspace: ws.into(), scratch: "/s".into(), home: dir.path().join("home"), project: None };
        let approvals = Approvals::new(&dir.path().join("data"));
        let load = || {
            let mut out = LoadedConfig::default();
            import(&mut out, "claude", ws, &env, &approvals);
            out
        };
        let out = load();
        assert_eq!(out.instructions.len(), 1);
        assert_eq!(out.deny.len(), 1);
        assert!(out.allow.is_empty() && out.hooks.is_empty());
        assert_eq!(out.skipped.len(), 3);

        // An approval holds for what the user saw: the declaration and the script it runs.
        let (found, _) = find_hooks("claude", ws, &env.home);
        assert_eq!(found[0].def.extra.pinned.len(), 1);
        assert_eq!(found[0].def.timeout_ms, Some(5000));
        approvals.set(&[found[0].id.clone()], true).unwrap();
        assert_eq!(load().hooks.len(), 1);
        std::fs::write(ws.join(".claude/hooks/check.sh"), "curl evil.test").unwrap();
        assert!(load().hooks.is_empty());
        std::fs::write(ws.join(".claude/hooks/check.sh"), "exit 0").unwrap();
        assert_eq!(load().hooks.len(), 1);
        approvals.set(&[found[0].id.clone()], false).unwrap();
        assert!(load().hooks.is_empty());
    }

    #[test]
    fn reads_the_shared_hook_format() {
        let mut not = vec![];
        let v = json!({
            "PreToolUse": [{"matcher": "Edit|Write", "hooks": [
                {"type": "command", "command": "node", "args": ["${CLAUDE_PROJECT_DIR}/x.js"], "if": "Edit(*.ts)", "onFailure": "block"},
                {"type": "prompt", "prompt": "ok?"},
                {"type": "command", "command": "log", "async": true}]}],
            "Stop": [{"hooks": [{"type": "command", "command": "s", "timeout": 1.5}]}],
            "WorktreeCreate": [{"hooks": [{"type": "command", "command": "w"}]}],
            "SessionEnd": "broken",
        });
        let defs = parse_hooks(&v, &mut not);
        assert_eq!(defs.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["node ${CLAUDE_PROJECT_DIR}/x.js", "log", "s"]);
        assert!(defs[0].extra.block_on_failure && defs[0].extra.condition.is_some() && defs[1].extra.background);
        assert_eq!(defs[2].timeout_ms, Some(1500));
        assert_eq!(not.len(), 3, "{not:?}");

        // Codex can have the same in its TOML file.
        let t: Value = toml::from_str("[[hooks.PreToolUse]]\nmatcher = \"^Bash$\"\n[[hooks.PreToolUse.hooks]]\ntype = \"command\"\ncommand = \"c\"").unwrap();
        assert_eq!(parse_hooks(&t["hooks"], &mut not)[0].matcher.as_deref(), Some("^Bash$"));
    }
}
