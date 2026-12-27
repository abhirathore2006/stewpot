mod common;

use std::time::Duration;

use common::*;
use serde_json::json;
use stewpot_core::provider::{ModelProvider, ProviderErrorKind, StreamDelta};
use stewpot_protocol::{ContentBlock, StopReason};
use stewpot_providers::AnthropicProvider;

fn message_start(model: &str) -> (Option<&'static str>, serde_json::Value) {
    (
        Some("message_start"),
        json!({"type": "message_start", "message": {"id": "msg_1", "type": "message", "role": "assistant", "model": model,
            "content": [], "stop_reason": null,
            "usage": {"input_tokens": 1000, "output_tokens": 1, "cache_creation_input_tokens": 2000, "cache_read_input_tokens": 3000}}}),
    )
}

fn ev(name: &'static str, data: serde_json::Value) -> (Option<&'static str>, serde_json::Value) {
    (Some(name), data)
}

fn provider(url: &str) -> AnthropicProvider {
    AnthropicProvider::new("sk-ant-test-key".into()).with_base_url(format!("{url}/"))
}

#[tokio::test]
async fn streams_text_and_reports_usage_and_cost() {
    let body = sse_body(&[
        message_start("claude-opus-5-5"),
        ev("content_block_start", json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})),
        ev("ping", json!({"type": "ping"})),
        ev("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hello"}})),
        ev("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": ", wörld"}})),
        ev("content_block_stop", json!({"type": "content_block_stop", "index": 0})),
        ev("message_delta", json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 500}})),
        ev("message_stop", json!({"type": "message_stop"})),
    ]);
    let server = MockServer::start(vec![MockResponse::sse_split(&body, 37)]).await;
    let (tx, mut rx) = sink();
    let resp = provider(&server.url).complete(&request("claude-opus-5-5"), &tx).await.unwrap();

    assert_eq!(resp.message.text(), "Hello, wörld");
    assert_eq!(resp.stop_reason, StopReason::EndTurn);
    assert_eq!(resp.model, "claude-opus-5-5");
    assert_eq!(drain(&mut rx), vec![StreamDelta::Text("Hello".into()), StreamDelta::Text(", wörld".into())]);
    let u = resp.usage;
    assert_eq!((u.input_tokens, u.output_tokens, u.cache_write_tokens, u.cache_read_tokens), (1000, 500, 2000, 3000));
    // 1000*4 + 500*20 + 2000*5 + 3000*0.2, per million.
    let expected = (4000.0 + 10_000.0 + 10_000.0 + 600.0) / 1_000_000.0;
    assert!((u.cost_usd.unwrap() - expected).abs() < 1e-12);

    let reqs = server.requests();
    assert_eq!(reqs.len(), 1);
    let r = &reqs[0];
    assert_eq!(r.request_line, "POST /v1/messages HTTP/1.1");
    assert_eq!(r.header("x-api-key"), Some("sk-ant-test-key"));
    assert_eq!(r.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(r.body["stream"], json!(true));
    assert_eq!(r.body["system"][0]["cache_control"], json!({"type": "ephemeral"}));
    assert_eq!(r.body["tools"][0]["cache_control"], json!({"type": "ephemeral"}));
    assert_eq!(r.body["messages"][0], json!({"role": "user", "content": [{"type": "text", "text": "hello"}]}));
}

#[tokio::test]
async fn tool_use_input_split_across_deltas() {
    let body = sse_body(&[
        message_start("claude-sonnet-4-5"),
        ev("content_block_start", json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})),
        ev("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Reading."}})),
        ev("content_block_stop", json!({"type": "content_block_stop", "index": 0})),
        ev("content_block_start", json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "core__read", "input": {}}})),
        ev("content_block_delta", json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": ""}})),
        ev("content_block_delta", json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{\"pa"}})),
        ev("content_block_delta", json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "th\": \"READ"}})),
        ev("content_block_delta", json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "ME.md\"}"}})),
        ev("content_block_stop", json!({"type": "content_block_stop", "index": 1})),
        ev("content_block_start", json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "toolu_2", "name": "core__list", "input": {}}})),
        ev("content_block_stop", json!({"type": "content_block_stop", "index": 2})),
        ev("message_delta", json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 40}})),
        ev("message_stop", json!({"type": "message_stop"})),
    ]);
    let server = MockServer::start(vec![MockResponse::sse_split(&body, 11)]).await;
    let (tx, _rx) = sink();
    let resp = provider(&server.url).complete(&request("claude-sonnet-4-5"), &tx).await.unwrap();
    assert_eq!(resp.stop_reason, StopReason::ToolUse);
    let uses = resp.message.tool_uses();
    assert_eq!(uses.len(), 2);
    assert_eq!(uses[0], ("toolu_1", "core__read", &json!({"path": "README.md"})));
    assert_eq!(uses[1], ("toolu_2", "core__list", &json!({})));
    assert_eq!(resp.message.content[0], ContentBlock::text("Reading."));
}

#[tokio::test]
async fn thinking_with_signature() {
    let body = sse_body(&[
        message_start("claude-opus-5-5"),
        ev("content_block_start", json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}})),
        ev("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "Let me "}})),
        ev("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "think."}})),
        ev("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "EqQBCgIYAh"}})),
        ev("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "IkB2"}})),
        ev("content_block_stop", json!({"type": "content_block_stop", "index": 0})),
        ev("content_block_start", json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}})),
        ev("content_block_delta", json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "42"}})),
        ev("content_block_stop", json!({"type": "content_block_stop", "index": 1})),
        ev("message_delta", json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 9}})),
        ev("message_stop", json!({"type": "message_stop"})),
    ]);
    let server = MockServer::start(vec![MockResponse::sse(vec![body])]).await;
    let (tx, mut rx) = sink();
    let mut req = request("claude-opus-5-5");
    req.thinking_budget = Some(4000);
    let resp = provider(&server.url).complete(&req, &tx).await.unwrap();
    assert_eq!(
        resp.message.content[0],
        ContentBlock::Thinking { thinking: "Let me think.".into(), signature: Some("EqQBCgIYAhIkB2".into()) }
    );
    assert_eq!(resp.message.text(), "42");
    assert_eq!(
        drain(&mut rx),
        vec![StreamDelta::Thinking("Let me ".into()), StreamDelta::Thinking("think.".into()), StreamDelta::Text("42".into())]
    );
    assert_eq!(server.requests()[0].body["thinking"]["type"], json!("adaptive"));
}

#[tokio::test]
async fn rate_limited_with_retry_after() {
    let server = MockServer::start(vec![MockResponse::error(
        429,
        r#"{"type":"error","error":{"type":"rate_limit_error","message":"Number of requests has exceeded your rate limit"}}"#,
    )
    .header("retry-after", "12")])
    .await;
    let (tx, _rx) = sink();
    let err = provider(&server.url).complete(&request("claude-opus-5-5"), &tx).await.unwrap_err();
    assert_eq!(err.kind, ProviderErrorKind::RateLimited);
    assert_eq!(err.retry_after, Some(Duration::from_secs(12)));
    assert!(err.retryable());
    assert!(err.message.contains("rate_limit_error"));
}

#[tokio::test]
async fn server_error_is_transient() {
    let server = MockServer::start(vec![
        MockResponse::error(500, r#"{"type":"error","error":{"type":"api_error","message":"Internal server error"}}"#),
        MockResponse::error(529, r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#),
    ])
    .await;
    let (tx, _rx) = sink();
    let p = provider(&server.url);
    let err = p.complete(&request("claude-opus-5-5"), &tx).await.unwrap_err();
    assert_eq!(err.kind, ProviderErrorKind::Transient);
    assert!(err.message.contains("500"));
    let err = p.complete(&request("claude-opus-5-5"), &tx).await.unwrap_err();
    assert_eq!(err.kind, ProviderErrorKind::Transient);
}

#[tokio::test]
async fn auth_and_context_errors() {
    let server = MockServer::start(vec![
        MockResponse::error(401, r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#),
        MockResponse::error(400, r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 1000001 tokens > 1000000 maximum"}}"#),
        MockResponse::error(400, r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages: field required"}}"#),
    ])
    .await;
    let (tx, _rx) = sink();
    let p = provider(&server.url);
    let kinds = [ProviderErrorKind::Auth, ProviderErrorKind::ContextTooLong, ProviderErrorKind::InvalidRequest];
    for k in kinds {
        let err = p.complete(&request("claude-opus-5-5"), &tx).await.unwrap_err();
        assert_eq!(err.kind, k);
        assert!(!err.message.contains("sk-ant-test-key"));
    }
}

#[tokio::test]
async fn error_event_mid_stream() {
    let body = sse_body(&[
        message_start("claude-opus-5-5"),
        ev("content_block_start", json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})),
        ev("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "partial"}})),
        ev("error", json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}})),
    ]);
    let server = MockServer::start(vec![MockResponse::sse_split(&body, 50)]).await;
    let (tx, mut rx) = sink();
    let err = provider(&server.url).complete(&request("claude-opus-5-5"), &tx).await.unwrap_err();
    assert_eq!(err.kind, ProviderErrorKind::Transient);
    assert!(err.message.contains("Overloaded"));
    assert_eq!(drain(&mut rx), vec![StreamDelta::Text("partial".into())]);
}

#[tokio::test]
async fn truncated_stream_is_transient() {
    let body = sse_body(&[
        message_start("claude-opus-5-5"),
        ev("content_block_start", json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})),
    ]);
    let server = MockServer::start(vec![MockResponse::sse(vec![body])]).await;
    let (tx, _rx) = sink();
    let err = provider(&server.url).complete(&request("claude-opus-5-5"), &tx).await.unwrap_err();
    assert_eq!(err.kind, ProviderErrorKind::Transient);
}

#[tokio::test]
async fn unknown_model_has_no_cost() {
    let body = sse_body(&[
        message_start("some-proxy-model"),
        ev("message_delta", json!({"type": "message_delta", "delta": {"stop_reason": "max_tokens"}, "usage": {"output_tokens": 3}})),
        ev("message_stop", json!({"type": "message_stop"})),
    ]);
    let server = MockServer::start(vec![MockResponse::sse(vec![body])]).await;
    let (tx, _rx) = sink();
    let resp = provider(&server.url).complete(&request("some-proxy-model"), &tx).await.unwrap();
    assert_eq!(resp.usage.cost_usd, None);
    assert_eq!(resp.stop_reason, StopReason::MaxTokens);
}

#[tokio::test]
async fn connection_refused_is_transient() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let (tx, _rx) = sink();
    let err = provider(&url).complete(&request("claude-opus-5-5"), &tx).await.unwrap_err();
    assert_eq!(err.kind, ProviderErrorKind::Transient);
}

/// The list for choosing a model (MDL-6). An error of the server does not show the key.
#[tokio::test]
async fn lists_its_models() {
    let list = json!({"data": [{"id": "a/one", "display_name": "One", "max_input_tokens": 200000}, {"id": "two"}, {"no": "id"}]}).to_string();
    let answers = vec![MockResponse::error(200, &list), MockResponse::error(200, "<html>"), MockResponse::error(401, r#"{"error": {"message": "bad key sk-test-key"}}"#)];
    let server = MockServer::start(answers).await;
    let p = AnthropicProvider::new("sk-test-key".to_string()).with_base_url(&server.url);
    let all = p.models().await.unwrap();
    assert_eq!(all.iter().map(|m| (m.id.as_str(), m.name.as_deref(), m.context)).collect::<Vec<_>>(), [("a/one", Some("One"), Some(200_000)), ("two", None, None)]);
    let r = &server.requests()[0];
    assert_eq!((r.request_line.as_str(), r.header("x-api-key")), ("GET /v1/models?limit=1000 HTTP/1.1", Some("sk-test-key")));
    assert!(p.models().await.unwrap_err().message.contains("not understood"));
    let e = p.models().await.unwrap_err();
    assert!(!e.message.contains("sk-test-key"), "{e}");
}

/// A key in a header of its own would go along to another host.
#[tokio::test]
async fn a_redirect_is_not_followed() {
    let other = MockServer::start(vec![MockResponse::error(200, "{\"data\": []}")]).await;
    let server = MockServer::start(vec![MockResponse::error(302, "").header("location", &format!("{}/v1/models", other.url))]).await;
    let e = AnthropicProvider::new("sk-test-key".to_string()).with_base_url(&server.url).models().await.unwrap_err();
    assert!(e.message.contains("HTTP 302") && other.requests().is_empty(), "{e}");
}

/// An answer without end says no more than one with an end.
#[tokio::test]
async fn an_error_is_read_only_so_far() {
    let body = format!("{{\"error\": {{\"message\": \"{}\"}}}}", "x".repeat(2 << 20));
    let server = MockServer::start(vec![MockResponse::error(400, &body)]).await;
    let e = AnthropicProvider::new("sk-test-key".to_string()).with_base_url(&server.url).models().await.unwrap_err();
    // Cut off, it is no JSON any more, so it is shown as it is.
    assert!(e.message.starts_with("HTTP 400: {\"error\"") && e.message.len() < 600, "{e}");
}
