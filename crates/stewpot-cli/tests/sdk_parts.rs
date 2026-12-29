//! Models, memory, a reviewer and summaries of this program, against the real engine (SDK-8, CTX-2). TypeScript and Python run the same.

mod sdk;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use sdk::Pot;
use serde_json::json;
use stewpot::protocol::{ConfigSource, ErrorCode, EventKind, Message, Mode, SessionCreateParams, StopReason, ToolOutcome};
use stewpot::{Client, KeptEntry, MemoryKeeper, ModelReply, ModelsAbout, Parts, Verdict};

struct Shelf;

impl MemoryKeeper for Shelf {
    async fn list(&self, spaces: Vec<String>) -> Result<Vec<KeptEntry>, String> {
        let entry = |space| KeptEntry { space, id: "m1".into(), text: "likes plums".into(), origin: String::new(), created_at: String::new(), expires_at: None };
        Ok(spaces.into_iter().filter(|s| s.ends_with("/user")).map(entry).collect())
    }
    async fn search(&self, spaces: Vec<String>, _: String, _: usize) -> Result<Vec<KeptEntry>, String> {
        self.list(spaces).await
    }
    async fn write(&self, _: KeptEntry) -> Result<(), String> {
        Err("the shelf is full".into())
    }
    async fn delete(&self, _: String, _: String) -> Result<bool, String> {
        Ok(false)
    }
}

#[tokio::test]
async fn a_session_uses_the_models_memory_and_reviewer_of_a_program() {
    let pot = Pot::start(&json!([]), &[]).await;
    let client = Client::connect_ws(&pot.url(), &pot.token).await.unwrap();
    let (seen, judged) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
    let parts = Parts::new();
    let (s, relay) = (seen.clone(), pot.relay.clone());
    parts.provider("mine", ModelsAbout { models: vec!["small".into()], pictures: true, ..Default::default() }, move |request, stream| {
        let first = {
            let mut s = s.lock().unwrap();
            s.push(format!("{request:?}"));
            s.len() == 1
        };
        let relay = relay.clone();
        async move {
            if first {
                // Its answer is lost. It is asked again when the client is back.
                relay.cut();
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            if request.messages.len() == 1 {
                let message = json!({"role": "assistant", "content": [{"type": "tool_use", "id": "c1", "name": "core__shell", "input": {"command": "echo soup > made"}}]});
                return Ok(ModelReply { message: serde_json::from_value(message).unwrap(), stop_reason: StopReason::ToolUse, usage: Default::default() });
            }
            stream.text("Done.").await;
            Ok(ModelReply { message: Message::assistant_text("Done."), stop_reason: StopReason::EndTurn, usage: Default::default() })
        }
    });
    let j = judged.clone();
    parts.reviewer("careful", move |call| {
        j.lock().unwrap().push((call.user_requests, call.proposed_action.tool));
        async { Ok(Verdict::Reject("not in my kitchen".into())) }
    });
    parts.memory("shelf", Shelf);
    parts.summarizer("short", |c| async move { Ok(format!("IN MY WORDS, {}", c.messages.len())) });
    client.serve(&parts).await.unwrap();
    assert!(client.models().list().await.unwrap().models.iter().any(|m| m.model == "client.mine/small"));
    let model = SessionCreateParams { workspace: pot.ws().display().to_string(), model: Some("client.mine/small".into()), ..Default::default() };
    let with = SessionCreateParams { acknowledge_no_sandbox: true, mode: Some(Mode::Auto), memory: Some("shelf".into()), reviewer: Some("careful".into()), ..model.clone() };
    let session = client.sessions().create(with).await.unwrap();
    let r = session.run("cook", None).await.unwrap();
    assert_eq!(r.result.as_deref(), Some("Done."));
    assert_eq!(*judged.lock().unwrap(), [(vec!["cook".to_string()], "core.shell".to_string())]);
    assert!(seen.lock().unwrap()[0].contains("likes plums"));
    let ended: Vec<_> = r.events.iter().filter_map(|e| if let EventKind::ToolFinished { outcome, output, .. } = &e.kind { Some((*outcome, output.clone())) } else { None }).collect();
    assert!(ended.len() == 1 && ended[0].0 == ToolOutcome::Rejected && ended[0].1.contains("not in my kitchen"), "{ended:?}");
    assert!(!pot.ws().join("made").exists());
    // They belong to one client, and what is refused changes nothing.
    let other = Client::connect_ws(&pot.url(), &pot.token).await.unwrap();
    assert!(other.serve(&parts).await.unwrap_err().to_string().contains("another client"));
    let bad = Parts::new();
    bad.memory("a/b", Shelf);
    assert_eq!(client.serve(&bad).await.unwrap_err().code(), Some(ErrorCode::InvalidParams));
    // What was refused or has a client that is gone can go to another one.
    assert_eq!(other.serve(&bad).await.unwrap_err().code(), Some(ErrorCode::InvalidParams));
    let good = Parts::new();
    good.memory("spare", Shelf);
    other.serve(&good).await.unwrap();
    assert!(client.serve(&good).await.unwrap_err().to_string().contains("another client"));
    drop(other);
    let third = Client::connect_ws(&pot.url(), &pot.token).await.unwrap();
    third.serve(&good).await.unwrap();
    assert_eq!(session.run("more", None).await.unwrap().result.as_deref(), Some("Done."));
    // A conversation that is too long goes on with the summary of the program.
    std::fs::write(pot.dir.path().join("data/config.toml"), "compact_at = 20000\n").unwrap();
    let long = SessionCreateParams { acknowledge_no_sandbox: true, mode: Some(Mode::Dangerous), summarizer: Some("short".into()), config_sources: vec![ConfigSource::User], ..model.clone() };
    let r = client.sessions().create(long).await.unwrap().run(&"plum ".repeat(20_000), None).await.unwrap();
    assert!(r.events.iter().any(|e| matches!(&e.kind, EventKind::ContextCompacted { by: Some(by), summary, .. } if by == "short" && summary.starts_with("IN MY WORDS, 3"))));
    assert!(seen.lock().unwrap().last().unwrap().contains("IN MY WORDS"));
    client.serve(&Parts::new()).await.unwrap();
    assert!(client.sessions().create(model).await.is_err());
}
