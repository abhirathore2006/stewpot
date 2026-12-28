//! Dictation in the terminal (DIC-5): record, let the Stewpot that does the work turn it into text, and put
//! that into the message box. It is never sent from here.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use anyhow::{anyhow, Result};
use serde_json::json;
use stewpot_protocol::{DictationBy, DictationGetResult, DictationTranscribeResult, ErrorCode};
use tokio::sync::mpsc;

use super::view::{Action, Key, Speaking, Then};
use super::Ui;
use crate::setup::Backend;
use crate::dictation::{self, Microphone, Recording};

/// The recorder, and the words that are on their way. What is dropped here ends.
pub struct Speech {
    mic: Box<dyn Microphone>,
    backend: Backend,
    recording: Option<(Recording, String)>,
    writing: Option<Writing>,
    /// Counts the recordings, so that words of one that was thrown away are not taken for the next.
    count: u64,
    done: mpsc::UnboundedSender<(u64, Result<String, String>)>,
    /// What to show of it.
    pub now: Option<Speaking>,
}

/// Apart from the rest of the interface, which stands still while it waits for another computer. A microphone
/// goes off then as well.
pub type Shared = Arc<Mutex<Speech>>;

pub fn lock(s: &Shared) -> MutexGuard<'_, Speech> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

/// Ends with its handle: then a recorder that is still ending, and its file, go too.
struct Writing(tokio::task::JoinHandle<()>);

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Speech {
    pub fn new(mic: Box<dyn Microphone>, backend: Backend, done: mpsc::UnboundedSender<(u64, Result<String, String>)>) -> Shared {
        Arc::new(Mutex::new(Speech { mic, backend, recording: None, writing: None, count: 0, done, now: None }))
    }

    fn listen(&mut self, to: String) -> Result<()> {
        let r = self.mic.start().map_err(|e| anyhow!("{}", super::clean(&e)))?;
        self.recording = Some((r, to.clone()));
        self.now = Some(Speaking::Listening { since: Instant::now(), to: super::clean(&to) });
        Ok(())
    }

    /// Stop to listen if the recording ended by itself, or has to: it is as long as one may be.
    pub fn look(&mut self) {
        if self.recording.as_mut().is_some_and(|(r, _)| r.over()) {
            self.heard_out();
            if let Some(Speaking::Writing { alone, .. }) = &mut self.now {
                *alone = true;
            }
        }
    }

    /// The user pressed a key since the recording ended by itself, so the next one is meant as it is.
    pub fn seen(&mut self) {
        match &mut self.now {
            Some(Speaking::Writing { alone, .. }) => *alone = false,
            Some(Speaking::Ended) => self.now = None,
            _ => {}
        }
    }

    /// Stop to listen, and turn it into text while everything else goes on.
    pub fn heard_out(&mut self) {
        let Some((recording, to)) = self.recording.take() else { return self.seen() };
        self.count += 1;
        self.now = Some(Speaking::Writing { since: Instant::now(), alone: false });
        let (n, done, backend) = (self.count, self.done.clone(), self.backend.clone());
        self.writing = Some(Writing(tokio::spawn(async move {
            let words = async {
                let sound = recording.stop().await?;
                let r = backend.call("dictation/transcribe", dictation::params(&sound, &to)).await.map_err(|e| e.message)?;
                let r: DictationTranscribeResult = serde_json::from_value(r).map_err(|e| e.to_string())?;
                if r.text.trim().is_empty() { Err("Nothing was heard.".into()) } else { Ok(r.text) }
            };
            let _ = done.send((n, words.await));
        })));
    }

    /// End everything, and throw away what was said.
    pub fn stop(&mut self) {
        (self.recording, self.writing, self.now) = (None, None, None);
        self.count += 1;
    }

    /// Do what a key means while there is something to end. Returns whether it was meant for this.
    pub fn key(&mut self, k: &Key) -> bool {
        let Some(does) = self.now.as_ref().and_then(|s| s.key(k)) else {
            self.seen();
            return false;
        };
        match does {
            Some(Action::Hush) => self.stop(),
            Some(Action::HeardOut) => self.heard_out(),
            _ => {}
        }
        true
    }
}

/// Where the sound leaves this computer for, in words. `None`: it stays here.
fn away(d: &DictationGetResult, remote: Option<&str>) -> Option<String> {
    let to = d.to.as_deref().map(super::clean).unwrap_or_default();
    match remote.map(super::clean) {
        None if d.local => None,
        None => Some(to),
        Some(r) if d.local => Some(format!("the Stewpot {r}")),
        Some(r) => Some(format!("{to}, through the Stewpot {r}")),
    }
}

impl Ui {
    /// Start to listen. When the sound goes elsewhere, the user is asked first, and told where.
    pub async fn dictate(&mut self) -> Result<()> {
        if lock(&self.speech).now.is_some() {
            return Ok(());
        }
        let r = self.backend.call("dictation/get", json!({})).await.map_err(|e| match e.kind() {
            ErrorCode::MethodNotFound => anyhow!("The Stewpot there is too old for dictation."),
            _ => anyhow!("{}", e.message),
        })?;
        let d: DictationGetResult = serde_json::from_value(r)?;
        let to = d.to.clone().filter(|_| d.by != DictationBy::Nobody && d.why.is_none());
        let Some(to) = to else { return Err(anyhow!("{}", super::clean(&d.why.unwrap_or_else(|| "Dictation is not set up.".into())))) };
        if let Some(place) = away(&d, self.app.info.remote.as_deref()) {
            if !dictation::agreed(&self.data_dir, &place) {
                self.app.confirm(&format!("What you say goes to {place} to become text."), "Agree, and listen", Then::Dictate { to, place });
                return Ok(());
            }
        }
        lock(&self.speech).listen(to)
    }

    /// The user agreed to the place.
    pub fn agreed(&mut self, to: String, place: &str) -> Result<()> {
        dictation::agree(&self.data_dir, place)?;
        lock(&self.speech).listen(to)
    }

    /// Put the words into the box, or say why there are none.
    pub fn words(&mut self, n: u64, words: Result<String, String>) {
        {
            let mut s = lock(&self.speech);
            if n != s.count {
                return;
            }
            s.writing = None;
            s.now = matches!(s.now, Some(Speaking::Writing { alone: true, .. })).then_some(Speaking::Ended);
        }
        match words {
            Ok(t) => self.app.said(&t),
            Err(e) => self.app.error(&super::clean(&e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_place_is_told_when_sound_leaves_this_computer() {
        let at = |local| DictationGetResult { by: DictationBy::Server, to: Some("speech.example.com".into()), local, ..Default::default() };
        assert_eq!(away(&at(true), None), None);
        assert_eq!(away(&at(false), None).unwrap(), "speech.example.com");
        assert_eq!(away(&at(true), Some("home")).unwrap(), "the Stewpot home");
        assert_eq!(away(&at(false), Some("home")).unwrap(), "speech.example.com, through the Stewpot home");
    }
}
