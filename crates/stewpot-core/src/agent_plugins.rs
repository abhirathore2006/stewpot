//! Plugins in the [Agent Plugins](https://agent-plugins.org/specification) format, versions 1.0.0
//! and 1.1.0: a folder with `plugin.json` and, all optional, `skills/`, `mcp.json` and `hooks.json`.
//!
//! The format has no capabilities, so [`read`] works out what a plugin will be able to do, for the
//! user to approve at install. Section numbers are those of the 1.1.0 specification.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde_json::{json, Map, Value};
use stewpot_protocol::McpServerSpec;

use crate::config::HookDef;
use crate::plugins::{err, PluginCaps, PluginError};

/// Manifest file name.
pub const MANIFEST: &str = "plugin.json";
const MCP: &str = "mcp.json";
const HOOKS: &str = "hooks.json";
const ROOT_VAR: &str = "PLUGIN_ROOT";
const DATA_VAR: &str = "PLUGIN_DATA";

/// Schemas by version; hooks came with 1.1.0.
struct Version {
    id: &'static str,
    plugin: &'static str,
    mcp: &'static str,
    hooks: Option<&'static str>,
}

const VERSIONS: [Version; 2] = [
    Version {
        id: "1.1.0",
        plugin: include_str!("../schemas/agent-plugins/1.1.0/plugin.schema.json"),
        mcp: include_str!("../schemas/agent-plugins/1.1.0/mcp.schema.json"),
        hooks: Some(include_str!("../schemas/agent-plugins/1.1.0/hooks.schema.json")),
    },
    Version {
        id: "1.0.0",
        plugin: include_str!("../schemas/agent-plugins/1.0.0/plugin.schema.json"),
        mcp: include_str!("../schemas/agent-plugins/1.0.0/mcp.schema.json"),
        hooks: None,
    },
];

/// Something in a plugin that is not used, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// `plugin`, `skill`, `mcp_server` or `hook`.
    pub kind: &'static str,
    /// What.
    pub name: String,
    /// Why.
    pub why: String,
}

/// A plugin that can be used, though parts of it may not.
#[derive(Clone, Debug)]
pub struct Plugin {
    /// Name.
    pub name: String,
    /// Version, possibly empty.
    pub version: String,
    /// Name for people and description.
    pub description: String,
    /// Programs and hosts, worked out from what it brings.
    pub caps: PluginCaps,
    /// What it does with them, one line each.
    pub does: Vec<String>,
    /// Hooks, ready to run.
    pub hooks: Vec<HookDef>,
    /// MCP servers, ready to start.
    pub servers: Vec<McpServerSpec>,
    /// Whether it has a `skills` folder.
    pub skills: bool,
    /// What is not used.
    pub problems: Vec<Problem>,
}

/// Whether a folder has this format.
pub fn is_one(root: &Path) -> bool {
    std::fs::symlink_metadata(root.join(MANIFEST)).is_ok()
}

/// The first way in which `v` does not fit `schema`, or a part of it.
fn misfit(schema: &str, part: Option<&str>, v: &Value) -> Option<String> {
    let mut s: Value = serde_json::from_str(schema).ok()?;
    if let Some(p) = part {
        s = json!({"$schema": s["$schema"], "$ref": format!("#/$defs/{p}"), "$defs": s["$defs"]});
    }
    let compiled = match jsonschema::JSONSchema::compile(&s) {
        Ok(c) => c,
        Err(e) => return Some(format!("schema: {e}")),
    };
    let first = compiled.validate(v).err().and_then(|mut e| e.next().map(|e| (e.instance_path.to_string(), e.to_string())));
    first.map(|(at, e)| {
        let e: String = e.chars().take(200).collect();
        if at.is_empty() { e } else { format!("{at}: {e}") }
    })
}

fn string(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().trim().to_string()
}

/// `mcp.json` or `hooks.json`: the object under `key`, or why the file cannot be used.
fn component(root: &Path, file: &str, key: &str, schema_id: &str) -> Option<Result<Map<String, Value>, String>> {
    let path = root.join(file);
    std::fs::symlink_metadata(&path).ok()?;
    let read = || {
        if !path.is_file() {
            return Err("not a file".to_string());
        }
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("not valid JSON: {e}"))?;
        let top = v.as_object().ok_or("not a JSON object")?;
        if v["$schema"] != schema_id {
            return Err(format!("$schema must be {schema_id}, the version of {MANIFEST}"));
        }
        if let Some(k) = top.keys().find(|k| *k != "$schema" && *k != key) {
            return Err(format!("unknown field {k}"));
        }
        v[key].as_object().cloned().ok_or(format!("{key} must be an object"))
    };
    Some(read())
}

/// Read the plugin in `root`. `data` is its data folder. Fails only when the whole plugin has to be
/// refused; what is wrong with a part of it is in [`Plugin::problems`] (§11.3).
pub fn read(root: &Path, data: &Path) -> Result<Plugin, PluginError> {
    let bad = |why: String| err(format!("{MANIFEST}: {why}"));
    let text = std::fs::read_to_string(root.join(MANIFEST)).map_err(|e| bad(e.to_string()))?;
    let mut m: Value = serde_json::from_str(&text).map_err(|e| bad(format!("not valid JSON: {e}")))?;
    let schema_id = |v: &Version, kind: &str| format!("https://agent-plugins.org/schemas/{}/{kind}.schema.json", v.id);
    let version = VERSIONS.iter().find(|v| m["$schema"] == schema_id(v, "plugin")).ok_or_else(|| {
        bad(match m["$schema"].as_str() {
            Some(s) => format!("this build of Stewpot does not know {s}; it knows Agent Plugins 1.0.0 and 1.1.0"),
            None => "no $schema, so not an Agent Plugins manifest".into(),
        })
    })?;
    let mut problems = vec![];
    let mut problem = |kind, name: &str, why: String| problems.push(Problem { kind, name: name.into(), why });

    let schema: Value = serde_json::from_str(version.plugin).unwrap_or_default();
    if let Some(top) = m.as_object_mut() {
        let unknown: Vec<String> = top.keys().filter(|k| schema["properties"].get(k.as_str()).is_none()).cloned().collect();
        for k in unknown {
            top.remove(&k);
            problem("plugin", &k, format!("unknown field in {MANIFEST}"));
        }
        // §8.1 of 1.0.0; from 1.1.0 on, the schema decides.
        if version.id == "1.0.0" {
            if let Some(e) = top.remove("extensions").filter(|e| !e.is_object()) {
                problem("plugin", "extensions", format!("must be an object, not {e}"));
            }
        }
    }
    if let Some(e) = misfit(version.plugin, None, &m) {
        return Err(bad(e));
    }
    let name = string(&m, "name");

    let place = Place { root, data };
    let mut caps = PluginCaps::default();
    let mut does = vec![];
    let mut servers = vec![];
    match component(root, MCP, "mcpServers", &schema_id(version, "mcp")) {
        None => {}
        Some(Err(e)) => problem("mcp_server", MCP, e),
        Some(Ok(all)) => {
            for (key, v) in all {
                let read = match misfit(version.mcp, Some("server"), &v) {
                    Some(_) => Err(match v["type"].as_str() {
                        Some(t @ ("stdio" | "streamable-http" | "sse")) => {
                            let part = match t {
                                "stdio" => "stdioServer",
                                "sse" => "sseServer",
                                _ => "streamableHttpServer",
                            };
                            misfit(version.mcp, Some(part), &v).unwrap_or_else(|| "does not fit the schema".into())
                        }
                        Some(t) => format!("unknown type {t}"),
                        None => "no type".into(),
                    }),
                    None => place.server(&key, &v),
                };
                match read {
                    Ok(s) => {
                        does.push(match (&s.command, &s.url) {
                            (Some(_), _) => format!("MCP server {}: starts {}", crate::plugins::server_name(&name, &key), shown(&v) + &crate::plugins::sets(&v.get("env").and_then(|e| serde_json::from_value(e.clone()).ok()).unwrap_or_default())),
                            (_, url) => format!("MCP server {}: contacts {}", crate::plugins::server_name(&name, &key), url.as_deref().unwrap_or_default()),
                        });
                        match s.url.as_deref().and_then(crate::plugins::url_host) {
                            Some(h) => caps.network.push(h),
                            None => caps.exec.push(string(&v, "command")),
                        }
                        servers.push(s);
                    }
                    Err(e) => problem("mcp_server", &key, e),
                }
            }
        }
    }

    let mut hooks = vec![];
    let found = match version.hooks {
        Some(schema) => component(root, HOOKS, "hooks", &schema_id(version, "hooks")).map(|r| r.map(|h| (schema, h))),
        None if root.join(HOOKS).exists() => Some(Err(format!("needs version 1.1.0 in {MANIFEST}"))),
        None => None,
    };
    match found {
        None => {}
        Some(Err(e)) => problem("hook", HOOKS, e),
        Some(Ok((schema, all))) => {
            for (event, handlers) in all {
                if !crate::hooks::PORTABLE_EVENTS.contains(&event.as_str()) {
                    problem("hook", &event, "not an event of Agent Plugins".into());
                    continue;
                }
                let Some(handlers) = handlers.as_array().filter(|h| !h.is_empty()) else {
                    problem("hook", &event, "must be a list with at least one handler".into());
                    continue;
                };
                for (i, v) in handlers.iter().enumerate() {
                    let label = format!("{event} {}", i + 1);
                    let read = match misfit(schema, Some("handler"), v) {
                        Some(e) => Err(e),
                        None => place.program(v),
                    };
                    match read {
                        Ok(command) => {
                            does.push(format!("hook on {event}: runs {}", shown(v)));
                            caps.exec.push(string(v, "command"));
                            let extra = crate::hooks::HookExtra {
                                portable: true,
                                origin: format!("plugin:{name}"),
                                env: place.vars().into(),
                                cwd: Some(root.to_path_buf()),
                                from: crate::confine::Whose::Plugin(name.clone()),
                                own: vec![(root.to_path_buf(), false), (data.to_path_buf(), true)],
                                ..Default::default()
                            };
                            hooks.push(HookDef { name: format!("{name}/{label}"), event: event.clone(), command, args: Some(place.args(v)), extra, ..Default::default() });
                        }
                        Err(e) => problem("hook", &label, e),
                    }
                }
            }
        }
    }

    let skills = root.join("skills");
    if skills.exists() && !skills.is_dir() {
        problem("skill", "skills", "not a folder".into());
    }
    for list in [&mut caps.exec, &mut caps.network] {
        list.sort();
        list.dedup();
    }
    let title = [string(&m, "displayName"), string(&m, "description")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(": ");
    Ok(Plugin { name, version: string(&m, "version"), description: title, caps, does, hooks, servers, skills: skills.is_dir(), problems })
}

/// A program with its arguments, as written.
fn shown(v: &Value) -> String {
    let args = v["args"].as_array().into_iter().flatten().filter_map(Value::as_str);
    std::iter::once(v["command"].as_str().unwrap_or_default())
        .chain(args)
        .map(|a| if a.is_empty() || a.contains(char::is_whitespace) || a.contains(char::is_control) { format!("{a:?}") } else { a.to_string() })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `rel` under `base`, if it stays there, also after links are followed.
fn within(base: &Path, rel: &str) -> Result<PathBuf, String> {
    let out = || format!("{rel} leads outside its folder");
    let mut depth = 0;
    for c in Path::new(rel).components() {
        match c {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir if depth > 0 => depth -= 1,
            _ => return Err(out()),
        }
    }
    let path = crate::paths::normalize(&base.join(rel));
    if path.starts_with(crate::paths::normalize(base)) { Ok(path) } else { Err(out()) }
}

/// The two folders of a plugin.
struct Place<'a> {
    root: &'a Path,
    data: &'a Path,
}

impl Place<'_> {
    fn vars(&self) -> [(String, String); 2] {
        [(ROOT_VAR.into(), self.root.display().to_string()), (DATA_VAR.into(), self.data.display().to_string())]
    }

    /// Both placeholders replaced, in one pass (§9.2).
    fn expand(&self, s: &str) -> String {
        let vars = self.vars().map(|(k, v)| (format!("${{{k}}}"), v));
        let mut out = String::new();
        let mut rest = s;
        while let Some(i) = rest.find("${PLUGIN_") {
            out.push_str(&rest[..i]);
            rest = &rest[i..];
            let (skip, text) = vars.iter().find(|(k, _)| rest.starts_with(k)).map_or((2, "${"), |(k, v)| (k.len(), v));
            out.push_str(text);
            rest = &rest[skip..];
        }
        out + rest
    }

    fn args(&self, v: &Value) -> Vec<String> {
        v["args"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|a| self.expand(a)).collect()
    }

    /// `command`: a program's plain name, or a file in the plugin that starts with `./`.
    fn program(&self, v: &Value) -> Result<String, String> {
        let c = v["command"].as_str().unwrap_or_default();
        if c.starts_with("./") {
            let p = within(self.root, c)?;
            return if p.is_file() { Ok(p.display().to_string()) } else { Err(format!("there is no file {c}")) };
        }
        if c.contains(['/', '\\', '\0']) || c == "." || c == ".." || c.trim().is_empty() || (cfg!(windows) && c.contains(':')) {
            return Err(format!("command {c:?} must be a program's name or a path that starts with ./"));
        }
        Ok(c.into())
    }

    fn server(&self, name: &str, v: &Value) -> Result<McpServerSpec, String> {
        let strings = |key: &str| -> BTreeMap<String, String> {
            v[key].as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()
        };
        let mut spec = McpServerSpec {
            name: name.into(),
            command: None,
            args: vec![],
            env: BTreeMap::new(),
            cwd: None,
            url: None,
            headers: BTreeMap::new(),
            enabled_tools: vec![],
            trust: "untrusted".into(),
            instance: "shared".into(),
            skills: false,
            sandbox: None,
        };
        if name.trim().is_empty() {
            return Err("has no name".into());
        }
        if v["type"] == "stdio" {
            spec.command = Some(self.program(v)?);
            spec.args = self.args(v);
            spec.env = strings("env").into_iter().map(|(k, v)| (k, self.expand(&v))).collect();
            if let Some(k) = spec.env.keys().find(|k| k.is_empty() || k.contains(['=', '\0'])) {
                return Err(format!("env has a name that cannot be used: {k:?}"));
            }
            // Names of variables ignore case on Windows.
            spec.env.retain(|k, _| !(cfg!(windows) && (k.eq_ignore_ascii_case(ROOT_VAR) || k.eq_ignore_ascii_case(DATA_VAR))));
            spec.env.extend(self.vars());
            spec.cwd = Some(self.cwd(v["cwd"].as_str())?.display().to_string());
            return Ok(spec);
        }
        let url = v["url"].as_str().unwrap_or_default();
        check_url(url)?;
        let headers = strings("headers");
        check_headers(&headers)?;
        if v["type"] == "sse" {
            return Err("the old HTTP+SSE transport is not supported".into());
        }
        spec.url = Some(url.into());
        spec.headers = headers;
        Ok(spec)
    }

    /// The working folder; the schema has checked its form.
    fn cwd(&self, given: Option<&str>) -> Result<PathBuf, String> {
        let Some(given) = given else { return Ok(self.root.to_path_buf()) };
        let after = |var: &str| given.strip_prefix(&format!("${{{var}}}")).map(|rest| self.expand(&format!(".{rest}")));
        if let Some(rest) = after(DATA_VAR) {
            return within(self.data, &rest);
        }
        let dir = within(self.root, &after(ROOT_VAR).unwrap_or_else(|| self.expand(given)))?;
        if dir.is_dir() { Ok(dir) } else { Err(format!("there is no folder {given}")) }
    }
}

/// §7.2.1: absolute, HTTPS except on this computer, no user information or fragment.
fn check_url(url: &str) -> Result<(), String> {
    let u = url::Url::parse(url).map_err(|e| format!("url: {e}"))?;
    let here = match u.host() {
        Some(url::Host::Domain(d)) => d == "localhost",
        Some(url::Host::Ipv4(a)) => a.is_loopback(),
        Some(url::Host::Ipv6(a)) => a.is_loopback(),
        None => false,
    };
    match u.scheme() {
        "https" => {}
        "http" if here => {}
        "http" => return Err("url must use https, except on this computer".into()),
        s => return Err(format!("url has scheme {s}, not http or https")),
    }
    let authority = url.split("//").nth(1).and_then(|r| r.split(['/', '?', '#', '\\']).next()).unwrap_or_default();
    if authority.contains('@') {
        return Err("url must not contain a user name or password".into());
    }
    if url.contains('#') {
        return Err("url must not contain a fragment".into());
    }
    Ok(())
}

fn check_headers(headers: &BTreeMap<String, String>) -> Result<(), String> {
    let mut seen = std::collections::BTreeSet::new();
    for (k, v) in headers {
        if k.is_empty() || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)) {
            return Err(format!("{k:?} is not the name of a header"));
        }
        if v.chars().any(|c| c.is_control() && c != '\t') {
            return Err(format!("the value of header {k} has characters that are not allowed"));
        }
        if !seen.insert(k.to_ascii_lowercase()) {
            return Err(format!("header {k} is there twice"));
        }
    }
    Ok(())
}

/// A file's place in the plugin, and where it really is.
pub type Found = (PathBuf, PathBuf);

/// Every file of the plugin in `src`, with where it really is. Links inside the plugin are followed;
/// what leads outside it is left out and reported (§4.1).
pub fn files(src: &Path) -> Result<(Vec<Found>, Vec<Problem>), PluginError> {
    let top = std::fs::canonicalize(src).map_err(|e| err(format!("{}: {e}", src.display())))?;
    let (mut out, mut problems, mut total, mut met) = (vec![], vec![], 0, 0);
    // A folder with the folders it is in, to notice links that go round in circles.
    let mut todo = vec![(PathBuf::new(), vec![top.clone()])];
    while let Some((rel, above)) = todo.pop() {
        let real = above.last().cloned().unwrap_or_default();
        for e in std::fs::read_dir(&real).map_err(|e| err(format!("{}: {e}", real.display())))? {
            let e = e.map_err(|e| err(e.to_string()))?;
            if e.file_name() == ".git" {
                continue;
            }
            // Folders and what is left out count too: links can lead to the same few folders without end.
            met += 1;
            if met > 2 * crate::plugins::MAX_PLUGIN_FILES {
                return Err(err("plugin is too large"));
            }
            let rel = rel.join(e.file_name());
            let mut left_out = |why: &str| problems.push(Problem { kind: "plugin", name: rel.display().to_string(), why: why.into() });
            let Ok(real) = std::fs::canonicalize(e.path()) else {
                left_out("a link that leads nowhere");
                continue;
            };
            if !real.starts_with(&top) {
                left_out("leads outside the plugin");
                continue;
            }
            let meta = std::fs::metadata(&real).map_err(|e| err(e.to_string()))?;
            if meta.is_dir() {
                if above.contains(&real) {
                    left_out("a link to a folder it is in");
                    continue;
                }
                todo.push((rel, above.iter().cloned().chain([real]).collect()));
            } else if meta.is_file() {
                total += meta.len();
                out.push((rel, real));
                if out.len() > crate::plugins::MAX_PLUGIN_FILES || total > crate::plugins::MAX_PLUGIN_BYTES {
                    return Err(err("plugin is too large"));
                }
            } else {
                left_out("not a file or folder");
            }
        }
        if todo.len() > crate::plugins::MAX_PLUGIN_FILES {
            return Err(err("plugin is too large"));
        }
    }
    out.sort();
    problems.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((out, problems))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, file: &str, v: &Value) {
        let p = root.join(file);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, v.as_str().map_or_else(|| v.to_string(), String::from)).unwrap();
    }

    fn id(kind: &str) -> String {
        format!("https://agent-plugins.org/schemas/1.1.0/{kind}.schema.json")
    }

    fn folders() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let top = crate::paths::normalize(t.path());
        let (root, data) = (top.join("kit"), top.join("data"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        (t, root, data)
    }

    /// Forty folders with two links each to the next are a small plugin, and a million million ways through it.
    #[cfg(unix)]
    #[test]
    fn links_to_the_same_folders_come_to_an_end() {
        let (_t, root, _) = folders();
        for i in 0..40 {
            std::fs::create_dir_all(root.join(format!("d{i}"))).unwrap();
            for l in ["a", "b"] {
                std::os::unix::fs::symlink(format!("../d{}", i + 1), root.join(format!("d{i}/{l}"))).unwrap();
            }
        }
        std::fs::create_dir_all(root.join("d40")).unwrap();
        assert!(files(&root).unwrap_err().0.contains("too large"));
    }

    #[test]
    fn the_manifest_follows_its_schema() {
        let (_t, root, data) = folders();
        let ok = |extra: Value| {
            let mut m = json!({"$schema": id("plugin"), "name": "acme.tools-2"});
            m.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            write(&root, "plugin.json", &m);
            read(&root, &data)
        };
        let p = ok(json!({"displayName": "Tools", "description": "For work", "homepage": "not a url", "extensions": {"com.x": {"a": 1}}})).unwrap();
        assert_eq!((p.description.as_str(), p.version.as_str(), p.problems.len()), ("Tools: For work", "", 0));
        let p = ok(json!({"mystery": 1})).unwrap();
        assert!(p.problems.len() == 1 && p.problems[0].name == "mystery", "reported and ignored");
        for bad in [
            json!({"name": "Big"}),
            json!({"name": "a--b"}),
            json!({"name": "a..b"}),
            json!({"name": "-a"}),
            json!({"name": "a."}),
            json!({"name": ""}),
            json!({"name": "a".repeat(65)}),
            json!({"name": "a\n"}),
            json!({"version": 1}),
            json!({"author": {"name": "x", "phone": "1"}}),
            json!({"keywords": "x"}),
            json!({"extensions": false}),
            json!({"extensions": {"com.x": 1}}),
            json!({"$schema": "https://agent-plugins.org/schemas/2.0.0/plugin.schema.json"}),
            json!({"$schema": null}),
        ] {
            assert!(ok(bad.clone()).is_err(), "{bad}");
        }
        // 1.0.0 was more lenient about extensions and did not know displayName.
        let old = "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json";
        let p = ok(json!({"$schema": old, "displayName": 7, "extensions": false})).unwrap();
        assert_eq!(p.problems.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["displayName", "extensions"]);
        write(&root, "plugin.json", &json!("{"));
        assert!(read(&root, &data).is_err());
    }

    #[test]
    fn servers_and_hooks_are_checked_one_by_one() {
        let (_t, root, data) = folders();
        write(&root, "plugin.json", &json!({"$schema": id("plugin"), "name": "kit"}));
        write(&root, "bin/a b", &json!("x"));
        write(&root, "sub/x", &json!("x"));
        let stdio = |extra: Value| {
            let mut m = json!({"type": "stdio", "command": "node"});
            m.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            m
        };
        let http = |url: &str| json!({"type": "streamable-http", "url": url});
        let good = [
            ("full", stdio(json!({"args": ["${PLUGIN_ROOT}/x", "${PLUGIN_DATA}${PLUGIN_ROOT}", "${HOME} $X ${PLUGIN_ROOTS}"], "env": {"D": "${PLUGIN_DATA}/d"}, "cwd": "${PLUGIN_DATA}/deep/er", "extensions": {"com.x": {}}}))),
            ("file", stdio(json!({"command": "./sub/../bin/a b", "cwd": "./sub"}))),
            ("root", stdio(json!({"cwd": "${PLUGIN_ROOT}/sub"}))),
            ("web", json!({"type": "streamable-http", "url": "https://example.com/mcp?a=$B", "headers": {"X-A": "${PLUGIN_ROOT}"}})),
            ("here", http("http://127.8.0.1:1/")),
            ("here6", http("http://[::1]:1/")),
            ("name", http("http://localhost:1/")),
        ];
        let bad = [
            stdio(json!({"command": "bin/x"})),
            stdio(json!({"command": "/bin/sh"})),
            stdio(json!({"command": "../x"})),
            stdio(json!({"command": "./../kit/bin/a b"})),
            stdio(json!({"command": "./missing"})),
            stdio(json!({"command": "./sub"})),
            stdio(json!({"command": ""})),
            stdio(json!({"command": "${PLUGIN_ROOT}/bin/x"})),
            stdio(json!({"cwd": "."})),
            stdio(json!({"cwd": "sub"})),
            stdio(json!({"cwd": "./.."})),
            stdio(json!({"cwd": "${PLUGIN_DATA}/.."})),
            stdio(json!({"cwd": "${PLUGIN_ROOT}/../data"})),
            stdio(json!({"cwd": "./missing"})),
            stdio(json!({"env": {"PLUGIN_DATA": "x"}})),
            stdio(json!({"env": {"A": 1}})),
            stdio(json!({"url": "https://example.com"})),
            stdio(json!({"extensions": 1})),
            json!({"command": "node"}),
            json!({"type": "http", "url": "https://example.com"}),
            json!({"type": "sse", "url": "https://example.com"}),
            http("http://example.com"),
            http("http://0.0.0.0/"),
            http("http://localhost.example.com/"),
            http("//example.com/"),
            http("ftp://example.com/"),
            http("https://a:b@example.com/"),
            http("https://@example.com/"),
            http("https://example.com/#"),
            json!({"type": "streamable-http", "url": "https://example.com", "headers": {"X-A": "1", "x-a": "2"}}),
            json!({"type": "streamable-http", "url": "https://example.com", "headers": {"X A": "1"}}),
            json!({"type": "streamable-http", "url": "https://example.com", "headers": {"X-A": "1\r\nB: 2"}}),
        ];
        let mut all: Map<String, Value> = good.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        all.extend(bad.iter().enumerate().map(|(i, v)| (format!("bad{i}"), v.clone())));
        write(&root, "mcp.json", &json!({"$schema": id("mcp"), "mcpServers": all}));
        let run = json!({"command": "./bin/a b", "args": ["${PLUGIN_DATA}/x"]});
        let hooks = json!({"Stop": [run, {"command": "a/b"}, {"command": "x", "timeout": 1}], "PreToolUse": [], "Notification": [run], "SessionStart": {}});
        write(&root, "hooks.json", &json!({"$schema": id("hooks"), "hooks": hooks}));
        let p = read(&root, &data).unwrap();
        let (r, d) = (root.display().to_string(), data.display().to_string());

        let mut names: Vec<_> = good.iter().map(|(k, _)| *k).collect();
        names.sort();
        assert_eq!(p.servers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), names, "{:?}", p.problems);
        assert_eq!(p.problems.iter().filter(|p| p.kind == "mcp_server").count(), bad.len());
        let of = |n: &str| p.servers.iter().find(|s| s.name == n).unwrap();
        let full = of("full");
        assert_eq!(full.args, [format!("{r}/x"), format!("{d}{r}"), "${HOME} $X ${PLUGIN_ROOTS}".into()]);
        assert_eq!((full.env["D"].as_str(), full.env["PLUGIN_ROOT"].as_str(), full.env["PLUGIN_DATA"].as_str()), (format!("{d}/d").as_str(), r.as_str(), d.as_str()));
        assert_eq!(full.cwd.as_deref(), data.join("deep").join("er").to_str());
        assert_eq!(of("file").command.as_deref(), root.join("bin").join("a b").to_str());
        assert_eq!((of("file").cwd.as_deref(), of("root").cwd.as_deref()), (root.join("sub").to_str(), root.join("sub").to_str()));
        assert_eq!((of("web").url.as_deref(), of("web").headers["X-A"].as_str()), (Some("https://example.com/mcp?a=$B"), "${PLUGIN_ROOT}"));

        assert_eq!(p.hooks.len(), 1);
        assert_eq!((p.hooks[0].event.as_str(), p.hooks[0].args.clone().unwrap()), ("Stop", vec![format!("{d}/x")]));
        assert_eq!(p.problems.iter().filter(|p| p.kind == "hook").count(), 5, "{:?}", p.problems);
        assert_eq!(p.caps.exec, ["./bin/a b", "./sub/../bin/a b", "node"]);
        assert_eq!(p.caps.network, ["127.8.0.1", "::1", "example.com", "localhost"]);
        assert!(p.does.contains(&"hook on Stop: runs \"./bin/a b\" ${PLUGIN_DATA}/x".to_string()), "{:?}", p.does);
    }

    #[test]
    fn a_bad_file_takes_only_its_own_part_away() {
        let (_t, root, data) = folders();
        write(&root, "plugin.json", &json!({"$schema": id("plugin"), "name": "kit"}));
        write(&root, "hooks.json", &json!({"$schema": id("hooks"), "hooks": {"Stop": [{"command": "x"}]}}));
        for mcp in [json!("{"), json!([]), json!({"$schema": id("mcp")}), json!({"$schema": id("hooks"), "mcpServers": {}}), json!({"$schema": id("mcp"), "mcpServers": {}, "x": 1})] {
            write(&root, "mcp.json", &mcp);
            let p = read(&root, &data).unwrap();
            assert_eq!((p.servers.len(), p.hooks.len(), p.problems.len()), (0, 1, 1), "{mcp}");
        }
        std::fs::remove_file(root.join("mcp.json")).unwrap();
        std::fs::create_dir(root.join("mcp.json")).unwrap();
        write(&root, "skills", &json!("a file"));
        // A plugin for 1.0.0 cannot have hooks for 1.1.0.
        write(&root, "plugin.json", &json!({"$schema": id("plugin").replace("1.1", "1.0"), "name": "kit"}));
        let p = read(&root, &data).unwrap();
        assert_eq!((p.hooks.len(), p.problems.len(), p.skills), (0, 3, false), "{:?}", p.problems);
    }

    #[cfg(unix)]
    #[test]
    fn links_out_of_the_plugin_are_left_out() {
        use std::os::unix::fs::symlink;
        let (_t, root, data) = folders();
        write(&data, "secret", &json!("s"));
        write(&root, "real/f", &json!("x"));
        for (to, at) in [("real/f", "inside"), ("real", "dir"), ("../data/secret", "out"), ("out", "chain"), ("..", "up"), ("gone", "dangling"), (".", "loop")] {
            symlink(to, root.join(at)).unwrap();
        }
        let (files, problems) = files(&root).unwrap();
        assert_eq!(files.iter().map(|(rel, _)| rel.display().to_string()).collect::<Vec<_>>(), ["dir/f", "inside", "real/f"]);
        assert_eq!(problems.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["chain", "dangling", "loop", "out", "up"]);
        // A plugin's own data folder can have links too.
        symlink("..", data.join("up")).unwrap();
        assert!(within(&data, "./up/kit").is_err() && within(&data, "./x").is_ok());
    }
}
