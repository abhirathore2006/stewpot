//! The files of a session's folder for a person to look at (FIL-1 to FIL-3), and the list of models (MDL-6).
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelEntry, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderErrorKind, ProviderRegistry};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::mpsc;

/// Only lists models: ID and name.
struct Lists(&'static str, Result<Vec<(&'static str, Option<&'static str>)>, &'static str>);

#[async_trait]
impl ModelProvider for Lists {
    fn id(&self) -> &str {
        self.0
    }
    async fn models(&self) -> Result<Vec<ModelEntry>, ProviderError> {
        let all = self.1.clone().map_err(|e| ProviderError::new(ProviderErrorKind::Other, e))?;
        Ok(all.into_iter().map(|(id, name)| ModelEntry { id: id.into(), name: name.map(String::from), context: None }).collect())
    }
    async fn complete(&self, _: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        unreachable!()
    }
}

struct H {
    engine: Engine,
    client: ClientCtx,
    _rx: mpsc::UnboundedReceiver<Notification>,
    ws: PathBuf,
}

fn at(root: &Path) -> H {
    let root = &std::fs::canonicalize(root).unwrap();
    let ws = root.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    let mut cfg = EngineConfig::from_home();
    cfg.data_dir = root.join("data");
    cfg.scratch_dir = root.join("scratch");
    cfg.home = root.join("home");
    let mut reg = ProviderRegistry::new();
    reg.add(Arc::new(Lists("fake", Ok(vec![("m1", Some("One")), ("evil\u{202e}", None), ("m2", Some("a\nb"))]))));
    reg.add(Arc::new(Lists("other", Err("refus\u{202e}ed\x1b"))));
    reg.set_default("fake", "m1");
    cfg.providers = reg;
    let engine = Engine::new(cfg).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let client = ClientCtx {
        client_id: "c_test".into(),
        owner: "tester".into(),
        scopes: Scope::ALL.to_vec(),
        sessions: None,
        agent: None,
        capabilities: ClientCapabilities { approvals: true, client_tools: true, ui_formats: vec![] },
        outbound: tx,
    };
    H { engine, client, _rx: rx, ws }
}

impl H {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.engine.handle(&self.client, method, params).await
    }

    async fn create(&self, extra: Value) -> String {
        let mut p = json!({"workspace": self.ws.display().to_string(), "acknowledge_no_sandbox": true, "mode": "dangerous"});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let id = self.call("session/create", p).await.unwrap()["session_id"].as_str().unwrap().to_string();
        id
    }

    fn write(&self, p: &str, text: &str) {
        let p = self.ws.join(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    async fn list(&self, id: &str, path: &str) -> Result<Vec<String>, RpcError> {
        let l: FileListResult = serde_json::from_value(self.call("file/list", json!({"session_id": id, "path": path})).await?).unwrap();
        Ok(l.entries.into_iter().map(|e| if e.kind == FileKind::Folder { e.name + "/" } else { e.name }).collect())
    }

    async fn read(&self, id: &str, path: &str) -> Result<FileReadResult, RpcError> {
        self.call("file/read", json!({"session_id": id, "path": path})).await.map(|v| serde_json::from_value(v).unwrap())
    }

    async fn find(&self, id: &str, query: &str) -> Vec<String> {
        let f: FileFindResult = serde_json::from_value(self.call("file/find", json!({"session_id": id, "query": query})).await.unwrap()).unwrap();
        assert!(f.complete);
        f.paths
    }
}

#[tokio::test]
async fn folders_and_files_are_shown() {
    let t = tempfile::tempdir().unwrap();
    let h = at(t.path());
    for f in ["src/main.rs", "src/deep/other.rs", "B.txt", "a.txt", "node_modules/x/main.rs", ".git/main.rs", "made/CACHEDIR.TAG", "made/main.rs"] {
        h.write(f, "one\n");
    }
    std::fs::write(h.ws.join("bin"), [0, 1, 2]).unwrap();
    std::fs::write(h.ws.join("big"), "x".repeat(600 << 10)).unwrap();
    let id = h.create(json!({})).await;
    assert_eq!(h.list(&id, "").await.unwrap(), [".git/", "made/", "node_modules/", "src/", "a.txt", "B.txt", "big", "bin"]);
    assert_eq!(h.list(&id, "src/").await.unwrap(), ["deep/", "main.rs"]);
    let f = h.read(&id, "src/main.rs").await.unwrap();
    assert_eq!((f.content.as_deref(), f.size, f.hidden), (Some("one\n"), 4, false));
    for (p, why) in [("bin", "not text"), ("big", "too large"), ("src", "a folder")] {
        let f = h.read(&id, p).await.unwrap();
        assert!(f.content.is_none() && f.why.as_ref().unwrap().contains(why), "{p}: {f:?}");
    }
    // Not what tools made, which would drown the rest.
    assert_eq!(h.find(&id, "main").await, ["src/main.rs"]);
    assert_eq!(h.find(&id, "sdoth").await, ["src/deep/other.rs"]);
    // Also without the session being open.
    h.call("session/close", json!({"session_id": id})).await.unwrap();
    assert_eq!(h.list(&id, "src").await.unwrap(), ["deep/", "main.rs"]);
}

/// Starting work is not reading: whoever may do only one of the two sees no file.
#[tokio::test]
async fn files_need_the_right_to_read_too() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.write("a.txt", "one\n");
    let id = h.create(json!({})).await;
    for scopes in [vec![Scope::SendTurns], vec![Scope::ReadEvents]] {
        h.client.scopes = scopes;
        for (method, more) in [("file/list", json!({"path": ""})), ("file/read", json!({"path": "a.txt"})), ("file/find", json!({"query": "a"}))] {
            let mut p = json!({"session_id": id});
            p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            assert_eq!(h.call(method, p).await.unwrap_err().data.code, ErrorCode::Forbidden, "{method}");
        }
    }
    h.client.scopes = vec![Scope::SendTurns, Scope::ReadEvents];
    assert_eq!(h.list(&id, "").await.unwrap(), ["a.txt"]);
}

/// Nothing leads out of the folder, and a link is named, not followed (FIL-2).
#[tokio::test]
async fn nothing_leads_out() {
    let t = tempfile::tempdir().unwrap();
    let h = at(t.path());
    let outside = h.ws.parent().unwrap().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("s"), "secret").unwrap();
    std::os::unix::fs::symlink(&outside, h.ws.join("dir")).unwrap();
    std::os::unix::fs::symlink(outside.join("s"), h.ws.join("file")).unwrap();
    h.write("a/b", "x");
    let id = h.create(json!({})).await;
    assert!(h.read(&id, "file").await.unwrap().why.unwrap().contains("a link"));
    for p in ["dir/s", "../outside/s", "a/../../outside/s", "a//b", "./a/b", &outside.join("s").display().to_string(), "a/b/c"] {
        assert_eq!(h.read(&id, p).await.unwrap_err().kind(), ErrorCode::NotFound, "{p}");
    }
    for p in ["dir", "..", "a/..", "a/b"] {
        assert_eq!(h.list(&id, p).await.unwrap_err().kind(), ErrorCode::NotFound, "{p}");
    }
    assert_eq!(h.find(&id, "s").await, Vec::<String>::new());
}

/// What a rule closes is not named, whatever way it is asked for, and hidden values stay hidden (FIL-2).
#[tokio::test]
async fn rules_and_masking_hold() {
    let t = tempfile::tempdir().unwrap();
    let h = at(t.path());
    let key = format!("ghp_{}", "a1B2".repeat(9));
    for f in ["private/plan.md", "keys/x.pem", "open.md", "docs/inner/y"] {
        h.write(f, "x\n");
    }
    h.write("conf", &format!("token = {key}\n"));
    let deny = json!([{"id": "a", "match": "read", "path": format!("{}/private", h.ws.display())}, {"id": "c", "match": "read", "path": format!("{}/docs/inner", h.ws.display())}, {"id": "b", "match": "path", "path": format!("{}/**/*.pem", h.ws.display())}]);
    let id = h.create(json!({"deny": deny})).await;
    for closed in [false, true] {
        assert_eq!(h.list(&id, "").await.unwrap(), ["docs/", "keys/", "conf", "open.md"]);
        assert_eq!(h.list(&id, "keys").await.unwrap(), Vec::<String>::new());
        // The last ones open the same file on a Mac.
        for p in ["private/plan.md", "keys/x.pem", "PRIVATE/plan.md", "Private/Plan.md", "keys/X.PEM", "docs/inner/y", "DOCS/inner/y"] {
            let (e, none) = (h.read(&id, p).await.unwrap_err(), h.read(&id, "nothing").await.unwrap_err());
            assert_eq!(e.message.replace(p, ""), none.message.replace("nothing", ""), "does not say that it is there");
        }
        assert!(h.list(&id, "private").await.is_err() && h.find(&id, "plan").await.is_empty() && h.find(&id, "x.pem").await.is_empty());
        let f = h.read(&id, "conf").await.unwrap();
        assert!(f.hidden && f.content.as_ref().unwrap().starts_with("token = ") && !f.content.unwrap().contains(&key));
        if !closed {
            h.call("session/close", json!({"session_id": id})).await.unwrap();
        }
    }
}

/// Who may only read the log, or see other sessions, gets no files (FIL-3).
#[tokio::test]
async fn others_get_no_files() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.write("a", "x");
    let id = h.create(json!({})).await;
    h.client.scopes = vec![Scope::ReadEvents];
    assert_eq!(h.read(&id, "a").await.unwrap_err().kind(), ErrorCode::Forbidden);
    assert_eq!(h.list(&id, "").await.unwrap_err().kind(), ErrorCode::Forbidden);
    assert_eq!(h.call("file/find", json!({"session_id": id, "query": "a"})).await.unwrap_err().kind(), ErrorCode::Forbidden);
    h.client.scopes = Scope::ALL.to_vec();
    h.client.sessions = Some(vec![SessionId("s_other".into())]);
    assert_eq!(h.read(&id, "a").await.unwrap_err().kind(), ErrorCode::NotFound);
    (h.client.sessions, h.client.owner) = (None, "somebody".into());
    assert_eq!(h.read(&id, "a").await.unwrap_err().kind(), ErrorCode::NotFound);
}

/// A session in a copy shows the copy (FIL-1).
#[tokio::test]
async fn a_copy_shows_its_own_files() {
    let t = tempfile::tempdir().unwrap();
    let h = at(t.path());
    h.write("a", "project\n");
    h.write("private/x", "p\n");
    let id = h.create(json!({"own_copy": true, "deny": [{"id": "a", "match": "path", "path": format!("{}/private", h.ws.display())}]})).await;
    h.write("a", "changed later\n");
    // One that a rule closes can come into the copy later.
    let copy = PathBuf::from(h.call("session/get", json!({"session_id": id})).await.unwrap()["copy"]["path"].as_str().unwrap());
    std::fs::create_dir_all(copy.join("private")).unwrap();
    std::fs::write(copy.join("private/x"), "p").unwrap();
    for closed in [false, true] {
        assert_eq!(h.read(&id, "a").await.unwrap().content.unwrap(), "project\n");
        assert!(!h.list(&id, "").await.unwrap().iter().any(|n| n.starts_with("private")));
        if !closed {
            h.call("session/close", json!({"session_id": id})).await.unwrap();
        }
    }
}

/// What another harness forbids closes files only while imports are on: in the project and in a copy of it, also of a session that
/// is closed (XH-1).
#[tokio::test(flavor = "multi_thread")]
async fn rules_of_another_harness_go_with_the_switch() {
    let t = tempfile::tempdir().unwrap();
    let h = at(t.path());
    h.write("shut.txt", "s\n");
    h.write(".claude/settings.json", r#"{"permissions": {"deny": ["Read(./shut.txt)"]}}"#);
    stewpot_core::config::Trust::new(&t.path().join("data")).trust(&h.ws).unwrap();
    for (on, own_copy) in [(true, false), (false, false), (true, true), (false, true)] {
        let flags = json!([{"name": "import.cross_harness", "enabled": on, "source": "session"}]);
        let id = h.create(json!({"own_copy": own_copy, "flags": flags, "config_sources": [{"kind": "import", "ecosystem": "claude"}]})).await;
        for closed in [false, true] {
            assert_eq!(h.list(&id, "").await.unwrap().iter().any(|n| n == "shut.txt"), !on, "copy {own_copy}, closed {closed}");
            if !closed {
                h.call("session/close", json!({"session_id": id})).await.unwrap();
            }
        }
    }
}

/// A session goes on with the switch as it was, so the settings of today open nothing in it, in its copy or when it is closed (FLG-7).
#[tokio::test(flavor = "multi_thread")]
async fn a_switch_turned_off_later_opens_nothing() {
    let t = tempfile::tempdir().unwrap();
    let h = at(t.path());
    h.write("shut.txt", "s\n");
    h.write(".claude/settings.json", r#"{"permissions": {"deny": ["Read(./shut.txt)"]}}"#);
    stewpot_core::config::Trust::new(&t.path().join("data")).trust(&h.ws).unwrap();
    for own_copy in [false, true] {
        std::fs::write(t.path().join("data/config.toml"), "[flags]\n\"import.cross_harness\" = true\n").unwrap();
        let id = h.create(json!({"own_copy": own_copy, "config_sources": [{"kind": "user"}, {"kind": "import", "ecosystem": "claude"}]})).await;
        std::fs::write(t.path().join("data/config.toml"), "[flags]\n\"import.cross_harness\" = false\n").unwrap();
        for closed in [false, true] {
            assert!(!h.list(&id, "").await.unwrap().iter().any(|n| n == "shut.txt"), "copy {own_copy}, closed {closed}");
            if !closed {
                h.call("session/close", json!({"session_id": id})).await.unwrap();
            }
        }
    }
}

/// Models as the providers list them. Names that could pass for others are left out, and a provider
/// without a list says why (MDL-6).
#[tokio::test]
async fn models_are_listed() {
    let t = tempfile::tempdir().unwrap();
    let h = at(t.path());
    let l: ModelListResult = serde_json::from_value(h.call("model/list", json!({})).await.unwrap()).unwrap();
    assert_eq!(l.default.as_deref(), Some("fake/m1"));
    assert_eq!(l.models.iter().map(|m| (m.model.as_str(), m.name.as_deref())).collect::<Vec<_>>(), [("fake/m1", Some("One")), ("fake/m2", None)]);
    assert_eq!(l.unlisted, [UnlistedProvider { provider: "other".into(), why: "refused".into() }]);
}

/// The masking that a session asked for holds after it is closed too (FIL-2).
#[tokio::test]
async fn masking_of_the_session_holds_when_it_is_closed() {
    let t = tempfile::tempdir().unwrap();
    let h = at(t.path());
    h.write("customers", "ann@corp-mail.org, Bluebird\n");
    let id = h.create(json!({"masking": {"kinds": {"email": "hide"}}})).await;
    for closed in [false, true] {
        let f = h.read(&id, "customers").await.unwrap();
        assert!(f.hidden && !f.content.unwrap().contains("ann@"), "closed: {closed}");
        if !closed {
            h.call("session/close", json!({"session_id": id})).await.unwrap();
        }
    }
}

/// A rule does not miss a folder that only has other capitals, where that is the same folder (FIL-2).
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_rule_with_other_capitals_closes_too() {
    let t = tempfile::tempdir().unwrap();
    let h = at(t.path());
    h.write("private/plan.md", "x");
    let id = h.create(json!({"deny": [{"id": "a", "match": "read", "path": "workspace/Private"}]})).await;
    assert_eq!(h.list(&id, "").await.unwrap(), Vec::<String>::new());
    assert!(h.read(&id, "private/plan.md").await.is_err());
}

/// A folder made huge on purpose costs little: it is not shown (FIL-1).
#[tokio::test]
async fn a_huge_folder_is_left_out() {
    let t = tempfile::tempdir().unwrap();
    let h = at(t.path());
    h.write("here", "x");
    std::fs::create_dir_all(h.ws.join("many")).unwrap();
    for i in 0..50_001 {
        std::fs::File::create(h.ws.join(format!("many/f{i}"))).unwrap();
    }
    let id = h.create(json!({})).await;
    assert!(h.list(&id, "many").await.unwrap_err().message.contains("more than 50000"));
    assert!(h.read(&id, "many/f1").await.is_err());
    let f: FileFindResult = serde_json::from_value(h.call("file/find", json!({"session_id": id, "query": "here"})).await.unwrap()).unwrap();
    assert_eq!((f.paths, f.complete), (vec!["here".to_string()], false));
}
