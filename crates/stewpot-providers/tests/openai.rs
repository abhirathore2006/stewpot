mod common;

use std::time::Duration;

use common::*;
use serde_json::json;
use stewpot_core::provider::{ModelProvider, ProviderErrorKind, StreamDelta};
use stewpot_protocol::StopReason;
use stewpot_providers::OpenAiProvider;

fn data(v: serde_json::Value) -> (Option<&'static str>, serde_json::Value) {
    (None, v)
}

fn chunk(delta: serde_json::Value, finish: Option<&str>) -> (Option<&'static str>, serde_json::Value) {
    data(json!({"id": "c1", "object": "chat.completion.chunk", "model": "gpt-test",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}))
}

fn with_done(mut body: String) -> String {
    body.push_str("data: [DONE]\n\n");
    body
}

#[tokio::test]
async fn streams_text_with_usage() {
    let body = with_done(sse_body(&[
        chunk(json!({"role": "assistant", "content": ""}), None),
        chunk(json!({"content": "Hel"}), None),
        chunk(json!({"content": "lo"}), None),
        chunk(json!({}), Some("stop")),
        data(json!({"id": "c1", "model": "gpt-test", "choices": [],
            "usage": {"prompt_tokens": 100, "completion_tokens": 7, "prompt_tokens_details": {"cached_tokens": 40}}})),
    ]));
    let server = MockServer::start(vec![MockResponse::sse_split(&body, 23)]).await;
    let p = OpenAiProvider::new("openai", format!("{}/v1", server.url), Some("sk-openai-test".into()));
    let (tx, mut rx) = sink();
    let resp = p.complete(&request("gpt-test"), &tx).await.unwrap();
    assert_eq!(resp.message.text(), "Hello");
    assert_eq!(resp.stop_reason, StopReason::EndTurn);
    assert_eq!((resp.usage.input_tokens, resp.usage.cache_read_tokens, resp.usage.output_tokens), (60, 40, 7));
    assert_eq!(resp.usage.cost_usd, None);
    assert_eq!(drain(&mut rx), vec![StreamDelta::Text("Hel".into()), StreamDelta::Text("lo".into())]);

    let r = &server.requests()[0];
    assert_eq!(r.request_line, "POST /v1/chat/completions HTTP/1.1");
    assert_eq!(r.header("authorization"), Some("Bearer sk-openai-test"));
    assert_eq!(r.body["stream"], json!(true));
    assert_eq!(r.body["stream_options"], json!({"include_usage": true}));
    assert_eq!(r.body["tools"][0]["type"], json!("function"));
    assert_eq!(r.body["tools"][0]["function"]["name"], json!("core__read"));
    assert_eq!(r.body["messages"][0], json!({"role": "system", "content": "You are a test."}));
}

#[tokio::test]
async fn tool_call_deltas_across_chunks() {
    let body = with_done(sse_body(&[
        chunk(json!({"role": "assistant", "content": null, "tool_calls": [
            {"index": 0, "id": "call_a", "type": "function", "function": {"name": "core__read", "arguments": ""}}]}), None),
        chunk(json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"pa"}}]}), None),
        chunk(json!({"tool_calls": [{"index": 1, "id": "call_b", "type": "function", "function": {"name": "core__list", "arguments": "{}"}}]}), None),
        chunk(json!({"tool_calls": [{"index": 0, "function": {"arguments": "th\":\"a.rs\"}"}}]}), None),
        chunk(json!({}), Some("tool_calls")),
    ]));
    let server = MockServer::start(vec![MockResponse::sse_split(&body, 17)]).await;
    // Local endpoint: no API key.
    let p = OpenAiProvider::new("ollama", format!("{}/v1", server.url), None);
    assert_eq!(p.id(), "ollama");
    let (tx, _rx) = sink();
    let resp = p.complete(&request("llama3"), &tx).await.unwrap();
    assert_eq!(resp.stop_reason, StopReason::ToolUse);
    let uses = resp.message.tool_uses();
    assert_eq!(uses, vec![("call_a", "core__read", &json!({"path": "a.rs"})), ("call_b", "core__list", &json!({}))]);
    let r = &server.requests()[0];
    assert_eq!(r.header("authorization"), None);
    assert_eq!(r.body["max_tokens"], json!(1024));
}

#[tokio::test]
async fn length_finish_and_reasoning() {
    let body = with_done(sse_body(&[
        chunk(json!({"reasoning_content": "hmm"}), None),
        chunk(json!({"content": "cut"}), None),
        chunk(json!({}), Some("length")),
    ]));
    let server = MockServer::start(vec![MockResponse::sse(vec![body])]).await;
    let p = OpenAiProvider::new("deepseek", server.url.clone(), None);
    let (tx, mut rx) = sink();
    let resp = p.complete(&request("m"), &tx).await.unwrap();
    assert_eq!(resp.stop_reason, StopReason::MaxTokens);
    assert_eq!(drain(&mut rx), vec![StreamDelta::Thinking("hmm".into()), StreamDelta::Text("cut".into())]);
}

#[tokio::test]
async fn http_errors() {
    let server = MockServer::start(vec![
        MockResponse::error(429, r#"{"error":{"message":"Rate limit reached","type":"requests","code":"rate_limit_exceeded"}}"#)
            .header("retry-after", "3"),
        MockResponse::error(500, r#"{"error":{"message":"boom","type":"server_error"}}"#),
        MockResponse::error(401, r#"{"error":{"message":"Incorrect API key provided: sk-opena***test","type":"invalid_request_error"}}"#),
        MockResponse::error(400, r#"{"error":{"message":"This model's maximum context length is 8192 tokens","type":"invalid_request_error","code":"context_length_exceeded"}}"#),
    ])
    .await;
    let p = OpenAiProvider::new("openai", server.url.clone(), Some("sk-openai-test".into()));
    let (tx, _rx) = sink();
    let e = p.complete(&request("m"), &tx).await.unwrap_err();
    assert_eq!(e.kind, ProviderErrorKind::RateLimited);
    assert_eq!(e.retry_after, Some(Duration::from_secs(3)));
    assert_eq!(p.complete(&request("m"), &tx).await.unwrap_err().kind, ProviderErrorKind::Transient);
    assert_eq!(p.complete(&request("m"), &tx).await.unwrap_err().kind, ProviderErrorKind::Auth);
    assert_eq!(p.complete(&request("m"), &tx).await.unwrap_err().kind, ProviderErrorKind::ContextTooLong);
}

#[tokio::test]
async fn error_chunk_mid_stream() {
    let body = sse_body(&[
        chunk(json!({"content": "par"}), None),
        data(json!({"error": {"message": "upstream overloaded", "type": "server_error"}})),
    ]);
    let server = MockServer::start(vec![MockResponse::sse(vec![body])]).await;
    let p = OpenAiProvider::new("openai", server.url.clone(), None);
    let (tx, _rx) = sink();
    let e = p.complete(&request("m"), &tx).await.unwrap_err();
    assert_eq!(e.kind, ProviderErrorKind::Transient);
    assert!(e.message.contains("upstream overloaded"));
}

#[tokio::test]
async fn stream_without_finish_is_transient() {
    let body = sse_body(&[chunk(json!({"content": "par"}), None)]);
    let server = MockServer::start(vec![MockResponse::sse(vec![body])]).await;
    let p = OpenAiProvider::new("openai", server.url.clone(), None);
    let (tx, _rx) = sink();
    assert_eq!(p.complete(&request("m"), &tx).await.unwrap_err().kind, ProviderErrorKind::Transient);
}

/// The list for choosing a model (MDL-6). An error of the server does not show the key.
#[tokio::test]
async fn lists_its_models() {
    let list = json!({"data": [{"id": "a/one", "name": "One", "context_length": 200000}, {"id": "two"}, {"no": "id"}]}).to_string();
    let answers = vec![MockResponse::error(200, &list), MockResponse::error(200, "<html>"), MockResponse::error(401, r#"{"error": {"message": "bad key sk-test-key"}}"#)];
    let server = MockServer::start(answers).await;
    let p = OpenAiProvider::new("openai", format!("{}/v1", server.url), Some("sk-test-key".into()));
    let all = p.models().await.unwrap();
    assert_eq!(all.iter().map(|m| (m.id.as_str(), m.name.as_deref(), m.context)).collect::<Vec<_>>(), [("a/one", Some("One"), Some(200_000)), ("two", None, None)]);
    let r = &server.requests()[0];
    assert_eq!((r.request_line.as_str(), r.header("authorization")), ("GET /v1/models HTTP/1.1", Some("Bearer sk-test-key")));
    assert!(p.models().await.unwrap_err().message.contains("not understood"));
    let e = p.models().await.unwrap_err();
    assert!(!e.message.contains("sk-test-key"), "{e}");
}

/// CLD-26: the numbers of texts come in the order of the texts, however the server sorts them.
#[tokio::test]
async fn says_what_texts_mean() {
    let one = |i: u32, v: serde_json::Value| json!({"index": i, "embedding": v});
    let answers = [json!({"data": [one(1, json!([0.5, 2])), one(0, json!([1, 0]))]}), json!({"data": [one(0, json!([1]))]}), json!({"data": [one(7, json!([1])), one(0, json!([1]))]}), json!({"data": [one(0, json!(["x"]))]})];
    let server = MockServer::start(answers.iter().map(|a| MockResponse::error(200, &a.to_string())).collect()).await;
    let p = OpenAiProvider::new("openai", format!("{}/v1", server.url), Some("sk-test-key".into()));
    let texts = ["tea".to_string(), "soup".to_string()];
    assert_eq!(p.embed("small", &texts).await.unwrap(), [vec![1.0, 0.0], vec![0.5, 2.0]]);
    let r = &server.requests()[0];
    assert_eq!((r.request_line.as_str(), r.header("authorization")), ("POST /v1/embeddings HTTP/1.1", Some("Bearer sk-test-key")));
    assert_eq!((&r.body["model"], &r.body["input"]), (&json!("small"), &json!(texts)));
    for _ in 1..4 {
        assert!(p.embed("small", &texts).await.unwrap_err().message.contains("not understood"));
    }
}
