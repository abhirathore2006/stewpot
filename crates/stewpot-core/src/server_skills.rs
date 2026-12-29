//! Skills that MCP servers publish (MCP-15 to MCP-17, SKL-3). A server's are used only if its entry says so, and
//! each only after the user allowed it. That holds for one exact set of files: when any of them changes, the user is
//! asked again. Nothing is loaded before it is needed, and nothing is used that is not what the server announced.
//!
//! They are called `SERVER:NAME`, so none can stand in for another.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stewpot_protocol::{ConfigItem, McpServerSpec};

use crate::ids::sha256_hex;
use crate::interfaces::{PublishedFile, PublishedSkill, SkillInfo, SkillServer};
use crate::questions::{Answer, AskUser, Question};
use crate::skills::{parse_frontmatter, unquote, valid_name, MAX_DESCRIPTION_CHARS, MAX_SKILLS, MAX_SKILL_BYTES};
use crate::store::{put_json, read_json, wait_lock, Store};

/// What the user allowed.
pub(crate) const RECORD: &str = "server-skills.json";
const LOCK: &str = "server-skills";
/// Files of one skill, and their size together.
const MAX_FILES: usize = 512;
const MAX_BYTES: u64 = 16 * 1024 * 1024;
const USER_ONLY: &str = "disable-model-invocation";
const MAIN: &str = "SKILL.md";

/// A skill at a server.
#[derive(Clone)]
pub struct Served {
    /// Name, description, origin and the hash of its `SKILL.md`.
    pub info: SkillInfo,
    /// Its own name for the user, and what the server said of it.
    description: String,
    user_only: Option<String>,
    server: String,
    uri: String,
    /// By path in the skill's folder.
    files: BTreeMap<String, PublishedFile>,
    /// Whose it is, where it is, and what it is made of.
    key: String,
    set: String,
    from: Arc<dyn SkillServer>,
    store: Arc<dyn Store>,
}

impl std::fmt::Debug for Served {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Served").field("info", &self.info).field("set", &self.set).finish()
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Allowed {
    /// The set of files that was allowed, by skill.
    #[serde(default)]
    skills: BTreeMap<String, OfUser>,
}

#[derive(Serialize, Deserialize)]
struct OfUser {
    /// For whoever reads the file.
    skill: String,
    set: String,
    at: String,
}

fn one_line(t: &str) -> String {
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A path in the skill's folder that means the same everywhere.
fn clean(path: &str) -> bool {
    let odd = |c: char| c.is_control() || matches!(c, '\\' | ':' | '%' | '?' | '#' | '*' | '"' | '<' | '>' | '|');
    path.len() <= 512 && !path.contains(odd) && path.split('/').all(|p| !p.is_empty() && !p.starts_with(' ') && !p.ends_with(['.', ' ']))
}

fn is_hash(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// What a server announces, checked.
fn take(p: PublishedSkill, server: &McpServerSpec, owner: &str, from: &Arc<dyn SkillServer>, store: &Arc<dyn Store>) -> Result<Served, String> {
    let text = |k: &str| p.frontmatter.get(k).and_then(Value::as_str).map(one_line).filter(|t| !t.is_empty());
    let name = text("name").ok_or("it has no name")?;
    let description = text("description").ok_or("it has no description")?;
    let odd = |c: char| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`');
    if p.uri.len() > 1000 || p.uri.contains(odd) {
        return Err("its address is not usable".into());
    }
    let folder = p.uri.strip_suffix(MAIN).filter(|f| f.ends_with('/')).ok_or("its address is not that of a SKILL.md")?;
    if !valid_name(&name) || folder.trim_end_matches('/').rsplit('/').next() != Some(name.as_str()) {
        return Err("its name is not usable, or not that of its folder".into());
    }
    let announced = p.files.ok_or("the server does not say what its files are, so a change would not be noticed")?;
    if announced.len() > MAX_FILES || announced.iter().try_fold(0u64, |n, f| n.checked_add(f.size)).is_none_or(|n| n > MAX_BYTES) {
        return Err(format!("it has more than {MAX_FILES} files or {} MB", MAX_BYTES / 1024 / 1024));
    }
    let (mut files, mut seen) = (BTreeMap::new(), HashSet::new());
    for f in announced {
        let path = f.uri.strip_prefix(folder).filter(|p| clean(p)).ok_or("a file of it has an address that is not usable")?.to_string();
        if !f.digest.strip_prefix("sha256:").is_some_and(is_hash) {
            return Err(format!("{path} has no usable digest"));
        }
        // Two that only differ in case are one file on some computers.
        if !seen.insert(path.to_lowercase()) {
            return Err(format!("{path} is there twice"));
        }
        files.insert(path, f);
    }
    let main = files.get(MAIN).ok_or("its files lack the SKILL.md")?;
    if main.size > MAX_SKILL_BYTES as u64 {
        return Err(format!("SKILL.md is larger than {MAX_SKILL_BYTES} bytes"));
    }
    let hash = main.digest.trim_start_matches("sha256:").to_string();
    let set: Vec<_> = files.values().map(|f| (&f.uri, &f.digest, f.size)).collect();
    let set = sha256_hex(json!([p.frontmatter, set]).to_string().as_bytes());
    let place = json!([owner, server.name, server.command, server.args, server.url, p.uri]);
    // The list of skills in the prompt has tags of its own.
    let shown: String = description.replace(['<', '>'], " ").chars().take(MAX_DESCRIPTION_CHARS).collect();
    Ok(Served {
        info: SkillInfo {
            name: format!("{}:{name}", server.name),
            description: shown,
            origin: format!("mcp:{}", server.name),
            hash,
            path: None,
            extra_fields: p.frontmatter.as_object().into_iter().flat_map(|o| o.keys()).filter(|k| *k != "name" && *k != "description").take(20).map(|k| k.chars().take(64).collect()).collect(),
        },
        description,
        user_only: text_of(&p.frontmatter, USER_ONLY),
        server: server.name.clone(),
        uri: p.uri,
        files,
        key: sha256_hex(place.to_string().as_bytes()),
        set,
        from: from.clone(),
        store: store.clone(),
    })
}

fn text_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string).trim().to_string())
}

/// The skills of a server that a session can use, and what to say about each.
pub(crate) async fn of_server(
    from: Arc<dyn SkillServer>,
    server: &McpServerSpec,
    owner: &str,
    store: &Arc<dyn Store>,
    disabled: &[String],
    items: &mut Vec<ConfigItem>,
    skipped: &mut Vec<ConfigItem>,
) -> Vec<Served> {
    let origin = format!("mcp:{}", server.name);
    let item = |name: &str, note: String| ConfigItem { kind: "skill".into(), name: name.into(), origin: origin.clone(), note: Some(note) };
    if !server.skills {
        skipped.push(item(&server.name, "the server has skills; to use them, write skills = true at the server in your config.toml".into()));
        return vec![];
    }
    let announced = match from.list().await {
        Ok(a) => a,
        Err(e) => {
            skipped.push(item(&server.name, format!("its skills could not be listed: {e}")));
            return vec![];
        }
    };
    let mut out: Vec<Served> = vec![];
    if announced.len() > MAX_SKILLS {
        skipped.push(item(&server.name, format!("the server has more than {MAX_SKILLS} skills; the others are not offered")));
    }
    for p in announced.into_iter().take(MAX_SKILLS) {
        let uri: String = p.uri.chars().filter(|c| !c.is_control()).take(200).collect();
        let s = match take(p, server, owner, &from, store) {
            Ok(s) => s,
            Err(why) => {
                skipped.push(item(&uri, why));
                continue;
            }
        };
        let why_not = if disabled.contains(&s.info.name) {
            "disabled in config".to_string()
        } else if out.iter().any(|o| o.info.name == s.info.name) {
            "the server has another one of this name".into()
        } else if s.user_only.as_deref() == Some("true") {
            "it says that the model may not choose it: not offered".into()
        } else {
            items.push(item(&s.info.name, format!("sha256:{}; you are asked before it is first used", &s.info.hash[..16])));
            out.push(s);
            continue;
        };
        skipped.push(item(&s.info.name, why_not));
    }
    out
}

impl Served {
    /// The other files, by path.
    pub(crate) fn others(&self) -> Vec<&str> {
        self.files.keys().map(String::as_str).filter(|f| *f != MAIN).collect()
    }

    /// Goes on only if the user allowed exactly this, now or before.
    pub(crate) async fn allowed(&self, ask: Option<&dyn AskUser>) -> Result<(), String> {
        let known: Allowed = read_json(&*self.store, RECORD).map_err(|e| e.to_string())?;
        let before = known.skills.get(&self.key);
        if before.is_some_and(|o| o.set == self.set) {
            return Ok(());
        }
        let size: u64 = self.files.values().map(|f| f.size).sum();
        let about: String = self.description.chars().take(MAX_DESCRIPTION_CHARS).collect();
        let message = format!(
            "{}The agent wants to use the skill {} of this server: “{about}”. It has {} {} with {} KB. The server wrote it, and nobody has checked it. Allow it?",
            if before.is_some() { "This skill CHANGED since you allowed it. " } else { "" },
            self.info.name,
            self.files.len(),
            if self.files.len() == 1 { "file" } else { "files" },
            size.div_ceil(1024),
        );
        let q = Question { server: self.server.clone(), message, fields: vec![], url: None };
        match ask {
            Some(ask) => match ask.ask(q).await {
                Answer::Accept(_) => self.remember().map_err(|e| format!("could not note that the skill is allowed: {e}")),
                Answer::Decline => Err(format!("the user does not allow the skill {}", self.info.name)),
                _ => Err(format!("the skill {} needs the user's permission, and nobody gave it", self.info.name)),
            },
            None => Err(format!("the skill {} needs the user's permission, and nobody can be asked here", self.info.name)),
        }
    }

    fn remember(&self) -> std::io::Result<()> {
        let _held = wait_lock(&*self.store, LOCK)?;
        let mut all: Allowed = read_json(&*self.store, RECORD)?;
        all.skills.insert(self.key.clone(), OfUser { skill: self.info.name.clone(), set: self.set.clone(), at: crate::ids::now() });
        put_json(&*self.store, RECORD, &all)
    }

    async fn file(&self, path: &str) -> Result<Vec<u8>, String> {
        let f = self.files.get(path).ok_or_else(|| format!("the skill has no file {path}"))?;
        let bytes = self.from.read(&f.uri, f.size as usize).await?;
        if bytes.len() as u64 != f.size || format!("sha256:{}", sha256_hex(&bytes)) != f.digest {
            return Err(format!("{path} of the skill {} is not what the server announced; a new session sees what it announces now", self.info.name));
        }
        Ok(bytes)
    }

    /// The instructions.
    pub(crate) async fn body(&self) -> Result<String, String> {
        let text = String::from_utf8(self.file(MAIN).await?).map_err(|_| "SKILL.md is not UTF-8")?;
        let (head, body) = parse_frontmatter(&text).ok_or("SKILL.md has no frontmatter block")?;
        // Another reader of YAML drops a comment behind the value.
        let same = |k: &str, v: &str| head.get(k).is_some_and(|h| one_line(h) == v || h.match_indices(" #").any(|(i, _)| one_line(&unquote(&h[..i])) == v));
        let name = self.info.name.rsplit(':').next().unwrap_or_default();
        if !same("name", name) || !same("description", &self.description) || !self.user_only.as_deref().map_or_else(|| head.get(USER_ONLY).is_none(), |v| same(USER_ONLY, v)) {
            return Err(format!("the SKILL.md of {} says something else about itself than the server did", self.info.name));
        }
        Ok(body)
    }

    /// Put files into a new folder in the scratchpad. `wanted` has paths, folders that end with `/`, or `*`.
    /// They are gathered beside the scratchpad, where commands cannot redirect them.
    pub(crate) async fn fetch(&self, wanted: &[String], scratch: &Path) -> Result<PathBuf, String> {
        let mut paths: Vec<&str> = vec![];
        for w in wanted {
            let more: Vec<&str> = self.files.keys().map(String::as_str).filter(|f| w == "*" || f == w || w.ends_with('/') && f.starts_with(w.as_str())).collect();
            if more.is_empty() {
                return Err(format!("the skill has no file {w}"));
            }
            paths.extend(more);
        }
        paths.sort_unstable();
        paths.dedup();
        let mut got = vec![];
        for p in paths {
            got.push((p.to_string(), self.file(p).await?));
        }
        let scratch = scratch.to_path_buf();
        let write = move || -> std::io::Result<PathBuf> {
            let name = crate::ids::new_id("skill");
            let (staging, to) = (scratch.parent().unwrap_or(&scratch).join(format!(".{name}")), scratch.join(&name));
            let done = got.iter().try_for_each(|(path, bytes)| {
                let at = staging.join(path);
                std::fs::create_dir_all(at.parent().unwrap_or(&staging))?;
                std::fs::write(at, bytes)
            });
            let done = done.and_then(|()| std::fs::rename(&staging, &to));
            if done.is_err() {
                let _ = std::fs::remove_dir_all(&staging);
            }
            done.map(|()| to)
        };
        tokio::task::spawn_blocking(write).await.map_err(|e| e.to_string())?.map_err(|e| format!("could not write the skill's files: {e}"))
    }

    /// Where the server has it.
    pub(crate) fn uri(&self) -> &str {
        &self.uri
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Shut;

    #[async_trait::async_trait]
    impl SkillServer for Shut {
        async fn list(&self) -> Result<Vec<PublishedSkill>, String> {
            Ok(vec![])
        }
        async fn read(&self, _: &str, _: usize) -> Result<Vec<u8>, String> {
            Err("shut".into())
        }
    }

    #[test]
    fn only_usable_skills_are_offered() {
        let dir = tempfile::tempdir().unwrap();
        let store: Arc<dyn Store> = Arc::new(crate::store::FileStore::new(dir.path()));
        let server: McpServerSpec = serde_json::from_value(json!({"name": "docs", "url": "https://a.test", "skills": true})).unwrap();
        let hash = format!("sha256:{}", "a".repeat(64));
        let good = json!({"uri": "skill://a/b/SKILL.md", "name": "b", "files": [["skill://a/b/SKILL.md", hash, 10], ["skill://a/b/x/y.py", hash, 10]]});
        let of = |v: &Value| {
            let files = v["files"].as_array().map(|a| a.iter().map(|f| PublishedFile { uri: f[0].as_str().unwrap().into(), digest: f[1].as_str().unwrap().into(), size: f[2].as_u64().unwrap() }).collect());
            let p = PublishedSkill { uri: v["uri"].as_str().unwrap().into(), frontmatter: json!({"name": v["name"], "description": v.get("d").cloned().unwrap_or(json!("does b"))}), files };
            take(p, &server, "me", &(Arc::new(Shut) as Arc<dyn SkillServer>), &store)
        };
        let s = of(&good).unwrap();
        assert_eq!((s.info.name.as_str(), s.info.origin.as_str(), s.others()), ("docs:b", "mcp:docs", vec!["x/y.py"]));
        let with = |f: &dyn Fn(&mut Value)| {
            let mut v = good.clone();
            f(&mut v);
            of(&v)
        };
        type Change<'a> = &'a dyn Fn(&mut Value);
        // Whatever changes, what was allowed is something else.
        for change in [&(|v: &mut Value| v["files"][1][2] = json!(11)) as Change, &|v| v["files"][1][1] = json!(format!("sha256:{}", "b".repeat(64))), &|v| v["d"] = json!("does c"), &|v| v["files"][1][0] = json!("skill://a/b/x/z.py")] {
            let other = with(change).unwrap();
            assert!(other.key == s.key && other.set != s.set);
        }
        let file = |v: &mut Value, uri: &str| v["files"].as_array_mut().unwrap().push(json!([uri, hash, 1]));
        let bad: [(&str, Change); 15] = [
            ("its files", &|v| v["files"] = Value::Null),
            ("lack the SKILL.md", &|v| drop(v["files"].as_array_mut().unwrap().remove(0))),
            ("name", &|v| v["name"] = json!("c")),
            ("no description", &|v| v["d"] = json!(" ")),
            ("address", &|v| v["uri"] = json!("skill://a/b/OTHER.md")),
            ("address", &|v| v["uri"] = json!("skill://a\" folder=\"/b/SKILL.md")),
            ("digest", &|v| v["files"][1][1] = json!("sha256:abc")),
            ("more than", &|v| v["files"][1][2] = json!(u64::MAX)),
            ("larger", &|v| v["files"][0][2] = json!(MAX_SKILL_BYTES + 1)),
            ("twice", &|v| file(v, "skill://a/b/X/Y.py")),
            ("not usable", &|v| file(v, "skill://a/b/../c")),
            ("not usable", &|v| file(v, "skill://a/c/d")),
            ("not usable", &|v| file(v, "skill://a/b//d")),
            ("not usable", &|v| file(v, "skill://a/b/c\\d")),
            ("not usable", &|v| file(v, "skill://a/b/%2e%2e/d")),
        ];
        for (why, change) in bad {
            let e = with(change).unwrap_err();
            assert!(e.contains(why), "{why}: {e}");
        }
    }
}
