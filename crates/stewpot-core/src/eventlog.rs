//! The append-only, per-session event log (P-4, PROTO-7, STB-1, STB-7, SEC-9).
//!
//! One JSON line per durable event in `events.jsonl`. Each event's `hash` chains it
//! to the previous one, so tampering is detectable. The log holds an exclusive lock
//! on `writer.lock` for as long as it is open: a second writer cannot open it (SID-4).

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use stewpot_protocol::{Event, EventKind, Provenance, SessionId};
use tokio::sync::broadcast;

use crate::ids::{now, sha256_hex};

/// Context attached to an event when it is appended.
#[derive(Clone, Debug, Default)]
pub struct EventMeta {
    /// Turn ID.
    pub turn_id: Option<String>,
    /// Call ID.
    pub call_id: Option<String>,
    /// Provenance; defaults to `system`.
    pub provenance: Option<Provenance>,
    /// Client that caused it.
    pub client_id: Option<String>,
}

impl EventMeta {
    /// Meta for a turn.
    pub fn turn(turn_id: &str) -> Self {
        EventMeta { turn_id: Some(turn_id.into()), ..Default::default() }
    }

    /// Meta for a tool call within a turn.
    pub fn call(turn_id: &str, call_id: &str) -> Self {
        EventMeta { turn_id: Some(turn_id.into()), call_id: Some(call_id.into()), ..Default::default() }
    }

    /// Set provenance.
    pub fn with_provenance(mut self, p: Provenance) -> Self {
        self.provenance = Some(p);
        self
    }

    /// Set the client.
    pub fn with_client(mut self, c: Option<String>) -> Self {
        self.client_id = c;
        self
    }
}

struct Inner {
    file: File,
    next_seq: u64,
    last_hash: String,
}

/// An open event log. Only one may exist per session at a time.
pub struct EventLog {
    session_id: SessionId,
    path: PathBuf,
    inner: Mutex<Inner>,
    _lock: File,
    tx: broadcast::Sender<Event>,
}

/// Errors opening a log.
#[derive(Debug, thiserror::Error)]
pub enum LogError {
    /// Another process or task holds the writer lock.
    #[error("session log is already open by another writer")]
    Locked,
    /// I/O failure.
    #[error("event log I/O: {0}")]
    Io(#[from] std::io::Error),
    /// A line could not be decoded or its hash does not match.
    #[error("event log corrupt at line {line}: {why}")]
    Corrupt {
        /// Line number, from 1.
        line: usize,
        /// Reason.
        why: String,
    },
}

fn hash_event(prev: &str, e: &Event) -> String {
    let mut copy = e.clone();
    copy.hash = None;
    let body = serde_json::to_string(&copy).unwrap_or_default();
    sha256_hex(format!("{prev}\n{body}").as_bytes())
}

/// Read every durable event in a log file, verifying the hash chain.
pub fn read_events(path: &Path) -> Result<Vec<Event>, LogError> {
    scan(path).map(|(events, _)| events)
}

/// Read events and the byte length of the verified prefix.
fn scan(path: &Path) -> Result<(Vec<Event>, u64), LogError> {
    let f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((vec![], 0)),
        Err(e) => return Err(e.into()),
    };
    let mut out = vec![];
    let mut prev = String::new();
    let mut len = 0u64;
    let mut reader = BufReader::new(f);
    let mut i = 0usize;
    loop {
        let mut raw = String::new();
        let n = reader.read_line(&mut raw)?;
        if n == 0 {
            break;
        }
        i += 1;
        if !raw.ends_with('\n') {
            // A torn final line after a crash.
            break;
        }
        let line = raw.trim_end_matches('\n');
        if line.trim().is_empty() {
            len += n as u64;
            continue;
        }
        let ev: Event = match serde_json::from_str(line) {
            Ok(e) => e,
            Err(err) => {
                // A torn final line after a crash is dropped; anything else is corruption.
                return Err(LogError::Corrupt { line: i, why: err.to_string() });
            }
        };
        let expect = hash_event(&prev, &ev);
        if ev.hash.as_deref() != Some(expect.as_str()) {
            return Err(LogError::Corrupt { line: i, why: "hash chain broken".into() });
        }
        prev = expect;
        len += n as u64;
        out.push(ev);
    }
    Ok((out, len))
}

/// Lock attempts (25 ms apart) before a log counts as open elsewhere.
const LOCK_RETRIES: u32 = 20;

impl EventLog {
    /// Open (creating if needed) the log in `dir`, taking the writer lock.
    pub fn open(dir: &Path, session_id: SessionId) -> Result<Self, LogError> {
        std::fs::create_dir_all(dir)?;
        let lock = OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("writer.lock"))?;
        // A child process between fork and exec briefly holds a copy of this descriptor, and
        // with it the lock. Retry for a short, bounded time before calling the log taken.
        let mut attempts = 0;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if attempts < LOCK_RETRIES => {
                    attempts += 1;
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(std::fs::TryLockError::WouldBlock) => return Err(LogError::Locked),
                Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        let path = dir.join("events.jsonl");
        let (existing, verified_len) = scan(&path)?;
        // Cut a torn tail away by truncating to the verified events.
        // Truncate through a write handle: Windows refuses set_len on an append-only handle.
        if std::fs::metadata(&path).map(|m| m.len() != verified_len).unwrap_or(false) {
            OpenOptions::new().write(true).open(&path)?.set_len(verified_len)?;
        }
        let file = OpenOptions::new().create(true).append(true).read(true).open(&path)?;
        let (next_seq, last_hash) = existing
            .last()
            .map(|e| (e.seq + 1, e.hash.clone().unwrap_or_default()))
            .unwrap_or((1, String::new()));
        let (tx, _) = broadcast::channel(4096);
        Ok(EventLog { session_id, path, inner: Mutex::new(Inner { file, next_seq, last_hash }), _lock: lock, tx })
    }

    /// The session this log belongs to.
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// Path of the JSONL file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn envelope(&self, seq: u64, kind: EventKind, meta: EventMeta) -> Event {
        Event {
            session_id: self.session_id.clone(),
            seq,
            ts: now(),
            turn_id: meta.turn_id,
            call_id: meta.call_id,
            provenance: meta.provenance.unwrap_or(Provenance::System),
            client_id: meta.client_id,
            trace_id: None,
            span_id: None,
            ephemeral: false,
            hash: None,
            kind,
        }
    }

    /// Append an event. Ephemeral kinds are broadcast but not stored.
    pub fn append(&self, kind: EventKind, meta: EventMeta) -> Result<Event, LogError> {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if kind.is_ephemeral() {
            let mut e = self.envelope(inner.next_seq.saturating_sub(1), kind, meta);
            e.ephemeral = true;
            let _ = self.tx.send(e.clone());
            return Ok(e);
        }
        let mut e = self.envelope(inner.next_seq, kind, meta);
        let h = hash_event(&inner.last_hash, &e);
        e.hash = Some(h.clone());
        let mut line = serde_json::to_string(&e).map_err(|err| LogError::Io(std::io::Error::other(err)))?;
        line.push('\n');
        inner.file.write_all(line.as_bytes())?;
        inner.next_seq += 1;
        inner.last_hash = h;
        drop(inner);
        let _ = self.tx.send(e.clone());
        Ok(e)
    }

    /// Flush to disk. Called at every step boundary (STB-1).
    pub fn sync(&self) -> Result<(), LogError> {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.file.sync_data()?;
        Ok(())
    }

    /// Sequence number of the latest durable event, or 0.
    pub fn last_seq(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).next_seq - 1
    }

    /// Every durable event from `from_seq` on.
    pub fn read_from(&self, from_seq: u64) -> Result<Vec<Event>, LogError> {
        let _guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        Ok(read_events(&self.path)?.into_iter().filter(|e| e.seq >= from_seq).collect())
    }

    /// Subscribe to new events, durable and ephemeral.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sid() -> SessionId {
        crate::ids::new_session_id()
    }

    #[test]
    fn append_read_and_chain() {
        let dir = tempfile::tempdir().unwrap();
        let id = sid();
        {
            let log = EventLog::open(dir.path(), id.clone()).unwrap();
            log.append(EventKind::TurnStarted { text: "a".into(), output_schema: None }, EventMeta::turn("t")).unwrap();
            log.append(EventKind::ModelDelta { text: "x".into(), thinking: false }, EventMeta::default()).unwrap();
            log.append(EventKind::SessionClosed {}, EventMeta::default()).unwrap();
            assert_eq!(log.last_seq(), 2);
        }
        let events = read_events(&dir.path().join("events.jsonl")).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].seq, 2);
        let log = EventLog::open(dir.path(), id).unwrap();
        assert_eq!(log.last_seq(), 2);
        let e = log.append(EventKind::SessionClosed {}, EventMeta::default()).unwrap();
        assert_eq!(e.seq, 3);
    }

    #[test]
    fn single_writer() {
        let dir = tempfile::tempdir().unwrap();
        let id = sid();
        let _a = EventLog::open(dir.path(), id.clone()).unwrap();
        assert!(matches!(EventLog::open(dir.path(), id), Err(LogError::Locked)));
    }

    #[test]
    fn tampering_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        {
            let log = EventLog::open(dir.path(), sid()).unwrap();
            log.append(EventKind::TurnStarted { text: "pay $5".into(), output_schema: None }, EventMeta::default()).unwrap();
        }
        let p = dir.path().join("events.jsonl");
        let text = std::fs::read_to_string(&p).unwrap().replace("pay $5", "pay $500");
        std::fs::write(&p, text).unwrap();
        assert!(matches!(read_events(&p), Err(LogError::Corrupt { .. })));
    }

    #[test]
    fn torn_tail_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let id = sid();
        {
            let log = EventLog::open(dir.path(), id.clone()).unwrap();
            log.append(EventKind::SessionClosed {}, EventMeta::default()).unwrap();
        }
        let p = dir.path().join("events.jsonl");
        let mut f = OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b"{\"session_id\":\"x\",\"seq\":2,\"ts").unwrap();
        drop(f);
        let log = EventLog::open(dir.path(), id).unwrap();
        assert_eq!(log.last_seq(), 1);
        log.append(EventKind::SessionClosed {}, EventMeta::default()).unwrap();
        assert_eq!(read_events(&p).unwrap().len(), 2);
    }
}
