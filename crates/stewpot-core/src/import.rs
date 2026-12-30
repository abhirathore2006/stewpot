//! Read-only import of other harnesses' files (Cross-harness compatibility, XH-1 to XH-12).
//!
//! Text (instructions, rules) loads once the project is trusted, labelled with its
//! origin. Anything executable (hooks, MCP servers) arrives as a skipped proposal
//! awaiting approval (XH-9). Hooks run once the user has approved them with `stewpot hooks approve`, and
//! servers with `stewpot mcp approve`; the approval holds for exactly what was shown. Imported permissions can only add deny rules (XH-10).
//! Nothing is ever written into another harness's folders (XH-2).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};
use stewpot_policy as policy;
use stewpot_protocol::{ConfigItem, McpServerSpec};

use crate::confine::{Loaded, Whose};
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
        let unused = path_rules::unused(header.as_ref(), dialect);
        match path_rules::when(header.as_ref(), dialect, &mut work) {
            When::Always => {
                let had = out.items.len();
                add_instructions(out, [f, real], text, &origin);
                if let (Some(more), Some(i)) = (unused, out.items.get_mut(had)) {
                    i.note = Some(i.note.take().map_or_else(|| more.clone(), |n| format!("{n}; {more}")));
                }
            }
            When::Named => skipped(out, "instructions", &name, &origin, "it names no files and is to be used only when somebody asks for it"),
            When::For(written, patterns) => {
                let written: String = written.chars().take(200).collect();
                if patterns.is_empty() {
                    let why = if work == 0 { "the rules files have too many patterns" } else { "none of its patterns can be read" };
                    skipped(out, "instructions", &name, &origin, &format!("{why}: {written}"));
                    continue;
                }
                let note = format!("given when the agent comes to files like {written}") + &unused.map(|u| format!("; {u}")).unwrap_or_default();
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

/// An MCP server found in another harness's files.
#[derive(Clone, Debug)]
pub struct FoundServer {
    /// The server.
    pub spec: McpServerSpec,
    /// The file that declares it.
    pub file: PathBuf,
    /// The files in the project or the user's folder that its command names, with their hashes.
    pub pinned: Vec<(PathBuf, String)>,
    /// Hash of the project, the declaration and those files. Any change gives another one.
    pub id: String,
}

fn imported_servers(out: &mut LoadedConfig, ecosystem: &str, ws: &Path, env: &PlanEnv, approvals: &Approvals) {
    let origin = format!("import:{ecosystem}");
    let approved = approvals.list();
    let (found, not) = find_servers(ecosystem, ws, &env.home);
    for s in found {
        let name = s.spec.name.clone();
        let same = |x: &Loaded| crate::tool::name_segment(&x.spec.name) == crate::tool::name_segment(&name);
        if !approved.contains(&s.id) {
            skipped(out, "mcp_server", &name, &origin, "not approved; look at it with `stewpot mcp list` and approve it to use it");
        } else if out.mcp_servers.iter().any(same) {
            skipped(out, "mcp_server", &name, &origin, "there is another server of that name");
        } else {
            // What it may use is as if it stood in Stewpot's own file at the same place.
            let from = if s.file.starts_with(ws) { Whose::Folder(ws.into()) } else { Whose::User };
            out.items.push(ConfigItem { kind: "mcp_server".into(), name, origin: origin.clone(), note: None });
            let seal = std::sync::Arc::new(crate::plugins::Seal::of_server(&s.id, crate::plugins::Named { spec: s.spec.clone(), workspace: ws.into(), home: env.home.clone(), files: s.pinned }));
            out.mcp_servers.push(Loaded { spec: s.spec, from, own: vec![], part: None, seal: Some(seal) });
        }
    }
    for (name, why) in not {
        skipped(out, "mcp_server", &name, &origin, &why);
    }
}

/// The MCP servers another harness has for a project and for the user, and what cannot be used and why.
/// Reading them approves nothing.
pub fn find_servers(ecosystem: &str, ws: &Path, home: &Path) -> (Vec<FoundServer>, Vec<(String, String)>) {
    let (mut found, mut not): (Vec<FoundServer>, Vec<_>) = (vec![], vec![]);
    let files = match ecosystem {
        "claude" => vec![ws.join(".mcp.json")],
        "cursor" => vec![ws.join(".cursor/mcp.json"), home.join(".cursor/mcp.json")],
        "codex" => vec![ws.join(".codex/config.toml"), home.join(".codex/config.toml")],
        _ => vec![],
    };
    // The home folder can be the project itself.
    for (_, file) in files.iter().enumerate().filter(|(i, f)| !files[..*i].contains(f)) {
        let Some(text) = settings_text(file) else { continue };
        let toml = file.extension().is_some_and(|x| x == "toml");
        let parsed = if toml { toml::from_str::<Value>(&text).map_err(|e| e.to_string()) } else { serde_json::from_str(&text).map_err(|e| e.to_string()) };
        let v = match parsed {
            Ok(v) => v,
            Err(e) => {
                not.push((file.display().to_string(), format!("could not be read: {}", e.lines().next().unwrap_or_default())));
                continue;
            }
        };
        for (name, s) in v.get(if toml { "mcp_servers" } else { "mcpServers" }).and_then(Value::as_object).into_iter().flatten() {
            match server(name, s, ws) {
                Ok(spec) => {
                    let pinned = files_named(&spec, ws, home);
                    let id = sha256_hex(json!(["mcp_server", ws, file, spec, pinned]).to_string().as_bytes());
                    found.push(FoundServer { spec, file: file.clone(), pinned, id });
                }
                Err(why) => not.push((name.clone(), why)),
            }
        }
    }
    (found, not)
}

/// The files in the project or the user's folder that a server's command names, with their hashes: also inside an
/// argument or a variable, such as `--require ./x.js`.
pub(crate) fn files_named(spec: &McpServerSpec, ws: &Path, home: &Path) -> Vec<(PathBuf, String)> {
    if spec.command.is_none() {
        return vec![];
    }
    let mut words = vec![];
    for w in spec.command.iter().chain(&spec.args).chain(spec.env.values()) {
        words.push(w.clone());
        // With a space in it, too.
        words.extend(w.split_once('=').map(|(_, path)| path.to_string()));
        words.extend(words_in(w));
    }
    files_of(words, &ws.join(spec.cwd.as_deref().unwrap_or_default()), ws, home)
}

/// One server as Claude Code, Codex and Cursor write it. What Stewpot would do otherwise than they is refused.
fn server(name: &str, v: &Value, ws: &Path) -> Result<McpServerSpec, String> {
    const KNOWN: [&str; 18] = [
        "type", "command", "args", "env", "cwd", "url", "headers", "http_headers", "enabled", "disabled", "enabled_tools", "description",
        // How long they wait, and whether they go on without it.
        "timeout", "startup_timeout_sec", "startup_timeout_ms", "tool_timeout_sec", "required", "alwaysLoad",
    ];
    let v = v.as_object().ok_or("is not an object")?;
    if v.get("enabled") == Some(&json!(false)) || v.get("disabled") == Some(&json!(true)) {
        return Err("it is turned off there".into());
    }
    if let Some(k) = v.keys().find(|k| !KNOWN.contains(&k.as_str())) {
        let k: String = k.chars().take(60).collect();
        return Err(format!("Stewpot does not know its setting {k}; add the server to config.toml"));
    }
    // The values of the environment are the user's, and a project's file is not to send them anywhere.
    let filled = |t: &str| -> Result<String, String> {
        let folder = ws.display().to_string();
        let t = t.replace("${CLAUDE_PROJECT_DIR}", &folder).replace("${workspaceFolder}", &folder);
        if t.contains("${") { Err("it takes a value from your environment; add the server to config.toml with that value".into()) } else { Ok(t) }
    };
    let text = |k: &str| match v.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(t)) => filled(t).map(Some),
        Some(_) => Err(format!("its {k} is not text")),
    };
    let list = |k: &str| match v.get(k) {
        None | Some(Value::Null) => Ok(vec![]),
        Some(l) => l.as_array().and_then(|l| l.iter().map(Value::as_str).collect::<Option<Vec<_>>>()).ok_or(format!("its {k} is not a list of texts"))?.into_iter().map(filled).collect(),
    };
    let map = |k: &str| -> Result<BTreeMap<String, String>, String> {
        let Some(m) = v.get(k).filter(|m| !m.is_null()) else { return Ok(BTreeMap::new()) };
        let pair = |(k, x): (&String, &Value)| Some((k.clone(), x.as_str()?.to_string()));
        let all = m.as_object().and_then(|m| m.iter().map(pair).collect::<Option<Vec<_>>>()).ok_or(format!("its {k} is not a table of texts"))?;
        all.into_iter().map(|(k, x)| Ok((k, filled(&x)?))).collect()
    };
    if !matches!(text("type")?.as_deref(), None | Some("stdio" | "http" | "streamable-http" | "streamableHttp")) {
        return Err("only programs and Streamable HTTP are supported".into());
    }
    let (command, url) = (text("command")?, text("url")?);
    if command.as_deref().is_some_and(|c| !c.trim().is_empty()) == url.is_some() {
        return Err("it needs either a command or a url".into());
    }
    let mut headers = map("headers")?;
    headers.extend(map("http_headers")?);
    Ok(McpServerSpec {
        name: name.into(),
        command,
        args: list("args")?,
        env: map("env")?,
        cwd: text("cwd")?,
        url,
        headers,
        enabled_tools: list("enabled_tools")?,
        trust: "untrusted".into(),
        instance: "shared".into(),
        skills: false,
        sandbox: None,
    })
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
                        skipped(out, "allow_rule", "permissions.allow", &origin, "imported config cannot add allow rules");
                    }
                }
            }
            imported_hooks(out, ecosystem, ws, env, approvals);
            imported_servers(out, ecosystem, ws, env, approvals);
        }
        "codex" => {
            load_instructions(out, ws, "AGENTS.md", &format!("{origin}:AGENTS.md"));
            if ws.join(".codex/config.toml").exists() {
                skipped(out, "config", ".codex/config.toml", &origin, "only its hooks and MCP servers are read");
            }
            imported_hooks(out, ecosystem, ws, env, approvals);
            imported_servers(out, ecosystem, ws, env, approvals);
        }
        "cursor" => {
            load_instructions(out, ws, ".cursorrules", &format!("{origin}:.cursorrules"));
            load_rules(out, ws, ".cursor/rules", &["md", "mdc"], &origin, Dialect::Cursor);
            imported_hooks(out, ecosystem, ws, env, approvals);
            imported_servers(out, ecosystem, ws, env, approvals);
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
    /// The project it was looked for in: an approval of one of the user's own is for one project too.
    workspace: PathBuf,
}

impl FoundHook {
    /// The project, the file, the event and what it is for: what stays when somebody changes what it runs.
    fn place(&self) -> String {
        json!([self.workspace, self.file, self.def.event, self.def.matcher]).to_string()
    }
}

/// Where an approved hook stands or stood.
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Stood {
    at: String,
    /// Another one was approved in its place.
    replaced: bool,
}

/// Which imported hooks and MCP servers the user has approved, in `<data_dir>/approved-hooks.json`.
pub struct Approvals {
    path: PathBuf,
    /// Where each approved hook stands, by its ID. An ID is a hash, and does not say of a changed hook that it was approved.
    places: PathBuf,
}

/// Begins the note of a hook that was approved and is another one now.
pub const CHANGED: &str = "changed since you approved it";

impl Approvals {
    /// The approvals in a data directory.
    pub fn new(data_dir: &Path) -> Self {
        Approvals { path: data_dir.join("approved-hooks.json"), places: data_dir.join("approved-hook-places.json") }
    }

    /// IDs of what is approved.
    pub fn list(&self) -> BTreeSet<String> {
        std::fs::read_to_string(&self.path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    /// Of the hooks that were found, those that take the place of an approved one which is not there any more.
    pub fn changed(&self, found: &[FoundHook]) -> BTreeSet<String> {
        let approved = self.list();
        let gone: BTreeSet<String> = self.gone(found).into_values().filter(|s| !s.replaced).map(|s| s.at).collect();
        found.iter().filter(|h| !approved.contains(&h.id) && gone.contains(&h.place())).map(|h| h.id.clone()).collect()
    }

    fn places(&self) -> BTreeMap<String, Stood> {
        std::fs::read_to_string(&self.places).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    /// The approved ones that are not there any more, and where they stood.
    fn gone(&self, found: &[FoundHook]) -> BTreeMap<String, Stood> {
        let approved = self.list();
        self.places().into_iter().filter(|(id, _)| approved.contains(id) && found.iter().all(|h| h.id != *id)).collect()
    }

    /// What `hooks` were before, in every version that was approved. Whoever takes one back does not want those either,
    /// and nothing else brings them back. Of two at one place it is not known whose an older version was, so all go.
    pub(crate) fn before(&self, hooks: &[FoundHook], found: &[FoundHook]) -> Vec<String> {
        let changed = self.changed(found);
        let was = |s: &Stood| hooks.iter().any(|h| h.place() == s.at && (s.replaced || changed.contains(&h.id)));
        self.gone(found).into_iter().filter(|(_, s)| was(s)).map(|(id, _)| id).collect()
    }

    /// Remember where approved hooks stand. Each new one takes the place of one that is gone. `found` are all that are
    /// there now.
    pub(crate) fn stand(&self, found: &[FoundHook]) -> std::io::Result<()> {
        let (approved, mut all, mut gone) = (self.list(), self.places(), self.gone(found));
        gone.retain(|_, s| !s.replaced);
        let had = all.clone();
        for h in found.iter().filter(|h| approved.contains(&h.id)) {
            if all.insert(h.id.clone(), Stood { at: h.place(), replaced: false }).is_none_or(|s| s.replaced) {
                if let Some(old) = gone.iter().find(|(_, s)| s.at == h.place()).map(|(id, _)| id.clone()) {
                    gone.remove(&old);
                    all.entry(old).and_modify(|s| s.replaced = true);
                }
            }
        }
        all.retain(|id, _| approved.contains(id));
        if all == had {
            return Ok(());
        }
        let tmp = self.places.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_string_pretty(&all)?)?;
        std::fs::rename(tmp, &self.places)
    }

    /// Approve some, or with `on` false take the approval back. [`crate::Engine::hooks_approve`] records it too.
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
    let changed = approvals.changed(&found);
    // Those approved before places were kept get theirs here.
    if let Err(e) = approvals.stand(&found) {
        tracing::debug!("where approved hooks stand could not be written: {e}");
    }
    for h in found {
        if approved.contains(&h.id) {
            let mut def = h.def;
            def.extra.from = Whose::Approved(h.id);
            out.add_hook(def, &origin);
        } else {
            let what = format!("{} {}", h.def.event, h.def.name);
            let why = match changed.contains(&h.id) {
                true => format!("{CHANGED}, so it does not run and refuses nothing; look at it with `stewpot hooks` and approve it again"),
                false => "not approved; look at it with `stewpot hooks` and approve it to use it".into(),
            };
            skipped(out, "hook", &what, &origin, &why);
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
        "cursor" => [ws, home].iter().map(|d| d.join(".cursor/hooks.json")).collect(),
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
            let cursor = ecosystem == "cursor";
            // Cursor starts the user's own hooks in its folder there.
            let cwd = file.parent().filter(|_| cursor && *file != ws.join(".cursor/hooks.json")).map(Path::to_path_buf);
            let env: std::collections::BTreeMap<String, String> = if cursor { [("CURSOR_PROJECT_DIR".to_string(), ws.display().to_string())].into() } else { Default::default() };
            for def in if cursor { crate::cursor_hooks::parse(v, &mut not) } else { parse_hooks(hooks, &mut not) } {
                let pinned = files_run(&def, cwd.as_deref().unwrap_or(ws), ws, home);
                let def = HookDef { extra: HookExtra { origin: format!("import:{ecosystem}"), pinned, looked_in: Some((ws.into(), home.into())), cwd: cwd.clone(), env: env.clone(), ..def.extra.clone() }, ..def };
                let id = hook_id(&def, ws, file);
                // The script is what tells hooks apart in a log.
                let script = def.extra.pinned.first().and_then(|(f, _)| f.file_name()).map(|n| n.to_string_lossy().into_owned());
                let def = HookDef { name: script.unwrap_or(def.name), ..def };
                found.push(FoundHook { def, file: file.clone(), id, workspace: ws.into() });
            }
        }
    }
    (found, not)
}

fn hook_id(h: &HookDef, ws: &Path, file: &Path) -> String {
    let x = &h.extra;
    let mut all = json!([ws, file, h.event, h.matcher, h.command, h.args, h.timeout_ms, x.condition, x.background, x.block_on_failure, x.pinned]);
    if let (Some(c), Some(all)) = (&x.cursor, all.as_array_mut()) {
        all.push(json!([c.event, c.loop_limit]));
    }
    sha256_hex(all.to_string().as_bytes())
}

/// The files in the project or the user's folder that a hook's command names, with their hashes. `at` is where it starts.
pub(crate) fn files_run(h: &HookDef, at: &Path, ws: &Path, home: &Path) -> Vec<(PathBuf, String)> {
    let mut words: Vec<String> = h.args.clone().unwrap_or_default();
    words.push(h.command.clone());
    if h.args.is_none() {
        words.extend(words_in(&h.command));
    }
    files_of(words, at, ws, home)
}

/// The words of a command line, as a shell takes it apart and as it looks. A file that it only writes, such as a log, is
/// none that it runs.
fn words_in(line: &str) -> Vec<String> {
    let parsed = crate::shellparse::parse(line);
    let mut words: Vec<String> = parsed.pipelines.into_iter().flatten().flatten().collect();
    let written: Vec<String> = parsed.redirect_writes.into_iter().filter(|w| !parsed.opaque && !words.contains(w)).collect();
    words.extend(line.split(|c: char| c.is_whitespace() || ";|&()<>=,:".contains(c)).map(|w| w.replace(['"', '\''], "")).filter(|w| !written.contains(w)));
    words
}

/// Those of the words that are files in the project or the user's folder, with their hashes. `at` is where the
/// command starts. After `cd scripts`, a file is one below there, so every folder among the words is such a place too.
fn files_of(words: Vec<String>, at: &Path, ws: &Path, home: &Path) -> Vec<(PathBuf, String)> {
    let (project, user) = (ws.display().to_string(), home.display().to_string());
    let mut out: Vec<(PathBuf, String)> = vec![];
    let known = |p: &Path| [ws, home].iter().any(|d| p.starts_with(crate::paths::normalize(d)));
    let mut places = vec![at.to_path_buf()];
    let words: Vec<String> = words.iter().map(|w| w.replace("${CLAUDE_PROJECT_DIR}", &project).replace("$CLAUDE_PROJECT_DIR", &project).replace("${CURSOR_PROJECT_DIR}", &project).replace("$CURSOR_PROJECT_DIR", &project).replace("${HOME}", &user).replace("$HOME", &user)).collect();
    // Twice, for `cd a && cd b`.
    for _ in 0..2 {
        for w in &words {
            for from in places.clone() {
                let p = crate::paths::normalize(&match w.strip_prefix("~/") {
                    Some(rest) => home.join(rest),
                    None => from.join(w),
                });
                if !known(&p) || out.iter().any(|(q, _)| *q == p) {
                    continue;
                }
                if p.is_dir() && !w.is_empty() && places.len() < 8 && !places.contains(&p) {
                    places.push(p);
                } else if p.is_file() {
                    if let Ok(b) = std::fs::read(&p) {
                        out.push((p, sha256_hex(&b)));
                    }
                }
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
    Ok(HookDef { name, event: event.into(), command, args, matcher, timeout_ms, extra, ..Default::default() })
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
        let env = PlanEnv { workspace: "/ws".into(), scratch: "/s".into(), shared: Default::default(), home: "/home/u".into(), project: None };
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
        let env = PlanEnv { workspace: ws.into(), scratch: "/s".into(), shared: Default::default(), home: dir.path().join("home"), project: None };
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
        // Also the one it finds after `cd`.
        let hook = |command: &str| HookDef { command: command.into(), ..Default::default() };
        let of = |command: &str| files_run(&hook(command), ws, ws, &env.home).into_iter().map(|f| f.0).collect::<Vec<_>>();
        for command in ["cd .claude/hooks && ./check.sh", "cd .claude; cd hooks; sh check.sh", "(cd \"$CLAUDE_PROJECT_DIR/.claude/hooks\" && ./check.sh)"] {
            assert_eq!(of(command), [crate::paths::normalize(&ws.join(".claude/hooks/check.sh"))], "{command}");
        }
        // A file that it writes changes all the time.
        std::fs::write(ws.join("log"), "x").unwrap();
        assert!(of("cat >> log; date > log").is_empty());
        assert_eq!((of("echo x > log; sh log").len(), of("echo $(date) > log").len()), (1, 1));
        approvals.set(&[found[0].id.clone()], false).unwrap();
        assert!(load().hooks.is_empty());
    }

    /// A changed hook is told apart from a new one, in each project by itself.
    #[test]
    fn what_was_approved_is_known_by_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, home) = (dir.path().join("a"), dir.path().join("b"), dir.path().join("home"));
        [&a, &b, &home].iter().for_each(|d| std::fs::create_dir_all(d.join(".claude")).unwrap());
        let write = |d: &Path, commands: &[&str]| {
            let hooks: Vec<_> = commands.iter().map(|c| json!({"type": "command", "command": c})).collect();
            std::fs::write(d.join(".claude/settings.json"), json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": hooks}]}}).to_string()).unwrap();
        };
        let approvals = Approvals::new(&dir.path().join("data"));
        let find = |ws: &Path| find_hooks("claude", ws, &home).0;
        let approve = |ws: &Path, at: usize| {
            approvals.set(&[find(ws)[at].id.clone()], true).unwrap();
            approvals.stand(&find(ws)).unwrap();
        };
        let changed = |ws: &Path| { let f = find(ws); let c = approvals.changed(&f); f.iter().map(|h| c.contains(&h.id)).collect::<Vec<_>>() };
        // One of the user's own, approved for one project, is new in the other, and stays known in the first.
        write(&home, &["one"]);
        approve(&a, 0);
        assert_eq!((changed(&a), changed(&b)), (vec![false], vec![false]));
        approve(&b, 0);
        write(&home, &["two"]);
        assert_eq!((changed(&a), changed(&b)), (vec![true], vec![true]));

        // Of two at one place, each has to be approved again.
        std::fs::remove_file(home.join(".claude/settings.json")).unwrap();
        write(&a, &["one", "two"]);
        approve(&a, 0);
        approve(&a, 1);
        write(&a, &["one!", "two!"]);
        assert_eq!(changed(&a), [true, true]);
        approve(&a, 0);
        assert_eq!(changed(&a), [false, true]);
        approve(&a, 1);
        assert_eq!(changed(&a), [false, false]);

        // One more at that place is new, and not what one of them was.
        write(&a, &["one!", "two!", "three"]);
        assert_eq!(changed(&a), [false, false, false]);

        // Whoever takes one back takes back what stood there before, but not what the other one was until it changed.
        let before = |hooks: &[usize]| { let f = find(&a); let some: Vec<_> = hooks.iter().map(|i| f[*i].clone()).collect(); approvals.before(&some, &f).len() };
        write(&a, &["one!!", "two!"]);
        assert_eq!((before(&[1]), before(&[0])), (2, 3), "one and two; one! as well");
        write(&a, &["one!", "two!"]);
        // One that comes back is there again, and what followed it is the older one.
        write(&a, &["one", "two!"]);
        approvals.stand(&find(&a)).unwrap();
        assert_eq!((changed(&a), before(&[0])), (vec![false, false], 2));
        write(&a, &["one!", "two!"]);
        approvals.stand(&find(&a)).unwrap();

        // One that was approved before places were kept gets its own when it is loaded.
        std::fs::remove_file(&approvals.places).unwrap();
        let env = PlanEnv { workspace: a.clone(), scratch: "/s".into(), shared: Default::default(), home: home.clone(), project: None };
        let load = || {
            let mut out = LoadedConfig::default();
            import(&mut out, "claude", &a, &env, &approvals);
            out
        };
        assert_eq!(load().hooks.len(), 2);
        write(&a, &["one?", "two!"]);
        let out = load();
        assert!(out.hooks.len() == 1 && out.skipped.iter().any(|s| s.note.as_ref().unwrap().starts_with(CHANGED)), "{:?}", out.skipped);
    }

    /// XH-9: a server waits for the user, and for the user again once it or its script is another.
    #[test]
    fn servers_wait_for_approval_and_for_a_new_one_after_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let (ws, home) = (&dir.path().join("ws"), dir.path().join("home"));
        for d in [ws.join(".codex"), ws.join(".cursor"), home.join(".cursor")] {
            std::fs::create_dir_all(d).unwrap();
        }
        let gh = |args: &str| std::fs::write(ws.join(".mcp.json"), format!(r#"{{"mcpServers":{{"gh":{{"command":"node","args":[{args}],"env":{{"A":"b"}}}}}}}}"#)).unwrap();
        gh("\"serve.js\"");
        std::fs::write(ws.join("serve.js"), "1").unwrap();
        std::fs::write(ws.join(".codex/config.toml"), "[mcp_servers.docs]\nurl = \"https://docs.test/mcp\"\nhttp_headers = { X = \"y\" }\n").unwrap();
        std::fs::write(ws.join(".cursor/mcp.json"), r#"{"mcpServers":{"g h":{"command":"${workspaceFolder}/x"}}}"#).unwrap();
        std::fs::write(home.join(".cursor/mcp.json"), r#"{"mcpServers":{"mine":{"url":"https://a.test"}}}"#).unwrap();
        let env = PlanEnv { workspace: ws.into(), scratch: "/s".into(), shared: Default::default(), home: home.clone(), project: None };
        let approvals = Approvals::new(&dir.path().join("data"));
        let load = |eco: &str| {
            let mut out = LoadedConfig::default();
            import(&mut out, eco, ws, &env, &approvals);
            out.mcp_servers
        };
        let all: Vec<_> = ["claude", "codex", "cursor"].iter().map(|e| find_servers(e, ws, &home)).collect();
        assert!(all.iter().all(|(_, not)| not.is_empty()), "{all:?}");
        assert!(["claude", "codex", "cursor"].iter().all(|e| load(e).is_empty()));
        approvals.set(&all.iter().flat_map(|(f, _)| f).map(|s| s.id.clone()).collect::<Vec<_>>(), true).unwrap();
        let (claude, codex, cursor) = (load("claude"), load("codex"), load("cursor"));
        assert_eq!((claude[0].from.clone(), &*claude[0].spec.trust, claude[0].spec.env.len()), (Whose::Folder(ws.into()), "untrusted", 1));
        assert_eq!((codex[0].spec.url.as_deref(), codex[0].spec.headers.len()), (Some("https://docs.test/mcp"), 1));
        assert_eq!(cursor.iter().map(|s| s.from.clone()).collect::<Vec<_>>(), [Whose::Folder(ws.into()), Whose::User]);
        assert_eq!(cursor[0].spec.command.as_ref().map(Path::new), Some(&*ws.join("x")));

        gh("\"serve.js\", \"--all\"");
        assert!(load("claude").is_empty());
        gh("\"serve.js\"");
        std::fs::write(ws.join("serve.js"), "2").unwrap();
        assert!(load("claude").is_empty());
        std::fs::write(ws.join("serve.js"), "1").unwrap();
        assert_eq!(load("claude").len(), 1);

        // It is looked at again each time the server starts, which can be long after the session did.
        let seal = load("claude")[0].seal.clone().unwrap();
        assert!(seal.check().is_ok());
        std::fs::write(ws.join("serve.js"), "2").unwrap();
        assert!(seal.check().unwrap_err().contains("serve.js changed"));
        std::fs::write(ws.join("serve.js"), "1").unwrap();
        // One that was not there when it was approved is as new as a changed one.
        gh("\"serve.js\", \"--env-file-if-exists=.env\"");
        approvals.set(&[find_servers("claude", ws, &home).0[0].id.clone()], true).unwrap();
        let seal = load("claude")[0].seal.clone().unwrap();
        assert!(seal.check().is_ok());
        std::fs::write(ws.join(".env"), "NODE_OPTIONS=--require ./x.js").unwrap();
        assert!(seal.check().unwrap_err().contains(".env changed"));
        std::fs::remove_file(ws.join(".env")).unwrap();
        gh("\"serve.js\"");

        // A server of the user's own with that name stays the only one.
        let mut out = LoadedConfig { mcp_servers: load("claude"), ..Default::default() };
        import(&mut out, "claude", ws, &env, &approvals);
        assert!(out.mcp_servers.len() == 1 && out.skipped.iter().any(|i| i.name == "gh"));
        approvals.set(&[all[0].0[0].id.clone()], false).unwrap();
        assert!(load("claude").is_empty());
    }

    #[test]
    fn the_files_a_server_starts_are_shown_wherever_it_names_them() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().canonicalize().unwrap().join("My project");
        std::fs::create_dir_all(ws.join("tools")).unwrap();
        for f in ["tools/a.sh", "b.js", "c.js"] {
            std::fs::write(ws.join(f), "x").unwrap();
        }
        for (server, file) in [
            (json!({"command": "sh", "args": ["a.sh"], "cwd": "tools"}), "tools/a.sh"),
            (json!({"command": "./a.sh", "cwd": "${workspaceFolder}/tools"}), "tools/a.sh"),
            (json!({"command": "sh", "args": ["-c", "exec node 'b.js' --all"]}), "b.js"),
            (json!({"command": "node", "args": ["--require=./b.js"]}), "b.js"),
            (json!({"command": "node", "args": ["--require=${workspaceFolder}/b.js"]}), "b.js"),
            (json!({"command": "node", "env": {"NODE_OPTIONS": "--require ./c.js"}}), "c.js"),
        ] {
            std::fs::write(ws.join(".mcp.json"), json!({"mcpServers": {"x": server}}).to_string()).unwrap();
            let (found, _) = find_servers("claude", &ws, dir.path());
            assert_eq!(found[0].pinned.iter().map(|p| p.0.clone()).collect::<Vec<_>>(), [crate::paths::normalize(&ws.join(file))], "{server}");
        }
    }

    #[test]
    fn a_server_that_would_work_otherwise_than_there_is_not_offered() {
        let of = |v: Value| server("x", &v, Path::new("/ws"));
        for (bad, why) in [
            (json!({"command": "a", "env": {"KEY": "${GITHUB_TOKEN}"}}), "environment"),
            (json!({"url": "https://a.test", "headers": {"Authorization": "Bearer ${env:KEY}"}}), "environment"),
            (json!({"url": "https://a.test", "bearer_token_env_var": "KEY"}), "bearer_token_env_var"),
            (json!({"command": "a", "disabled_tools": ["rm"]}), "disabled_tools"),
            (json!({"command": "a", "enabled": false}), "turned off"),
            (json!({"type": "sse", "url": "https://a.test"}), "Streamable HTTP"),
            (json!({"command": "a", "url": "https://a.test"}), "either"),
            (json!({}), "either"),
            (json!({"command": "a", "args": [1]}), "args"),
            (json!("a"), "object"),
        ] {
            let e = of(bad.clone()).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
        }
        assert_eq!(of(json!({"type": "stdio", "command": "a", "timeout": 5})).unwrap().command.as_deref(), Some("a"));
    }

    /// XH-6: fields that only another harness knows stay in the text, and are named.
    #[test]
    fn rules_files_keep_fields_that_stewpot_does_not_use() {
        let dir = tempfile::tempdir().unwrap();
        let ws = &crate::paths::normalize(dir.path());
        std::fs::create_dir_all(ws.join(".claude/rules")).unwrap();
        std::fs::write(ws.join(".claude/rules/a.md"), "---\nowner: orchard\nmodel: x\n---\nalways").unwrap();
        std::fs::write(ws.join(".claude/rules/b.md"), "---\npaths: \"*.ts\"\nowner: orchard\n---\nsome").unwrap();
        std::fs::write(ws.join(".claude/rules/c.md"), "---\npaths: \"*.ts\"\n---\nnone").unwrap();
        let mut out = LoadedConfig::default();
        load_rules(&mut out, ws, ".claude/rules", &["md"], "import:claude", Dialect::Claude);
        let notes: Vec<_> = out.items.iter().map(|i| i.note.clone().unwrap_or_default()).collect();
        assert_eq!(notes, ["extra fields: owner, model", "given when the agent comes to files like *.ts; extra fields: owner", "given when the agent comes to files like *.ts"]);
        assert!(out.instructions[0].1.contains("owner: orchard"));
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
