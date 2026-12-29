//! Declarative command tools (Ways to define a tool: declarative command template;
//! `ToolKind::Command`).
//!
//! A `[tools.<name>]` table wraps a CLI as a tool:
//!
//! ```toml
//! [tools.todo]
//! description = "Find TODO comments"
//! command = ["rg", "-n", "--", "TODO{suffix}", "{path}"]
//! input_schema = { type = "object", properties = { suffix = { type = "string" }, path = { type = "string" } }, required = ["path"], additionalProperties = false }
//! paths = { path = "read" }
//! [tools.todo.capabilities]
//! fs_read = ["workspace"]
//! effect = "read_only"
//! ```
//!
//! The command is an argv array, never a shell string. `{field}` placeholders take
//! values from the input after it has been validated against the schema: a
//! placeholder that is a whole argument becomes one argument (an array becomes
//! several, a missing value drops the argument); an embedded placeholder is
//! substituted inside the argument (a missing value drops the argument). `{{` and
//! `}}` are literal braces. The program itself cannot be a placeholder, and a
//! whole-argument string value may not start with `-` unless `allow_dash_values`
//! is set, so input cannot smuggle in options. Fields listed in `paths` are
//! resolved and checked by the policy pipeline as reads or writes. Every call runs
//! through [`ToolContext::run`], so the deny list, the mode, the capability check
//! and the sandbox all apply. With `fs_read`, the program can open nothing else but
//! itself and the files of the system (SBX-4); without it, what the commands of the
//! agent can.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use stewpot_protocol::{CapabilityDecl, ConfigItem, Effect, ExecDecl, ToolKind, ToolRole, ToolSpec};

use crate::config::LoadedConfig;
use crate::sandbox::CommandSpec;
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// Default timeout for a command tool.
pub const DEFAULT_TIMEOUT_MS: u64 = 60_000;
/// Default output cap for a command tool.
pub const DEFAULT_MAX_OUTPUT: u64 = 64 * 1024;

pub(crate) fn default_schema() -> Value {
    serde_json::json!({"type": "object", "properties": {}, "additionalProperties": false})
}

/// Capabilities as written for a command tool. Process execution is implied and
/// limited to the command's program.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandCaps {
    /// Path scopes it may read.
    #[serde(default)]
    pub fs_read: Vec<String>,
    /// Path scopes it may write.
    #[serde(default)]
    pub fs_write: Vec<String>,
    /// Hosts it may contact.
    #[serde(default)]
    pub network: Vec<String>,
    /// Most severe effect. Default `mutating`.
    #[serde(default)]
    pub effect: Option<Effect>,
    /// Safe to retry.
    #[serde(default)]
    pub idempotent: bool,
    /// Safe to run alongside other calls.
    #[serde(default)]
    pub parallel: bool,
}

/// A `[tools.<name>]` table.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandToolToml {
    /// Description shown to the model.
    pub description: String,
    /// The argv template.
    pub command: Vec<String>,
    /// JSON Schema for the input. Default: an object with no properties.
    #[serde(default = "default_schema")]
    pub input_schema: Value,
    /// Input fields that are paths, mapped to `read` or `write`.
    #[serde(default)]
    pub paths: BTreeMap<String, String>,
    /// Capabilities.
    #[serde(default)]
    pub capabilities: CommandCaps,
    /// A role to claim, replacing the built-in for it (TOOL-3).
    #[serde(default)]
    pub role: Option<ToolRole>,
    /// Working directory as a path scope: `workspace` (default), `workspace/<dir>` or `scratch`.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Timeout in milliseconds.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Output cap in bytes.
    #[serde(default)]
    pub max_output: Option<u64>,
    /// Let whole-argument string values start with `-`.
    #[serde(default)]
    pub allow_dash_values: bool,
}

/// A command tool definition with its resolved name and origin.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandToolDef {
    /// Full tool name, such as `cmd.todo` or `plugin.kit.todo`.
    pub name: String,
    /// Where it was defined: `user`, `project`, `plugin:<name>`, …
    pub origin: String,
    /// The definition.
    pub def: CommandToolToml,
    /// What it says itself that it may use, from a plugin that does.
    pub part: Option<crate::confine::Part>,
    /// The files of the plugin it is from, as approved.
    pub seal: Option<std::sync::Arc<crate::plugins::Seal>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Seg {
    Lit(String),
    Var(String),
}

fn parse_arg(arg: &str) -> Result<Vec<Seg>, String> {
    let mut segs = vec![];
    let mut lit = String::new();
    let mut chars = arg.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                lit.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                lit.push('}');
            }
            '{' => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(ch) if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' => name.push(ch),
                        Some(ch) => return Err(format!("invalid character {ch:?} in placeholder in {arg:?}")),
                        None => return Err(format!("unclosed placeholder in {arg:?}")),
                    }
                }
                if name.is_empty() {
                    return Err(format!("empty placeholder in {arg:?}"));
                }
                if !lit.is_empty() {
                    segs.push(Seg::Lit(std::mem::take(&mut lit)));
                }
                segs.push(Seg::Var(name));
            }
            '}' => return Err(format!("unmatched }} in {arg:?}; write }}}} for a literal brace")),
            c => lit.push(c),
        }
    }
    if !lit.is_empty() || segs.is_empty() {
        segs.push(Seg::Lit(lit));
    }
    Ok(segs)
}

fn valid_tool_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= 64 && k.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// Check a definition: name, template, schema and path fields.
pub fn validate(key: &str, def: &CommandToolToml) -> Result<(), String> {
    if !valid_tool_key(key) {
        return Err("tool names use lowercase letters, digits, - and _".into());
    }
    if def.description.trim().is_empty() {
        return Err("description is required".into());
    }
    let Some(program) = def.command.first() else { return Err("command is empty".into()) };
    if program.is_empty() || program.contains('{') || program.contains('}') {
        return Err("the program (first element of command) must be a literal".into());
    }
    if def.input_schema.get("type").and_then(|t| t.as_str()) != Some("object") {
        return Err("input_schema must be an object schema".into());
    }
    crate::tool::compile_schema(&def.input_schema).map_err(|e| format!("input_schema is invalid: {e}"))?;
    let props = def.input_schema.get("properties").and_then(|p| p.as_object());
    let has = |n: &str| props.is_some_and(|p| p.contains_key(n));
    for arg in &def.command[1..] {
        for seg in parse_arg(arg)? {
            if let Seg::Var(n) = seg {
                if !has(&n) {
                    return Err(format!("placeholder {{{n}}} is not a property of input_schema"));
                }
            }
        }
    }
    for (field, access) in &def.paths {
        if !has(field) {
            return Err(format!("paths.{field} is not a property of input_schema"));
        }
        match access.as_str() {
            "read" if def.capabilities.fs_read.is_empty() && def.capabilities.fs_write.is_empty() => {
                return Err(format!("paths.{field} is read but capabilities.fs_read is empty"))
            }
            "write" if def.capabilities.fs_write.is_empty() => {
                return Err(format!("paths.{field} is write but capabilities.fs_write is empty"))
            }
            "read" | "write" => {}
            other => return Err(format!("paths.{field} must be read or write, not {other:?}")),
        }
    }
    if let Some(cwd) = &def.cwd {
        if !(cwd == "workspace" || cwd == "scratch" || cwd.starts_with("workspace/") || cwd.starts_with("scratch/")) || cwd.contains("..") {
            return Err("cwd must be workspace, scratch or a folder under them".into());
        }
    }
    Ok(())
}

fn within_workspace_or_scratch(scope: &str) -> bool {
    (scope == "workspace" || scope == "scratch" || scope.starts_with("workspace/") || scope.starts_with("scratch/")) && !scope.contains("..")
}

/// Add command tools from one config layer. Weak layers (project) may not widen
/// the sandbox: their tools may write only inside the workspace or scratchpad and
/// may contact only hosts already on the user's allowlist.
pub fn collect(out: &mut LoadedConfig, tools: BTreeMap<String, CommandToolToml>, origin: &str, weak: bool) {
    for (key, def) in tools {
        let name = format!("cmd.{key}");
        if let Err(e) = validate(&key, &def) {
            out.skipped.push(ConfigItem { kind: "tool".into(), name, origin: origin.into(), note: Some(e) });
            continue;
        }
        if weak {
            if let Some(s) = def.capabilities.fs_write.iter().find(|s| !within_workspace_or_scratch(s)) {
                let note = format!("project config cannot widen the sandbox: fs_write scope {s}");
                out.skipped.push(ConfigItem { kind: "tool".into(), name, origin: origin.into(), note: Some(note) });
                continue;
            }
            let any = out.network.iter().any(|h| h == "*");
            if let Some(h) = def.capabilities.network.iter().find(|h| !any && !crate::plugins::host_within(h, &out.network)) {
                let note = format!("project config cannot widen the sandbox: host {h} is not on the user's allowlist");
                out.skipped.push(ConfigItem { kind: "tool".into(), name, origin: origin.into(), note: Some(note) });
                continue;
            }
        }
        push(out, CommandToolDef { name, origin: origin.into(), def, part: None, seal: None });
    }
}

/// Add one validated definition, replacing an earlier one of the same name.
pub fn push(out: &mut LoadedConfig, d: CommandToolDef) {
    if let Some(i) = out.command_tools.iter().position(|x| x.name == d.name) {
        let prev = out.command_tools.remove(i);
        out.skipped.push(ConfigItem {
            kind: "tool".into(),
            name: prev.name,
            origin: prev.origin,
            note: Some(format!("replaced by the definition from {}", d.origin)),
        });
    }
    out.items.push(ConfigItem { kind: "tool".into(), name: d.name.clone(), origin: d.origin.clone(), note: Some("command".into()) });
    out.command_tools.push(d);
}

/// A declarative command tool.
pub struct CommandTool {
    name: String,
    def: CommandToolToml,
    template: Vec<Vec<Seg>>,
    seal: Option<std::sync::Arc<crate::plugins::Seal>>,
    /// It starts in a folder of its own, and not in the project.
    own_place: bool,
    /// The user or the administrator wrote it.
    mine: bool,
    /// The project did.
    projects: bool,
}

impl CommandTool {
    /// Build from a definition, validating it again.
    pub fn new(d: &CommandToolDef) -> Result<Self, String> {
        let key = d.name.rsplit('.').next().unwrap_or_default();
        validate(key, &d.def)?;
        let template = d.def.command[1..].iter().map(|a| parse_arg(a)).collect::<Result<Vec<_>, _>>()?;
        Ok(CommandTool { name: d.name.clone(), def: d.def.clone(), template, seal: d.seal.clone(), own_place: d.part.is_some(), mine: matches!(d.origin.as_str(), "user" | "system"), projects: d.origin == "project" })
    }

    fn scalar(v: &Value) -> Option<String> {
        match v {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(b.to_string()),
            _ => None,
        }
    }

    /// The argv for an input.
    pub fn argv(&self, input: &Value) -> Result<Vec<String>, ToolError> {
        let mut argv = vec![self.def.command[0].clone()];
        let get = |n: &str| input.get(n).filter(|v| !v.is_null());
        let check = |s: &str, whole: bool| -> Result<(), ToolError> {
            if s.contains('\0') {
                return Err(ToolError::InvalidInput("values may not contain NUL".into()));
            }
            if whole && s.starts_with('-') && !self.def.allow_dash_values {
                return Err(ToolError::InvalidInput(format!("value {s:?} may not start with '-'")));
            }
            Ok(())
        };
        'args: for segs in &self.template {
            if let [Seg::Var(n)] = segs.as_slice() {
                match get(n) {
                    None => {}
                    Some(Value::Array(items)) => {
                        for it in items {
                            let s = Self::scalar(it).ok_or_else(|| ToolError::InvalidInput(format!("{n}: array items must be scalars")))?;
                            check(&s, it.is_string())?;
                            argv.push(s);
                        }
                    }
                    Some(v) => {
                        let s = Self::scalar(v).ok_or_else(|| ToolError::InvalidInput(format!("{n} must be a scalar or an array")))?;
                        check(&s, v.is_string())?;
                        argv.push(s);
                    }
                }
                continue;
            }
            let mut arg = String::new();
            for seg in segs {
                match seg {
                    Seg::Lit(l) => arg.push_str(l),
                    Seg::Var(n) => {
                        let Some(v) = get(n) else { continue 'args };
                        let s = Self::scalar(v).ok_or_else(|| ToolError::InvalidInput(format!("{n} must be a scalar here")))?;
                        check(&s, false)?;
                        arg.push_str(&s);
                    }
                }
            }
            argv.push(arg);
        }
        Ok(argv)
    }

    /// The input with its paths written out, for a program that does not start in the project: it has to open
    /// what was asked about.
    fn with_paths<'a>(&self, input: &'a Value, env: &PlanEnv) -> Result<std::borrow::Cow<'a, Value>, ToolError> {
        if !self.own_place {
            return Ok(std::borrow::Cow::Borrowed(input));
        }
        let mut input = input.clone();
        for field in self.def.paths.keys() {
            let values = match input.get_mut(field) {
                Some(Value::Array(a)) => a.iter_mut().collect(),
                Some(v) => vec![v],
                None => vec![],
            };
            for v in values {
                let Value::String(s) = v else { continue };
                // Written out it would no longer look like an option such as `-rf`.
                if s.starts_with('-') && !self.def.allow_dash_values {
                    return Err(ToolError::InvalidInput(format!("{field}: {s:?} starts with a dash; write ./{s} for a file of that name")));
                }
                *s = env.resolve(s).display().to_string();
            }
        }
        Ok(std::borrow::Cow::Owned(input))
    }

    fn cwd(&self, env: &PlanEnv) -> std::path::PathBuf {
        match self.def.cwd.as_deref() {
            None | Some("workspace") => env.workspace.clone(),
            Some("scratch") => env.scratch.clone(),
            Some(s) => match s.strip_prefix("workspace/") {
                Some(rest) => crate::paths::normalize(&env.workspace.join(rest)),
                None => crate::paths::normalize(&env.scratch.join(s.trim_start_matches("scratch/"))),
            },
        }
    }
}

#[async_trait]
impl Tool for CommandTool {
    fn spec(&self) -> ToolSpec {
        let c = &self.def.capabilities;
        ToolSpec {
            name: self.name.clone(),
            description: self.def.description.clone(),
            input_schema: self.def.input_schema.clone(),
            output_schema: None,
            capabilities: CapabilityDecl {
                fs_read: c.fs_read.clone(),
                fs_write: c.fs_write.clone(),
                network: c.network.clone(),
                exec: ExecDecl { allowed: true, binaries: vec![self.def.command[0].clone()] },
                effect: c.effect.unwrap_or(Effect::Mutating),
                idempotent: c.idempotent,
                parallel: c.parallel,
                long_running: false,
                secrets: vec![],
                timeout_ms: Some(self.def.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS)),
                max_output: Some(self.def.max_output.unwrap_or(DEFAULT_MAX_OUTPUT)),
            },
            role: self.def.role,
            kind: ToolKind::Command,
        }
    }

    fn plan(&self, input: &Value, env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let input = self.with_paths(input, env)?;
        let input = &*input;
        let argv = self.argv(input)?;
        let mut plan = CallPlan { effect: Some(self.def.capabilities.effect.unwrap_or(Effect::Mutating)), ..Default::default() };
        for (field, access) in &self.def.paths {
            let vals: Vec<&str> = match input.get(field) {
                Some(Value::String(s)) => vec![s.as_str()],
                Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str()).collect(),
                _ => vec![],
            };
            for v in vals {
                let p = env.resolve(v);
                if access == "write" {
                    plan.writes.push(p);
                } else {
                    plan.reads.push(p);
                }
            }
        }
        let shown: Vec<String> = argv
            .iter()
            .map(|a| if a.is_empty() || a.chars().any(|c| c.is_whitespace() || "'\"\\$`;|&<>*?".contains(c)) { format!("'{}'", a.replace('\'', "'\\''")) } else { a.clone() })
            .collect();
        plan.summary = format!("{}: $ {}", self.name, shown.join(" ").chars().take(160).collect::<String>());
        plan.pipelines = vec![vec![argv]];
        Ok(plan)
    }

    async fn run(&self, input: Value, mut ctx: ToolContext) -> Result<ToolResult, ToolError> {
        if let Some(s) = &self.seal {
            s.check().map_err(ToolError::Denied)?;
        }
        let mut argv = self.argv(&*self.with_paths(&input, &ctx.env)?)?;
        let program = argv.remove(0);
        let cwd = self.cwd(&ctx.env);
        // One of a plugin that says itself what it may use has a sandbox of its own.
        if !self.own_place {
            let caps = &self.def.capabilities;
            let written = crate::confine::writes(&ctx.env, &ctx.opened, &caps.fs_write).map_err(ToolError::Failed)?;
            crate::confine::settle(&mut ctx.profile.write_roots, &written, &ctx.env.scratchpads()).map_err(ToolError::Failed)?;
            ctx.profile.fixed = written.iter().map(|w| w.1.clone()).collect();
            let made = crate::confine::Made { command: &self.def.command, mine: self.mine, projects: self.projects, cwd: &cwd };
            if !caps.fs_read.is_empty() {
                if let Some((open, fixed)) = crate::confine::reads(&ctx.env, &ctx.opened, &self.spec().capabilities, &written, &made).map_err(ToolError::Failed)? {
                    ctx.profile.read_roots = open;
                    ctx.profile.fixed.extend(fixed);
                }
            }
        }
        let closed = !ctx.profile.read_roots.is_empty() && ctx.sandbox.is_enforcing();
        let spec = CommandSpec { program, args: argv, cwd, env: Default::default(), stdin: None, after_kill: None };
        let out = ctx.run(spec).await?;
        if out.timed_out {
            return Err(ToolError::Timeout);
        }
        if out.cancelled {
            return Err(ToolError::Cancelled);
        }
        let mut text = out.output.clone();
        if out.truncated {
            text.push_str(&format!("\n… output truncated ({} bytes total)", out.total_bytes));
        }
        let code = out.status.map(|c| c.to_string()).unwrap_or_else(|| "killed".into());
        let body = if text.trim().is_empty() { "(no output)".to_string() } else { text };
        if let Some(over) = out.over {
            return Ok(ToolResult::error(format!("{body}\n[{over}]")));
        }
        // What it reads besides the declared files is mostly its own settings, and its message does not say why it cannot.
        let why = match closed && out.status != Some(0) && ["not permitted", "ermission denied", "No such file"].iter().any(|m| body.contains(m)) {
            true => "\n[Stewpot: this tool can only read what its fs_read names, its own program and the files of the system]",
            false => "",
        };
        Ok(ToolResult { output: format!("{body}\n[exit {code}]{why}"), is_error: out.status != Some(0), ..Default::default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn def(command: &[&str], props: Value) -> CommandToolToml {
        CommandToolToml {
            description: "d".into(),
            command: command.iter().map(|s| s.to_string()).collect(),
            input_schema: json!({"type": "object", "properties": props}),
            paths: BTreeMap::new(),
            capabilities: CommandCaps { fs_read: vec!["workspace".into()], ..Default::default() },
            role: None,
            cwd: None,
            timeout_ms: None,
            max_output: None,
            allow_dash_values: false,
        }
    }

    fn tool(d: CommandToolToml) -> CommandTool {
        CommandTool::new(&CommandToolDef { name: "cmd.t".into(), origin: "user".into(), def: d, part: None, seal: None }).unwrap()
    }

    #[test]
    fn templates_expand_without_a_shell() {
        let t = tool(def(
            &["rg", "-n", "{pattern}", "--glob={glob}", "{files}", "{{lit}}"],
            json!({"pattern": {"type": "string"}, "glob": {"type": "string"}, "files": {"type": "array"}}),
        ));
        let argv = t.argv(&json!({"pattern": "a; rm -rf / $(id)", "files": ["x", "y"]})).unwrap();
        assert_eq!(argv, vec!["rg", "-n", "a; rm -rf / $(id)", "x", "y", "{lit}"]);
        let argv = t.argv(&json!({"pattern": "p", "glob": "*.rs"})).unwrap();
        assert_eq!(argv, vec!["rg", "-n", "p", "--glob=*.rs", "{lit}"]);
        assert!(t.argv(&json!({"pattern": "--pre=sh"})).is_err(), "option injection is refused");
    }

    #[test]
    fn validation() {
        assert!(validate("t", &def(&["{x}"], json!({"x": {}}))).is_err());
        assert!(validate("t", &def(&["rg", "{missing}"], json!({}))).is_err());
        assert!(validate("t", &def(&["rg", "{unclosed"], json!({}))).is_err());
        assert!(validate("Bad Name", &def(&["rg"], json!({}))).is_err());
        let mut d = def(&["rg", "{p}"], json!({"p": {"type": "string"}}));
        d.paths.insert("p".into(), "write".into());
        assert!(validate("t", &d).is_err(), "write paths need fs_write");
        assert!(validate("t", &def(&["rg", "{p}"], json!({"p": {"type": "string"}}))).is_ok());
    }

    #[test]
    fn plan_resolves_paths_and_pipeline() {
        let mut d = def(&["cat", "{file}"], json!({"file": {"type": "string"}}));
        d.paths.insert("file".into(), "read".into());
        let t = tool(d);
        let env = PlanEnv { workspace: "/ws".into(), scratch: "/s".into(), shared: Default::default(), home: "/home/u".into(), project: None };
        let p = t.plan(&json!({"file": "src/main.rs"}), &env).unwrap();
        assert_eq!(p.pipelines, vec![vec![vec!["cat".to_string(), "src/main.rs".to_string()]]]);
        assert!(p.reads[0].ends_with("src/main.rs"));
        assert_eq!(p.effect, Some(Effect::Mutating));
    }

    #[test]
    fn weak_layers_cannot_widen() {
        let mut out = LoadedConfig::default();
        let mut d = def(&["rg"], json!({}));
        d.capabilities.fs_write = vec!["/".into()];
        let mut n = def(&["curl"], json!({}));
        n.capabilities.network = vec!["evil.test".into()];
        let ok = def(&["rg"], json!({}));
        collect(&mut out, BTreeMap::from([("a".into(), d), ("b".into(), n), ("c".into(), ok)]), "project", true);
        assert_eq!(out.command_tools.len(), 1);
        assert_eq!(out.skipped.len(), 2);
    }
}
