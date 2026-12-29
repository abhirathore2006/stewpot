//! Memory that is searched by meaning too (CLD-26), once the user named a model for it with `[memory] search_model`.
//!
//! The model turns each entry and the question into numbers, which are close to each other where the texts mean something
//! alike. They are kept in this process only: an entry that is erased leaves nothing behind.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use stewpot_protocol::MaskPlace;

use crate::interfaces::{MemoryEntry, MemoryStore};
use crate::masking::Masker;
use crate::memory::{MAX_ENTRY_BYTES, SCOPES};
use crate::runtime::Runtime;
use crate::session::lock;

/// How long the model has. After that the words alone decide.
const WAIT: Duration = Duration::from_secs(10);
/// Texts in one request.
const AT_ONCE: usize = 64;
/// Texts whose numbers are kept.
const MAX_KEPT: usize = 5000;
/// Most entries that are found by meaning alone.
const MOST: usize = 8;
/// How alike an entry has to be, and how much less than the best one it may be. Every text is a little like every other.
const LEAST: f32 = 0.2;
const BELOW_BEST: f32 = 0.2;

/// The numbers of texts, by a hash of the model and the text.
pub(crate) type Kept = Mutex<HashMap<String, Arc<Vec<f32>>>>;

/// The model that searches the user's memory, if they named one.
pub(crate) fn chosen(rt: &Runtime) -> Result<Option<String>, String> {
    let admin = rt.admin()?;
    Ok(crate::config::user_file(&rt.cfg.data_dir, &admin)?.memory.search_model.or(admin.cfg.memory.search_model))
}

/// The same for a session. One that was not to load the user's settings sends nothing to a model that they name.
pub(crate) fn chosen_for(rt: &Runtime, sources: &[stewpot_protocol::ConfigSource]) -> Result<Option<String>, String> {
    use stewpot_protocol::ConfigSource::{User, UserLimits};
    if sources.iter().any(|s| matches!(s, User | UserLimits)) {
        return chosen(rt);
    }
    let admin = rt.admin()?;
    Ok(if admin.locked("memory.search_model") { admin.cfg.memory.search_model } else { None })
}

/// A store that asks the model as well.
pub(crate) struct ByMeaning {
    store: Arc<dyn MemoryStore>,
    rt: Weak<Runtime>,
    model: String,
    /// What must not leave: as the model of the conversation has it, with what the project hides.
    mask: Arc<Masker>,
    /// Why the model did not help the last time.
    problem: Mutex<Option<String>>,
}

/// `store`, searched by meaning if there is a model for it. The program of a plugin searches its own way.
pub(crate) fn with(rt: &Arc<Runtime>, model: Option<String>, mask: impl FnOnce() -> Arc<Masker>, store: Arc<dyn MemoryStore>) -> Arc<dyn MemoryStore> {
    match model {
        Some(model) if store.kept_by().is_none() => Arc::new(ByMeaning { store, rt: Arc::downgrade(rt), model, mask: mask(), problem: Default::default() }),
        _ => store,
    }
}

/// How alike two texts are, from their numbers: 1 for the same.
fn alike(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return 0.0;
    }
    let long = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    let s = a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>() / (long(a) * long(b));
    if s.is_finite() { s } else { 0.0 }
}

/// Two lists as one. What is in both, or high in one, comes first.
fn together(words: Vec<MemoryEntry>, near: Vec<MemoryEntry>, limit: usize) -> Vec<MemoryEntry> {
    let mut all: Vec<(f32, MemoryEntry)> = vec![];
    for list in [words, near] {
        for (at, e) in list.into_iter().enumerate() {
            let worth = 1.0 / (60.0 + at as f32);
            match all.iter_mut().find(|(_, x)| x.id == e.id && x.scope == e.scope) {
                Some(there) => there.0 += worth,
                None => all.push((worth, e)),
            }
        }
    }
    all.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
    all.into_iter().take(limit).map(|x| x.1).collect()
}

impl ByMeaning {
    /// The numbers of texts, asked for where they are not known yet.
    async fn numbers(&self, rt: &Runtime, texts: &[String]) -> Result<Vec<Arc<Vec<f32>>>, String> {
        // Looked at each time, as the administrator may have changed it.
        crate::dispatch::approved(rt, &self.model).map_err(|e| e.message)?;
        let (provider, model) = rt.cfg.providers.resolve(&self.model).ok_or_else(|| rt.cfg.providers.missing(&self.model))?;
        let key = |t: &String| crate::ids::sha256_hex(format!("{}\n{t}", self.model).as_bytes());
        let mut found: Vec<Option<Arc<Vec<f32>>>> = { let kept = lock(&rt.longrun.meanings); texts.iter().map(|t| kept.get(&key(t)).cloned()).collect() };
        let new: Vec<usize> = (0..texts.len()).filter(|i| found[*i].is_none()).collect();
        for some in new.chunks(AT_ONCE) {
            let got = provider.embed(&model, &some.iter().map(|i| texts[*i].clone()).collect::<Vec<_>>()).await.map_err(|e| e.to_string())?;
            if got.len() != some.len() {
                return Err("the model did not answer for every text".into());
            }
            let mut kept = lock(&rt.longrun.meanings);
            if kept.len() + got.len() > MAX_KEPT {
                kept.clear();
            }
            for (i, v) in some.iter().zip(got) {
                let v = Arc::new(v);
                kept.insert(key(&texts[*i]), v.clone());
                found[*i] = Some(v);
            }
        }
        Ok(found.into_iter().flatten().collect())
    }

    /// The entries that mean something like the question, best first.
    async fn near(&self, query: &str) -> Result<Vec<MemoryEntry>, String> {
        let rt = self.rt.upgrade().ok_or("Stewpot is stopping")?;
        let mut all = vec![];
        for scope in SCOPES {
            all.extend(self.store.list(scope).await.unwrap_or_default());
        }
        if all.is_empty() {
            return Ok(vec![]);
        }
        // Files can be edited by hand, so what must not leave is looked for again.
        let known = rt.cfg.secrets.known_values();
        let leaves = |t: &str| {
            let mut t = self.mask.at(MaskPlace::Model).text(&crate::memory::scrub_secrets(t, &known).0).into_owned();
            // Cut last: half a secret looks like none.
            t.truncate((0..=t.len().min(MAX_ENTRY_BYTES)).rev().find(|i| t.is_char_boundary(*i)).unwrap_or(0));
            t
        };
        let texts: Vec<String> = std::iter::once(leaves(query)).chain(all.iter().map(|e| leaves(&e.text))).collect();
        let numbers = self.numbers(&rt, &texts).await?;
        let mut scored: Vec<(f32, MemoryEntry)> = numbers[1..].iter().map(|v| alike(&numbers[0], v)).zip(all).collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
        let least = scored.first().map_or(LEAST, |s| (s.0 - BELOW_BEST).max(LEAST));
        Ok(scored.into_iter().take(MOST).filter(|s| s.0 >= least).map(|s| s.1).collect())
    }
}

#[async_trait]
impl MemoryStore for ByMeaning {
    async fn search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<MemoryEntry>> {
        let words = self.store.search(query, limit).await?;
        if query.trim().is_empty() {
            return Ok(words);
        }
        let near = tokio::time::timeout(WAIT, self.near(query)).await.unwrap_or_else(|_| Err("the model did not answer in time".into()));
        *lock(&self.problem) = near.as_ref().err().map(|why| why.chars().map(|c| if c.is_control() { ' ' } else { c }).take(300).collect());
        Ok(together(words, near.unwrap_or_default(), limit))
    }

    fn note(&self) -> Option<String> {
        lock(&self.problem).as_ref().map(|why| format!("Only words were looked for, as {} did not help: {why}", self.model))
    }

    async fn write(&self, entry: MemoryEntry) -> anyhow::Result<()> {
        self.store.write(entry).await
    }
    async fn list(&self, scope: &str) -> anyhow::Result<Vec<MemoryEntry>> {
        self.store.list(scope).await
    }
    async fn delete(&self, scope: &str, id: &str) -> anyhow::Result<bool> {
        self.store.delete(scope, id).await
    }
    async fn undo(&self, scope: &str, id: &str) -> anyhow::Result<bool> {
        self.store.undo(scope, id).await
    }
    async fn erase(&self, scope: &str, id: &str) -> anyhow::Result<bool> {
        self.store.erase(scope, id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_words_and_meaning_find_is_one_list() {
        let e = |id: &str| MemoryEntry { id: id.into(), scope: "user".into(), ..Default::default() };
        let ids = |v: Vec<MemoryEntry>| v.into_iter().map(|e| e.id).collect::<Vec<_>>().join(" ");
        assert_eq!(ids(together(vec![e("a"), e("b")], vec![e("c"), e("b")], 9)), "b a c");
        assert_eq!(ids(together(vec![e("a"), e("b")], vec![e("c")], 2)), "a c");
        assert!(alike(&[1.0, 0.0], &[2.0, 0.0]) > 0.99 && alike(&[1.0, 0.0], &[0.0, 1.0]) < 0.01);
        assert_eq!((alike(&[0.0], &[0.0]), alike(&[1.0], &[1.0, 1.0])), (0.0, 0.0));
    }
}
