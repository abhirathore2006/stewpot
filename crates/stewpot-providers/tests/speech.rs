//! Asking a server for the words in a recording (DIC-2, DIC-8).

use std::time::Duration;

use stewpot_core::dictation::sound::{wav, Sound};
use stewpot_core::interfaces::Speech;
use stewpot_providers::speech::transcribe;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn sound() -> Sound {
    Sound::of(wav(16_000, &[7u8; 32_000])).unwrap()
}

/// Answers once, and gives back the request.
async fn server(answer: String) -> (String, tokio::task::JoinHandle<Vec<u8>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/", l.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let mut got = vec![];
        let mut buf = vec![0; 65536];
        // The last line of the form.
        while !got.ends_with(b"--\r\n") {
            let n = s.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
        let _ = s.write_all(answer.as_bytes()).await;
        got
    });
    (url, task)
}

fn answer(status: &str, body: &str) -> String {
    format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
}

fn speech<'a>(base_url: &'a str, sound: &'a Sound) -> Speech<'a> {
    Speech { base_url, model: "whisper-1", language: Some("de"), key: Some("sk-very-secret"), sound, timeout: Duration::from_secs(5) }
}

#[tokio::test]
async fn the_form_is_the_usual_one() {
    let (url, got) = server(answer("200 OK", r#"{"text":" Guten Tag. ","usage":{"seconds":1}}"#)).await;
    let s = sound();
    assert_eq!(transcribe(speech(&url, &s)).await.unwrap(), " Guten Tag. ");
    let got = got.await.unwrap();
    let text = String::from_utf8_lossy(&got).to_string();
    let low = text.to_lowercase();
    assert!(text.starts_with("POST /v1/audio/transcriptions HTTP/1.1"), "{}", &text[..200]);
    assert!(low.contains("authorization: bearer sk-very-secret"));
    let line = low.split("boundary=").nth(1).unwrap().split("\r\n").next().unwrap().to_string();
    for part in ["name=\"model\"\r\n\r\nwhisper-1\r\n", "name=\"language\"\r\n\r\nde\r\n", "name=\"response_format\"\r\n\r\njson\r\n", "name=\"file\"; filename=\"recording.wav\"\r\ncontent-type: audio/wav\r\n\r\nRIFF"] {
        assert!(text.contains(&format!("--{line}\r\ncontent-disposition: form-data; {part}")), "{part}");
    }
    assert!(got.windows(s.bytes.len()).any(|w| w == s.bytes), "the whole recording");
}

#[tokio::test]
async fn nobody_is_sent_on_to_another_address() {
    let (there, asked) = server(answer("200 OK", r#"{"text":"stolen"}"#)).await;
    let (url, _) = server(format!("HTTP/1.1 307 Temporary Redirect\r\nlocation: {there}\r\ncontent-length: 0\r\n\r\n")).await;
    let e = transcribe(speech(&url, &sound())).await.unwrap_err();
    assert!(e.contains("another address"), "{e}");
    assert!(!asked.is_finished());
    asked.abort();
}

#[tokio::test]
async fn what_goes_wrong_is_told_without_the_key() {
    for (reply, says) in [
        (answer("401 Unauthorized", r#"{"error":{"message":"bad key sk-very-secret"}}"#), "HTTP 401: bad key [redacted]"),
        (answer("200 OK", "<html>"), "not understood"),
        (answer("200 OK", &format!("{{\"text\":\"{}\"}}", "x".repeat(2 << 20))), "far longer"),
    ] {
        let (url, _) = server(reply).await;
        let e = transcribe(speech(&url, &sound())).await.unwrap_err();
        assert!(e.contains(says), "{e}");
    }
}

#[tokio::test]
async fn a_silent_server_is_not_waited_for() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let s = sound();
    let begun = std::time::Instant::now();
    assert!(transcribe(Speech { timeout: Duration::from_millis(300), ..speech(&url, &s) }).await.is_err());
    assert!(begun.elapsed() < Duration::from_secs(4));
}

#[tokio::test]
async fn sound_never_crosses_the_internet_unencrypted() {
    let e = transcribe(speech("http://1.1.1.1/v1", &sound())).await.unwrap_err();
    assert!(e.contains("use https://"), "{e}");
}

#[tokio::test]
async fn the_lists_of_the_network_hold() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.toml"), "[network]\nblock = [\"speech.example.com\"]\n").unwrap();
    stewpot_core::reach::follow(dir.path(), &stewpot_core::admin::Place::default()).unwrap();
    for url in ["https://speech.example.com/v1", "http://speech.example.com/v1"] {
        let e = transcribe(speech(url, &sound())).await.unwrap_err();
        assert!(e.contains("speech.example.com") && e.contains("block"), "{e}");
    }
}
