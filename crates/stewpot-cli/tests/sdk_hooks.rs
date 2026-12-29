//! Hooks that run in this program, against the real engine with the fake model (SDK-5). TypeScript and Python run
//! the same.

mod sdk;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use sdk::{until, Pot};
use serde_json::{json, Value};
use stewpot::protocol::{ApprovalDecision, ErrorCode, Event, EventKind, SessionCreateParams, SessionResumeParams, ToolOutcome};
use stewpot::{ApprovalAnswer, Client, ClientHook, HookAnswer, LinkState, Session, WsOptions};

fn given() -> Value {
    serde_json::from_str(include_str!("../../../sdk/conformance/hooks.json")).unwrap()
}

async fn session(pot: &Pot, client: &Client) -> Session {
    for (name, text) in given()["files"].as_object().unwrap() {
        std::fs::write(pot.ws().join(name), text.as_str().unwrap()).unwrap();
    }
    let rules = |name: &str| serde_json::from_value(given()[name].clone()).unwrap();
    client.sessions().create(SessionCreateParams { workspace: pot.ws().display().to_string(), acknowledge_no_sandbox: true, allow: rules("allow"), deny: rules("deny"), ..Default::default() }).await.unwrap()
}

fn ended(events: &[Event]) -> Vec<(ToolOutcome, String)> {
    events.iter().filter_map(|e| if let EventKind::ToolFinished { outcome, output, .. } = &e.kind { Some((*outcome, output.clone())) } else { None }).collect()
}

#[tokio::test]
async fn functions_of_a_program_decide_before_calls_and_are_told_after_them() {
    let g = given();
    let pot = Pot::start(&g["model"], &[]).await;
    let lost = Arc::new(Mutex::new(false));
    let l = lost.clone();
    let opts = WsOptions { on_link: Some(Arc::new(move |s| *l.lock().unwrap() |= s == LinkState::Lost)), ..Default::default() };
    let client = Client::connect_ws_with(&pot.url(), &pot.token, opts).await.unwrap();
    let s = session(&pot, &client).await;
    let (reasons, asked, told) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
    let r = reasons.clone();
    s.answer_approvals(move |e| {
        if let EventKind::ApprovalRequested { reason, .. } = e.kind {
            r.lock().unwrap().push(reason);
        }
        async { ApprovalAnswer { reason: Some("not without me".into()), ..ApprovalDecision::Reject.into() } }
    })
    .await
    .unwrap();
    let (a, t, relay, says) = (asked.clone(), told.clone(), pot.relay.clone(), g["says"].clone());
    let hook = ClientHook::new("guard")
        .tools(["core.r*"])
        .timeout(Duration::from_secs(20))
        .before(move |call| {
            let path = call.input["path"].as_str().unwrap().to_string();
            let says = says[&path].clone();
            a.lock().unwrap().push(path);
            let (relay, lost) = (relay.clone(), lost.clone());
            async move {
                assert!(says["fail"] != true, "a secret of this program");
                if says["stay_away"] == true {
                    relay.cut();
                    until(|| *lost.lock().unwrap()).await;
                }
                let why = says["reason"].as_str().unwrap_or_default().to_string();
                match says["decision"].as_str() {
                    Some("reject") => HookAnswer::Reject(why),
                    Some("ask") => HookAnswer::Ask(why),
                    _ if says["input"].is_object() => HookAnswer::Change(says["input"].clone()),
                    _ => HookAnswer::Continue,
                }
            }
        })
        .after(move |call| {
            t.lock().unwrap().push((call.input["path"].clone(), call.outcome.unwrap(), call.output.unwrap()));
            async {}
        });
    s.add_hook(hook).await.unwrap();
    let r = s.run("read them", None).await.unwrap();
    assert_eq!(r.result.as_deref(), Some("Done."));
    let outs = ended(&r.events);
    assert_eq!(outs.len(), g["outcomes"].as_array().unwrap().len());
    for (got, want) in outs.iter().zip(g["outcomes"].as_array().unwrap()) {
        assert!(json!(got.0) == want[0] && got.1.contains(want[1].as_str().unwrap()), "{got:?} {want}");
    }
    assert!(!serde_json::to_string(&r.events).unwrap().contains("a secret of this program"));
    assert!(serde_json::to_string(&outs).unwrap().contains("rejected by the user: not without me"));
    assert_eq!(json!(*asked.lock().unwrap()), g["asked"]);
    assert!(matches!(&reasons.lock().unwrap()[..], [one] if one.contains("look twice")));
    until(|| told.lock().unwrap().len() >= g["told"].as_array().unwrap().len()).await;
    // The first may have ended while the connection was away.
    let last = told.lock().unwrap().last().unwrap().clone();
    let want = g["told"].as_array().unwrap().last().unwrap().clone();
    assert!(last.0 == want[0] && json!(last.1) == want[1] && last.2.contains(want[2].as_str().unwrap()), "{last:?}");

    s.remove_hook("guard").await.unwrap();
    assert_eq!(ended(&s.run("again", None).await.unwrap().events)[0].0, ToolOutcome::Ok);
    assert_eq!(asked.lock().unwrap().len(), g["asked"].as_array().unwrap().len());
}

#[tokio::test]
async fn a_hook_without_its_program_refuses_the_call_and_another_takes_its_place() {
    let read = |id: &str| json!({"tool_calls": [{"id": id, "name": "core.read", "input": {"path": "a.txt"}}]});
    let pot = Pot::start(&json!([read("c1"), {"text": "one"}, read("c2"), {"text": "two"}, read("c3"), {"text": "three"}]), &[]).await;
    let client = Client::connect_ws(&pot.url(), &pot.token).await.unwrap();
    let s = session(&pot, &client).await;
    assert_eq!(s.add_hook(ClientHook::new("guard")).await.unwrap_err().code(), Some(ErrorCode::InvalidParams));
    let guard = |a: HookAnswer| ClientHook::new("guard").timeout(Duration::from_millis(500)).before(move |_| std::future::ready(a.clone()));
    let first = Arc::new(Mutex::new(0));
    let n = first.clone();
    let old = ClientHook::new("guard").before(move |_| {
        *n.lock().unwrap() += 1;
        std::future::ready(HookAnswer::Reject("the first".into()))
    });
    s.add_hook(old).await.unwrap();
    s.add_hook(guard(HookAnswer::Reject("the second".into()))).await.unwrap();
    let outs = ended(&s.run("go", None).await.unwrap().events);
    assert!(outs[0].0 == ToolOutcome::Rejected && outs[0].1.contains("the second"), "{outs:?}");
    assert_eq!(*first.lock().unwrap(), 0);
    // Another program has the session now, and does not know of the hook.
    s.close().await.unwrap();
    let again = client.sessions().resume(SessionResumeParams { session_id: Some(s.id().clone()), ..Default::default() }).await.unwrap();
    let r = again.run("go", None).await.unwrap();
    assert_eq!(ended(&r.events)[0].0, ToolOutcome::Rejected);
    assert!(r.events.iter().any(|e| matches!(&e.kind, EventKind::HookRan { outcome, message: Some(m), .. } if outcome == "failed" && m.contains("no answer"))));
    // Two programs with a hook of the same name: only the later one is asked.
    let asked = Arc::new(Mutex::new(0));
    let n = asked.clone();
    let yes = ClientHook::new("guard").before(move |_| {
        *n.lock().unwrap() += 1;
        std::future::ready(HookAnswer::Continue)
    });
    again.add_hook(yes).await.unwrap();
    let second = Client::connect_ws(&pot.url(), &pot.token).await.unwrap();
    let theirs = second.sessions().resume(SessionResumeParams { session_id: Some(s.id().clone()), ..Default::default() }).await.unwrap();
    let slow = ClientHook::new("guard").before(|_| async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        HookAnswer::Reject("the later one".into())
    });
    theirs.add_hook(slow).await.unwrap();
    let outs = ended(&again.run("go", None).await.unwrap().events);
    assert!(outs[0].0 == ToolOutcome::Rejected && outs[0].1.contains("the later one"), "{outs:?}");
    assert_eq!(*asked.lock().unwrap(), 0);
}
