//! The append-only, per-session event log (P-4, PROTO-7, STB-1, STB-7, SEC-9).
//!
//! One JSON line per durable event, kept by a [`Store`]. Each event's `hash` chains it to
//! the previous one, so tampering is detectable. A log is held for as long as it is open:
//! a second writer cannot open it (SID-4).

use std::sync::{Arc, Mutex};

use stewpot_protocol::{Event, EventKind, Provenance, SessionId};
use tokio::sync::broadcast;

use crate::ids::{now, sha256_hex};
use crate::store::{LogWriter, Store};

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
    /// What made it happen, when that was not a client.
    pub cause: Option<String>,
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

    /// Set the cause.
    pub fn with_cause(mut self, c: Option<String>) -> Self {
        self.cause = c;
        self
    }
}

struct Inner {
    writer: Box<dyn LogWriter>,
    next_seq: u64,
    last_hash: String,
}

/// An open event log. Only one may exist per session at a time.
pub struct EventLog {
    session_id: SessionId,
    store: Arc<dyn Store>,
    epoch: u64,
    inner: Mutex<Inner>,
    tx: broadcast::Sender<Event>,
}

/// Errors opening a log.
#[derive(Debug, thiserror::Error)]
pub enum LogError {
    /// Another process or task holds the writer lock.
    #[error("session log is already open by another writer")]
    Locked,
    /// It was moved to another store, or is being moved.
    #[error("{0}")]
    Moved(String),
    /// The store failed.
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

/// Hash of an event given its JSON without the `hash` field.
fn chain(prev: &str, body: &str) -> String {
    sha256_hex(format!("{prev}\n{body}").as_bytes())
}

/// The text a stored line was hashed as: the line without its `hash` field.
///
/// Works on the text itself. Decoding and encoding the event again would add any field the
/// protocol has gained since, and an untouched old log would look tampered with. A quote
/// inside a JSON string is escaped, so the first match is the field and not content.
fn hashed_text(line: &str, hash: &str) -> Option<String> {
    let field = format!("\"hash\":\"{hash}\",");
    let at = line.find(&field)?;
    Some(format!("{}{}", &line[..at], &line[at + field.len()..]))
}

/// Read every durable event of a session, verifying the hash chain.
pub fn read_events(store: &dyn Store, id: &SessionId) -> Result<Vec<Event>, LogError> {
    verify(&store.read_log(id)?)
}

/// The events before the first damaged one, for salvaging a session.
pub fn read_undamaged(store: &dyn Store, id: &SessionId) -> Result<Vec<Event>, LogError> {
    let lines = store.read_log(id)?;
    match verify(&lines) {
        Err(LogError::Corrupt { line, .. }) => verify(&lines[..line - 1]),
        other => other,
    }
}

/// Decode lines and check that each event's hash follows from the one before.
pub(crate) fn verify(lines: &[String]) -> Result<Vec<Event>, LogError> {
    let mut out = Vec::with_capacity(lines.len());
    let mut prev = String::new();
    for (i, line) in lines.iter().enumerate() {
        let corrupt = |why: String| LogError::Corrupt { line: i + 1, why };
        let ev: Event = serde_json::from_str(line).map_err(|e| corrupt(e.to_string()))?;
        let hash = ev.hash.clone().ok_or_else(|| corrupt("no hash".into()))?;
        if hashed_text(line, &hash).is_none_or(|body| chain(&prev, &body) != hash) {
            return Err(corrupt("hash chain broken".into()));
        }
        prev = hash;
        out.push(ev);
    }
    Ok(out)
}

impl EventLog {
    /// Open (creating if needed) a session's log as its only writer.
    pub fn open(store: Arc<dyn Store>, session_id: SessionId) -> Result<Self, LogError> {
        let (writer, lines) = store.open_log(&session_id)?.ok_or(LogError::Locked)?;
        // Looked at while holding the log: a move marks the store before it takes any log.
        crate::store::moving::usable(&*store).map_err(|e| if e.kind() == std::io::ErrorKind::ResourceBusy { LogError::Moved(e.to_string()) } else { LogError::Io(e) })?;
        let existing = verify(&lines)?;
        let (next_seq, last_hash, epoch) = existing
            .last()
            .map(|e| (e.seq + 1, e.hash.clone().unwrap_or_default(), e.epoch + 1))
            .unwrap_or((1, String::new(), 1));
        let (tx, _) = broadcast::channel(4096);
        Ok(EventLog { session_id, store, epoch, inner: Mutex::new(Inner { writer, next_seq, last_hash }), tx })
    }

    /// The session this log belongs to.
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    fn envelope(&self, seq: u64, kind: EventKind, meta: EventMeta) -> Event {
        Event {
            session_id: self.session_id.clone(),
            seq,
            epoch: self.epoch,
            ts: now(),
            turn_id: meta.turn_id,
            call_id: meta.call_id,
            provenance: meta.provenance.unwrap_or(Provenance::System),
            client_id: meta.client_id,
            cause: meta.cause,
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
        let h = chain(&inner.last_hash, &serde_json::to_string(&e).map_err(std::io::Error::from)?);
        e.hash = Some(h.clone());
        let line = serde_json::to_string(&e).map_err(std::io::Error::from)?;
        inner.writer.append(e.seq, &line)?;
        inner.next_seq += 1;
        inner.last_hash = h;
        // Still under the lock, so that events go out in the order of their numbers. Sending waits for nobody.
        let _ = self.tx.send(e.clone());
        drop(inner);
        Ok(e)
    }

    /// Flush to disk. Called at every step boundary (STB-1).
    pub fn sync(&self) -> Result<(), LogError> {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        Ok(inner.writer.sync()?)
    }

    /// Sequence number of the latest durable event, or 0.
    pub fn last_seq(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).next_seq - 1
    }

    /// Every durable event from `from_seq` on.
    pub fn read_from(&self, from_seq: u64) -> Result<Vec<Event>, LogError> {
        let _guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        Ok(read_events(&*self.store, &self.session_id)?.into_iter().filter(|e| e.seq >= from_seq).collect())
    }

    /// Subscribe to new events, durable and ephemeral.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{FileStore, MemStore};

    fn sid() -> SessionId {
        crate::ids::new_session_id()
    }

    #[test]
    fn append_read_and_chain() {
        let store: Arc<dyn Store> = Arc::new(MemStore::new());
        let id = sid();
        {
            let log = EventLog::open(store.clone(), id.clone()).unwrap();
            log.append(EventKind::TurnStarted { text: "a".into(), output_schema: None, idempotency_key: None, attachments: vec![] }, EventMeta::turn("t")).unwrap();
            log.append(EventKind::ModelDelta { text: "x".into(), thinking: false }, EventMeta::default()).unwrap();
            log.append(EventKind::SessionClosed {}, EventMeta::default()).unwrap();
            assert_eq!(log.last_seq(), 2);
            assert!(matches!(EventLog::open(store.clone(), id.clone()), Err(LogError::Locked)));
        }
        let events = read_events(&*store, &id).unwrap();
        assert_eq!(events.iter().map(|e| (e.seq, e.epoch)).collect::<Vec<_>>(), [(1, 1), (2, 1)]);
        // Each writer that takes the log over is told apart.
        let e = EventLog::open(store, id).unwrap().append(EventKind::SessionClosed {}, EventMeta::default()).unwrap();
        assert_eq!((e.seq, e.epoch), (3, 2));
    }

    /// Clients leave out what is not newer than the last event they got, so an event that overtakes
    /// another one would hide it from them.
    #[test]
    fn events_go_out_in_their_order_when_several_write() {
        let log = Arc::new(EventLog::open(Arc::new(MemStore::new()), sid()).unwrap());
        for _ in 0..50 {
            let mut rx = log.subscribe();
            let start = Arc::new(std::sync::Barrier::new(8));
            let writers: Vec<_> = (0..8)
                .map(|_| {
                    let (log, start) = (log.clone(), start.clone());
                    std::thread::spawn(move || {
                        start.wait();
                        (0..10).for_each(|_| _ = log.append(EventKind::SessionClosed {}, EventMeta::default()).unwrap());
                    })
                })
                .collect();
            writers.into_iter().for_each(|w| w.join().unwrap());
            let got: Vec<u64> = std::iter::from_fn(|| rx.try_recv().ok()).map(|e| e.seq).collect();
            assert!(got.len() == 80 && got.is_sorted(), "{got:?}");
        }
    }

    #[test]
    fn tampering_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let store: Arc<dyn Store> = Arc::new(FileStore::new(dir.path()));
        let id = sid();
        let paid = EventKind::TurnStarted { text: "pay $5".into(), output_schema: None, idempotency_key: None, attachments: vec![] };
        EventLog::open(store.clone(), id.clone()).unwrap().append(paid, EventMeta::default()).unwrap();
        let p = dir.path().join("sessions").join(&id.0).join("events.jsonl");
        let text = std::fs::read_to_string(&p).unwrap().replace("pay $5", "pay $500");
        std::fs::write(&p, text).unwrap();
        assert!(matches!(read_events(&*store, &id), Err(LogError::Corrupt { line: 1, .. })));
        assert!(matches!(EventLog::open(store, id), Err(LogError::Corrupt { .. })));
    }

    /// A log keeps verifying after the protocol gains fields. This one was written before events
    /// had an epoch and `session.started` had an owner.
    #[test]
    fn logs_from_older_builds_still_open() {
        let store = MemStore::new();
        let id = sid();
        let body = |rest: &str| format!(r#"{{"session_id":"{id}","seq":1,"ts":"2026-12-01T00:00:00Z","provenance":"system",{rest}}}"#);
        let kind = r#""type":"session.started","workspace":"/w \"hash\":\"x\",","mode":"manual","model":"m","system_prompt":"","tools":[],"flags":[],"budgets":{},"resumed":false,"sandbox":"none""#;
        let hash = chain("", &body(kind));
        let line = body(&format!(r#""hash":"{hash}",{kind}"#));
        store.open_log(&id).unwrap().unwrap().0.append(1, &line).unwrap();
        let log = EventLog::open(Arc::new(store), id).unwrap();
        let e = log.append(EventKind::SessionClosed {}, EventMeta::default()).unwrap();
        assert_eq!((e.seq, e.epoch), (2, 1));
        assert_eq!(log.read_from(1).unwrap().len(), 2);
    }

    /// Moving the field, dropping it or editing anything else breaks the chain.
    #[test]
    fn every_edit_breaks_the_chain() {
        let store: Arc<dyn Store> = Arc::new(MemStore::new());
        let id = sid();
        let log = EventLog::open(store.clone(), id.clone()).unwrap();
        for text in ["one", "two"] {
            log.append(EventKind::InputAdded { text: text.into(), attachments: vec![] }, EventMeta::default()).unwrap();
        }
        let lines = store.read_log(&id).unwrap();
        assert!(verify(&lines).is_ok());
        let hash = verify(&lines).unwrap()[1].hash.clone().unwrap();
        let edits = [
            lines[1].replace("two", "2"),
            lines[1].replace("\"seq\":2", "\"seq\":3"),
            lines[1].replace(&format!("\"hash\":\"{hash}\","), ""),
            lines[1].replace(&hash, &hash.replace(&hash[..1], "z")),
            lines[1].replacen('{', "{\"extra\":1,", 1),
        ];
        for edited in edits {
            assert!(verify(&[lines[0].clone(), edited.clone()]).is_err(), "{edited}");
        }
        assert!(verify(&lines[1..]).is_err(), "a missing first event");
        assert!(verify(&[lines[1].clone(), lines[0].clone()]).is_err(), "swapped events");
    }
}
