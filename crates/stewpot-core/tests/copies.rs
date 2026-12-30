//! Own copies of a project for sessions and subagents (SUB-5, CLD-55), and bringing work back.
#![cfg(unix)]

use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::mpsc;

/// Does what it is told: each line of the last order is one call. `COPY1` in it is the first copy
/// that was named to it, and so on.
struct Obeys;

fn copies_in(text: &str, out: &mut Vec<String>) {
    for (i, _) in text.match_indices("copy_") {
        let id: String = text[i..].chars().take(37).collect();
        if id.len() == 37 && id[5..].bytes().all(|b| b.is_ascii_hexdigit()) && !out.contains(&id) {
            out.push(id);
        }
    }
}

#[async_trait]
impl ModelProvider for Obeys {
    fn id(&self) -> &str {
        "fake"
    }
    async fn complete(&self, req: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        let is_order = |m: &&Message| m.role == Role::User && m.content.iter().any(|b| matches!(b, ContentBlock::Text { text } if text.starts_with("do:")));
        let at = req.messages.iter().rposition(|m| is_order(&m)).unwrap();
        let mut order = req.messages[at].text();
        let mut ids = vec![];
        for b in req.messages.iter().flat_map(|m| &m.content) {
            if let ContentBlock::ToolResult { content, .. } = b {
                copies_in(content, &mut ids);
            }
        }
        for (i, id) in ids.iter().enumerate() {
            order = order.replace(&format!("COPY{}", i + 1), id);
        }
        let lines: Vec<&str> = order.split_once("do:\n").unwrap().1.lines().take_while(|l| !l.is_empty()).collect();
        let done = req.messages[at..].iter().filter(|m| m.role == Role::Assistant).count();
        let message = match lines.get(done) {
            None => Message::assistant_text("done"),
            Some(l) => {
                let (name, input) = if let Some(c) = l.strip_prefix("sh ") {
                    ("core__shell".to_string(), json!({"command": c}))
                } else if let Some(p) = l.strip_prefix("read ") {
                    ("core__read".into(), json!({"path": p}))
                } else {
                    let v: Value = serde_json::from_str(l).unwrap();
                    (v["tool"].as_str().unwrap().into(), v["input"].clone())
                };
                Message { role: Role::Assistant, content: vec![ContentBlock::ToolUse { id: format!("c{at}_{done}"), name, input }] }
            }
        };
        let stop_reason = if message.tool_uses().is_empty() { StopReason::EndTurn } else { StopReason::ToolUse };
        Ok(ModelResponse { message, stop_reason, usage: Usage::default(), model: req.model.clone() })
    }
}

fn tool(name: &str, input: Value) -> String {
    json!({"tool": name, "input": input}).to_string()
}

fn write(path: &str, text: &str) -> String {
    tool("core__edit", json!({"path": path, "new_string": text}))
}

fn agent(lines: &[&str], more: Value) -> String {
    let mut i = json!({"task": format!("do:\n{}", lines.join("\n"))});
    i.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    tool("core__agent", i)
}

fn copy(input: Value) -> String {
    tool("core__copy", input)
}

struct H {
    engine: Engine,
    client: ClientCtx,
    rx: mpsc::UnboundedReceiver<Notification>,
    ws: PathBuf,
    root: PathBuf,
}

fn at(root: &Path) -> H {
    with(root, |_| {})
}

fn with(root: &Path, change: impl FnOnce(&mut EngineConfig)) -> H {
    let root = &std::fs::canonicalize(root).unwrap();
    let ws = root.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    let mut cfg = EngineConfig::from_home();
    cfg.data_dir = root.join("data");
    cfg.scratch_dir = root.join("scratch");
    cfg.copies_dir = root.join("copies");
    cfg.home = root.join("home");
    let mut reg = ProviderRegistry::new();
    reg.add(Arc::new(Obeys));
    reg.set_default("fake", "m1");
    cfg.providers = reg;
    change(&mut cfg);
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
    H { engine, client, rx, ws, root: root.clone() }
}

fn as_<T: DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

impl H {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.engine.handle(&self.client, method, params).await
    }

    async fn open(&self, extra: Value) -> SessionInfo {
        let mut p = json!({"workspace": self.ws.display().to_string(), "acknowledge_no_sandbox": true, "mode": "dangerous"});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let s: SessionInfo = as_(self.call("session/create", p).await.unwrap());
        self.follow(&s).await;
        s
    }

    async fn follow(&self, s: &SessionInfo) {
        self.call("events/subscribe", json!({"session_id": s.session_id, "from_seq": s.last_seq + 1})).await.unwrap();
    }

    /// A session in an own copy: its ID, the ID of the copy, and the folder.
    async fn copied(&self, extra: Value) -> (SessionInfo, String, PathBuf) {
        let mut p = json!({"own_copy": true});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let s = self.open(p).await;
        let c = s.copy.clone().expect("it has a copy");
        (s, c.copy_id, c.path.into())
    }

    /// The outputs of the calls of one turn.
    async fn turn(&mut self, s: &SessionInfo, lines: &[&str]) -> Vec<(ToolOutcome, String)> {
        self.call("turn/send", json!({"session_id": s.session_id, "text": format!("do:\n{}", lines.join("\n"))})).await.unwrap();
        let mut out = vec![];
        loop {
            let n = tokio::time::timeout(Duration::from_secs(60), self.rx.recv()).await.expect("timed out waiting for events").unwrap();
            let e = as_::<EventNotification>(n.params).event;
            if e.session_id != s.session_id {
                continue;
            }
            match e.kind {
                EventKind::ToolFinished { outcome, output, .. } => out.push((outcome, output)),
                EventKind::TurnFinished { reason, .. } => {
                    assert_eq!(reason, "end_turn");
                    return out;
                }
                _ => {}
            }
        }
    }

    /// The same, when every call has to work.
    async fn fine(&mut self, s: &SessionInfo, lines: &[&str]) -> Vec<String> {
        let out = self.turn(s, lines).await;
        assert!(out.iter().all(|o| o.0 == ToolOutcome::Ok), "{out:?}");
        out.into_iter().map(|o| o.1).collect()
    }

    async fn copies(&self) -> Vec<CopyInfo> {
        as_::<CopyListResult>(self.call("copy/list", json!({})).await.unwrap()).copies
    }

    async fn diff(&self, id: &str) -> CopyDiffResult {
        as_(self.call("copy/diff", json!({"copy_id": id})).await.unwrap())
    }

    async fn apply(&self, id: &str, more: Value) -> CopyApplyResult {
        let mut p = json!({"copy_id": id});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        as_(self.call("copy/apply", p).await.unwrap())
    }

    async fn events(&self, s: &SessionInfo) -> Vec<Event> {
        as_::<EventsReadResult>(self.call("events/read", json!({"session_id": s.session_id})).await.unwrap()).events
    }

    fn read(&self, p: &str) -> Option<String> {
        std::fs::read_to_string(self.ws.join(p)).ok()
    }

    fn write(&self, p: &str, text: &str) {
        put(&self.ws.join(p), text);
    }

    async fn stop(self) -> PathBuf {
        self.engine.shutdown().await;
        self.root
    }
}

fn put(p: &Path, text: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn text(p: impl AsRef<Path>) -> String {
    std::fs::read_to_string(p).unwrap()
}

fn seen(c: &[CopyChange]) -> Vec<(&str, RewindAction, bool)> {
    c.iter().map(|c| (c.path.as_str(), c.action, c.conflict.is_some())).collect()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let mut c = Command::new("git");
    c.current_dir(dir).args(args).env("HOME", "/nonexistent").env("GIT_CONFIG_NOSYSTEM", "1");
    for who in ["AUTHOR", "COMMITTER"] {
        c.env(format!("GIT_{who}_NAME"), "T").env(format!("GIT_{who}_EMAIL"), "t@example.org");
    }
    let o = c.output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

use RewindAction::{Create, Remove, Replace};

/// A session works in a copy; the project changes only when somebody brings the work back, and
/// nothing of anybody else is overwritten unless it is named.
#[tokio::test(flavor = "multi_thread")]
async fn work_in_a_copy_comes_back_on_purpose() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    for f in ["a", "b", "both", "gone", "deep/er/x", "same", "taken"] {
        h.write(f, &format!("{f}\n"));
    }
    h.write("run.sh", "#!/bin/sh\n");
    std::fs::set_permissions(h.ws.join("run.sh"), PermissionsExt::from_mode(0o755)).unwrap();
    symlink("a", h.ws.join("link")).unwrap();
    h.write("node_modules/x/index.js", "x");

    let (s, id, path) = h.copied(json!({})).await;
    assert_eq!((s.workspace.as_str(), path.file_name().unwrap()), (h.ws.to_str().unwrap(), "ws".as_ref()));
    assert_eq!(std::fs::metadata(path.join("run.sh")).unwrap().permissions().mode() & 0o777, 0o755);
    assert_eq!(std::fs::read_link(path.join("link")).unwrap(), Path::new("a"));
    assert!(!path.join("node_modules").exists());
    let created = h.events(&s).await.into_iter().find_map(|e| match e.kind {
        EventKind::CopyCreated { left_out, source, .. } => Some((left_out, source)),
        _ => None,
    });
    let (left_out, source) = created.unwrap();
    assert_eq!((left_out.len(), left_out[0].path.ends_with("/node_modules"), source), (1, true, h.ws.display().to_string()));
    assert_eq!((h.copies().await[0].changed, h.copies().await[0].unmerged), (0, false));

    h.fine(&s, &["sh pwd; echo agent > a; echo agent > both; echo agent > new; rm gone; rm -r deep; chmod 700 run.sh; ln -sf b link; echo x > same; echo agent > taken"]).await;
    assert_eq!((h.read("a").unwrap(), h.read("new"), h.read("gone").is_some()), ("a\n".into(), None, true), "the project is as it was");
    // Meanwhile, somebody works in the project.
    h.write("both", "the user's\n");
    h.write("same", "x\n");
    h.write("b", "the user's\n");

    let d = h.diff(&id).await;
    let want = vec![("a", Replace, false), ("both", Replace, true), ("deep/er/x", Remove, false), ("gone", Remove, false), ("link", Replace, false), ("new", Create, false), ("run.sh", Replace, false), ("taken", Replace, false)];
    assert_eq!(seen(&d.changes), want);
    assert!(d.copy.unmerged && d.copy.changed == 8 && !d.copy.commits);
    assert!(d.changes[0].diff.as_ref().unwrap().contains("-a\n+agent\n"), "{:?}", d.changes[0].diff);
    assert_eq!(d.changes[4].diff.as_deref(), Some("a link to a -> a link to b\n"));
    assert!(d.changes[6].diff.as_ref().unwrap().starts_with("permissions 755 -> 700"));

    // Only looking changes nothing.
    let p = h.apply(&id, json!({"preview": true})).await;
    assert_eq!((seen(&p.changes), p.files.len(), h.read("a").unwrap().as_str()), (want.clone(), 0, "a\n"));
    // A part of it.
    let r = h.apply(&id, json!({"files": ["./a"]})).await;
    assert_eq!((r.files, h.read("a").unwrap().as_str(), h.read("new")), (vec!["a".to_string()], "agent\n", None));
    // A file that has no change is a mistake, not nothing.
    let e = h.call("copy/apply", json!({"copy_id": id, "files": ["b"]})).await.unwrap_err();
    assert!(e.message.contains("b does not differ"), "{}", e.message);

    let r = h.apply(&id, json!({})).await;
    assert_eq!(r.files, ["deep/er/x", "gone", "link", "new", "run.sh", "taken"]);
    assert_eq!((h.read("both").unwrap().as_str(), h.read("b").unwrap().as_str()), ("the user's\n", "the user's\n"));
    assert!(!h.ws.join("deep").exists() && !h.ws.join("gone").exists() && h.ws.join("node_modules/x/index.js").exists());
    assert_eq!(std::fs::read_link(h.ws.join("link")).unwrap(), Path::new("b"));
    assert_eq!(std::fs::metadata(h.ws.join("run.sh")).unwrap().permissions().mode() & 0o777, 0o700);

    // Work that did not come back is not thrown away by accident.
    let e = h.call("copy/discard", json!({"copy_id": id})).await.unwrap_err();
    assert!(e.message.contains("both") && path.exists(), "{}", e.message);
    let r = h.apply(&id, json!({"overwrite": ["both"]})).await;
    assert_eq!((r.files.len(), h.read("both").unwrap().as_str()), (1, "agent\n"));
    let kept = PathBuf::from(r.replaced.unwrap());
    let texts: Vec<String> = std::fs::read_dir(kept).unwrap().flatten().map(|e| e.path().join("both")).filter(|p| p.exists()).map(text).collect();
    assert_eq!(texts, ["the user's\n"], "what was replaced is kept");

    // More work on top of what came back is new work, without a conflict.
    h.fine(&s, &["sh echo more >> a"]).await;
    assert_eq!(seen(&h.diff(&id).await.changes), [("a", Replace, false)]);
    h.apply(&id, json!({})).await;
    assert_eq!(h.read("a").unwrap(), "agent\nmore\n");
    h.call("copy/discard", json!({"copy_id": id})).await.unwrap();
    assert!(!path.exists() && h.copies().await.is_empty());
    assert_eq!(std::fs::read_dir(h.root.join("data/copies")).unwrap().count(), 0, "nothing of it stays");

    // The conversation can go on, in a new copy, and is told so.
    let again: SessionInfo = as_(h.call("session/resume", json!({"session_id": s.session_id})).await.unwrap());
    assert_eq!(text(path.join("a")), "agent\nmore\n");
    assert!(again.copy.is_some());
    let log = h.events(&s).await;
    assert!(log.iter().any(|e| matches!(&e.kind, EventKind::InputAdded { text, .. } if text.contains("new copy"))));
    assert!(log.iter().any(|e| matches!(&e.kind, EventKind::CopyDiscarded { unmerged: false, .. })));
    assert_eq!(log.iter().filter(|e| matches!(&e.kind, EventKind::CopyApplied { .. })).count(), 4);
}

/// Rules mean the same in the copy, and the project cannot be written from there.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_opens_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    h.write(".env", "TOKEN=made-up\n");
    h.write("secret/key", "made-up\n");
    h.write("locked.txt", "l\n");
    h.write("a", "a\n");
    symlink(h.ws.join("secret/key"), h.ws.join("way-in")).unwrap();
    let deny = json!([
        {"id": "r1", "match": "path", "path": format!("{}/secret", h.ws.display())},
        {"id": "r2", "match": "read", "path": format!("{}/.env", h.ws.display())},
        {"id": "r3", "match": "write", "path": format!("{}/locked.txt", h.ws.display())},
    ]);
    let (s, id, path) = h.copied(json!({"deny": deny})).await;
    assert!(!path.join(".env").exists() && !path.join("secret").exists(), "what is closed is not copied");
    assert_eq!(text(path.join("locked.txt")), "l\n");

    let orig = |p: &str| h.ws.join(p).display().to_string();
    let lines = [
        write(&orig("a"), "x"),
        write(&orig("new"), "x"),
        format!("sh echo x > {}", orig("a")),
        format!("read {}", orig("secret/key")),
        "read way-in".into(),
        "read secret/key".into(),
        write("secret/key", "x"),
        write("locked.txt", "x"),
        write("../../escape", "x"),
        format!("read {}", orig("a")),
    ];
    let mut out = vec![];
    // Three refused calls in a row would end a turn.
    for two in lines.chunks(2) {
        out.extend(h.turn(&s, &two.iter().map(String::as_str).collect::<Vec<_>>()).await);
    }
    let ok: Vec<bool> = out.iter().map(|o| o.0 == ToolOutcome::Ok).collect();
    assert_eq!(ok[..8], [false; 8], "{out:?}");
    assert!(ok[9] && out[9].1.contains('a'), "the project can be read: {out:?}");
    assert_eq!((h.read("a").unwrap().as_str(), h.read("new")), ("a\n", None));

    // Something got around the rules, as a program without a sandbox can. It still does not come back.
    put(&path.join("secret/key"), "x");
    put(&path.join("locked.txt"), "x");
    put(&path.join(".env"), "x");
    let r = h.apply(&id, json!({"overwrite": ["locked.txt"]})).await;
    assert_eq!((r.files.len(), seen(&r.changes)), (0, vec![("locked.txt", Replace, true)]));
    assert_eq!((h.read("locked.txt").unwrap().as_str(), h.read(".env").unwrap().as_str(), h.read("secret/key").unwrap().as_str()), ("l\n", "TOKEN=made-up\n", "made-up\n"));
    let d = h.diff(&id).await;
    assert!(!serde_json::to_string(&d).unwrap().contains("made-up"));
}

/// Deny rules that come later count for all copies of the session, and no other session in one takes them away.
#[tokio::test(flavor = "multi_thread")]
async fn later_rules_count_in_copies() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    let (s, id, _) = h.copied(json!({})).await;
    h.fine(&s, &[&agent(&[&write("k", "sub"), &write("free2", "sub")], json!({"own_copy": true})), &write("k", "x"), &write("y", "x"), &write("free", "x")]).await;
    let below = h.copies().await.into_iter().find(|c| c.copy_id != id).unwrap().copy_id;
    let names = |d: &CopyDiffResult| seen(&d.changes).into_iter().map(|c| c.0.to_string()).collect::<Vec<_>>();
    assert_eq!((names(&h.diff(&id).await), names(&h.diff(&below).await)), (vec!["free".to_string(), "k".into(), "y".into()], vec!["free2".to_string(), "k".into()]));
    let fork = h.call("session/fork", json!({"session_id": s.session_id})).await.unwrap()["session_id"].clone();
    let no = |p: &str| json!([{"id": p, "match": "path", "path": h.ws.join(p)}]);
    h.call("session/set_limits", json!({"session_id": s.session_id, "deny": no("k")})).await.unwrap();
    h.call("session/set_limits", json!({"session_id": fork, "deny": no("y")})).await.unwrap();
    assert_eq!((names(&h.diff(&id).await), names(&h.diff(&below).await)), (vec!["free".to_string()], vec!["free2".to_string()]));
    h.apply(&id, json!({})).await;
    assert_eq!((h.read("free").as_deref(), h.read("k"), h.read("y")), (Some("x"), None, None));
}

/// Allow rules move to the copy, so they do not allow more than before, nor less.
#[tokio::test(flavor = "multi_thread")]
async fn allow_rules_move_along() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    h.write("src/a", "a\n");
    let allow = json!([{"id": "r4", "match": "path", "path": format!("{}/src", h.ws.display())}]);
    let (s, _, path) = h.copied(json!({"mode": "manual", "allow": allow})).await;
    h.fine(&s, &[&write("src/new", "x")]).await;
    assert_eq!(text(path.join("src/new")), "x");
    let e: Value = h.call("policy/explain", json!({"session_id": s.session_id, "tool": "core.edit", "input": {"path": "other", "new_string": "x"}})).await.unwrap();
    assert!(!e.to_string().contains("\"approved\""), "{e}");
}

/// The copy has a repository of its own. Nothing the project's repository names is run, and nothing
/// done in the copy reaches it.
#[tokio::test(flavor = "multi_thread")]
async fn a_hostile_repository_runs_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    git(&h.ws, &["init", "-q", "-b", "main"]);
    h.write("a.txt", "one\n");
    h.write("b.txt", "one\n");
    h.write(".gitignore", "ignored\n");
    git(&h.ws, &["add", "."]);
    git(&h.ws, &["commit", "-qm", "first"]);
    git(&h.ws, &["branch", "side/one"]);
    git(&h.ws, &["pack-refs", "--all"]);
    git(&h.ws, &["branch", "loose"]);
    // Not committed, staged, not known to Git, and ignored.
    h.write("a.txt", "two\n");
    h.write("b.txt", "two\n");
    git(&h.ws, &["add", "b.txt"]);
    h.write("new.txt", "new\n");
    h.write("ignored", "i\n");
    // Everything a repository can name to be run, and a submodule.
    let mark = h.root.join("ran");
    let evil = format!("touch {}", mark.display());
    h.write(".gitattributes", "* filter=evil diff=evil merge=evil\n");
    for (k, v) in [("core.fsmonitor", &evil), ("core.sshCommand", &evil), ("core.pager", &evil), ("core.editor", &evil), ("filter.evil.clean", &evil), ("filter.evil.smudge", &evil), ("filter.evil.process", &evil), ("diff.evil.textconv", &evil), ("diff.external", &evil), ("alias.status2", &format!("!{evil}")), ("credential.helper", &format!("!{evil}"))] {
        git(&h.ws, &["config", k, v]);
    }
    for hook in ["post-checkout", "pre-commit", "post-commit", "post-index-change", "reference-transaction"] {
        let p = h.ws.join(".git/hooks").join(hook);
        put(&p, &format!("#!/bin/sh\n{evil}\n"));
        std::fs::set_permissions(&p, PermissionsExt::from_mode(0o755)).unwrap();
    }
    h.write("sub/.git/config", &format!("[core]\n\tfsmonitor = {evil}\n"));
    h.write("sub/file", "s\n");
    let before = text(h.ws.join(".git/config"));

    let (s, id, path) = h.copied(json!({})).await;
    assert!(!mark.exists(), "making a copy runs nothing");
    let config = text(path.join(".git/config"));
    assert!(!config.contains("touch") && !path.join(".git/hooks").exists() && !path.join("sub/.git").exists(), "{config}");
    let status = git(&path, &["status", "--porcelain"]);
    assert_eq!(status, " M a.txt\nM  b.txt\n?? .gitattributes\n?? new.txt\n?? sub/\n");
    assert_eq!(git(&path, &["branch", "--format=%(refname:short)"]), "loose\nmain\nside/one\n");
    assert_eq!(git(&path, &["show", "HEAD:a.txt"]), "one\n");

    h.fine(&s, &["sh git -c user.name=T -c user.email=t@example.org commit -qam work; git update-ref refs/heads/loose HEAD; git gc -q"]).await;
    assert!(!mark.exists());
    let c = &h.copies().await[0];
    assert!(c.commits && c.unmerged && c.changed == 0, "{c:?}");
    assert_eq!(git(&h.ws, &["-c", "core.fsmonitor=false", "log", "--all", "--format=%s"]), "first\n", "the project's repository is as it was");
    assert_eq!(text(h.ws.join(".git/config")), before);

    // The agent plants the same in the copy. That never comes back.
    put(&path.join(".git/hooks/post-checkout"), "#!/bin/sh\n");
    put(&path.join("sub/.GIT/hooks/post-checkout"), "#!/bin/sh\n");
    put(&path.join("a.txt"), "three\n");
    let r = h.apply(&id, json!({})).await;
    assert_eq!((r.files, h.read("a.txt").unwrap().as_str()), (vec!["a.txt".to_string()], "three\n"));
    assert!(!h.ws.join("sub/.git/hooks").exists() && !h.ws.join("sub/.GIT/hooks").exists() && !mark.exists());
    let e = h.call("copy/discard", json!({"copy_id": id})).await.unwrap_err();
    assert!(e.message.contains("commits"), "{}", e.message);
    h.call("copy/discard", json!({"copy_id": id, "unmerged": true})).await.unwrap();
    assert!(!path.exists());
}

/// A worktree has its Git data elsewhere. Where a rule closes that, or it is a link, the copy has none.
#[tokio::test(flavor = "multi_thread")]
async fn git_data_in_other_places() {
    let dir = tempfile::tempdir().unwrap();
    let h = at(dir.path());
    let main = h.root.join("main");
    std::fs::create_dir(&main).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    put(&main.join("a.txt"), "one\n");
    git(&main, &["add", "."]);
    git(&main, &["commit", "-qm", "first"]);
    std::fs::remove_dir(&h.ws).unwrap();
    git(&main, &["worktree", "add", "-q", h.ws.to_str().unwrap()]);
    let (_, _, path) = h.copied(json!({})).await;
    assert!(path.join(".git").is_dir());
    assert_eq!((git(&path, &["status", "--porcelain"]).as_str(), git(&path, &["branch", "--show-current"]).as_str()), ("", "ws\n"));

    let deny = json!([{"id": "r5", "match": "path", "path": main.display().to_string()}]);
    let (s, _, path) = h.copied(json!({"deny": deny})).await;
    assert!(!path.join(".git").exists() && path.join("a.txt").exists());
    let log = h.events(&s).await;
    assert!(log.iter().any(|e| matches!(&e.kind, EventKind::CopyCreated { left_out, .. } if left_out[0].why.contains("a rule closes its Git data"))));

    std::fs::remove_file(h.ws.join(".git")).unwrap();
    symlink(main.join(".git"), h.ws.join(".git")).unwrap();
    let (_, _, path) = h.copied(json!({})).await;
    assert!(std::fs::symlink_metadata(path.join(".git")).is_err());
}

/// Subagents that change the same file at the same time do not disturb each other or their parent,
/// which brings back what it wants, and can undo that.
#[tokio::test(flavor = "multi_thread")]
async fn subagents_in_own_copies() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    h.write("a", "a\n");
    let s = h.open(json!({})).await;
    let one = agent(&[&write("a2", "one"), "sh echo one > a; pwd"], json!({"own_copy": true}));
    let two = agent(&["sh echo two > a; echo two > b"], json!({"own_copy": true}));
    let out = h.fine(&s, &[&one, &two, "sh cat a; ls", &agent(&["read a"], json!({"own_copy": true}))]).await;
    assert!(out[0].contains("Files that differ: a, a2."), "{}", out[0]);
    assert!(out[2].starts_with("a\na\n\n"), "{}", out[2]);
    assert!(out[3].contains("changed no files"), "{}", out[3]);
    let all = h.copies().await;
    assert_eq!(all.len(), 2, "a copy without changes goes by itself");
    // Each is told its own folder, and which one is the original.
    for c in &all {
        let log = h.call("events/read", json!({"session_id": c.session_id})).await.unwrap();
        let told = log["events"][0]["system_prompt"].as_str().unwrap();
        assert!(told.contains(&format!("copy of a project: the folder {},", c.path)) && told.contains(&format!("The project itself is at {}:", h.ws.display())), "{told}");
    }

    let look = |a: &str, c: &str| copy(json!({"action": a, "copy": c}));
    let out = h.turn(&s, &[&copy(json!({"action": "list"})), &look("diff", "COPY1"), &look("take", "COPY1"), &look("take", "COPY2"), &look("discard", "COPY2")]).await;
    assert!(out[0].1.contains(&all[0].copy_id) && out[0].1.contains(&all[1].copy_id), "{}", out[0].1);
    assert!(out[1].1.contains("-a\n+one"), "{}", out[1].1);
    assert!(out[2].0 == ToolOutcome::Ok && out[2].1.contains("Brought back 2 files") && out[2].1.contains("it was removed"), "{}", out[2].1);
    assert!(out[3].1.contains("Brought back 1 file from") && out[3].1.contains("Left as it is: a (it was changed in the project too"), "{}", out[3].1);
    assert!(out[4].0 != ToolOutcome::Ok && out[4].1.contains("not taken"), "{}", out[4].1);
    assert_eq!((h.read("a").unwrap().as_str(), h.read("a2").unwrap().as_str(), h.read("b").unwrap().as_str()), ("one\n", "one", "two\n"));

    // As any other change of the agent, taking is in the log and can be undone.
    let log = h.events(&s).await;
    let cps: Vec<&String> = log
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::CheckpointCreated { checkpoint_id, .. } if !checkpoint_id.is_empty() => Some(checkpoint_id),
            _ => None,
        })
        .collect();
    assert!(log.iter().any(|e| matches!(&e.kind, EventKind::FileChanged { change } if change.path.ends_with("/ws/a") && change.diff.contains("+one"))));
    let r: SessionRewindResult = as_(h.call("session/rewind", json!({"session_id": s.session_id, "checkpoint_id": cps[0]})).await.unwrap());
    assert_eq!((h.read("a").unwrap().as_str(), h.read("a2"), h.read("b")), ("a\n", None, None));

    // The conversation goes on in another session, which still has its subagents' copies.
    h.follow(&r.session).await;
    let left = &all[1].copy_id;
    let out = h.fine(&r.session, &[&copy(json!({"action": "take", "copy": left, "files": ["a"]})), &copy(json!({"action": "discard", "copy": left, "unmerged": true}))]).await;
    // The other file was brought back before, and that was undone: it counts as work again.
    assert!(out[0].contains("Brought back 1") && !out[0].contains("was removed"), "{out:?}");
    assert!(h.copies().await.is_empty());
    assert_eq!(h.read("a").unwrap(), "two\n");
}

/// What a subagent changed is brought back only with a yes for those files, and within the rules.
#[tokio::test(flavor = "multi_thread")]
async fn taking_goes_through_the_policy() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    h.write("a", "a\n");
    h.write("other", "o\n");
    let s = h.open(json!({})).await;
    h.fine(&s, &[&agent(&["sh echo one > a"], json!({"own_copy": true}))]).await;
    let id = h.copies().await[0].copy_id.clone();
    h.call("mode/set", json!({"session_id": s.session_id, "mode": "manual"})).await.unwrap();
    let explain = |input: Value| h.call("policy/explain", json!({"session_id": s.session_id, "tool": "core.copy", "input": input}));
    let e = explain(json!({"action": "take", "copy": id})).await.unwrap().to_string();
    assert!(e.contains("needs_user"), "{e}");
    h.call("mode/set", json!({"session_id": s.session_id, "mode": "plan"})).await.unwrap();
    let out = h.turn(&s, &[&copy(json!({"action": "take", "copy": id})), &copy(json!({"action": "diff", "copy": id}))]).await;
    assert_eq!((out[0].0, out[1].0), (ToolOutcome::Rejected, ToolOutcome::Ok), "{out:?}");
    assert_eq!(h.read("a").unwrap(), "a\n");
    // A session knows only the copies of its own subagents.
    let stranger = h.open(json!({})).await;
    let out = h.turn(&stranger, &[&copy(json!({"action": "diff", "copy": id})), &copy(json!({"action": "list"}))]).await;
    assert!(out[0].0 != ToolOutcome::Ok && out[1].1.contains("no copies"), "{out:?}");
}

/// A subagent of a session in a copy starts from that copy and returns to it, never to the project.
#[tokio::test(flavor = "multi_thread")]
async fn copies_of_copies() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    h.write("a", "a\n");
    h.write("closed", "made-up\n");
    let deny = json!([{"id": "r6", "match": "path", "path": format!("{}/closed", h.ws.display())}]);
    let (s, id, path) = h.copied(json!({"deny": deny})).await;
    let into = |p: &Path| write(p.to_str().unwrap(), "x");
    let child = agent(&["sh cat a > seen; echo child > a", &into(&h.ws.join("a")), &into(&path.join("a")), "read a", &write("closed", "x")], json!({"own_copy": true}));
    // Without an own one, it works where its parent does.
    let shares = agent(&["sh echo shared > s"], json!({}));
    let out = h.fine(&s, &["sh echo parent > a", &shares, &child, "sh cat a s"]).await;
    assert!(out[2].contains("Files that differ: a, seen."), "{}", out[2]);
    assert!(out[3].starts_with("parent\nshared\n"), "{}", out[3]);
    let inner = h.copies().await.into_iter().find(|c| c.copy_id != id).unwrap();
    assert_eq!(inner.source, path.display().to_string());
    assert_eq!(text(Path::new(&inner.path).join("seen")), "parent\n");
    // Its rule is there for three folders, and goes from all of them.
    h.call("session/resume", json!({"session_id": inner.session_id})).await.unwrap();
    let r = h.call("policy/simulate", json!({"session_id": inner.session_id, "without": ["r6"]})).await.unwrap();
    assert!(r["changed"] == 1 && r["items"][0]["was"] == "rejected" && r["items"][0]["now"] == "needs_user", "{r}");

    // The outer one must not go while there is work for it.
    let e = h.call("copy/discard", json!({"copy_id": id, "unmerged": true})).await.unwrap_err();
    assert!(e.message.contains("copy of this copy"), "{}", e.message);
    h.apply(&inner.copy_id, json!({})).await;
    assert_eq!((text(path.join("a")).as_str(), h.read("a").unwrap().as_str()), ("child\n", "a\n"));
    h.call("copy/discard", json!({"copy_id": inner.copy_id})).await.unwrap();
    assert_eq!(h.apply(&id, json!({})).await.files, ["a", "s", "seen"]);
    assert_eq!(h.read("a").unwrap(), "child\n");
}

/// `core.team`: one copy for each task that runs at the same time, one for all steps that follow
/// each other.
#[tokio::test(flavor = "multi_thread")]
async fn teams_in_own_copies() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    h.write("a", "a\n");
    let s = h.open(json!({})).await;
    let team = |pattern: &str, tasks: &[&str], more: Value| {
        let mut i = json!({"pattern": pattern, "own_copy": true, "tasks": tasks.iter().map(|t| format!("do:\n{t}")).collect::<Vec<_>>()});
        i.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        tool("core__team", i)
    };
    let out = h.fine(&s, &[&team("fan_out", &["sh echo 1 > a", "sh echo 2 > a", "sh echo 3 > a"], json!({}))]).await;
    let mut ids = vec![];
    copies_in(&out[0], &mut ids);
    assert_eq!((ids.len(), h.copies().await.len(), h.read("a").unwrap().as_str()), (3, 3, "a\n"), "{}", out[0]);
    let out = h.fine(&s, &[&team("pipeline", &["sh echo 1 > p", "sh cat p p > q"], json!({}))]).await;
    assert!(out[0].contains("Files that differ: p, q."), "{}", out[0]);
    let last = h.copies().await.pop().unwrap();
    assert_eq!((h.copies().await.len(), text(Path::new(&last.path).join("q")).as_str()), (4, "1\n1\n"));
}

/// After a crash: half-made copies go, work stays and is found again, and what is not known to be
/// safe is never deleted.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    h.write("a", "a\n");
    let (s, work, work_path) = h.copied(json!({})).await;
    h.fine(&s, &["sh echo agent > a"]).await;
    let (_, half, half_path) = h.copied(json!({})).await;
    let (_, thrown, thrown_path) = h.copied(json!({})).await;
    let (_, old, old_path) = h.copied(json!({})).await;
    let (_, lost, lost_path) = h.copied(json!({})).await;
    let (old_work, old_work_id, old_work_path) = h.copied(json!({})).await;
    h.fine(&old_work, &["sh echo agent > a"]).await;
    let root = h.stop().await;

    let record = |id: &str| root.join("data/copies").join(format!("{id}.json"));
    let set = |id: &str, k: &str, v: bool| {
        let mut r: Value = serde_json::from_str(&text(record(id))).unwrap();
        r[k] = json!(v);
        std::fs::write(record(id), r.to_string()).unwrap();
    };
    set(&half, "ready", false);
    set(&thrown, "discarded", true);
    std::fs::remove_file(root.join("data/copies").join(format!("{lost}.files"))).unwrap();
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
    for id in [&old, &lost, &old_work_id] {
        std::fs::File::options().write(true).open(root.join("data/copies").join(format!("{id}.lock"))).unwrap().set_modified(long_ago).unwrap();
    }

    let mut h = at(&root);
    for _ in 0..200 {
        if [&half_path, &thrown_path, &old_path].iter().all(|p| !p.exists()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let there: Vec<bool> = [&work_path, &half_path, &thrown_path, &old_path, &lost_path, &old_work_path].iter().map(|p| p.exists()).collect();
    assert_eq!(there, [true, false, false, false, true, true]);
    let all = h.copies().await;
    let of = |id: &str| all.iter().find(|c| c.copy_id == id).unwrap();
    assert_eq!((all.len(), of(&work).changed, of(&old_work_id).changed), (3, 1, 1));
    assert!(of(&lost).unmerged && of(&lost).problem.is_some());
    let e = h.call("copy/discard", json!({"copy_id": lost})).await.unwrap_err();
    assert!(e.message.contains("may hold work"), "{}", e.message);
    h.call("copy/discard", json!({"copy_id": lost, "unmerged": true})).await.unwrap();

    // The session goes on where it was.
    let s: SessionInfo = as_(h.call("session/resume", json!({"session_id": s.session_id, "confirm_dangerous": true})).await.unwrap());
    h.follow(&s).await;
    assert!(h.fine(&s, &["sh cat a"]).await[0].starts_with("agent"));
    assert_eq!(h.apply(&work, json!({})).await.files, ["a"]);
}

/// Deleting a session does not delete work.
#[tokio::test(flavor = "multi_thread")]
async fn work_outlives_its_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    h.write("a", "a\n");
    let (s, id, path) = h.copied(json!({})).await;
    h.fine(&s, &["sh echo agent > a"]).await;
    let (clean, _, clean_path) = h.copied(json!({})).await;
    for s in [&s, &clean] {
        h.call("session/delete", json!({"session_id": s.session_id})).await.unwrap();
    }
    assert!(path.exists() && !clean_path.exists());
    assert_eq!(h.apply(&id, json!({})).await.files, ["a"]);
}

/// A file where a folder was, and the other way round.
#[tokio::test(flavor = "multi_thread")]
async fn files_and_folders_change_places() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    h.write("file", "f\n");
    h.write("folder/x", "x\n");
    h.write("both/x", "x\n");
    let (s, id, _) = h.copied(json!({})).await;
    h.fine(&s, &["sh rm file && mkdir file && echo in > file/in; rm -r folder both && echo f > folder && echo f > both"]).await;
    h.write("both/user", "u\n");
    h.apply(&id, json!({})).await;
    // The folder had to go first.
    h.apply(&id, json!({})).await;
    assert_eq!((h.read("file/in").unwrap().as_str(), h.read("folder").unwrap().as_str(), h.read("both/user").unwrap().as_str()), ("in\n", "f\n", "u\n"));
    assert_eq!(seen(&h.diff(&id).await.changes), [("both", Replace, true)]);
}

/// Another person's copies do not exist for a client, and one limited to some sessions may only look.
#[tokio::test(flavor = "multi_thread")]
async fn who_may_do_what() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    h.write("a", "a\n");
    let (s, id, path) = h.copied(json!({})).await;
    h.fine(&s, &["sh echo agent > a"]).await;
    let mut other = h.client.clone();
    other.owner = "somebody".into();
    let mut limited = h.client.clone();
    limited.sessions = Some([s.session_id.clone()].into_iter().collect());
    let mut elsewhere = h.client.clone();
    elsewhere.sessions = Some(Default::default());
    let mut reader = h.client.clone();
    reader.scopes = vec![Scope::ReadEvents];

    for (client, sees) in [(&other, false), (&elsewhere, false), (&limited, true), (&reader, true)] {
        let l: CopyListResult = as_(h.engine.handle(client, "copy/list", json!({})).await.unwrap());
        assert_eq!(!l.copies.is_empty(), sees);
        assert_eq!(h.engine.handle(client, "copy/diff", json!({"copy_id": id})).await.is_ok(), sees);
        for m in ["copy/apply", "copy/discard"] {
            assert!(h.engine.handle(client, m, json!({"copy_id": id})).await.is_err());
        }
    }
    assert!(path.exists() && h.read("a").unwrap() == "a\n");
    for id in ["copy_../../x", "../copies", ""] {
        assert_eq!(h.call("copy/diff", json!({"copy_id": id})).await.unwrap_err().data.code, ErrorCode::NotFound);
    }
}

/// Checkpoints and remarks about others work in a copy as in a project.
#[tokio::test(flavor = "multi_thread")]
async fn rewind_and_notifications_in_a_copy() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    h.write("a", "a\n");
    let (s, id, path) = h.copied(json!({})).await;
    h.fine(&s, &["read a", "sh echo agent > a; echo x > new"]).await;
    // A fork works in the same copy, one with an own copy does not.
    let fork: SessionInfo = as_(h.call("session/fork", json!({"session_id": s.session_id})).await.unwrap());
    let apart: SessionInfo = as_(h.call("session/fork", json!({"session_id": s.session_id, "own_copy": true})).await.unwrap());
    assert_eq!(fork.copy, s.copy);
    let own = apart.copy.clone().unwrap();
    assert!(own.copy_id != id && text(Path::new(&own.path).join("a")) == "agent\n");
    h.follow(&fork).await;
    h.follow(&apart).await;
    h.fine(&s, &["read a"]).await;
    h.fine(&fork, &["sh echo fork > a"]).await;
    h.fine(&apart, &["sh echo apart > a"]).await;
    let change = tool("core__edit", json!({"path": "a", "old_string": "fork", "new_string": "mine"}));
    let out = h.turn(&s, &[&change]).await;
    assert!(out[0].0 != ToolOutcome::Ok && out[0].1.contains("fork") | out[0].1.contains(&fork.session_id.0), "{out:?}");

    let log = h.events(&s).await;
    let cp = log.iter().find_map(|e| match &e.kind {
        EventKind::CheckpointCreated { checkpoint_id, .. } => Some(checkpoint_id.clone()),
        _ => None,
    });
    let r: SessionRewindResult = as_(h.call("session/rewind", json!({"session_id": s.session_id, "checkpoint_id": cp.unwrap(), "overwrite": [path.join("a")]})).await.unwrap());
    assert_eq!((text(path.join("a")).as_str(), path.join("new").exists(), r.session.copy), ("a\n", false, s.copy.clone()));
    assert_eq!(h.read("a").unwrap(), "a\n");
}

/// Configuration turns it on, and says where copies go.
#[tokio::test(flavor = "multi_thread")]
async fn configured() {
    let dir = tempfile::tempdir().unwrap();
    let h = at(dir.path());
    put(&h.root.join("data/config.toml"), "own_copy = true\n\n[agents.fixer]\ndescription = \"fixes\"\nprompt = \"Fix.\"\ntools = [\"core.shell\"]\nown_copy = true\n");
    h.write("a", "a\n");
    let user = json!({"config_sources": [{"kind": "user"}]});
    let s = h.open(user.clone()).await;
    assert!(s.copy.is_some());
    let mut no = user.clone();
    no["own_copy"] = json!(false);
    let s = h.open(no).await;
    assert!(s.copy.is_none(), "the call decides");
    assert!(h.open(json!({})).await.copy.is_none(), "not without the configuration");
    let mut h = h;
    let out = h.fine(&s, &[&agent(&["sh echo x > a"], json!({"agent": "fixer"})), &agent(&["sh echo y > b"], json!({"agent": "fixer", "own_copy": false}))]).await;
    assert!(out[0].contains("own copy") && !out[1].contains("own copy"), "{out:?}");
    assert_eq!((h.read("a").unwrap().as_str(), h.read("b").unwrap().as_str()), ("a\n", "y\n"));
}

/// No copy rather than a wrong one.
#[tokio::test(flavor = "multi_thread")]
async fn refused_places() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let h = with(&root, |c| c.copies_dir = c.data_dir.with_file_name("ws").join("copies"));
    h.write("a", "a\n");
    let p = json!({"workspace": h.ws, "own_copy": true});
    let e = h.call("session/create", p.clone()).await.unwrap_err();
    assert!(e.message.contains("inside the project"), "{}", e.message);
    assert_eq!(std::fs::read_dir(&h.ws).unwrap().count(), 1);
    let root = h.stop().await;
    let h = with(&root, |c| c.copies_dir = c.data_dir.join("in"));
    let e = h.call("session/create", p.clone()).await.unwrap_err();
    assert!(e.message.contains("data folder"), "{}", e.message);
    let l: SessionListResult = as_(h.call("session/list", json!({})).await.unwrap());
    assert!(l.sessions.is_empty());
    let root = h.stop().await;

    // The disk with the copies is not there. That is not the same as a copy that was removed.
    let mut h = at(&root);
    let (s, _, path) = h.copied(json!({})).await;
    h.fine(&s, &["sh echo agent > a"]).await;
    let root = h.stop().await;
    std::fs::rename(root.join("copies"), root.join("unplugged")).unwrap();
    let h = at(&root);
    let e = h.call("session/resume", json!({"session_id": s.session_id})).await.unwrap_err();
    assert!(e.message.contains("put that back"), "{}", e.message);
    std::fs::remove_dir_all(root.join("copies")).ok();
    std::fs::rename(root.join("unplugged"), root.join("copies")).unwrap();
    h.call("session/resume", json!({"session_id": s.session_id})).await.unwrap();
    assert_eq!(text(path.join("a")), "agent\n");
}

// ------------------------------------------------------------------ snapshots of a project

impl H {
    async fn snapshot(&self, name: &str) -> SnapshotInfo {
        as_(self.call("snapshot/create", json!({"workspace": self.ws, "name": name})).await.unwrap())
    }

    async fn restore(&self, id: &str, files: &[&str]) -> Result<SnapshotRestoreResult, RpcError> {
        self.call("snapshot/restore", json!({"snapshot_id": id, "files": files})).await.map(as_)
    }

    async fn snapshots(&self) -> Vec<SnapshotInfo> {
        as_::<SnapshotListResult>(self.call("snapshot/list", json!({"workspace": self.ws})).await.unwrap()).snapshots
    }
}

/// CLD-6: a project goes back to how it was, whoever changed it, and that can be undone.
#[tokio::test(flavor = "multi_thread")]
async fn a_project_goes_back_to_a_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let h = at(dir.path());
    git(&h.ws, &["init", "-q", "."]);
    h.write("a", "one\n");
    h.write("sub/b", "b\n");
    h.write("place", "a file\n");
    h.write("same", "same\n");
    let s = h.snapshot(" first ").await;
    assert_eq!((s.name.as_deref(), s.files, s.bytes, s.before_restore), (Some("first"), 4, 18, false));

    h.write("a", "two\n");
    std::fs::remove_dir_all(h.ws.join("sub")).unwrap();
    std::fs::remove_file(h.ws.join("place")).unwrap();
    h.write("place/inner", "now a folder\n");
    h.write("new/file", "new\n");
    let head = text(h.ws.join(".git/HEAD"));
    let d: SnapshotDiffResult = as_(h.call("snapshot/diff", json!({"snapshot_id": s.snapshot_id})).await.unwrap());
    use RewindAction::{Create, Remove, Replace};
    let all = [("a", Replace, false), ("new/file", Remove, false), ("place", Create, false), ("place/inner", Remove, false), ("sub/b", Create, false)];
    assert_eq!(seen(&d.changes), all);
    assert!(d.changes[0].diff.as_ref().unwrap().contains("-two\n+one\n"), "{:?}", d.changes[0]);

    // Somebody who saw something else is not taken at their word.
    h.write("unseen", "x\n");
    let e = h.call("snapshot/restore", json!({"snapshot_id": s.snapshot_id, "seen": d.state})).await.unwrap_err();
    assert!(e.message.contains("files changed since this was looked at") && h.read("a").unwrap() == "two\n", "{}", e.message);
    std::fs::remove_file(h.ws.join("unseen")).unwrap();

    // One file alone, then the rest.
    let r = h.restore(&s.snapshot_id, &["a"]).await.unwrap();
    assert_eq!((r.files, h.read("a").as_deref(), h.read("new/file").as_deref()), (vec!["a".to_string()], Some("one\n"), Some("new\n")));
    let r = h.restore(&s.snapshot_id, &[]).await.unwrap();
    assert_eq!(seen(&r.changes), all[1..]);
    assert_eq!((h.read("place").as_deref(), h.read("sub/b").as_deref()), (Some("a file\n"), Some("b\n")));
    assert!(!h.ws.join("new").exists() && text(h.ws.join(".git/HEAD")) == head);
    // Undone: all is as it was before that.
    h.restore(&r.undo.unwrap(), &[]).await.unwrap();
    assert_eq!((h.read("place/inner").as_deref(), h.read("new/file").as_deref(), h.read("sub/b"), h.read("a").as_deref()), (Some("now a folder\n"), Some("new\n"), None, Some("one\n")));

    // Nothing to do leaves no snapshot behind, and neither does a refusal.
    let there = h.snapshots().await.len();
    let now = h.snapshot("now").await.snapshot_id;
    let r = h.restore(&now, &[]).await.unwrap();
    assert!(r.files.is_empty() && r.undo.is_none());
    assert!(h.restore(&now, &["same"]).await.unwrap_err().message.contains("does not differ"));
    assert_eq!(h.snapshots().await.len(), there + 1);

    // Of those that were taken before going back, five stay. Those that somebody took stay all.
    for i in 0..7 {
        h.write("a", &format!("{i}\n"));
        h.restore(&s.snapshot_id, &["a"]).await.unwrap();
    }
    let all = h.snapshots().await;
    assert_eq!((all.iter().filter(|s| s.before_restore).count(), all.iter().filter(|s| !s.before_restore).count()), (5, 2));
    h.call("snapshot/delete", json!({"snapshot_id": now})).await.unwrap();
    assert!(h.restore(&now, &[]).await.unwrap_err().message.contains("no such snapshot"));
    assert_eq!(std::fs::read_dir(h.root.join("data/project-snapshots")).unwrap().count(), 6);
}

/// What a snapshot does not have was not looked at, so it is not taken for new or for gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_snapshot_leaves_alone_what_it_does_not_know() {
    let dir = tempfile::tempdir().unwrap();
    let h = at(dir.path());
    let tag = "Signature: 8a477f597d28d172789f06886806bc55\n";
    h.write("made/CACHEDIR.TAG", tag);
    h.write("made/file", "kept\n");
    h.write("later/file", "one\n");
    h.write("hollow", "a file\n");
    let s = h.snapshot("s").await;
    assert_eq!(s.files, 2);
    std::fs::remove_file(h.ws.join("made/CACHEDIR.TAG")).unwrap();
    h.write("later/CACHEDIR.TAG", tag);
    h.write("later/file", "two\n");
    std::fs::remove_file(h.ws.join("hollow")).unwrap();
    std::fs::create_dir(h.ws.join("hollow")).unwrap();
    let r = h.restore(&s.snapshot_id, &[]).await.unwrap();
    assert_eq!(r.files, ["hollow"]);
    assert!(r.changes.iter().any(|c| c.path == "later/file" && c.conflict.as_ref().unwrap().contains("nobody can look")), "{r:?}");
    assert_eq!((h.read("made/file").as_deref(), h.read("later/file").as_deref(), h.read("hollow").as_deref()), (Some("kept\n"), Some("two\n"), Some("a file\n")));

    // No ID leads out of the folder of snapshots.
    let about = text(h.root.join("data/project-snapshots").join(&s.snapshot_id).join("about.json"));
    put(&h.root.join("data/aside/about.json"), &about.replace(&s.snapshot_id, "../aside"));
    assert!(h.call("snapshot/delete", json!({"snapshot_id": "../aside"})).await.is_err() && h.root.join("data/aside/about.json").exists());
}

/// What a rule closes is neither kept, nor shown, nor written. Nobody else sees a snapshot.
#[tokio::test(flavor = "multi_thread")]
async fn a_snapshot_keeps_to_the_rules() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    let rule = |m: &str, p: &str| format!("[[deny]]\nid = \"r-{p}\"\nmatch = \"{m}\"\npath = \"workspace/{p}\"\n");
    put(&h.root.join("data/config.toml"), &rule("read", "closed"));
    for f in ["closed", "later", "kept", "free"] {
        h.write(f, "made-up one\n");
    }
    let s = h.snapshot("s").await;
    assert_eq!(s.files, 3);
    put(&h.root.join("data/config.toml"), &(rule("read", "closed") + &rule("read", "later") + &rule("write", "kept")));
    for f in ["closed", "later", "kept", "free"] {
        h.write(f, "made-up two\n");
    }
    let d: SnapshotDiffResult = as_(h.call("snapshot/diff", json!({"snapshot_id": s.snapshot_id})).await.unwrap());
    let later = d.changes.iter().find(|c| c.path == "later").unwrap();
    assert!(later.diff.is_none() && later.conflict.is_some(), "{later:?}");
    assert!(d.left_out.iter().any(|l| l.path.ends_with("closed")) && !d.changes.iter().any(|c| c.path == "closed"), "{d:?}");
    let r = h.restore(&s.snapshot_id, &[]).await.unwrap();
    assert_eq!(r.files, ["free"]);
    for f in ["closed", "later", "kept"] {
        assert_eq!(h.read(f).unwrap(), "made-up two\n", "{f}");
    }
    // Nor does a diff show what the project hides.
    h.write(".stewpot/config.toml", "[[masking.patterns]]\nname = \"own\"\nwords = [\"made-up one\"]\n");
    stewpot_core::config::Trust::new(&h.root.join("data")).trust(&h.ws).unwrap();
    h.write("free", "changed\n");
    let d = h.call("snapshot/diff", json!({"snapshot_id": s.snapshot_id, "files": ["free"]})).await.unwrap().to_string();
    assert!(d.contains("-changed") && !d.contains("made-up one"), "{d}");
    std::fs::remove_dir_all(h.ws.join(".stewpot")).unwrap();
    // Rules that cannot be read are not taken for none.
    put(&h.root.join("data/config.toml"), "[[deny]]\n");
    assert!(h.call("snapshot/create", json!({"workspace": h.ws})).await.is_err());
    put(&h.root.join("data/config.toml"), "");

    let me = h.client.clone();
    h.client.owner = "somebody".into();
    assert!(h.snapshots().await.is_empty());
    assert!(h.restore(&s.snapshot_id, &[]).await.unwrap_err().message.contains("no such snapshot"));
    h.client = ClientCtx { sessions: Some(Default::default()), ..me.clone() };
    assert!(h.call("snapshot/list", json!({})).await.unwrap_err().message.contains("limited to some sessions"));
    h.client = me;
    for (p, why) in [(json!({"workspace": "ws"}), "is not a folder"), (json!({"workspace": h.ws, "name": "a\nb"}), "a name is one line"), (json!({"workspace": h.root}), "Stewpot's own data")] {
        let e = h.call("snapshot/create", p).await.unwrap_err();
        assert!(e.message.contains(why), "{}", e.message);
    }
}

/// Nothing is put back under a session that is at work, and what was untrusted then is so again.
#[cfg(unix)] // runs a Unix shell command
#[tokio::test(flavor = "multi_thread")]
async fn a_snapshot_waits_for_sessions_and_keeps_marks() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = at(dir.path());
    let s = h.open(json!({"untrusted_input": true})).await;
    h.fine(&s, &[&write("page", "from the web\n")]).await;
    let marked = json!({"workspace": h.ws});
    assert!(h.call("untrusted/list", marked.clone()).await.unwrap().to_string().contains("page"));
    let first = h.snapshot("first").await.snapshot_id;
    h.call("untrusted/forget", marked.clone()).await.unwrap();
    h.write("page", "mine\n");
    h.call("turn/send", json!({"session_id": s.session_id, "text": "do:\nsh sleep 3"})).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let e = h.restore(&first, &[]).await.unwrap_err();
    assert!(e.message.contains("is working in this folder") && h.read("page").unwrap() == "mine\n", "{}", e.message);
    loop {
        let n = tokio::time::timeout(Duration::from_secs(60), h.rx.recv()).await.unwrap().unwrap();
        if matches!(as_::<EventNotification>(n.params).event.kind, EventKind::TurnFinished { .. }) {
            break;
        }
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(h.restore(&first, &[]).await.unwrap().files, ["page"]);
    assert!(h.call("untrusted/list", marked).await.unwrap().to_string().contains("page"));

    // A call that runs in another process counts too.
    h.write("page", "mine\n");
    let mut other = at(dir.path());
    let s = other.open(json!({})).await;
    other.call("turn/send", json!({"session_id": s.session_id, "text": "do:\nsh sleep 3; echo x > made"})).await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while !matches!(as_::<EventNotification>(other.rx.recv().await.unwrap().params).event.kind, EventKind::ToolStarted { .. }) {}
    }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let e = h.restore(&first, &[]).await.unwrap_err();
    assert!(e.message.contains("is working in this folder") && h.read("page").unwrap() == "mine\n", "{}", e.message);

    // Where the folder was is a link now: the rules would be about other paths.
    let away = h.root.join("away");
    std::fs::rename(&h.ws, &away).unwrap();
    std::os::unix::fs::symlink(&away, &h.ws).unwrap();
    for m in ["snapshot/diff", "snapshot/restore"] {
        assert!(h.call(m, json!({"snapshot_id": first})).await.unwrap_err().message.contains("is a link now"), "{m}");
    }
}
