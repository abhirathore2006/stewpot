//! Dictation in the terminal (DIC-5): record, let the Stewpot that does the work turn it into text, and put
//! that into the message box. It is never sent from here.

use std::time::Instant;

use anyhow::{anyhow, Result};
use serde_json::json;
use stewpot_protocol::{DictationBy, DictationGetResult, DictationTranscribeResult, ErrorCode};
use tokio::sync::mpsc;

use super::view::{Speaking, Then};
use super::Ui;
use crate::dictation::{self, Microphone, Recording};

/// The recorder, and the words that are on their way. What is dropped here ends.
pub struct Speech {
    mic: Box<dyn Microphone>,
    recording: Option<(Recording, String)>,
    writing: Option<Writing>,
    /// Counts the recordings, so that words of one that was thrown away are not taken for the next.
    count: u64,
    done: mpsc::UnboundedSender<(u64, Result<String, String>)>,
}

/// Ends with its handle: then a recorder that is still ending, and its file, go too.
struct Writing(tokio::task::JoinHandle<()>);

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Speech {
    pub fn new(mic: Box<dyn Microphone>, done: mpsc::UnboundedSender<(u64, Result<String, String>)>) -> Speech {
        Speech { mic, recording: None, writing: None, count: 0, done }
    }

    /// Whether the recording ended by itself, or has to: it is as long as one may be.
    pub fn over(&self) -> bool {
        self.recording.as_ref().is_some_and(|(r, _)| r.over())
    }

    /// End everything, and throw away what was said.
    pub fn stop(&mut self) {
        (self.recording, self.writing) = (None, None);
        self.count += 1;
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
        if self.app.speaking.is_some() {
            return Ok(());
        }
        let r = self.backend.call("dictation/get", json!({})).await.map_err(|e| match e.kind() {
            ErrorCode::MethodNotFound => anyhow!("The Stewpot there is too old for dictation."),
            _ => anyhow!("{}", e.message),
        })?;
        let d: DictationGetResult = serde_json::from_value(r)?;
        let to = d.to.clone().filter(|_| d.by != DictationBy::Nobody);
        let Some(to) = to else { return Err(anyhow!("{}", super::clean(&d.why.unwrap_or_else(|| "Dictation is not set up.".into())))) };
        if let Some(place) = away(&d, self.app.info.remote.as_deref()) {
            if !dictation::agreed(&self.data_dir, &place) {
                self.app.confirm(&format!("What you say goes to {place} to become text."), "Agree, and listen", Then::Dictate { to, place });
                return Ok(());
            }
        }
        self.listen(to)
    }

    /// The user agreed to the place.
    pub fn agreed(&mut self, to: String, place: &str) -> Result<()> {
        dictation::agree(&self.data_dir, place)?;
        self.listen(to)
    }

    fn listen(&mut self, to: String) -> Result<()> {
        let r = self.speech.mic.start().map_err(|e| anyhow!("{}", super::clean(&e)))?;
        self.speech.recording = Some((r, to.clone()));
        self.app.speaking = Some(Speaking::Listening { since: Instant::now(), to: super::clean(&to) });
        Ok(())
    }

    /// Stop to listen, and turn it into text while everything else goes on.
    pub fn heard_out(&mut self) {
        let Some((recording, to)) = self.speech.recording.take() else { return };
        self.speech.count += 1;
        self.app.speaking = Some(Speaking::Writing { since: Instant::now() });
        let (n, done, backend) = (self.speech.count, self.speech.done.clone(), self.backend.clone());
        self.speech.writing = Some(Writing(tokio::spawn(async move {
            let words = async {
                let sound = recording.stop().await?;
                let r = backend.call("dictation/transcribe", dictation::params(&sound, &to)).await.map_err(|e| e.message)?;
                let r: DictationTranscribeResult = serde_json::from_value(r).map_err(|e| e.to_string())?;
                if r.text.trim().is_empty() { Err("Nothing was heard.".into()) } else { Ok(r.text) }
            };
            let _ = done.send((n, words.await));
        })));
    }

    /// Put the words into the box, or say why there are none.
    pub fn words(&mut self, n: u64, words: Result<String, String>) {
        if n != self.speech.count {
            return;
        }
        (self.speech.writing, self.app.speaking) = (None, None);
        match words {
            Ok(t) => self.app.said(&t),
            Err(e) => self.app.error(&super::clean(&e)),
        }
    }

    pub fn hush(&mut self) {
        self.speech.stop();
        self.app.speaking = None;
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
