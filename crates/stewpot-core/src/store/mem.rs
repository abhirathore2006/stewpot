//! A store in memory, for tests and for sessions that should leave nothing behind.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use stewpot_protocol::SessionId;

use super::{check_key, LogWriter, OpenedLog, Store, StoreLock};

#[derive(Default)]
struct State {
    records: BTreeMap<String, Vec<u8>>,
    logs: BTreeMap<String, Vec<String>>,
    held: HashSet<String>,
}

/// Everything in one process's memory. Clones share the same state.
#[derive(Clone, Default)]
pub struct MemStore {
    state: Arc<Mutex<State>>,
}

impl MemStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// A separate copy of what is stored now, with nothing held open: what another process
    /// would find if this one died at this moment.
    pub fn snapshot(&self) -> Self {
        let state = self.lock();
        let copy = State { records: state.records.clone(), logs: state.logs.clone(), held: HashSet::new() };
        MemStore { state: Arc::new(Mutex::new(copy)) }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn hold(&self, name: String) -> Option<Held> {
        self.lock().held.insert(name.clone()).then(|| Held { store: self.clone(), name })
    }
}

struct Held {
    store: MemStore,
    name: String,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.store.lock().held.remove(&self.name);
    }
}
impl StoreLock for Held {}

struct MemLog {
    id: String,
    held: Held,
}

impl LogWriter for MemLog {
    fn append(&mut self, seq: u64, line: &str) -> io::Result<()> {
        let mut state = self.held.store.lock();
        let log = state.logs.entry(self.id.clone()).or_default();
        if seq != log.len() as u64 + 1 {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("expected entry {}, got {seq}", log.len() + 1)));
        }
        log.push(line.to_string());
        Ok(())
    }

    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Store for MemStore {
    fn name(&self) -> &str {
        "memory"
    }

    fn open_log(&self, id: &SessionId) -> io::Result<Option<OpenedLog>> {
        check_key(&id.0)?;
        let Some(held) = self.hold(format!("log:{}", id.0)) else { return Ok(None) };
        let lines = self.lock().logs.entry(id.0.clone()).or_default().clone();
        Ok(Some((Box::new(MemLog { id: id.0.clone(), held }), lines)))
    }

    fn read_log(&self, id: &SessionId) -> io::Result<Vec<String>> {
        check_key(&id.0)?;
        Ok(self.lock().logs.get(&id.0).cloned().unwrap_or_default())
    }

    fn delete_session(&self, id: &SessionId) -> io::Result<bool> {
        check_key(&id.0)?;
        let Some(_held) = self.hold(format!("log:{}", id.0)) else { return Ok(false) };
        let below = format!("sessions/{}/", id.0);
        let mut state = self.lock();
        state.logs.remove(&id.0);
        state.records.retain(|k, _| !k.starts_with(&below));
        Ok(true)
    }

    fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        check_key(key)?;
        Ok(self.lock().records.get(key).cloned())
    }

    fn put(&self, key: &str, bytes: &[u8]) -> io::Result<()> {
        check_key(key)?;
        self.lock().records.insert(key.into(), bytes.into());
        Ok(())
    }

    fn delete(&self, key: &str) -> io::Result<bool> {
        check_key(key)?;
        Ok(self.lock().records.remove(key).is_some())
    }

    fn list(&self, prefix: &str) -> io::Result<Vec<String>> {
        check_key(prefix)?;
        let below = format!("{prefix}/");
        let state = self.lock();
        let mut names: BTreeSet<String> = state
            .records
            .keys()
            .filter_map(|k| k.strip_prefix(&below))
            .filter_map(|rest| rest.split('/').next())
            .map(String::from)
            .collect();
        if prefix == "sessions" {
            names.extend(state.logs.keys().cloned());
        }
        Ok(names.into_iter().collect())
    }

    fn try_lock(&self, name: &str) -> io::Result<Option<Box<dyn StoreLock>>> {
        check_key(name)?;
        Ok(self.hold(format!("lock:{name}")).map(|h| Box::new(h) as Box<dyn StoreLock>))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conforms() {
        let store = MemStore::new();
        super::super::conformance::check(&|| Arc::new(store.clone()));
    }
}
