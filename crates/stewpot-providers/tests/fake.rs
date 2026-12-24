mod common;

use std::sync::Arc;

use common::*;
use serde_json::json;
use stewpot_core::provider::{ModelProvider, ModelResponse, RetryingProvider, StreamDelta};
use stewpot_protocol::{ContentBlock, Message, Role, StopReason, Usage};
use stewpot_providers::{FakeProvider, FakeStep, SCRIPT_EXHAUSTED_TEXT};

const SCRIPT: &str = r#"{"steps": [
  {"text": "I'll read it.", "tool_calls": [{"id": "call_1", "name": "core.read", "input": {"path": "README.md"}}]},
  {"tool_calls": [{"name": "core.list"}, {"name": "core.grep", "input": {"q": "x"}}]},
  {"text": "Done.", "thinking": "optional reasoning text", "stop_reason": "end_turn"}
]}"#;

#[tokio::test]
async fn plays_script_in_order() {
    let fake = FakeProvider::from_json(SCRIPT).unwrap();
    assert_eq!(fake.id(), "fake");
    assert_eq!(fake.remaining(), 3);
    let (tx, mut rx) = sink();
    let req = request("fake-model");

    let r1 = fake.complete(&req, &tx).await.unwrap();
    assert_eq!(r1.stop_reason, StopReason::ToolUse);
    assert_eq!(r1.message.text(), "I'll read it.");
    assert_eq!(r1.message.tool_uses(), vec![("call_1", "core.read", &json!({"path": "README.md"}))]);
    assert_eq!(r1.model, "fake-model");
    let text: String = drain(&mut rx)
        .into_iter()
        .map(|d| match d {
            StreamDelta::Text(t) => t,
            StreamDelta::Thinking(_) => panic!("no thinking expected"),
        })
        .collect();
    assert_eq!(text, "I'll read it.");

    let r2 = fake.complete(&req, &tx).await.unwrap();
    assert_eq!(r2.stop_reason, StopReason::ToolUse);
    assert_eq!(
        r2.message.tool_uses(),
        vec![("fake_call_1", "core.list", &json!({})), ("fake_call_2", "core.grep", &json!({"q": "x"}))]
    );
    assert_eq!(r2.message.text(), "");

    let r3 = fake.complete(&req, &tx).await.unwrap();
    assert_eq!(r3.stop_reason, StopReason::EndTurn);
    assert_eq!(r3.message.content[0], ContentBlock::Thinking { thinking: "optional reasoning text".into(), signature: None });
    let deltas = drain(&mut rx);
    assert!(deltas.len() > 2, "text and thinking arrive as several deltas");
    assert!(matches!(deltas[0], StreamDelta::Thinking(_)));

    let r4 = fake.complete(&req, &tx).await.unwrap();
    assert_eq!(r4.message.text(), SCRIPT_EXHAUSTED_TEXT);
    assert_eq!(r4.stop_reason, StopReason::EndTurn);
    assert_eq!(fake.remaining(), 0);
    assert_eq!(fake.requests().len(), 4);
}

#[tokio::test]
async fn records_requests_and_estimates_usage() {
    let fake = FakeProvider::new(vec![FakeStep::text("abcdefgh")]);
    let (tx, _rx) = sink();
    let mut req = request("m");
    req.system = "x".repeat(40);
    req.messages = vec![Message::user_text("y".repeat(60))];
    let r = fake.complete(&req, &tx).await.unwrap();
    assert_eq!(r.usage.input_tokens, 25);
    assert_eq!(r.usage.output_tokens, 2);
    assert_eq!(r.usage.cost_usd, None);
    let seen = fake.requests();
    assert_eq!(seen, vec![req]);
}

#[tokio::test]
async fn loads_from_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script.json");
    std::fs::write(&path, SCRIPT).unwrap();
    let fake = FakeProvider::from_file(&path).unwrap();
    assert_eq!(fake.remaining(), 3);
}

#[tokio::test]
async fn replays_recorded_responses() {
    let recorded = ModelResponse {
        message: Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::text("recorded"),
                ContentBlock::ToolUse { id: "toolu_9".into(), name: "core__read".into(), input: json!({"path": "x"}) },
            ],
        },
        stop_reason: StopReason::ToolUse,
        usage: Usage { input_tokens: 10, output_tokens: 5, ..Default::default() },
        model: "claude-opus-5-5".into(),
    };
    let fake = FakeProvider::replay(vec![recorded.clone()]);
    let (tx, mut rx) = sink();
    let r = fake.complete(&request("whatever"), &tx).await.unwrap();
    assert_eq!(r, recorded);
    let text: String = drain(&mut rx)
        .into_iter()
        .filter_map(|d| if let StreamDelta::Text(t) = d { Some(t) } else { None })
        .collect();
    assert_eq!(text, "recorded");
    assert_eq!(fake.complete(&request("whatever"), &tx).await.unwrap().message.text(), SCRIPT_EXHAUSTED_TEXT);
}

#[tokio::test]
async fn works_behind_retrying_provider() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<FakeProvider>();
    let fake = Arc::new(FakeProvider::new(vec![FakeStep::text("ok")]));
    let chain = RetryingProvider::new(vec![(fake.clone() as Arc<dyn ModelProvider>, "fake-1".into())]);
    let (tx, _rx) = sink();
    let r = chain.complete(&request("ignored"), &tx, &tokio_util::sync::CancellationToken::new()).await.unwrap();
    assert_eq!(r.message.text(), "ok");
    assert_eq!(fake.requests()[0].model, "fake-1");
}
