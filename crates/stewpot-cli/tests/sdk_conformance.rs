//! The shared scenarios of `sdk/conformance`, through the Rust SDK, against a real `stewpot` with the fake model
//! (SDK-14).

#[path = "../../stewpot/examples/groups.rs"]
mod groups;
mod sdk;

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use sdk::{calls::call, Got, Pot};
use serde_json::{json, Value};
use stewpot::{api, Client, Session};

const PDF: &str = "%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n3 0 obj\n<< /Type /Page /Contents 4 0 R /Resources << /Font << /F1 << /Subtype /Type1 >> >> >> >>\nendobj\n4 0 obj\n<< /Length 25 >>\nstream\nBT /F1 9 Tf (plums) Tj ET\nendstream\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF";

fn scenarios() -> Vec<Value> {
    let file: Value = serde_json::from_str(include_str!("../../../sdk/conformance/scenarios.json")).unwrap();
    file["scenarios"].as_array().unwrap().clone()
}

fn fill(v: &Value, kept: &HashMap<String, Value>) -> Value {
    match v {
        Value::Object(o) => o.iter().map(|(k, x)| (k.clone(), fill(x, kept))).collect(),
        Value::Array(a) => a.iter().map(|x| fill(x, kept)).collect(),
        Value::String(s) if s.starts_with('$') => kept.get(&s[1..]).unwrap_or_else(|| panic!("nothing is kept as {s}")).clone(),
        v => v.clone(),
    }
}

/// Whether what is wanted is in what came.
fn fits(want: &Value, got: &Value) -> bool {
    match (want, got) {
        (Value::Object(w), Value::Object(_)) => w.iter().all(|(k, w)| fits(w, &got[k])),
        (Value::Array(w), Value::Array(g)) => (!w.is_empty() || g.is_empty()) && w.iter().all(|w| g.iter().any(|g| fits(w, g))),
        (Value::String(w), Value::String(g)) if w.starts_with('~') => g.contains(&w[1..]),
        _ => want == got,
    }
}

fn at<'a>(v: &'a Value, path: &str) -> &'a Value {
    path.split('.').fold(v, |v, k| k.parse::<usize>().map_or_else(|_| &v[k], |i| &v[i]))
}

async fn play(s: &Value, client: &Client, ws: &Path) {
    for (name, text) in s["files"].as_object().unwrap() {
        std::fs::write(ws.join(name), text.as_str().unwrap()).unwrap();
    }
    let mut kept = HashMap::from([("workspace".to_string(), json!(ws)), ("pdf".into(), json!(base64::engine::general_purpose::STANDARD.encode(PDF)))]);
    let (mut session, mut seen): (Option<Session>, u64) = (None, 0);
    for step in s["steps"].as_array().unwrap() {
        let why = format!("{}: {step}", s["name"]);
        let got = if let Some(kind) = step["wait"].as_str() {
            let s = session.as_ref().unwrap();
            let mut got = None;
            for _ in 0..1500 {
                let r = s.read_events(stewpot::args::ReadEvents { from_seq: Some(seen + 1), ..Default::default() }).await.unwrap();
                got = r.events.iter().map(|e| serde_json::to_value(e).unwrap()).find(|e| e["type"] == kind);
                if got.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let got = got.unwrap_or_else(|| panic!("{why}"));
            seen = got["seq"].as_u64().unwrap();
            got
        } else {
            let (on, path) = step["do"].as_str().unwrap().split_once('.').unwrap();
            let params = step.get("with").map_or(json!({}), |w| fill(w, &kept));
            let r = call(client, session.as_ref().filter(|_| on == "session"), path, params).await;
            if let Some(code) = step["fails"].as_str() {
                let Err(e) = r else { panic!("it did not fail: {why}") };
                assert_eq!(json!(e.code()), json!(code), "{why}: {e}");
                continue;
            }
            match r.unwrap_or_else(|e| panic!("{why}: {e}")) {
                Got::Value(v) => v,
                Got::Session(new) => {
                    let info = serde_json::to_value(new.info()).unwrap();
                    if on == "client" && path != "sessions.fork" {
                        session = Some(new);
                    }
                    info
                }
            }
        };
        if let Some(want) = step.get("get") {
            assert!(fits(&fill(want, &kept), &got), "{why}\n{got}");
        }
        for (name, path) in step["keep"].as_object().into_iter().flatten() {
            kept.insert(name.clone(), at(&got, path.as_str().unwrap()).clone());
        }
    }
}

#[test]
fn every_method_has_a_function() {
    // From the schema, so that a method counts as soon as the protocol has it.
    let have: BTreeSet<&str> = api::FUNCTIONS.iter().map(|f| f.0).chain(api::LEFT_OUT.iter().map(|l| l.0)).collect();
    assert_eq!(have, stewpot::protocol::METHODS.iter().map(|m| m.name).collect());
}

#[test]
fn the_scenarios_use_every_function() {
    let all = scenarios();
    let used: BTreeSet<&str> = all.iter().flat_map(|s| s["steps"].as_array().unwrap()).filter_map(|s| s["do"].as_str()).collect();
    for (method, client, session) in api::FUNCTIONS {
        assert!(used.contains(&*format!("client.{client}")), "{method}");
        assert!(session.is_none_or(|s| used.contains(&*format!("session.{s}"))), "{method}");
    }
}

/// `call` is one large match over every function, which needs more than the stack of a test.
#[test]
fn the_shared_scenarios_pass() {
    let run = || tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(all_pass());
    std::thread::Builder::new().stack_size(16 << 20).spawn(run).unwrap().join().unwrap();
}

async fn all_pass() {
    // Measuring runs commands, and only in a sandbox. There is none on Windows.
    let measures = |s: &Value| s["steps"].as_array().unwrap().iter().any(|s| s["do"].as_str().is_some_and(|d| d.starts_with("client.evaluations.")));
    for s in scenarios().into_iter().filter(|s| cfg!(unix) || !measures(s)) {
        if s["service"] == true {
            let pot = Pot::start(&s["model"], &[]).await;
            let client = Client::connect_ws(&pot.url(), &pot.token).await.unwrap();
            play(&s, &client, &pot.ws()).await;
        } else {
            let dir = tempfile::tempdir().unwrap();
            let ws = sdk::real(dir.path()).join("ws");
            std::fs::create_dir(&ws).unwrap();
            play(&s, &sdk::spawn(dir.path(), &s["model"]).await, &ws).await;
        }
    }
}

#[cfg(unix)] // measures models too
#[tokio::test]
async fn the_examples_of_the_reference_run() {
    let given: Value = serde_json::from_str(include_str!("../../../sdk/conformance/examples.json")).unwrap();
    let pot = Pot::start(&given["model"], &[]).await;
    for (name, text) in given["files"].as_object().unwrap() {
        std::fs::write(pot.ws().join(name), text.as_str().unwrap()).unwrap();
    }
    let client = Client::connect_ws(&pot.url(), &pot.token).await.unwrap();
    let said = Box::pin(groups::groups(&client, pot.ws().to_str().unwrap(), |_| true)).await.unwrap().join("\n");
    // What each group gave is there. The content of the artifact is base64.
    for part in ["Hello.", "app.price: Ended(Ok)", "+good morning", "menu.pdf", "look again", "Greeting: PGgxPmdvb2QgbW9ybmluZzwvaDE+", "gardener: Idle", "nightly", "attempt 2 with fake/fake-model: 0 files changed", "[REDACTED email]"] {
        assert!(said.contains(part), "{part} is missing in:\n{said}");
    }
    assert!(client.sessions().list(Default::default()).await.unwrap().sessions.iter().all(|s| s.name.as_deref() != Some("greeting")));
}
