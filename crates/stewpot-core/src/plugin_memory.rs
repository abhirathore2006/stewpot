//! Memory that the program of a plugin keeps (PLG-15), once the user chose it with `[memory] plugin`.
//!
//! What agents and people save goes to the program instead of into files, secrets gone as always. What it gives back is
//! text that nobody here has seen before: it is limited, and its origin says that it came through the plugin, so that a
//! session which reads it has read something from outside.

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stewpot_protocol::ProgramPart;

use crate::interfaces::{MemoryEntry, MemoryStore};
use crate::memory::{valid_id, FileMemoryStore, MAX_ENTRIES_PER_SCOPE, MAX_ENTRY_BYTES, SCOPES};
use crate::programs::For;
use crate::runtime::Runtime;
use crate::session::lock;

/// How long it has for an answer. A session waits for it to open.
const WAIT: Duration = Duration::from_secs(10);
/// Longest origin, in characters.
const MAX_ORIGIN: usize = 1000;

/// `[memory]`: who keeps memory, and what searches it. In the user's and the administrator's file only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryToml {
    /// A plugin whose program does it, as `PLUGIN.NAME`. Otherwise it is files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    /// A model that compares texts by meaning, as `PROVIDER/MODEL`. What is remembered is sent to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_model: Option<String>,
}

impl MemoryToml {
    pub(crate) fn check(&self) -> Result<(), String> {
        match &self.plugin {
            Some(p) if !p.split_once('.').is_some_and(|(a, b)| !a.trim().is_empty() && !b.trim().is_empty()) => Err("[memory] plugin is written as PLUGIN.NAME".into()),
            _ => match &self.search_model {
                Some(m) if m.starts_with(crate::external_agents::PREFIX) || !m.split_once('/').is_some_and(|(a, b)| !a.trim().is_empty() && !b.trim().is_empty()) => Err("[memory] search_model is written as PROVIDER/MODEL".into()),
                _ => Ok(()),
            },
        }
    }
}

/// Who keeps the user's memory, if not files.
pub(crate) fn chosen(rt: &Runtime) -> Result<Option<String>, String> {
    let admin = rt.admin()?;
    Ok(crate::config::user_file(&rt.cfg.data_dir, &admin)?.memory.plugin.or(admin.cfg.memory.plugin))
}

/// The same for a session. One that was not to load the user's settings knows nothing of their choice, unless what holds for
/// everybody is locked.
pub(crate) fn chosen_for(rt: &Runtime, sources: &[stewpot_protocol::ConfigSource]) -> Result<Option<String>, String> {
    use stewpot_protocol::ConfigSource::{User, UserLimits};
    if sources.iter().any(|s| matches!(s, User | UserLimits)) {
        return chosen(rt);
    }
    let admin = rt.admin()?;
    Ok(if admin.locked("memory.plugin") { admin.cfg.memory.plugin } else { None })
}

/// An entry as programs know it.
#[derive(Serialize, Deserialize)]
struct Item {
    space: String,
    id: String,
    text: String,
    #[serde(default)]
    origin: String,
    #[serde(default)]
    created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at: Option<String>,
}

/// A space as the program knows it. What different users of one Stewpot save is kept apart, and it does not learn who they are.
fn space_of(owner: &str, space: &str) -> String {
    format!("{}/{space}", &crate::ids::sha256_hex(owner.as_bytes())[..12])
}

/// Memory as the program of a plugin has it.
pub(crate) struct OfProgram {
    rt: Weak<Runtime>,
    owner: String,
    /// `PLUGIN.NAME`, or `client.NAME` for a connected program.
    by: String,
    /// A connected program does it (SDK-8).
    served: bool,
    /// It knows which spaces there are. Its files are not touched.
    files: FileMemoryStore,
    /// Why the last answer did not come.
    problem: Mutex<Option<String>>,
    /// Why it is not asked at all.
    off: Option<String>,
    /// The plugin's flags in the session, if it is one.
    flags: Option<std::collections::BTreeMap<String, bool>>,
}

impl OfProgram {
    pub fn new(rt: &Arc<Runtime>, owner: &str, by: &str, files: FileMemoryStore) -> Self {
        OfProgram { rt: Arc::downgrade(rt), owner: owner.into(), by: by.into(), served: false, files, problem: Default::default(), off: None, flags: None }
    }

    /// Memory that a connected program serves by this name.
    pub fn of_client(rt: &Arc<Runtime>, owner: &str, name: &str, files: FileMemoryStore) -> Self {
        OfProgram { served: true, ..Self::new(rt, owner, &format!("{}{name}", crate::provider::CLIENT_PREFIX), files) }
    }

    /// For a session that does not have the plugin.
    pub fn off(self, why: Option<String>) -> Self {
        OfProgram { problem: Mutex::new(why.clone()), off: why, ..self }
    }

    /// For a session with these flags.
    pub fn with_flags(mut self, all: &[stewpot_protocol::FlagState]) -> Self {
        self.flags = self.by.split_once('.').map(|(plugin, _)| crate::plugins::flags_of(plugin, all));
        self
    }

    async fn ask(&self, input: Value) -> anyhow::Result<Value> {
        let done = match &self.off {
            Some(why) => Err(why.clone()),
            None => match self.rt.upgrade() {
                Some(rt) if self.served => crate::client_parts::ask_memory(&rt, &self.owner, self.client().unwrap_or_default(), input, WAIT).await,
                Some(rt) => ask(&rt, For::flags(&self.owner, self.flags.clone()), &self.by, input).await,
                None => Err("Stewpot is stopping".into()),
            },
        };
        *lock(&self.problem) = done.as_ref().err().cloned();
        done.map_err(anyhow::Error::msg)
    }

    fn space(&self, scope: &str) -> anyhow::Result<String> {
        Ok(space_of(&self.owner, &self.files.space(scope)?))
    }

    async fn done(&self, op: &str, scope: &str, id: &str) -> anyhow::Result<bool> {
        if !valid_id(id) {
            return Ok(false);
        }
        let v = self.ask(json!({"op": op, "space": self.space(scope)?, "id": id})).await?;
        v["done"].as_bool().ok_or_else(|| anyhow::anyhow!("{} did not say whether it did that", self.who()))
    }

    /// The name of the connected program that does it, if it is one.
    fn client(&self) -> Option<&str> {
        self.by.strip_prefix(crate::provider::CLIENT_PREFIX).filter(|_| self.served)
    }

    /// For what goes wrong.
    fn who(&self) -> String {
        self.client().map_or_else(|| format!("the plugin {}", self.by), |n| format!("the program that serves memory {n}"))
    }

    fn mark(&self) -> String {
        match self.client() {
            Some(name) => format!("updated by program {name}; {}", crate::untrusted::IN_MEMORY),
            None => format!("updated by plugin {}; {}", self.by, crate::untrusted::IN_MEMORY),
        }
    }

    /// What came back, as far as it is entries of the spaces that were asked for.
    fn taken(&self, v: &Value, spaces: &[(&str, String)], most: usize) -> anyhow::Result<Vec<MemoryEntry>> {
        let all = v["entries"].as_array().ok_or_else(|| anyhow::anyhow!("{} gave no entries", self.who()))?;
        let line = |s: &str, most: usize| s.chars().map(|c| if c.is_control() { ' ' } else { c }).take(most).collect::<String>();
        let fits = |i: Item| {
            let scope = spaces.iter().find(|(_, s)| *s == i.space)?.0;
            let text = i.text.trim();
            if !valid_id(&i.id) || text.is_empty() || text.len() > MAX_ENTRY_BYTES {
                return None;
            }
            let said = line(&i.origin, MAX_ORIGIN);
            let origin = if said.trim().is_empty() { self.mark() } else { format!("{}; {}", said.trim(), self.mark()) };
            let at = time::OffsetDateTime::parse(&i.created_at, &time::format_description::well_known::Rfc3339).map_or(String::new(), |_| i.created_at.clone());
            let expires_at = i.expires_at.filter(|t| crate::ids::moment(t).is_some());
            Some(MemoryEntry { id: i.id, scope: scope.into(), text: text.into(), origin, created_at: at, expires_at }).filter(|e| !e.is_over())
        };
        Ok(all.iter().filter_map(|i| Item::deserialize(i).ok()).filter_map(fits).take(most).collect())
    }
}

async fn ask(rt: &Arc<Runtime>, whose: For<'_>, by: &str, input: Value) -> Result<Value, String> {
    let there = crate::plugins::offered_memory(&rt.cfg.data_dir, &rt.admin()?);
    let (plugin, name, _) = there.into_iter().find(|(p, n, _)| by == format!("{p}.{n}")).ok_or_else(|| format!("no plugin that is on keeps memory as {by}"))?;
    crate::programs::ask_for(rt, whose, &plugin, ProgramPart::Memory, &name, input, WAIT).await
}

#[async_trait]
impl MemoryStore for OfProgram {
    async fn write(&self, mut e: MemoryEntry) -> anyhow::Result<()> {
        if e.id.is_empty() {
            e.id = crate::ids::new_id("mem");
        }
        if e.created_at.is_empty() {
            e.created_at = crate::ids::now();
        }
        anyhow::ensure!(valid_id(&e.id), "invalid memory id {:?}", e.id);
        anyhow::ensure!(!e.text.trim().is_empty(), "memory entry is empty");
        anyhow::ensure!(e.text.len() <= MAX_ENTRY_BYTES, "memory entries are limited to {MAX_ENTRY_BYTES} bytes");
        let there = self.list(&e.scope).await?;
        anyhow::ensure!(there.len() < MAX_ENTRIES_PER_SCOPE || there.iter().any(|x| x.id == e.id), "the {} memory scope is full ({MAX_ENTRIES_PER_SCOPE} entries); delete some first", e.scope);
        // It is put there again when the entry comes back.
        let origin = e.origin.replace(&format!("; {}", self.mark()), "").replace(&self.mark(), "");
        let entry = Item { space: self.space(&e.scope)?, id: e.id, text: e.text, origin, created_at: e.created_at, expires_at: e.expires_at };
        self.ask(json!({"op": "write", "entry": entry})).await.map(|_| ())
    }

    async fn list(&self, scope: &str) -> anyhow::Result<Vec<MemoryEntry>> {
        let space = self.space(scope)?;
        let v = self.ask(json!({"op": "list", "spaces": [space]})).await?;
        let mut all = self.taken(&v, &[(scope, space)], usize::MAX)?;
        all.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        // The newest are the ones that somebody looks for.
        all.drain(..all.len().saturating_sub(MAX_ENTRIES_PER_SCOPE));
        Ok(all)
    }

    async fn search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<MemoryEntry>> {
        let spaces: Vec<_> = SCOPES.iter().filter_map(|s| Some((*s, self.space(s).ok()?))).collect();
        let v = self.ask(json!({"op": "search", "spaces": spaces.iter().map(|s| &s.1).collect::<Vec<_>>(), "query": query, "limit": limit})).await?;
        self.taken(&v, &spaces, limit)
    }

    async fn delete(&self, scope: &str, id: &str) -> anyhow::Result<bool> {
        self.done("delete", scope, id).await
    }

    async fn undo(&self, scope: &str, id: &str) -> anyhow::Result<bool> {
        self.done("undo", scope, id).await
    }

    async fn erase(&self, scope: &str, id: &str) -> anyhow::Result<bool> {
        self.done("erase", scope, id).await
    }

    fn kept_by(&self) -> Option<(String, Option<String>)> {
        Some((self.by.clone(), lock(&self.problem).clone()))
    }
}

/// What `stewpot memory store` does.
impl crate::Engine {
    /// The plugins that can keep memory, as `PLUGIN.NAME`, with what they say of it.
    pub fn memory_plugins(&self) -> Result<Vec<(String, String)>, String> {
        let all = crate::plugins::offered_memory(&self.config().data_dir, &self.inner.admin()?);
        Ok(all.into_iter().map(|(p, n, about)| (format!("{p}.{n}"), about)).collect())
    }

    /// Who keeps memory now, if not files.
    pub fn memory_plugin(&self) -> Result<Option<String>, String> {
        chosen(&self.inner)
    }

    /// Whether the plugin `by` answers.
    pub async fn memory_try(&self, owner: &str, by: &str) -> Result<(), String> {
        let v = ask(&self.inner, (owner, None).into(), by, json!({"op": "list", "spaces": [space_of(owner, "user")]})).await?;
        v["entries"].is_array().then_some(()).ok_or_else(|| format!("the plugin {by} gave no entries"))
    }

    /// Give the entries that are in files to the plugin `by`, and say how many. The files stay. Those of single
    /// sessions are left out.
    pub async fn memory_copy(&self, owner: &str, by: &str) -> Result<usize, String> {
        let all = FileMemoryStore::everything(&self.config().memory_root(), owner).map_err(|e| e.to_string())?;
        let n = all.len();
        for (at, (space, e)) in all.into_iter().enumerate() {
            let entry = Item { space: space_of(owner, &space), id: e.id, text: e.text, origin: e.origin, created_at: e.created_at, expires_at: e.expires_at };
            ask(&self.inner, (owner, None).into(), by, json!({"op": "write", "entry": entry})).await.map_err(|e| format!("{e} ({at} of {n} entries were copied)"))?;
        }
        Ok(n)
    }
}
