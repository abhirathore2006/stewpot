//! Commits that a person makes from a review (REV-6 to REV-8). In folders of their own, with nothing of
//! the user's Git settings, and never with a server.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry};
use stewpot_core::{ClientCtx, CommitDone, CommitParams, CommitPreview, Engine, EngineConfig};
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
        let events = self.until(id, |k| matches!(k, EventKind::TurnFinished { .. })).await;
        for e in &events {
            if let EventKind::ToolFinished { outcome, output, .. } = &e.kind {
                assert_eq!(*outcome, ToolOutcome::Ok, "{output}");
            }
        }
        events
    }

    fn write(&self, p: &str, text: &str) {
        let p = self.ws.join(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// Git as the user runs it, here with settings of the test only.
    fn try_git(&self, args: &[&str]) -> (bool, String) {
        let mut c = std::process::Command::new("git");
        for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("GIT_")) {
            c.env_remove(k);
        }
        let o = c.args(args).current_dir(&self.ws).env("HOME", self.root.join("home")).env("GIT_CONFIG_NOSYSTEM", "1").env_remove("XDG_CONFIG_HOME").output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    }

    fn git(&self, args: &[&str]) -> String {
        let (ok, said) = self.try_git(args);
        assert!(ok, "{args:?}: {said}");
        said
    }

    /// A repository with these files in its first commit.
    fn repo(&self, files: &[(&str, &str)]) {
        std::fs::write(self.root.join("home/.gitconfig"), "[user]\n\tname = Ada\n\temail = ada@example.org\n").unwrap();
        self.git(&["init", "-q", "-b", "work"]);
        for (p, c) in files {
            self.write(p, c);
        }
        if !files.is_empty() {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-qm", "first"]);
        }
    }

    async fn look(&self, id: &str, files: &[&str]) -> Result<CommitPreview, RpcError> {
        self.look_as(self.client.clone(), id, files).await
    }

    async fn look_as(&self, client: ClientCtx, id: &str, files: &[&str]) -> Result<CommitPreview, RpcError> {
        let (engine, p) = (self.engine.clone(), CommitParams { session_id: SessionId(id.into()), files: files.iter().map(|f| f.to_string()).collect(), ..Default::default() });
        tokio::task::spawn_blocking(move || engine.commit_preview(&client, &p)).await.unwrap()
    }

    async fn commit(&self, id: &str, files: &[&str], state: &str, message: &str, confirmed: bool) -> Result<CommitDone, RpcError> {
        let (engine, client) = (self.engine.clone(), self.client.clone());
        let p = CommitParams { session_id: SessionId(id.into()), files: files.iter().map(|f| f.to_string()).collect(), message: message.into(), state: state.into(), confirmed };
        tokio::task::spawn_blocking(move || engine.commit(&client, &p)).await.unwrap()
    }

    /// Look at these files and commit them.
    async fn take(&self, id: &str, files: &[&str], message: &str) -> CommitDone {
        let seen = self.look(id, files).await.unwrap();
        assert!(seen.left_out.is_empty() && seen.warnings.is_empty(), "{seen:#?}");
        self.commit(id, files, &seen.state, message, false).await.unwrap()
    }
}

fn why<'a>(p: &'a CommitPreview, path: &str) -> &'a str {
    p.left_out.iter().find(|l| l.path == path).map_or_else(|| panic!("{path}: {p:#?}"), |l| l.why.as_str())
}

#[tokio::test]
async fn only_the_picked_files_and_nothing_else_moves() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.repo(&[("a", "1\n"), ("b", "1\n"), ("gone", "1\n"), ("mine", "1\n"), ("run", "1\n"), ("dir/x", "1\n")]);
    let id = h.create(json!({})).await;
    h.turn(&id, &["sh echo 2 > a; echo 2 > b; rm gone; echo new > new; chmod +x run; ln -s a link; echo 2 > dir/x"]).await;
    // The user has something staged, and something not.
    h.write("mine", "2\n");
    h.git(&["add", "mine", "b"]);
    h.write("mine", "3\n");
    let files = ["a", "gone", "new", "run", "link", "dir/x"];
    let seen = h.look(&id, &files).await.unwrap();
    assert_eq!((seen.branch.as_str(), seen.author.as_str()), ("work", "Ada <ada@example.org>"));
    assert_eq!(seen.files.len(), 6, "{seen:#?}");
    assert!(seen.files[0].diff.ends_with("-1\n+2\n") && !seen.files[0].diff.contains("permissions"), "{seen:#?}");
    let before = h.git(&["rev-parse", "HEAD"]);
    let done = h.commit(&id, &files, &seen.state, "-m Take $(touch pwned)\n\n--amend `x`\n", false).await.unwrap();

    assert_eq!(h.git(&["rev-parse", "HEAD", "work"]), format!("{0}\n{0}\n", done.commit));
    assert_eq!(h.git(&["rev-parse", "HEAD^"]), before);
    assert_eq!(h.git(&["log", "-1", "--format=%an <%ae>, %cn%n%B"]).trim(), "Ada <ada@example.org>, Ada\n-m Take $(touch pwned)\n\n--amend `x`");
    assert_eq!(h.git(&["show", "--format=", "--name-status", "--no-renames"]), "M\ta\nM\tdir/x\nD\tgone\nA\tlink\nA\tnew\nM\trun\n");
    assert!(h.git(&["ls-tree", "HEAD", "run", "link"]).contains("120000") && h.git(&["ls-tree", "HEAD", "run"]).starts_with("100755"));
    // What was staged still is, as it was, and the rest is as it was.
    assert_eq!(h.git(&["status", "--porcelain"]), "M  b\nMM mine\n");
    assert_eq!(h.git(&["show", ":mine"]), "2\n");
    h.git(&["fsck", "--strict"]);
    assert!(h.git(&["reflog", "-1"]).contains("commit: -m Take"));
    let left: Vec<_> = std::fs::read_dir(h.root.join("scratch")).unwrap().flatten().map(|e| e.file_name()).filter(|n| n.to_string_lossy().starts_with("commit")).collect();
    assert_eq!(left, Vec::<std::ffi::OsString>::new());

    // The next one goes on from there, also when the branch is packed away.
    h.git(&["pack-refs", "--all"]);
    h.git(&["reset", "-q", "b"]);
    h.take(&id, &["b"], "second").await;
    assert_eq!(h.git(&["log", "--format=%s"]), "second\n-m Take $(touch pwned)\nfirst\n");
    let none = h.look(&id, &["a", "mine"]).await.unwrap();
    assert!(none.files.is_empty() && why(&none, "a").contains("last commit") && why(&none, "mine").contains("did not change"), "{none:#?}");
}

#[tokio::test]
async fn what_changed_since_it_was_shown_is_refused() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.repo(&[("a", "1\n"), ("b", "1\n")]);
    // Not committed before the session, so it is not the session's, but it would go in as well.
    h.write("a", "1\nbefore\n");
    let id = h.create(json!({})).await;
    h.turn(&id, &["sh echo agent >> a; echo agent >> b"]).await;
    let seen = h.look(&id, &["a"]).await.unwrap();
    assert!(seen.files[0].diff.ends_with(" 1\n+before\n+agent\n"), "{seen:#?}");
    let head = h.git(&["rev-parse", "HEAD"]);

    let refused = |r: Result<CommitDone, RpcError>, with: &str| {
        let e = r.unwrap_err();
        assert!(e.message.contains(with), "{e:?}");
    };
    h.write("a", "1\nbefore\nagent\nlater\n");
    refused(h.commit(&id, &["a"], &seen.state, "x", false).await, "changed since");
    h.write("a", "1\nbefore\nagent\n");
    refused(h.commit(&id, &["a", "b"], &seen.state, "x", false).await, "changed since");
    refused(h.commit(&id, &["a"], &seen.state, " \n", false).await, "needs a message");
    // Another Git command holds the index.
    std::fs::write(h.ws.join(".git/index.lock"), "").unwrap();
    refused(h.commit(&id, &["a"], &seen.state, "x", false).await, "another Git command");
    assert!(h.ws.join(".git/index.lock").exists(), "it is not ours");
    std::fs::remove_file(h.ws.join(".git/index.lock")).unwrap();
    // A version that the user staged would be lost.
    h.write("b", "1\nstaged\n");
    h.git(&["add", "b"]);
    h.write("b", "1\nagent\n");
    assert!(why(&h.look(&id, &["b"]).await.unwrap(), "b").contains("staged"));
    h.write(".git/MERGE_HEAD", &head);
    refused(h.commit(&id, &["a"], &seen.state, "x", false).await, "a merge");
    std::fs::remove_file(h.ws.join(".git/MERGE_HEAD")).unwrap();
    assert_eq!(h.git(&["rev-parse", "HEAD"]), head);
    // Somebody else commits.
    h.git(&["commit", "-qm", "theirs"]);
    refused(h.commit(&id, &["a"], &seen.state, "x", false).await, "changed since");
    // The agent is still at it.
    h.send(&id, &["sh while [ ! -e go ]; do sleep 0.05; done"]).await;
    h.until(&id, |k| matches!(k, EventKind::ToolRequested { .. })).await;
    assert!(h.look(&id, &["a"]).await.unwrap_err().message.contains("at work"));
    h.write("go", "");
    h.until(&id, |k| matches!(k, EventKind::TurnFinished { .. })).await;
    h.take(&id, &["a"], "now").await;
}

#[tokio::test]
async fn nothing_that_the_repository_names_runs() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.repo(&[("a", "1\n"), ("big.bin", "1\n")]);
    let id = h.create(json!({})).await;
    h.turn(&id, &["sh echo 2 > a; echo 2 > big.bin"]).await;
    // As an agent could have written it.
    let ran = h.root.join("ran");
    let trap = h.root.join("trap");
    std::fs::write(&trap, format!("#!/bin/sh\necho \"$0 $*\" >> '{}'\ncat\n", ran.display())).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&trap).status().unwrap();
    for hook in ["pre-commit", "prepare-commit-msg", "commit-msg", "post-commit", "reference-transaction", "post-index-change", "pre-auto-gc"] {
        std::fs::create_dir_all(h.ws.join(".git/hooks")).unwrap();
        std::fs::copy(&trap, h.ws.join(".git/hooks").join(hook)).unwrap();
    }
    let trap = trap.display().to_string();
    for (k, v) in [("core.fsmonitor", trap.as_str()), ("filter.x.clean", &trap), ("filter.x.process", &trap), ("commit.gpgsign", "true"), ("gpg.program", &trap), ("core.sshCommand", &trap), ("core.editor", &trap), ("core.pager", &trap), ("diff.external", &trap), ("credential.helper", &trap), ("alias.commit-tree", &format!("!{trap}"))] {
        h.git(&["config", k, v]);
    }
    h.write(".git/info/attributes", "*.bin filter=x\n");
    let _ = std::fs::remove_file(&ran);

    let seen = h.look(&id, &["a", "big.bin"]).await.unwrap();
    assert!(seen.files.len() == 1 && why(&seen, "big.bin").contains("runs none"), "{seen:#?}");
    let done = h.commit(&id, &["a", "big.bin"], &seen.state, "quiet", false).await.unwrap();
    assert!(!ran.exists(), "{}", std::fs::read_to_string(&ran).unwrap());
    assert_eq!(std::fs::read_to_string(h.ws.join(".git/refs/heads/work")).unwrap().trim(), done.commit);
    // The traps do work: Git itself falls into them.
    h.try_git(&["status"]);
    assert!(ran.exists());
}

#[tokio::test]
async fn names_are_never_options_or_patterns() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.repo(&[("a", "1\n"), ("b", "1\n")]);
    let id = h.create(json!({})).await;
    h.turn(&id, &["sh for f in ./--all ./-f ./'*' ./':(top)' ./'a b' ./'\"q\"' ./ü; do echo x > \"$f\"; done; printf x > \"$(printf 'l\\ni')\"; echo 2 > a; echo 2 > b"]).await;
    let odd = ["--all", "-f", "*", ":(top)", "a b", "\"q\"", "ü", "l\ni"];
    h.take(&id, &odd, "odd names").await;
    let said = h.git(&["show", "--format=", "--name-only", "-z"]);
    let mut got: Vec<&str> = said.split('\0').filter(|n| !n.is_empty()).collect();
    let mut want = odd.to_vec();
    got.sort();
    want.sort();
    assert_eq!(got, want);
    assert_eq!(h.git(&["status", "--porcelain"]), " M a\n M b\n");
}

#[tokio::test]
async fn a_key_needs_a_clear_yes() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.repo(&[("a", "1\n")]);
    let id = h.create(json!({})).await;
    h.turn(&id, &["sh echo 2 > a"]).await;
    let key = format!("ghp_{}", "a1B2".repeat(9));
    h.write("a", &format!("TOKEN={key}\n"));
    let seen = h.look(&id, &["a"]).await.unwrap();
    assert!(seen.warnings.len() == 1 && seen.warnings[0].starts_with("a holds") && !format!("{seen:?}").contains(&key), "{seen:#?}");
    let e = h.commit(&id, &["a"], &seen.state, "x", false).await.unwrap_err();
    assert!(e.message.contains("clear yes"), "{e:?}");
    assert_eq!(h.git(&["log", "--format=%s"]), "first\n");
    h.commit(&id, &["a"], &seen.state, "x", true).await.unwrap();
    // In the message as well.
    h.write("a", "3\n");
    let seen = h.look(&id, &["a"]).await.unwrap();
    assert!(seen.warnings.is_empty());
    assert!(h.commit(&id, &["a"], &seen.state, &format!("use {key}"), false).await.unwrap_err().message.contains("The message"));
}

#[tokio::test]
async fn only_a_person_for_all_sessions_can_commit() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.repo(&[("a", "1\n")]);
    let id = h.create(json!({})).await;
    h.turn(&id, &["sh echo 2 > a"]).await;
    let with = |f: &dyn Fn(&mut ClientCtx)| {
        let mut c = h.client.clone();
        f(&mut c);
        c
    };
    for c in [with(&|c| c.scopes.retain(|s| *s != Scope::AnswerApprovals)), with(&|c| c.sessions = Some(vec![SessionId(id.clone())])), with(&|c| c.agent = Some("helper".into()))] {
        assert_eq!(h.look_as(c.clone(), &id, &["a"]).await.unwrap_err().data.code, ErrorCode::Forbidden);
        let (engine, p) = (h.engine.clone(), CommitParams { session_id: SessionId(id.clone()), files: vec!["a".into()], message: "x".into(), ..Default::default() });
        assert_eq!(tokio::task::spawn_blocking(move || engine.commit(&c, &p)).await.unwrap().unwrap_err().data.code, ErrorCode::Forbidden);
    }
    assert!(h.look_as(with(&|c| c.owner = "somebody".into()), &id, &["a"]).await.is_err());
    // There is no method that a token, an agent or a program could call.
    assert!(!METHODS.iter().any(|m| m.name.contains("commit") || m.name.contains("push") || m.name.contains("pull_request")));
}

#[tokio::test]
async fn first_commits_working_trees_and_copies() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.repo(&[]);
    let id = h.create(json!({})).await;
    h.turn(&id, &["sh echo 1 > a; mkdir d; echo 1 > d/b"]).await;
    h.take(&id, &["a", "d/b"], "the first").await;
    assert_eq!(h.git(&["status", "--porcelain"]), "");
    assert_eq!(h.git(&["log", "--format=%s %P"]), "the first \n");

    // A working tree beside the main one has its own index and branch.
    h.git(&["worktree", "add", "-q", "-b", "feature/x", "../tree"]);
    let main = std::mem::replace(&mut h.ws, h.root.join("tree"));
    let id = h.create(json!({})).await;
    h.turn(&id, &["sh echo 2 > a"]).await;
    let done = h.take(&id, &["a"], "in the tree").await;
    assert_eq!((done.branch.as_str(), h.git(&["status", "--porcelain"]).as_str()), ("feature/x", ""));
    h.ws = main;
    assert_eq!(h.git(&["log", "-1", "--format=%s"]), "the first\n");

    // Work in a copy is brought back first.
    let id = h.create(json!({"own_copy": true})).await;
    h.turn(&id, &["sh echo 3 > a"]).await;
    assert!(h.look(&id, &["a"]).await.unwrap_err().message.contains("own copy"));

    // A folder that only says it belongs to a repository.
    std::fs::rename(h.ws.join(".git"), h.root.join("elsewhere")).unwrap();
    h.write(".git", &format!("gitdir: {}\n", h.root.join("elsewhere").display()));
    let id = h.create(json!({})).await;
    h.turn(&id, &["sh echo 4 > a"]).await;
    assert!(h.look(&id, &["a"]).await.unwrap_err().message.contains("not the top of a Git repository"));
}
