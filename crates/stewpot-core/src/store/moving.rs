//! Checking everything a store holds, and moving it to another one (CLD-33).
//!
//! A move copies, reads back and compares, checks every hash chain, and only then switches. What it
//! copied from stays as it is, marked as moved, so that nothing goes on writing there. The copy
//! carries a mark as well until it is complete. So a move that was cut short can be run again, and
//! goes on from what is there.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use stewpot_protocol::SessionId;

use super::{put_json, wait_lock, Store, ALL_TREES, MOVE_RECORD, RECORDS};
use crate::ids::now;

/// Held by a running move, so that a mark can be told from one a killed move left.
const LOCK: &str = "moving";

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Side {
    From,
    To,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Mark {
    side: Side,
    /// Where the other side is.
    other: String,
    complete: bool,
    at: String,
}

fn mark(store: &dyn Store) -> io::Result<Option<Mark>> {
    super::read_json(store, MOVE_RECORD)
}

fn set_mark(store: &dyn Store, side: Side, other: &dyn Store, complete: bool) -> io::Result<()> {
    put_json(store, MOVE_RECORD, &Some(Mark { side, other: other.place(), complete, at: now() }))
}

fn refuse<T>(why: String) -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::ResourceBusy, why))
}

/// An error, when the store was moved away or is one side of a move.
pub(crate) fn usable(store: &dyn Store) -> io::Result<()> {
    let Some(m) = mark(store)? else { return Ok(()) };
    match m {
        Mark { side: Side::From, complete: true, other, at } => refuse(format!(
            "what is in {} was moved to {other} at {at}, and only an old copy is left. Check [storage] in config.toml",
            store.place()
        )),
        Mark { side: Side::To, complete: false, other, .. } => refuse(format!(
            "{} holds only a part of what is being moved from {other}; run `stewpot storage move` again to finish, with the settings from before",
            store.place()
        )),
        // A move that was cut short, a finished copy that is in use now, or a move that runs.
        _ => match store.try_lock(LOCK)? {
            Some(_free) => store.delete(MOVE_RECORD).map(drop),
            None => refuse(format!("what is in {} is being moved right now", store.place())),
        },
    }
}

/// What a store holds, and what is wrong with it.
#[derive(Debug, Default)]
pub struct Checked {
    /// Sessions.
    pub sessions: usize,
    /// Events in them.
    pub events: usize,
    /// Other records.
    pub records: usize,
    /// One sentence for each problem.
    pub problems: Vec<String>,
}

/// Read everything, and check every hash chain. A service may be running.
pub fn check(store: &dyn Store, clean: bool) -> io::Result<Checked> {
    let mut c = Checked::default();
    for id in store.list("sessions")? {
        c.sessions += 1;
        let lines = match store.read_log(&SessionId(id.clone())) {
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                c.problems.push(e.to_string());
                continue;
            }
            r => r?,
        };
        c.events += lines.len();
        if let Err(why) = chain(&id, &lines) {
            c.problems.push(why);
        }
    }
    fn walk(store: &dyn Store, key: &str, c: &mut Checked) -> io::Result<()> {
        let names = store.list(key)?;
        if names.is_empty() {
            match store.get(key) {
                Ok(found) => c.records += usize::from(found.is_some()),
                // Missing or damaged. When the store is away, the rest cannot be read either.
                Err(e) if e.kind() == io::ErrorKind::InvalidData => c.problems.push(e.to_string()),
                Err(e) => return Err(e),
            }
        }
        names.iter().filter(|n| *n != "events.jsonl" && !n.ends_with(".lock")).try_for_each(|n| walk(store, &format!("{key}/{n}"), c))
    }
    RECORDS.iter().chain(ALL_TREES).try_for_each(|k| walk(store, k, &mut c))?;
    c.problems.extend(store.inspect(clean)?);
    Ok(c)
}

fn chain(id: &str, lines: &[String]) -> Result<(), String> {
    match crate::eventlog::verify(lines) {
        Ok(events) if events.iter().all(|e| e.session_id.0 == id) => Ok(()),
        Ok(_) => Err(format!("session {id} holds the log of another one")),
        Err(e) => Err(format!("session {id}: {e}")),
    }
}

/// What a move did.
#[derive(Debug, Default)]
pub struct Moved {
    /// Sessions copied, or found complete from an earlier try.
    pub sessions: usize,
    /// Events in them.
    pub events: usize,
    /// Other records.
    pub records: usize,
    /// Sessions whose log was damaged already, and was copied as it is.
    pub damaged: Vec<String>,
}

/// How to move.
#[derive(Default)]
pub struct Options<'a> {
    /// Copy logs whose hash chain is broken as they are, instead of refusing to move.
    pub keep_damaged: bool,
    /// Told after each session: how many are done, and of how many.
    pub progress: Option<&'a dyn Fn(usize, usize)>,
}

const RUNNING: &str = "Stewpot is running with this data; stop it first";
const CHANGED: &str = "something was written while it was copied. Close every other Stewpot and run it again";

fn other(why: impl Into<String>) -> io::Error {
    io::Error::other(why.into())
}

/// Copy everything in `from` to `to`, check it there, and call `switch`, after which `to` is the
/// one in use. If anything fails before that, `from` can be used as before.
pub fn move_to(from: &Arc<dyn Store>, to: &Arc<dyn Store>, o: &Options, switch: impl FnOnce() -> io::Result<()>) -> io::Result<Moved> {
    let (a, b) = (&**from, &**to);
    if a.name() == "memory" || b.name() == "memory" {
        return Err(other("sessions are kept in memory only here (`sessions = \"temporary\"`), so there is nothing to move"));
    }
    if a.place() == b.place() {
        return Err(other(format!("that is where everything is already: {}", a.place())));
    }
    let _moving = (wait_lock(a, LOCK)?, wait_lock(b, LOCK)?);
    let (Some(_from), Some(_to)) = (a.try_lock(crate::schedule::LOCK)?, b.try_lock(crate::schedule::LOCK)?) else { return Err(other(RUNNING)) };
    match mark(a)? {
        Some(Mark { side: Side::From, complete: true, other: there, at }) => return Err(other(format!("this was moved to {there} at {at} already"))),
        Some(Mark { side: Side::To, complete: false, other: there, .. }) => return Err(other(format!("this is an unfinished copy of {there}"))),
        _ => {}
    }
    match mark(b)? {
        // Our own unfinished copy. It may be older than what is here now, which comparing settles.
        Some(m) if m.side == Side::To && m.other == a.place() => {}
        None if empty(b)? => {}
        _ => return Err(other(format!("{} already holds something. Choose an empty place, or remove what is there first", b.place()))),
    }
    set_mark(b, Side::To, a, false)?;
    // From here on nobody opens a session in `from`; and one that is open is found below.
    set_mark(a, Side::From, b, false)?;
    let done = copy(a, b, o).and_then(|m| {
        set_mark(b, Side::To, a, true)?;
        switch()?;
        Ok(m)
    });
    match done {
        Ok(m) => {
            if let Err(e) = set_mark(a, Side::From, b, true) {
                tracing::warn!("could not mark {} as moved: {e}", a.place());
            }
            Ok(m)
        }
        Err(e) => {
            let _ = a.delete(MOVE_RECORD);
            Err(e)
        }
    }
}

fn empty(s: &dyn Store) -> io::Result<bool> {
    for k in ALL_TREES {
        if !s.list(k)?.is_empty() {
            return Ok(false);
        }
    }
    for k in RECORDS {
        if s.get(k)?.is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn copy(a: &dyn Store, b: &dyn Store, o: &Options) -> io::Result<Moved> {
    let mut m = Moved::default();
    let sessions = a.list("sessions")?;
    for id in b.list("sessions")?.iter().filter(|id| sessions.binary_search(id).is_err()) {
        b.delete_session(&SessionId(id.clone()))?;
    }
    for (i, id) in sessions.iter().enumerate() {
        let sid = SessionId(id.clone());
        // Held while it is copied. Whoever comes later sees the mark.
        let Some((held, lines)) = a.open_log(&sid)? else { return Err(other(RUNNING)) };
        if let Err(why) = chain(id, &lines) {
            if !o.keep_damaged {
                return Err(other(format!("{why}. Nothing was switched. Continue that session with `stewpot resume {id} --salvage`, or pass --keep-damaged to move it as it is")));
            }
            m.damaged.push(id.clone());
        }
        copy_log(b, &sid, &lines)?;
        m.records += copy_records(a, b, &format!("sessions/{id}"))?;
        drop(held);
        m.sessions += 1;
        m.events += lines.len();
        if let Some(p) = o.progress {
            p(i + 1, sessions.len());
        }
    }
    for tree in ALL_TREES.iter().filter(|t| **t != "sessions") {
        let names: BTreeSet<String> = a.list(tree)?.into_iter().chain(b.list(tree)?).collect();
        for n in names {
            m.records += copy_records(a, b, &format!("{tree}/{n}"))?;
        }
    }
    // Last, and compared once more: these are what a command without a session changes.
    for k in RECORDS {
        m.records += copy_records(a, b, k)?;
    }
    let same = a.list("sessions")? == sessions && b.list("sessions")? == sessions && RECORDS.iter().try_fold(true, |ok, k| Ok::<_, io::Error>(ok && a.get(k)? == b.get(k)?))?;
    if !same {
        return Err(other(CHANGED));
    }
    Ok(m)
}

/// Make the log at `b` the one in `lines`, and read it back.
fn copy_log(b: &dyn Store, id: &SessionId, lines: &[String]) -> io::Result<()> {
    let open = || b.open_log(id)?.ok_or_else(|| other(format!("session {} is in use in {}", id.0, b.place())));
    let (mut log, there) = open()?;
    let mut have = there.len();
    if !lines.starts_with(&there) {
        // It went another way since the copy was begun.
        drop(log);
        b.delete_session(id)?;
        (log, have) = (open()?.0, 0);
    }
    log.append_all(have as u64 + 1, &lines[have..])?;
    log.sync()?;
    drop(log);
    if b.read_log(id)? != lines {
        return Err(other(format!("session {} is not the same in {}", id.0, b.place())));
    }
    Ok(())
}

/// Make the records below `key` at `b` those of `a`, and read them back. Returns how many there are.
fn copy_records(a: &dyn Store, b: &dyn Store, key: &str) -> io::Result<usize> {
    let read = |s: &dyn Store| {
        let mut all = BTreeMap::new();
        crate::backup::records(s, key, &mut all).map(|()| all)
    };
    let (want, have) = (read(a)?, read(b)?);
    for (k, _) in have.iter().filter(|(k, _)| !want.contains_key(*k)) {
        b.delete(k)?;
    }
    for (k, v) in want.iter().filter(|(k, v)| have.get(*k) != Some(v)) {
        b.put(k, v)?;
    }
    if want != have && read(b)? != want {
        return Err(other(format!("{key} is not the same in {}", b.place())));
    }
    Ok(want.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eventlog::{EventLog, EventMeta, LogError};
    use crate::store::{FileStore, LogWriter, OpenedLog, StoreLock};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use stewpot_protocol::EventKind;

    fn session(s: &Arc<dyn Store>, events: usize) -> SessionId {
        let id = crate::ids::new_session_id();
        let log = EventLog::open(s.clone(), id.clone()).unwrap();
        for n in 0..events {
            log.append(EventKind::InputAdded { text: format!("héllo {n}"), attachments: vec![] }, EventMeta::default()).unwrap();
        }
        s.put(&format!("sessions/{}/meta.json", id.0), b"{}").unwrap();
        s.put(&format!("sessions/{}/checkpoints/c/0.bin", id.0), &[0, 159]).unwrap();
        id
    }

    fn stores() -> (tempfile::TempDir, Arc<dyn Store>, Arc<dyn Store>) {
        let t = tempfile::tempdir().unwrap();
        let s = |n: &str| Arc::new(FileStore::new(t.path().join(n))) as Arc<dyn Store>;
        let (a, b) = (s("a"), s("b"));
        a.put("agents.json", b"[1]").unwrap();
        a.put("artifacts/x/v1", b"art").unwrap();
        a.put("webhooks/h/e", b"body").unwrap();
        a.put("calls/2026-01-01/k.json", b"{}").unwrap();
        a.put("notifications.json", b"[]").unwrap();
        (t, a, b)
    }

    /// Fails at the n-th write, as when the program is killed there.
    struct Dies(Arc<dyn Store>, Arc<AtomicUsize>);
    struct DyingLog(Box<dyn LogWriter>, Arc<AtomicUsize>);
    fn tick(n: &AtomicUsize) -> io::Result<()> {
        match n.load(Ordering::Relaxed) {
            0 => Err(io::Error::other("killed")),
            left => {
                n.store(left - 1, Ordering::Relaxed);
                Ok(())
            }
        }
    }
    impl LogWriter for DyingLog {
        fn append(&mut self, seq: u64, line: &str) -> io::Result<()> {
            tick(&self.1)?;
            self.0.append(seq, line)
        }
        fn sync(&mut self) -> io::Result<()> {
            self.0.sync()
        }
    }
    impl Store for Dies {
        fn name(&self) -> &str {
            "file"
        }
        fn place(&self) -> String {
            self.0.place()
        }
        fn open_log(&self, id: &SessionId) -> io::Result<Option<OpenedLog>> {
            Ok(self.0.open_log(id)?.map(|(w, l)| (Box::new(DyingLog(w, self.1.clone())) as Box<dyn LogWriter>, l)))
        }
        fn read_log(&self, id: &SessionId) -> io::Result<Vec<String>> {
            self.0.read_log(id)
        }
        fn delete_session(&self, id: &SessionId) -> io::Result<bool> {
            self.0.delete_session(id)
        }
        fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
            self.0.get(key)
        }
        fn put(&self, key: &str, bytes: &[u8]) -> io::Result<()> {
            tick(&self.1)?;
            self.0.put(key, bytes)
        }
        fn delete(&self, key: &str) -> io::Result<bool> {
            self.0.delete(key)
        }
        fn list(&self, prefix: &str) -> io::Result<Vec<String>> {
            self.0.list(prefix)
        }
        fn try_lock(&self, name: &str) -> io::Result<Option<Box<dyn StoreLock>>> {
            self.0.try_lock(name)
        }
    }

    #[test]
    fn a_move_cut_short_anywhere_can_go_on() {
        let (_t, a, b) = stores();
        let ids = [session(&a, 5), session(&a, 3)];
        let gone = session(&a, 2);
        let mut cuts = 0;
        for at in 0.. {
            let dying: Arc<dyn Store> = Arc::new(Dies(b.clone(), Arc::new(AtomicUsize::new(at))));
            let mut switched = false;
            let done = move_to(&a, &dying, &Options::default(), || { switched = true; Ok(()) });
            if at == 4 {
                // The old place stays in use after a cut, and may change before the next try.
                usable(&*a).unwrap();
                let log = EventLog::open(a.clone(), ids[0].clone()).unwrap();
                log.append(EventKind::SessionClosed {}, EventMeta::default()).unwrap();
                assert!(a.delete_session(&gone).unwrap());
                a.put("agents.json", b"[2]").unwrap();
            }
            assert_eq!(done.is_ok(), switched);
            match done {
                Ok(m) => {
                    assert_eq!((m.sessions, m.events), (2, 9));
                    break;
                }
                Err(_) => {
                    cuts += 1;
                    assert!(at < 2 || usable(&*b).unwrap_err().to_string().contains("only a part"), "{at}");
                }
            }
        }
        assert!(cuts > 5, "{cuts}");
        // The copy is taken into use, and the old one is not used by accident.
        usable(&*b).unwrap();
        assert_eq!(mark(&*b).unwrap(), None);
        for id in &ids {
            assert_eq!(a.read_log(id).unwrap(), b.read_log(id).unwrap());
        }
        for k in ["agents.json", "artifacts/x/v1", "webhooks/h/e", "calls/2026-01-01/k.json", "notifications.json"] {
            assert_eq!(a.get(k).unwrap(), b.get(k).unwrap(), "{k}");
        }
        assert_eq!(b.list("sessions").unwrap().len(), 2);
        assert!(matches!(EventLog::open(a.clone(), ids[0].clone()), Err(LogError::Moved(w)) if w.contains("only an old copy")));
        assert!(EventLog::open(b.clone(), ids[0].clone()).is_ok());
        let c = check(&*b, false).unwrap();
        assert_eq!((c.sessions, c.events, c.problems.len()), (2, 9, 0));
        // Back, into a third place: the first is not empty.
        let back = move_to(&b, &a, &Options::default(), || Ok(())).unwrap_err().to_string();
        assert!(back.contains("already holds something"), "{back}");
        usable(&*b).unwrap();
    }

    #[test]
    fn it_refuses_while_something_writes_and_when_a_chain_is_broken() {
        let (t, a, b) = stores();
        let id = session(&a, 3);
        let never = || -> io::Result<()> { panic!("switched") };
        let service = a.try_lock(crate::schedule::LOCK).unwrap();
        assert!(move_to(&a, &b, &Options::default(), never).unwrap_err().to_string().contains("stop it first"));
        drop(service);
        let log = EventLog::open(a.clone(), id.clone()).unwrap();
        assert!(move_to(&a, &b, &Options::default(), never).unwrap_err().to_string().contains("stop it first"));
        log.append(EventKind::SessionClosed {}, EventMeta::default()).unwrap();
        drop(log);
        let p = t.path().join("a/sessions").join(&id.0).join("events.jsonl");
        std::fs::write(&p, std::fs::read_to_string(&p).unwrap().replace("héllo 1", "hello 1")).unwrap();
        let e = move_to(&a, &b, &Options::default(), never).unwrap_err().to_string();
        assert!(e.contains(&id.0) && e.contains("hash chain broken"), "{e}");
        assert_eq!(check(&*a, false).unwrap().problems.len(), 1);
        // A failed switch leaves the old place in use.
        let keep = Options { keep_damaged: true, ..Default::default() };
        assert!(move_to(&a, &b, &keep, || Err(io::Error::other("disk full"))).is_err());
        usable(&*a).unwrap();
        assert_eq!(move_to(&a, &b, &keep, || Ok(())).unwrap().damaged, [id.0]);
        assert!(move_to(&b, &b, &keep, never).is_err());
    }
}
