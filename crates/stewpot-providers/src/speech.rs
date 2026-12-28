//! Speech into text, by a server with the OpenAI API: `POST …/audio/transcriptions` (DIC-2). Many servers
//! have it, also ones that run at home.
//!
//! Spec: <https://platform.openai.com/docs/api-reference/audio/createTranscription>

use stewpot_core::interfaces::Speech;

use crate::http::{build_client, network_error, send};

/// Bytes read of an answer. It is a few pages of text at most.
const MAX_ANSWER: usize = 1 << 20;

/// The words in a recording. The error is for the user.
pub async fn transcribe(s: Speech<'_>) -> Result<String, String> {
    let url = format!("{}/audio/transcriptions", s.base_url.trim().trim_end_matches('/'));
    let url = reqwest::Url::parse(&url).map_err(|_| "base_url of [dictation] is not a web address")?;
    // Without encryption only on this computer and inside the network, whatever a name leads to.
    let client = if url.scheme() == "http" { stewpot_net::guarded(url.as_str(), true, s.timeout)?.1 } else { build_client() };
    let host = url.host_str().unwrap_or_default().to_string();
    let (kind, body) = form(&s);
    let mut req = client.post(url).timeout(s.timeout).header("content-type", kind).body(body);
    if let Some(k) = s.key {
        req = req.bearer_auth(k);
    }
    let mut resp = send(req, s.key.as_slice()).await.map_err(|e| match e.message.strip_prefix("network error: ") {
        // The first words of the library say only that something was sent.
        Some(_) => format!("{host} cannot be reached, or it took too long"),
        None => e.message,
    })?;
    let mut body = vec![];
    while let Some(c) = resp.chunk().await.map_err(|e| network_error(e).message)? {
        body.extend_from_slice(&c);
        if body.len() > MAX_ANSWER {
            return Err("its answer is far longer than anybody can say in that time".into());
        }
    }
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    v["text"].as_str().map(String::from).ok_or_else(|| "its answer is not understood; the address has to be one with /audio/transcriptions, as the OpenAI API has it".into())
}

/// The form with the recording, and its content type.
fn form(s: &Speech) -> (String, Vec<u8>) {
    let line = format!("stewpot-{:032x}", rand::random::<u128>());
    let mut out = vec![];
    for (name, value) in [("model", Some(s.model)), ("language", s.language), ("response_format", Some("json"))] {
        if let Some(v) = value {
            out.extend_from_slice(format!("--{line}\r\ncontent-disposition: form-data; name=\"{name}\"\r\n\r\n{v}\r\n").as_bytes());
        }
    }
    // The name is for the kind of file only, and says nothing about anybody.
    let (ending, kind) = (s.sound.kind.extension(), s.sound.kind.media_type());
    out.extend_from_slice(format!("--{line}\r\ncontent-disposition: form-data; name=\"file\"; filename=\"recording.{ending}\"\r\ncontent-type: {kind}\r\n\r\n").as_bytes());
    out.extend_from_slice(&s.sound.bytes);
    out.extend_from_slice(format!("\r\n--{line}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={line}"), out)
}
