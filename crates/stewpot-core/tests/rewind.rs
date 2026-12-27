//! Rewind (STB-3) and sessions that share a folder (STB-7).
#![cfg(unix)]

use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::mpsc;

/// Does what the user says: each line of the last message is one call, `sh …`, `read …`, or JSON.
struct Obeys;

#[async_trait]
impl ModelProvider for Obeys {
    fn id(&self) -> &str {
        "fake"
    }
    async fn complete(&self, req: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        let is_order = |m: &&Message| m.role == Role::User && m.content.iter().any(|b| matches!(b, ContentBlock::Text { text } if text.starts_with("do:")));
        let at = req.messages.iter().rposition(|m| is_order(&m)).unwrap();
        let order = req.messages[at].text();
        let lines: Vec<&str> = order.split_once("do:\n").unwrap().1.lines().collect();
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

fn edit(path: &str, old: Option<&str>, new: &str) -> String {
    let mut i = json!({"path": path, "new_string": new});
    if let Some(o) = old {
        i["old_string"] = json!(o);
    }
    json!({"tool": "core__edit", "input": i}).to_string()
}

struct H {
    engine: Engine,
    client: ClientCtx,
    rx: mpsc::UnboundedReceiver<Notification>,
    ws: PathBuf,
    root: PathBuf,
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
    reg.add(Arc::new(Obeys));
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
    H { engine, client, rx, ws, root: root.clone() }
}

impl H {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.engine.handle(&self.client, method, params).await
    }

    async fn create(&self, extra: Value) -> String {
        let mut p = json!({"workspace": self.ws.display().to_string(), "acknowledge_no_sandbox": true, "mode": "dangerous"});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let id = self.call("session/create", p).await.unwrap()["session_id"].as_str().unwrap().to_string();
        self.call("events/subscribe", json!({"session_id": id, "from_seq": 1})).await.unwrap();
        id
    }

    async fn send(&self, id: &str, lines: &[&str]) {
        self.call("turn/send", json!({"session_id": id, "text": format!("do:\n{}", lines.join("\n"))})).await.unwrap();
    }

    async fn until(&mut self, id: &str, done: impl Fn(&EventKind) -> bool) -> Vec<Event> {
        let mut out = vec![];
        loop {
            let n = tokio::time::timeout(Duration::from_secs(30), self.rx.recv()).await.expect("timed out waiting for events").unwrap();
            let e = serde_json::from_value::<EventNotification>(n.params).unwrap().event;
            if e.session_id.0 != id {
                continue;
            }
            let last = done(&e.kind);
            out.push(e);
            if last {
                return out;
            }
        }
    }

    async fn turn(&mut self, id: &str, lines: &[&str]) -> Vec<Event> {
        self.send(id, lines).await;
        self.until(id, |k| matches!(k, EventKind::TurnFinished { .. })).await
    }

    async fn rewind(&self, id: &str, cp: &str, more: Value) -> SessionRewindResult {
        let mut p = json!({"session_id": id, "checkpoint_id": cp});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        serde_json::from_value(self.call("session/rewind", p).await.unwrap()).unwrap()
    }

    fn read(&self, p: &str) -> Option<String> {
        std::fs::read_to_string(self.ws.join(p)).ok()
    }

    fn write(&self, p: &str, text: &str) {
        let p = self.ws.join(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn path(&self, p: &str) -> String {
        self.ws.join(p).display().to_string()
    }

    /// Everything below the workspace: kind, permissions and content.
    fn tree(&self) -> Vec<String> {
        fn go(d: &Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let (p, m) = (e.path(), std::fs::symlink_metadata(e.path()).unwrap());
                let what = if m.is_symlink() {
                    format!("-> {}", std::fs::read_link(&p).unwrap().display())
                } else if m.is_dir() {
                    go(&p, out);
                    "folder".into()
                } else {
                    format!("{:o} {:?}", m.permissions().mode() & 0o777, String::from_utf8_lossy(&std::fs::read(&p).unwrap()))
                };
                out.push(format!("{} {what}", p.display()));
            }
        }
        let mut out = vec![];
        go(&self.ws, &mut out);
        out.sort();
        out
    }
}

fn checkpoints(events: &[Event]) -> Vec<(String, Vec<String>, Vec<LeftOut>)> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::CheckpointCreated { checkpoint_id, files, not_kept, .. } => Some((checkpoint_id.clone(), files.clone(), not_kept.clone())),
            _ => None,
        })
        .collect()
}

fn outputs(events: &[Event]) -> Vec<(ToolOutcome, String)> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::ToolFinished { outcome, output, .. } => Some((*outcome, output.clone())),
            _ => None,
        })
        .collect()
}

fn clashes(events: &[Event]) -> Vec<(String, Option<String>, bool)> {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::WorkspaceConflict { path, other, prevented, .. } => Some((path.clone(), other.as_ref().map(|o| o.0.clone()), *prevented)),
            _ => None,
        })
        .collect()
}

fn conflicts(r: &SessionRewindResult) -> Vec<(String, String)> {
    r.changes.iter().filter_map(|c| Some((c.path.clone(), c.conflict.clone()?))).collect()
}

#[tokio::test]
async fn a_command_is_undone_whole_and_the_rewind_too() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    for (p, c) in [("change", "old\n"), ("gone", "gone\n"), ("from/name", "moved\n"), ("run.sh", "#!/bin/sh\n"), ("dir/deep/file", "deep\n"), ("same", "same\n"), ("was-file", "f\n")] {
        h.write(p, c);
    }
    std::fs::create_dir(h.ws.join("empty")).unwrap();
    symlink("same", h.ws.join("link")).unwrap();
    let before = h.tree();
    let id = h.create(json!({})).await;
    let command = "sh echo new > change; rm gone; mv from to; chmod 755 run.sh; rm -r dir; mkdir -p made/sub; echo x > made/sub/new; ln -sfn change link; ln -s same link2; rmdir empty; rm was-file; mkdir was-file; echo in > was-file/a";
    let events = h.turn(&id, &["sh ls", command]).await;
    let after = h.tree();
    assert_ne!(before, after);
    let cps = checkpoints(&events);
    assert_eq!(cps.len(), 1, "one, for the command that changed something: {cps:?}");
    assert!(cps[0].1.contains(&h.path("change")) && !cps[0].1.contains(&h.path("same")) && cps[0].2.is_empty(), "{cps:?}");

    let r = h.rewind(&id, &cps[0].0, json!({"preview": true})).await;
    assert_eq!(h.tree(), after, "a preview changes nothing");
    assert!(r.files.is_empty() && r.undo.is_none() && r.session.session_id.0 == id);
    let action = |p: &str| r.changes.iter().find(|c| c.path == h.path(p)).map(|c| c.action);
    assert_eq!((action("change"), action("gone"), action("made/sub/new")), (Some(RewindAction::Replace), Some(RewindAction::Create), Some(RewindAction::Remove)));

    let r = h.rewind(&id, &cps[0].0, json!({})).await;
    assert_eq!(conflicts(&r), []);
    assert_eq!(h.tree(), before);
    assert_eq!(r.session.parent.as_ref().unwrap().kind, ParentKind::Fork);
    let u = h.rewind(&id, r.undo.as_ref().unwrap(), json!({})).await;
    assert_eq!(conflicts(&u), []);
    assert_eq!(h.tree(), after, "the rewind is undone");
}

#[tokio::test]
async fn a_rewind_goes_back_over_every_later_call() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.write("a", "0\n");
    let id = h.create(json!({})).await;
    let e1 = edit("a", Some("0"), "1");
    let e3 = edit("a", Some("2"), "3");
    let events = h.turn(&id, &[&e1, "sh echo 2 > a; echo b > b", &e3]).await;
    let cps = checkpoints(&events);
    assert_eq!(cps.len(), 3);
    assert_eq!(h.read("a").unwrap(), "3\n");
    let r = h.rewind(&id, &cps[1].0, json!({})).await;
    assert_eq!((h.read("a").unwrap().as_str(), h.read("b")), ("1\n", None), "{r:?}");
    // The new session goes on, and can go back further, to before it began.
    let fork = r.session.session_id.0;
    let log = h.call("events/read", json!({"session_id": fork})).await.unwrap().to_string();
    assert!(!log.contains("restart") && !log.contains("harness stopped"), "nothing crashed: {log}");
    assert!(log.contains("This session goes on from here."), "{log}");
    h.turn(&id, &["sh true"]).await;
    h.call("events/subscribe", json!({"session_id": fork, "from_seq": 1})).await.unwrap();
    h.until(&fork, |k| matches!(k, EventKind::CheckpointRestored { .. })).await;
    h.turn(&fork, &["sh echo fork > a"]).await;
    let r = h.rewind(&fork, &cps[0].0, json!({})).await;
    assert_eq!(conflicts(&r), []);
    assert_eq!(h.read("a").unwrap(), "0\n");
}

#[tokio::test]
async fn work_of_others_is_never_lost() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    for f in ["mine", "between", "deleted"] {
        h.write(f, "old\n");
    }
    let id = h.create(json!({})).await;
    let e = h.turn(&id, &["sh echo agent > mine; echo agent > between; echo agent > made; mkdir d; echo agent > d/a; rm deleted"]).await;
    let cp = checkpoints(&e)[0].0.clone();
    h.write("mine", "the user's\n");
    h.write("between", "the user's too\n");
    h.write("made", "the user's now\n");
    h.write("d/user", "in the agent's folder\n");
    h.write("deleted", "made again by the user\n");
    // The agent is told of the change first, and does it all the same.
    let again = "sh echo agent again > between; echo free > free";
    let e = h.turn(&id, &[again, again]).await;
    assert_eq!(clashes(&e), [(h.path("between"), None, true)]);
    let before = h.tree();
    let r = h.rewind(&id, &cp, json!({})).await;
    let names: Vec<_> = conflicts(&r).into_iter().map(|c| c.0).collect();
    assert_eq!(names, ["between", "d", "deleted", "made", "mine"].map(|f| h.path(f)));
    assert_eq!(r.files, [h.path("d/a"), h.path("free")]);
    let left: Vec<_> = before.iter().filter(|l| !l.contains("/d/a ") && !l.contains("/free ")).cloned().collect();
    assert_eq!(h.tree(), left, "what others wrote is as it was");
    let events = h.call("events/list", json!({"session_id": id, "from_seq": 1})).await;
    if let Ok(v) = events {
        assert!(v.to_string().contains("conflicts"), "the log says what was left");
    }

    // Named, a file goes back all the same, and the undo has the user's version.
    let r = h.rewind(&id, &cp, json!({"overwrite": [h.path("mine"), "made"]})).await;
    assert_eq!((h.read("mine").unwrap().as_str(), h.read("made")), ("old\n", None));
    assert_eq!(h.read("deleted").unwrap(), "made again by the user\n");
    h.rewind(&id, r.undo.as_ref().unwrap(), json!({})).await;
    assert_eq!((h.read("mine").unwrap().as_str(), h.read("made").unwrap().as_str()), ("the user's\n", "the user's now\n"));
}

#[tokio::test]
async fn what_is_not_covered_is_said() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.write("node_modules/a/i.js", "x");
    std::fs::File::create(h.ws.join("big.bin")).unwrap().set_len(5 << 20).unwrap();
    let id = h.create(json!({})).await;
    let e = h.turn(&id, &["sh echo more >> big.bin; echo a > a", "sh rm -r node_modules"]).await;
    let cps = checkpoints(&e);
    assert_eq!(cps[0].1, [h.path("a")]);
    assert_eq!(cps[0].2, [LeftOut { path: h.path("big.bin"), why: "larger than 4 MB".into() }]);
    assert_eq!((cps[1].1.len(), cps[1].2[0].path.clone()), (0, h.path("node_modules")));
    let r = h.rewind(&id, &cps[0].0, json!({})).await;
    let left: Vec<_> = r.left_out.iter().map(|l| l.path.clone()).collect();
    assert!(left.contains(&h.path("big.bin")) && left.contains(&h.path("node_modules")), "{left:?}");
    assert_eq!(h.read("a"), None);
}

fn holds(dir: &Path, needle: &str) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    rd.flatten().any(|e| if e.path().is_dir() { holds(&e.path(), needle) } else { std::fs::read(e.path()).is_ok_and(|b| String::from_utf8_lossy(&b).contains(needle)) })
}

#[tokio::test]
async fn closed_files_are_not_copied_and_copies_are_private() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.write("keys/prod.pem", "CLOSED-CONTENT");
    h.write("sub/.env", "CLOSED-CONTENT");
    h.write("open", "OPEN-CONTENT");
    let deny = json!([{"id": "keys", "match": "path", "path": format!("{}/keys/*", h.ws.display())}, {"id": "env", "match": "path", "path": "*/.env"}]);
    let id = h.create(json!({"deny": deny})).await;
    let e = h.turn(&id, &["sh echo x > open"]).await;
    let cp = checkpoints(&e)[0].0.clone();
    assert!(!holds(&h.root.join("data"), "CLOSED-CONTENT"));
    assert!(holds(&h.root.join("data/sessions"), "OPEN-CONTENT"), "what is needed to go back is with the session");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o077;
    let mut dirs = vec![h.root.join("data/snapshots")];
    while let Some(d) = dirs.pop() {
        assert_eq!(mode(&d), 0, "{}", d.display());
        dirs.extend(std::fs::read_dir(&d).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_dir()));
    }
    let r = h.rewind(&id, &cp, json!({"preview": true})).await;
    let left: Vec<_> = r.left_out.iter().map(|l| (l.path.clone(), l.why.clone())).collect();
    assert!(left.contains(&(h.path("sub/.env"), "a rule closes it".into())), "{left:?}");
    // No tool can read the copies.
    let e = h.turn(&id, &[&format!("read {}", h.root.join("data/snapshots").display())]).await;
    assert_eq!(outputs(&e)[0].0, ToolOutcome::Rejected);
}

#[tokio::test]
async fn a_rewind_writes_nothing_outside() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.write("d/f", "inside\n");
    let out = h.root.join("out");
    std::fs::create_dir(&out).unwrap();
    std::fs::write(out.join("f"), "outside\n").unwrap();
    let id = h.create(json!({})).await;
    let e = h.turn(&id, &["sh echo agent > d/f"]).await;
    let cp = checkpoints(&e)[0].0.clone();
    std::fs::remove_dir_all(h.ws.join("d")).unwrap();
    symlink(&out, h.ws.join("d")).unwrap();
    let r = h.rewind(&id, &cp, json!({"overwrite": ["d/f"]})).await;
    assert_eq!(std::fs::read_to_string(out.join("f")).unwrap(), "outside\n");
    assert_eq!(conflicts(&r).len(), 1, "{r:?}");
    // A checkpoint someone tampered with names a file elsewhere.
    let m = h.root.join("data/sessions").join(&id).join("checkpoints").join(&cp).join("manifest.json");
    let text = std::fs::read_to_string(&m).unwrap();
    for bad in [out.join("f").display().to_string(), h.path("../out/f")] {
        std::fs::write(&m, text.replace(&h.path("d/f"), &bad)).unwrap();
        let r = h.rewind(&id, &cp, json!({"overwrite": [bad]})).await;
        assert!(r.files.is_empty(), "{r:?}");
        assert_eq!(std::fs::read_to_string(out.join("f")).unwrap(), "outside\n");
    }
}

#[tokio::test]
async fn the_users_git_state_is_not_touched() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    let git = |ws: &Path, args: &[&str]| {
        let o = std::process::Command::new("git").current_dir(ws).args(args).env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_OPTIONAL_LOCKS", "0").output().unwrap();
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    };
    h.write("a", "one\n");
    git(&h.ws, &["init", "-q"]);
    git(&h.ws, &["add", "a"]);
    git(&h.ws, &["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-qm", "first"]);
    h.write("a", "two\n");
    git(&h.ws, &["add", "a"]);
    h.write("a", "three\n");
    let state = |ws: &Path| h_tree(&ws.join(".git"));
    let before = (state(&h.ws), git(&h.ws, &["status", "--porcelain"]));
    let id = h.create(json!({})).await;
    let e = h.turn(&id, &["sh echo agent > a; echo new > b"]).await;
    let r = h.rewind(&id, &checkpoints(&e)[0].0, json!({})).await;
    assert_eq!(h.read("a").unwrap(), "three\n");
    assert_eq!(before, (state(&h.ws), git(&h.ws, &["status", "--porcelain"])));
    assert!(r.left_out.iter().any(|l| l.path == h.path(".git")), "{:?}", r.left_out);
}

fn h_tree(d: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = vec![];
    for e in std::fs::read_dir(d).unwrap().flatten() {
        if e.path().is_dir() {
            out.extend(h_tree(&e.path()));
        } else {
            out.push((e.path(), std::fs::read(e.path()).unwrap()));
        }
    }
    out.sort();
    out
}

#[tokio::test]
async fn hooks_and_background_tasks_and_subagents_are_covered() {
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(t.path().join("ws")).unwrap();
    std::fs::create_dir_all(t.path().join("data")).unwrap();
    let hook = "[[hooks]]\nname = \"fmt\"\nevent = \"post_tool\"\nmatcher = \"core.edit\"\ncommand = \"echo formatted >> a\"\n";
    std::fs::write(t.path().join("data/config.toml"), hook).unwrap();
    let mut h = at(t.path());
    h.write("a", "old\n");
    let id = h.create(json!({"config_sources": [{"kind": "user"}]})).await;
    let (e1, e2) = (edit("a", Some("old"), "new"), edit("a", Some("new"), "newer"));
    let e = h.turn(&id, &["read a", &e1, &e2]).await;
    assert!(clashes(&e).is_empty(), "the session's own hook is nobody else: {:?}", clashes(&e));
    assert_eq!(h.read("a").unwrap(), "newer\nformatted\nformatted\n", "{:?}", outputs(&e));
    let r = h.rewind(&id, &checkpoints(&e)[0].0, json!({})).await;
    assert_eq!(conflicts(&r), []);
    assert_eq!(h.read("a").unwrap(), "old\n");

    // A task in the background is recorded when it ends, and no rewind goes under it.
    let task = json!({"tool": "core__shell", "input": {"command": "sleep 1; echo late > late", "background": true}}).to_string();
    let e = h.turn(&id, &["sh echo x > x", &task]).await;
    let first = checkpoints(&e)[0].0.clone();
    let err = h.call("session/rewind", json!({"session_id": id, "checkpoint_id": first})).await.unwrap_err();
    assert!(err.message.contains("background"), "{err:?}");
    let late = h.path("late");
    // The end of the task also starts a turn, which may finish before or after that.
    let (recorded, finished) = (std::cell::Cell::new(false), std::cell::Cell::new(false));
    h.until(&id, |k| {
        recorded.set(recorded.get() || matches!(k, EventKind::CheckpointCreated { files, .. } if files.contains(&late)));
        finished.set(finished.get() || matches!(k, EventKind::TurnFinished { .. }));
        recorded.get() && finished.get()
    })
    .await;
    let r = h.rewind(&id, &first, json!({})).await;
    assert_eq!((h.read("late"), h.read("x")), (None, None), "{r:?}");

    let child = json!({"tool": "core__agent", "input": {"task": format!("do:\nsh echo child > c\n{}", edit("a", Some("old"), "child"))}}).to_string();
    let e = h.turn(&id, &[&child]).await;
    assert_eq!(h.read("c").unwrap(), "child\n", "{:?}", outputs(&e));
    let r = h.rewind(&id, &checkpoints(&e)[0].0, json!({})).await;
    assert_eq!(conflicts(&r), []);
    assert_eq!((h.read("c"), h.read("a").as_deref()), (None, Some("old\n")), "{r:#?} {e:#?}");
}

#[tokio::test]
async fn two_sessions_do_not_overwrite_each_other() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.write("a", "x = 1\ny = 1\n");
    h.write("b", "one\n");
    let (one, two) = (h.create(json!({})).await, h.create(json!({})).await);
    h.turn(&one, &["read a", "read b"]).await;
    h.turn(&two, &[&edit("a", Some("y = 1"), "y = 2"), "sh echo two > b; echo two > c"]).await;

    let e1 = edit("a", Some("x = 1"), "x = 9");
    let e = h.turn(&one, &[&e1, "sh echo one > b", "sh echo one > c"]).await;
    let out = outputs(&e);
    assert!(out.iter().all(|o| o.0 == ToolOutcome::Error && o.1.contains(&two) && o.1.contains("Read it again")), "{out:?}");
    assert_eq!(clashes(&e), ["a", "b", "c"].map(|f| (h.path(f), Some(two.clone()), true)));
    assert_eq!((h.read("a").unwrap().as_str(), h.read("b").unwrap().as_str()), ("x = 1\ny = 2\n", "two\n"));
    // Having looked, it may go on.
    let e = h.turn(&one, &["read a", &e1]).await;
    assert!(clashes(&e).is_empty());
    assert_eq!(h.read("a").unwrap(), "x = 9\ny = 2\n");

    // An editor counts too.
    h.write("a", "the user's\n");
    let e = h.turn(&one, &[&edit("a", Some("x"), "z")]).await;
    assert_eq!(clashes(&e), [(h.path("a"), None, true)]);
    assert_eq!(h.read("a").unwrap(), "the user's\n");

    // A program that names no file is noticed afterwards, and the other version is kept.
    h.turn(&two, &["sh echo from two > c"]).await;
    let e = h.turn(&one, &["sh awk 'BEGIN { print \"one\" > \"c\" }'"]).await;
    assert_eq!(clashes(&e), [(h.path("c"), Some(two.clone()), false)], "{:?}", outputs(&e));
    h.rewind(&one, &checkpoints(&e)[0].0, json!({})).await;
    assert_eq!(h.read("c").unwrap(), "from two\n");

    // Rewinding one session leaves the other's later work alone.
    let e = h.turn(&one, &["sh echo one > d; echo one > e"]).await;
    h.turn(&two, &["read d", &edit("d", Some("one"), "two")]).await;
    let r = h.rewind(&one, &checkpoints(&e)[0].0, json!({})).await;
    assert_eq!((h.read("d").unwrap().as_str(), h.read("e")), ("two\n", None), "{r:?}");
}

#[tokio::test]
async fn commands_at_the_same_time_are_not_taken_for_certain() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    let (one, two) = (h.create(json!({})).await, h.create(json!({})).await);
    h.send(&one, &["sh sleep 2; echo one > one"]).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    h.send(&two, &["sh echo two > two"]).await;
    let e = h.until(&one, |k| matches!(k, EventKind::TurnFinished { .. })).await;
    let cps = checkpoints(&e);
    assert_eq!(cps.len(), 1);
    let r = h.rewind(&one, &cps[0].0, json!({})).await;
    assert_eq!(h.read("two").unwrap(), "two\n", "{r:?}");
    assert!(r.files.iter().all(|f| *f == h.path("one")), "{r:?}");
}

/// The process dies while a command runs: what changed is recorded when the session is opened
/// again, but nothing says who changed it.
#[test]
fn a_crash_during_a_command_is_recorded() {
    let t = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let (id, ws) = rt.block_on(async {
        let mut h = at(t.path());
        h.write("a", "old\n");
        let id = h.create(json!({})).await;
        h.send(&id, &["sh echo half > a; sleep 30"]).await;
        h.until(&id, |k| matches!(k, EventKind::ToolStarted { .. })).await;
        for _ in 0..100 {
            if h.read("a").unwrap() == "half\n" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        (id, h.ws.clone())
    });
    rt.shutdown_timeout(Duration::from_secs(5));
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut h = at(t.path());
        h.call("session/resume", json!({"session_id": id})).await.unwrap();
        h.call("events/subscribe", json!({"session_id": id, "from_seq": 1})).await.unwrap();
        let e = h.until(&id, |k| matches!(k, EventKind::CheckpointCreated { .. })).await;
        let cp = checkpoints(&e)[0].0.clone();
        let r = h.rewind(&id, &cp, json!({})).await;
        assert!(conflicts(&r)[0].1.contains("stopped while a command ran"), "{r:?}");
        assert_eq!(std::fs::read_to_string(ws.join("a")).unwrap(), "half\n");
        h.rewind(&id, &cp, json!({"overwrite": ["a"]})).await;
        assert_eq!(std::fs::read_to_string(ws.join("a")).unwrap(), "old\n");
    });
}

/// A checkpoint of a version that did not record how files looked after the change.
#[tokio::test]
async fn old_checkpoints_can_still_be_restored() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.write("a", "0\n");
    let id = h.create(json!({})).await;
    let e = h.turn(&id, &[&edit("a", Some("0"), "1")]).await;
    let cp = checkpoints(&e)[0].0.clone();
    let dir = h.root.join("data/sessions").join(&id).join("checkpoints").join(&cp);
    let seq = serde_json::from_slice::<Value>(&std::fs::read(dir.join("manifest.json")).unwrap()).unwrap()["seq"].clone();
    let old = json!({"checkpoint_id": cp, "seq": seq, "entries": [{"path": h.path("a"), "existed": true, "blob": "0.bin"}, {"path": h.path("n"), "existed": false, "blob": null}]});
    std::fs::write(dir.join("manifest.json"), old.to_string()).unwrap();
    std::fs::write(dir.join("0.bin"), "0\n").unwrap();
    h.write("n", "new\n");
    let r = h.rewind(&id, &cp, json!({})).await;
    assert_eq!(conflicts(&r).len(), 2, "nobody knows who changed them last: {r:?}");
    h.rewind(&id, &cp, json!({"overwrite": ["a", "n"]})).await;
    assert_eq!((h.read("a").unwrap().as_str(), h.read("n")), ("0\n", None));
}

/// A tool that says it only reads runs in the client, so what it does to the files is looked at.
#[tokio::test]
async fn tools_of_a_client_are_covered() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.write("a", "old\n");
    let id = h.create(json!({})).await;
    let spec = json!({"name": "app.write", "description": "writes", "kind": "client", "input_schema": {"type": "object"}, "capabilities": {"effect": "read_only"}});
    h.call("tool/register", json!({"session_id": id, "spec": spec})).await.unwrap();
    h.send(&id, &[r#"{"tool": "app__write", "input": {}}"#]).await;
    let e = h.until(&id, |k| matches!(k, EventKind::ToolRequested { client_side: true, .. })).await;
    h.write("a", "client\n");
    let call = e.last().unwrap().call_id.clone().unwrap();
    h.call("tool/result", json!({"session_id": id, "call_id": call, "output": "ok"})).await.unwrap();
    let e = h.until(&id, |k| matches!(k, EventKind::TurnFinished { .. })).await;
    let r = h.rewind(&id, &checkpoints(&e)[0].0, json!({})).await;
    assert_eq!((conflicts(&r), h.read("a").unwrap().as_str()), (vec![], "old\n"));
}

#[tokio::test]
async fn scratch_files_are_in_no_checkpoint() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    let id = h.create(json!({})).await;
    let note = h.root.join("scratch").join(&id).join("x.md").display().to_string();
    let e = h.turn(&id, &[&edit(&note, None, "note")]).await;
    assert_eq!(outputs(&e)[0].0, ToolOutcome::Ok, "{e:?}");
    assert!(checkpoints(&e).is_empty());
}

/// How much time checkpoints add to a command. Run it on a folder of your own:
/// `STEWPOT_MEASURE=<folder> cargo test --release -p stewpot-core --test rewind measure -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn measure_a_folder() {
    let ws = std::env::var("STEWPOT_MEASURE").expect("STEWPOT_MEASURE names a folder");
    // Different ones, because a model that repeats itself is stopped.
    let commands: Vec<String> = (0..21).map(|i| format!("sh touch .measured{i}; rm .measured{i}")).collect();
    let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
    for checkpoints in [false, true, true] {
        let t = tempfile::tempdir().unwrap();
        let mut h = at(t.path());
        // The second time with checkpoints is another session of the same engine.
        for round in 0..if checkpoints { 2 } else { 1 } {
            let flags = json!([{"name": "checkpoints", "enabled": checkpoints, "source": "session"}]);
            let id = h.create(json!({"workspace": ws, "flags": flags})).await;
            h.send(&id, &commands).await;
            let mut times = vec![];
            for _ in &commands {
                let started = std::time::Instant::now();
                let e = h.until(&id, |k| matches!(k, EventKind::ToolFinished { .. })).await;
                assert_eq!(outputs(&e)[0].0, ToolOutcome::Ok);
                times.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            h.until(&id, |k| matches!(k, EventKind::TurnFinished { .. })).await;
            let first = times.remove(0);
            times.sort_by(f64::total_cmp);
            println!("checkpoints {checkpoints}, session {round}: first {first:.0} ms, then {:.1} ms (middle of 20), slowest {:.1} ms", times[10], times[19]);
        }
        let mut files = (0, 0);
        let mut dirs = vec![h.root.join("data/snapshots")];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let m = e.metadata().unwrap();
                if m.is_dir() { dirs.push(e.path()) } else { files = (files.0 + 1, files.1 + m.len()) }
            }
        }
        println!("  copies: {} files, {:.1} MB", files.0, files.1 as f64 / 1e6);
    }
}
