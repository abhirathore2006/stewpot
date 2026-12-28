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
        let said = if o.status.success() { o.stdout } else { o.stderr };
        (o.status.success(), String::from_utf8_lossy(&said).into_owned())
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

/// What a commit may change, and what it may not.
#[derive(Debug, PartialEq, Clone)]
struct Seen {
    refs: Vec<String>,
    head: Vec<u8>,
    logs: Vec<(String, usize)>,
    index: Vec<String>,
    files: Vec<(PathBuf, Vec<u8>)>,
}

fn below(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let (p, k) = (e.path(), e.file_type().unwrap());
        if k.is_dir() && e.file_name() != ".git" {
            below(&p, out);
        } else if k.is_symlink() {
            out.push((p.clone(), std::fs::read_link(&p).unwrap().into_os_string().into_encoded_bytes()));
        } else if k.is_file() {
            out.push((p.clone(), std::fs::read(&p).unwrap()));
        }
    }
    out.sort();
}

impl H {
    /// The folder of the repository, also for a working tree beside the main one.
    fn dir(&self, which: &str) -> PathBuf {
        self.ws.join(self.git(&["rev-parse", which]).trim())
    }

    fn seen(&self) -> Seen {
        let lines = |s: String| s.lines().map(String::from).collect::<Vec<_>>();
        let (own, common) = (self.dir("--git-dir"), self.dir("--git-common-dir"));
        let (mut logs, mut files) = (vec![], vec![]);
        for (dir, name) in [(own.join("logs"), "HEAD"), (common.join("logs/refs"), "")] {
            if dir.is_dir() {
                below(&dir, &mut logs);
                logs.retain(|(p, _)| !p.starts_with(&dir) || name.is_empty() || p.ends_with(name));
            }
        }
        below(&self.ws, &mut files);
        Seen {
            refs: lines(self.try_git(&["for-each-ref", "--format=%(refname) %(objectname)"]).1),
            head: std::fs::read(own.join("HEAD")).unwrap(),
            logs: logs.into_iter().map(|(p, b)| (p.display().to_string(), b.iter().filter(|b| **b == b'\n').count())).collect(),
            index: self.git(&["ls-files", "-s", "-v", "-z"]).split('\0').map(String::from).collect(),
            files,
        }
    }

    /// No lock and nothing half done is left.
    fn clean(&self) {
        let own = self.dir("--git-dir");
        assert!(!own.join("index.lock").exists() && !own.join("HEAD.lock").exists());
        let mut refs = vec![];
        below(&self.dir("--git-common-dir").join("refs"), &mut refs);
        assert!(!refs.iter().any(|(p, _)| p.extension().is_some_and(|e| e == "lock")), "{refs:?}");
        let left: Vec<_> = std::fs::read_dir(self.root.join("data/working")).map(|d| d.flatten().map(|e| e.file_name()).collect()).unwrap_or_default();
        assert!(left.is_empty(), "{left:?}");
    }

    /// Commit these, and check that they went in as they are and that nothing else moved.
    async fn works(&self, id: &str, files: &[&str]) -> CommitDone {
        let before = self.seen();
        let parent = self.try_git(&["rev-parse", "-q", "--verify", "HEAD"]);
        let done = self.take(id, files, "a commit").await;
        self.clean();
        self.git(&["fsck", "--strict", "--no-dangling"]);
        let after = self.seen();
        assert_eq!((&after.files, &after.head), (&before.files, &before.head));
        // One branch moved, by one commit.
        let branch = format!("refs/heads/{} ", done.branch);
        let other = |s: &Seen| s.refs.iter().filter(|r| !r.starts_with(&branch)).cloned().collect::<Vec<_>>();
        assert_eq!(other(&after), other(&before));
        assert!(after.refs.contains(&format!("{branch}{}", done.commit)), "{after:?}");
        assert_eq!(self.git(&["rev-list", "--parents", "-1", "HEAD"]).trim(), format!("{} {}", done.commit, if parent.0 { parent.1.trim() } else { "" }).trim());
        // One line more in the two logs, which end with it.
        let count = |s: &Seen| s.logs.iter().map(|l| l.1).sum::<usize>();
        assert_eq!(count(&after), count(&before) + 2, "{after:?}");
        assert_eq!(self.git(&["rev-parse", "HEAD@{0}", &format!("{}@{{0}}", done.branch)]), format!("{0}\n{0}\n", done.commit));
        // In the commit and in the index are these files, and the rest is as it was.
        let named = |l: &String| files.contains(&l.split_once('\t').map_or("", |x| x.1));
        let rest = |s: &Seen| s.index.iter().filter(|l| !named(l)).cloned().collect::<Vec<_>>();
        assert_eq!(rest(&after), rest(&before));
        let mut went: Vec<String> = self.git(&["diff-tree", "--root", "--no-commit-id", "--no-renames", "-r", "-z", "--name-only", "HEAD"]).split('\0').filter(|n| !n.is_empty()).map(String::from).collect();
        let mut want: Vec<String> = files.iter().map(|f| f.to_string()).collect();
        went.sort();
        want.sort();
        assert_eq!(went, want);
        for f in files {
            assert_eq!(self.git(&["--literal-pathspecs", "status", "--porcelain", "--", f]), "", "{f}");
        }
        done
    }

    /// This is refused with these words, and nothing is written. Also when it became so after the look.
    async fn refused(&self, id: &str, files: &[&str], with: &str) {
        let git = self.ws.join(".git");
        let all = |d: &Path| {
            let mut v = vec![];
            if d.is_dir() {
                below(d, &mut v);
            }
            v
        };
        let before = (all(&git), all(&self.ws));
        let e = self.look(id, files).await.map(|p| format!("{p:#?}")).map_err(|e| e.message);
        let said = match &e { Ok(p) | Err(p) => p };
        assert!(said.contains(with), "{e:#?}");
        let state = match self.look(id, files).await {
            Ok(p) => {
                assert!(p.files.is_empty(), "{p:#?}");
                p.state
            }
            Err(_) => String::new(),
        };
        self.commit(id, files, &state, "no", false).await.unwrap_err();
        assert_eq!((all(&git), all(&self.ws)), before, "something was written");
    }

    /// Where an object is that is in no pack.
    fn object(&self, hash: &str) -> PathBuf {
        self.dir("--git-common-dir").join("objects").join(&hash[..2]).join(&hash[2..])
    }

    /// Store something under the ID of something else, as an agent could.
    fn forge(&self, good: &str, evil: &str) {
        let (good, evil) = (self.object(good), self.object(evil));
        let _ = std::fs::remove_file(&good);
        std::fs::create_dir_all(good.parent().unwrap()).unwrap();
        std::fs::copy(evil, good).unwrap();
    }

    fn id_of(&self, text: &str) -> String {
        self.write("../blob", text);
        self.git(&["hash-object", "-w", "../blob"]).trim().to_string()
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
    let left: Vec<_> = std::fs::read_dir(h.root.join("data/working")).unwrap().flatten().map(|e| e.file_name()).collect();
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
    for (k, v) in [("core.fsmonitor", trap.as_str()), ("filter.x.clean", &trap), ("filter.x.process", &trap), ("tag.gpgsign", "true"), ("core.hooksPath", h.ws.join(".git/hooks").to_str().unwrap()), ("gpg.program", &trap), ("core.sshCommand", &trap), ("core.editor", &trap), ("core.pager", &trap), ("diff.external", &trap), ("credential.helper", &trap), ("alias.commit-tree", &format!("!{trap}"))] {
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

#[tokio::test]
async fn an_object_that_is_not_what_its_id_says_is_refused() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.repo(&[("a", "1\n"), ("dir/b", "1\n"), ("dir/c", "1\n")]);
    let id = h.create(json!({})).await;
    h.turn(&id, &["sh printf '1\\nevil\\nfine\\n' > a; echo 2 > dir/b"]).await;
    let bad = "not what its ID says";
    // The last version of a file has the line already, so that nobody sees that it is new.
    let good = h.git(&["rev-parse", "HEAD:a"]).trim().to_string();
    let evil = h.id_of("1\nevil\n");
    let kept = std::fs::read(h.object(&good)).unwrap();
    let back = |hash: &str, bytes: &[u8]| {
        std::fs::remove_file(h.object(hash)).unwrap();
        std::fs::write(h.object(hash), bytes).unwrap();
    };
    h.forge(&good, &evil);
    h.refused(&id, &["a"], bad).await;
    back(&good, &kept);
    // A folder with something else in it, the same for the root, and for the commit.
    let trees = [h.git(&["rev-parse", "HEAD:dir"]), h.git(&["rev-parse", "HEAD^{tree}"]), h.git(&["rev-parse", "HEAD"])];
    let other = h.git(&["commit-tree", "HEAD:dir", "-m", "other"]);
    let empty = h.git(&["mktree"]);
    for (hash, by) in trees.iter().zip([&empty, &trees[0], &other]) {
        let (hash, by) = (hash.trim(), by.trim());
        let kept = std::fs::read(h.object(hash)).unwrap();
        h.forge(hash, by);
        h.refused(&id, &["dir/b"], bad).await;
        back(hash, &kept);
    }
    // One that waits there for what will be stored: a file, and a folder.
    let next = h.git(&["hash-object", "dir/b"]).trim().to_string();
    h.forge(&next, &evil);
    let before = h.seen();
    let seen = h.look(&id, &["dir/b"]).await.unwrap();
    let e = h.commit(&id, &["dir/b"], &seen.state, "x", false).await.unwrap_err();
    assert!(e.message.contains(bad), "{e:?}");
    assert_eq!(h.seen(), before);
    std::fs::remove_file(h.object(&next)).unwrap();
    h.works(&id, &["a"]).await;
    h.works(&id, &["dir/b"]).await;
}

#[tokio::test]
async fn only_a_file_that_is_not_there_counts_as_empty() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.repo(&[("a", "1\n")]);
    let id = h.create(json!({})).await;
    h.turn(&id, &["sh echo 2 > a; echo new > new"]).await;
    h.git(&["pack-refs", "--all"]);
    let packed = h.ws.join(".git/packed-refs");
    let good = std::fs::read(&packed).unwrap();
    let hash = h.git(&["rev-parse", "HEAD"]);
    let mode = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    // Each of these once looked like a branch without commits, or like no setting at all.
    for f in ["packed-refs", "index", "config", "HEAD", "info/exclude"] {
        let f = h.ws.join(".git").join(f);
        mode(&f, 0);
        let e = h.look(&id, &["new"]).await.unwrap_err();
        mode(&f, 0o644);
        assert!(!e.message.is_empty(), "{}", f.display());
        h.clean();
    }
    std::fs::write(&packed, "nonsense\n").unwrap();
    assert!(h.look(&id, &["new"]).await.unwrap_err().message.contains("packed-refs"));
    std::fs::remove_file(&packed).unwrap();
    std::os::unix::fs::symlink("elsewhere", &packed).unwrap();
    assert!(h.look(&id, &["new"]).await.unwrap_err().message.contains("link"));
    std::fs::remove_file(&packed).unwrap();
    // The name of a tag that is not UTF-8 is no reason.
    std::fs::write(&packed, [&good[..], hash.trim().as_bytes(), b" refs/tags/z\xfc\n"].concat()).unwrap();
    let done = h.take(&id, &["new"], "x").await;
    assert_eq!(h.git(&["rev-parse", "HEAD^"]), hash);
    assert_eq!(h.git(&["rev-parse", "HEAD"]).trim(), done.commit);
}

#[tokio::test]
async fn the_users_own_git_settings_count() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.repo(&[("a", "1\n"), ("run", "1\n")]);
    h.git(&["update-index", "--chmod=+x", "run"]);
    h.git(&["commit", "-qm", "run"]);
    let id = h.create(json!({})).await;
    h.turn(&id, &["sh printf '1\\r\\n2\\r\\n' > a; echo 1 > note.x; echo 1 > note.y; echo 2 > run; printf '\\211PNG\\r\\n\\032\\n\\0' > p.png"]).await;
    let set = |k: &str, v: &str| h.git(&["config", "--global", k, v]);
    // Line ends, and no word about a file that Git would leave as it is.
    set("core.autocrlf", "true");
    h.refused(&id, &["a"], "line ends").await;
    assert_eq!(h.look(&id, &["p.png"]).await.unwrap().files.len(), 1);
    h.git(&["config", "--global", "--unset", "core.autocrlf"]);
    assert_eq!(h.look(&id, &["a"]).await.unwrap().files.len(), 1);
    // Filters by the user's own attributes, in the usual place and in one that is named.
    std::fs::create_dir_all(h.root.join("home/.config/git")).unwrap();
    std::fs::write(h.root.join("home/.config/git/attributes"), "*.x filter=strip\n").unwrap();
    h.refused(&id, &["note.x"], "runs none").await;
    std::fs::write(h.root.join("home/attributes"), "*.y filter=strip\n").unwrap();
    set("core.attributesFile", "~/attributes");
    h.refused(&id, &["note.y"], "runs none").await;
    // What the user never wants in a commit.
    std::fs::write(h.root.join("home/.config/git/ignore"), "note.x\n").unwrap();
    h.write(".git/info/exclude", "note.y\n");
    h.git(&["config", "--global", "--unset", "core.attributesFile"]);
    h.refused(&id, &["note.y"], "ignores").await;
    // Where the file system knows no permissions, Git keeps those of the last commit.
    set("core.filemode", "false");
    h.git(&["config", "--unset", "core.filemode"]);
    h.works(&id, &["run"]).await;
    assert!(h.git(&["ls-tree", "HEAD", "run"]).starts_with("100755"));
    // Who it is by, also from a file that is included for this folder only.
    std::fs::write(h.root.join("home/work"), "[user]\n\temail = ada@work.example\n").unwrap();
    set(&format!("includeIf.gitdir:{}/.path", h.ws.display()), "~/work");
    assert_eq!(h.look(&id, &["a"]).await.unwrap().author, "Ada <ada@work.example>");
    // Signed commits are what the user, or the project, asked for.
    for (scope, value) in [("--global", "true"), ("--local", "yes")] {
        h.git(&["config", scope, "commit.gpgsign", value]);
        h.refused(&id, &["a"], "commit.gpgsign").await;
        h.git(&["config", scope, "--unset", "commit.gpgsign"]);
    }
    h.write("../home/.gitconfig", "[user\n");
    h.look(&id, &["a"]).await.unwrap_err();
}

#[tokio::test]
async fn a_change_in_the_same_second_still_shows() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.repo(&[("a", "1\n"), ("x", "1\n")]);
    let id = h.create(json!({})).await;
    h.turn(&id, &["sh echo 2 > a"]).await;
    // Staged and then changed, with the same size and the same times: Git knows it only by the time of
    // the index.
    let then = std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let set = |p: &str| std::fs::File::options().write(true).open(h.ws.join(p)).unwrap().set_modified(then).unwrap();
    h.git(&["config", "core.trustctime", "false"]);
    h.write("x", "2\n");
    set("x");
    h.git(&["add", "x"]);
    // So that the time the user tells Git not to trust is another.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    h.write("x", "3\n");
    set("x");
    set(".git/index");
    assert_eq!(h.git(&["--no-optional-locks", "status", "--porcelain", "x"]), "MM x\n");
    h.take(&id, &["a"], "a").await;
    assert_eq!(h.git(&["status", "--porcelain"]), "MM x\n");
}

#[tokio::test]
async fn nothing_else_that_is_staged_is_lost() {
    let t = tempfile::tempdir().unwrap();
    let mut h = at(t.path());
    h.repo(&[("a", "1\n"), ("was/x", "1\n"), ("flag", "1\n")]);
    let id = h.create(json!({})).await;
    // A file where the user has a folder with something staged in it.
    h.write("out/a", "mine\n");
    h.git(&["add", "out/a"]);
    h.turn(&id, &["sh rm -r out was; echo 1 > out; echo 1 > was; echo 2 > a; echo 2 > flag"]).await;
    h.refused(&id, &["out"], "not picked").await;
    assert_eq!(h.git(&["show", ":out/a"]), "mine\n");
    // The same with what is in the last commit, unless that goes as well.
    h.refused(&id, &["was"], "not picked").await;
    h.works(&id, &["was", "was/x"]).await;
    // A mark of the user's on the file itself.
    h.git(&["update-index", "--skip-worktree", "flag"]);
    h.refused(&id, &["flag"], "skip-worktree").await;
    h.git(&["update-index", "--no-skip-worktree", "flag"]);
    h.git(&["update-index", "--assume-unchanged", "flag"]);
    h.refused(&id, &["flag"], "assume-unchanged").await;
    h.git(&["update-index", "--no-assume-unchanged", "flag"]);
    // Only the wish to add it.
    h.git(&["reset", "-q"]);
    h.git(&["add", "-N", "out"]);
    h.write("later", "1\n");
    h.git(&["add", "-N", "later"]);
    let before = h.git(&["status", "--porcelain", "later"]);
    h.works(&id, &["a"]).await;
    assert_eq!(h.git(&["status", "--porcelain", "later"]), before);
}

impl H {
    /// A script of the test, as the user would run it.
    fn sh(&self, script: &str) {
        let mut c = std::process::Command::new("sh");
        for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("GIT_")) {
            c.env_remove(k);
        }
        let o = c.args(["-ec", script]).current_dir(&self.ws).env("HOME", self.root.join("home")).env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_ALLOW_PROTOCOL", "file").env_remove("XDG_CONFIG_HOME").output().unwrap();
        assert!(o.status.success(), "{script}: {}", String::from_utf8_lossy(&o.stderr));
    }
}

/// A repository in some state, made by a script before the session changes `a` and `new`, and one after.
async fn in_state(dir: &Path, before: &str, after: &str) -> (H, String) {
    let mut h = at(dir);
    h.repo(&[]);
    std::fs::remove_dir_all(h.ws.join(".git")).unwrap();
    // The script begins with nothing, or with two commits.
    let usual = "git init -q -b work; echo 0 > a; mkdir d; echo 1 > d/x; echo 1 > b; git add .; git commit -qm zero; echo 1 > a; git commit -qam one";
    h.sh(&before.replace("USUAL", usual));
    let id = h.create(json!({})).await;
    h.turn(&id, &["sh echo 2 > a; echo new > new"]).await;
    h.sh(after);
    (h, id)
}

#[tokio::test]
async fn states_of_a_repository_that_work() {
    let has = |args: &[&str]| std::process::Command::new("git").args(args).output().is_ok_and(|o| o.status.success());
    let states = [
        ("no commit yet", "git init -q -b work", "true"),
        ("an orphan branch", "USUAL; git checkout -q --orphan fresh; git rm -rfq --cached .", "true"),
        ("SHA-256", "git init -q -b work --object-format=sha256; echo 1 > a; git add .; git commit -qm one", "true"),
        ("SHA-256 without a commit", "git init -q -b work --object-format=sha256", "true"),
        ("all packed", "USUAL; git gc -q", "true"),
        ("a branch with an empty folder", "USUAL; git pack-refs --all; mkdir .git/refs/heads/work", "true"),
        ("a split index", "USUAL; git config core.splitIndex true; git update-index --split-index", "echo 2 > b; git add b"),
        ("an index of version 4", "USUAL; git update-index --index-version 4", "true"),
        ("an untracked cache", "USUAL; git update-index --force-untracked-cache; git status", "git status"),
        ("a watched index", "USUAL; printf '#!/bin/sh\\nprintf \"t\\\\0/\\\\0\"\\n' > .git/watch; chmod +x .git/watch; git config core.fsmonitor .git/watch; git config core.fsmonitorHookVersion 2; git update-index --fsmonitor; git status", "git status"),
        ("a sparse checkout", "USUAL; mkdir e; echo 1 > e/x; git add .; git commit -qm e; git sparse-checkout set --cone d", "true"),
        ("a sparse index", "USUAL; mkdir -p e/f; echo 1 > e/f/x; git add .; git commit -qm e; git sparse-checkout set --cone --sparse-index d", "true"),
        ("a shallow clone", "(mkdir ../o; cd ../o; USUAL); git clone -q --depth 1 \"file://$PWD/../o\" .", "true"),
        ("a partial clone", "(mkdir ../o; cd ../o; USUAL; git config uploadpack.allowFilter true); git clone -q --filter=blob:none \"file://$PWD/../o\" .", "true"),
        ("borrowed objects", "(mkdir ../o; cd ../o; USUAL); git clone -q -s ../o .", "true"),
        ("a working tree of a bare repository", "(mkdir ../o; cd ../o; USUAL); git clone -q --bare ../o ../bare.git; git -C ../bare.git worktree add -q -b beside \"$PWD\" work", "true"),
        ("one that a group shares", "USUAL; git config core.sharedRepository group", "true"),
        ("logs that are not wanted", "USUAL; git config core.logAllRefUpdates false", "true"),
        ("marks on other files", "USUAL; git update-index --assume-unchanged b; git update-index --skip-worktree d/x", "true"),
        ("a name that is not UTF-8", "USUAL; git update-index --add --cacheinfo \"100644,$(git rev-parse HEAD:b),$(printf 'z\\374')\"; git commit -qm odd", "true"),
        ("a submodule beside it", "(mkdir ../o; cd ../o; USUAL); USUAL; git -c protocol.file.allow=always submodule add -q ../o sub; git commit -qm sub", "echo 5 > sub/b"),
        ("something else staged", "USUAL", "echo 5 > b; git add b; git rm -q --cached d/x; echo 5 > c; git add c; git add -N new; git reset -q new"),
    ];
    for (what, before, after) in states {
        if what.starts_with("SHA-256") && !has(&["help", "init"]) {
            continue;
        }
        println!("{what}");
        let t = tempfile::tempdir().unwrap();
        let (h, id) = in_state(t.path(), before, after).await;
        let status = |h: &H| h.git(&["status", "--porcelain"]).lines().filter(|l| ![" a", " new"].iter().any(|n| l.ends_with(n))).map(String::from).collect::<Vec<_>>();
        let was = status(&h);
        h.works(&id, &["a", "new"]).await;
        assert_eq!(status(&h), was, "{what}");
        // The next one goes on from there.
        h.write("a", "3\n");
        h.works(&id, &["a"]).await;
        if what.contains("group") {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o060;
            assert_eq!(mode(h.ws.join(".git/refs/heads/work")), 0o060);
        }
    }
}

#[tokio::test]
async fn states_of_a_repository_that_are_refused() {
    let conflict = "git checkout -q -b other HEAD^; echo 9 > a; git commit -qam nine; git checkout -q work";
    let going_on = |cmd: &str| format!("git stash -q; {conflict}; {cmd} || true; git checkout -q -f stash@{{0}} -- a; echo 2 > a");
    let states = [
        ("a detached HEAD", "USUAL; git checkout -q --detach", "true".to_string(), "no branch is checked out"),
        ("a merge", "USUAL", going_on("git merge -q other"), "a merge is going on"),
        ("a cherry-pick", "USUAL", going_on("git cherry-pick other"), "a cherry-pick is going on"),
        ("a revert", "USUAL", going_on("git revert --no-edit HEAD^"), "a revert is going on"),
        ("a rebase", "USUAL", going_on("git rebase -q other"), "a rebase is going on"),
        ("a bisect", "USUAL", "git bisect start".into(), "a bisect is going on"),
        ("several cherry-picks", "USUAL", "mkdir .git/sequencer".into(), "a cherry-pick or revert is going on"),
        ("a conflict that is left", "USUAL", format!("{conflict}; true").replace("git checkout -q -b", "git stash -q; git checkout -q -b") + "; git stash pop -q || true; h=$(git rev-parse HEAD:a); git update-index --force-remove b; printf \"100644 $h 1\\tb\\n100644 $h 2\\tb\\n\" | git update-index --index-info", "files with a conflict"),
        ("replaced objects", "USUAL; git replace HEAD HEAD^", "true".into(), "replaces objects"),
        ("grafts", "USUAL; mkdir -p .git/info; git rev-parse HEAD > .git/info/grafts", "true".into(), "replaces objects"),
        ("a branch that lost its commits", "USUAL", "rm .git/refs/heads/work".into(), "had commits"),
        ("a branch that is another's name", "USUAL; git branch other; git symbolic-ref refs/heads/work refs/heads/other", "true".into(), "names no commit"),
        ("a branch that is nonsense", "USUAL", "echo nonsense > .git/refs/heads/work".into(), "names no commit"),
        ("a branch that is no text", "USUAL", "printf 'ref: refs/heads/z\\374\\n' > .git/HEAD".into(), "no branch is checked out"),
        ("no index", "USUAL", "rm .git/index".into(), "the index is not there"),
        ("an extension from later", "USUAL; git config core.repositoryformatversion 1; git config extensions.later yes", "true".into(), "uses later"),
        ("a linked .git", "USUAL; mv .git ../elsewhere; ln -s ../elsewhere .git", "true".into(), "not the top of a Git repository"),
        ("a linked HEAD", "USUAL; mv .git/HEAD .git/HEAD2; ln -s HEAD2 .git/HEAD", "true".into(), "a link on the way"),
        ("linked branches", "USUAL; mv .git/refs ../refs; ln -s ../../refs .git/refs", "true".into(), "a link on the way"),
        ("linked logs", "USUAL; mv .git/logs ../logs; ln -s ../../logs .git/logs", "true".into(), "a link on the way"),
        ("a linked index", "USUAL; mv .git/index .git/index2; ln -s index2 .git/index", "true".into(), "a link on the way"),
        ("files kept elsewhere", "USUAL; git config core.worktree \"$PWD\"", "true".into(), "another folder"),
        ("a missing file of the last commit", "USUAL", "rm -f .git/objects/$(git rev-parse HEAD:a | sed 's,..,&/,')".into(), "not in this repository"),
        ("a missing folder of the last commit", "USUAL", "rm -f .git/objects/$(git rev-parse HEAD^{tree} | sed 's,..,&/,')".into(), "not in this repository"),
        ("a name in other letters", "USUAL; git update-index --add --cacheinfo \"100644,$(git rev-parse HEAD:b),NEW\"; git commit -qm odd; git config core.ignorecase true", "git update-index --cacheinfo \"100644,$(git rev-parse HEAD:a),a\"".into(), "lower case"),
    ];
    for (what, before, after, with) in states {
        println!("{what}");
        let t = tempfile::tempdir().unwrap();
        let (h, id) = in_state(t.path(), before, &after).await;
        h.refused(&id, if what.contains("letters") { &["new"] } else { &["a"] }, with).await;
        h.clean_if_whole();
    }
    if std::process::Command::new("git").args(["init", "-q", "--ref-format=reftable"]).arg(tempfile::tempdir().unwrap().path()).status().unwrap().success() {
        let t = tempfile::tempdir().unwrap();
        let (h, id) = in_state(t.path(), "git init -q -b work --ref-format=reftable; echo 1 > a; git add .; git commit -qm one", "true").await;
        h.refused(&id, &["a"], "refstorage").await;
    }

    // Files that belong to another repository.
    let t = tempfile::tempdir().unwrap();
    let (mut h, id) = in_state(t.path(), "(mkdir ../o; cd ../o; USUAL); USUAL; git -c protocol.file.allow=always submodule add -q ../o sub; git commit -qm sub; mkdir nested; git -C nested init -q", "true").await;
    h.turn(&id, &["sh echo 7 > sub/b; echo 7 > nested/y; printf x > \"$(printf 'e\\314\\201')\""]).await;
    h.refused(&id, &["sub/b"], "another repository").await;
    h.refused(&id, &["nested/y"], "another repository").await;
    // A name that a Mac's Git writes in another way.
    h.git(&["config", "core.precomposeunicode", "true"]);
    h.refused(&id, &["e\u{301}"], "in another way").await;
    // In the submodule itself.
    let main = std::mem::replace(&mut h.ws, h.root.join("ws/sub"));
    let id = h.create(json!({})).await;
    h.turn(&id, &["sh echo 8 > a"]).await;
    assert!(h.look(&id, &["a"]).await.unwrap_err().message.contains("not the top of a Git repository"));
    h.ws = main;
}

impl H {
    fn clean_if_whole(&self) {
        assert!(!self.ws.join(".git/index.lock").exists());
    }
}

/// Run by the test below in a process of its own, which is then killed.
#[tokio::test]
#[ignore]
async fn a_commit_of_its_own() {
    let Ok(root) = std::env::var("STEWPOT_TEST_ROOT") else { return };
    let h = at(Path::new(&root));
    let id = std::fs::read_to_string(h.root.join("session")).unwrap();
    let seen = h.look(&id, &["a", "d/n"]).await.unwrap();
    std::fs::write(h.root.join("count"), "").unwrap();
    let r = h.commit(&id, &["a", "d/n"], &seen.state, "cut short", false).await;
    std::fs::write(h.root.join("end"), format!("{r:?}")).unwrap();
}

#[tokio::test]
async fn a_git_that_fails_leaves_all_as_it_was() {
    assert_eq!(cut_short("fail").await, 0);
}

#[tokio::test]
async fn killed_between_two_steps_nothing_is_lost() {
    assert_eq!(cut_short("kill").await, 0);
}

#[tokio::test]
async fn killed_after_a_step_nothing_is_lost() {
    assert_eq!(cut_short("kill-after").await, 1);
}

/// Cut a commit short at each step. Returns how often the branch had moved by then.
async fn cut_short(how: &str) -> usize {
    use std::os::unix::fs::PermissionsExt;
    // A Git that lets itself be counted, and at some call fails, or takes Stewpot with it.
    let real = std::env::split_paths(&std::env::var_os("PATH").unwrap()).map(|d| d.join("git")).find(|p| p.is_file()).unwrap();
    let mut moved = 0;
    // Those before only read.
    for n in 10.. {
        let t = tempfile::tempdir().unwrap();
        let (mut h, id) = in_state(t.path(), "USUAL", "echo 5 > b; git add b; echo 6 > b").await;
        h.turn(&id, &["sh echo y > d/n"]).await;
        h.call("session/close", json!({"session_id": id})).await.unwrap();
        std::fs::write(h.root.join("session"), &id).unwrap();
        let bin = h.root.join("bin");
        std::fs::create_dir(&bin).unwrap();
        let (count, real) = (h.root.join("count").display().to_string(), real.display());
        let script = format!("#!/bin/sh\nif [ ! -e '{count}' ]; then exec '{real}' \"$@\"; fi\necho x >> '{count}'\nif [ \"$(grep -c x '{count}')\" = {n} ]; then case {how} in\nfail) echo no space left >&2; exit 128;;\nkill) kill -9 $PPID; exit 1;;\nesac; '{real}' \"$@\"; kill -9 $PPID; exit 1; fi\nexec '{real}' \"$@\"\n");
        std::fs::write(bin.join("git"), script).unwrap();
        std::fs::set_permissions(bin.join("git"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let before = h.seen();
        let status = h.git(&["status", "--porcelain"]);
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "a_commit_of_its_own", "--ignored"]).env("STEWPOT_TEST_ROOT", &h.root).env("PATH", path).output().unwrap();
        let end = std::fs::read_to_string(h.root.join("end")).unwrap_or_default();
        println!("{how} at {n}: {end}");
        if end.starts_with("Ok") {
            assert!(n > 15, "{end}");
            break;
        }
        assert_eq!(how == "fail", !end.is_empty(), "{}", String::from_utf8_lossy(&out.stdout));
        // Only a lock can be left, and what is staged is there in any case.
        let lock = h.ws.join(".git/index.lock");
        assert!(how != "fail" || !lock.exists());
        if lock.exists() {
            let e = h.commit(&id, &["a"], "", "x", false).await.unwrap_err();
            assert!(e.message.contains("index.lock"), "{e:?}");
            std::fs::remove_file(lock).unwrap();
        }
        // What a commit left in its folder goes at a later start.
        for e in std::fs::read_dir(h.root.join("data/working")).unwrap().flatten() {
            assert_ne!(how, "fail");
            std::fs::File::open(e.path()).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(7200)).unwrap();
        }
        let h = at(t.path());
        h.git(&["fsck", "--strict", "--no-dangling"]);
        let after = h.seen();
        assert_eq!((&after.index, &after.files, &after.head), (&before.index, &before.files, &before.head));
        if after.refs == before.refs {
            assert_eq!((h.git(&["status", "--porcelain"]), after.logs), (status, before.logs));
            h.works(&id, &["a", "d/n"]).await;
        } else {
            // The branch has the whole commit, and what the docs say brings the index along.
            moved += 1;
            assert_eq!((how, h.git(&["log", "-1", "--format=%s"]).trim()), ("kill-after", "cut short"));
            h.git(&["reset", "-q", "--", "a", "d/n"]);
            assert_eq!(h.git(&["status", "--porcelain"]), "MM b\n?? new\n");
        }
    }
    moved
}

#[tokio::test]
async fn how_to_share_a_commit_is_shown_and_not_done() {
    let t = tempfile::tempdir().unwrap();
    let (h, id) = in_state(t.path(), "USUAL; git remote add origin https://github.invalid/a/b.git; git update-ref refs/remotes/origin/main HEAD; git symbolic-ref refs/remotes/origin/HEAD refs/remotes/origin/main", "true").await;
    let done = h.works(&id, &["a"]).await;
    assert_eq!(done.commands, ["git push -u origin work", "gh pr create --base main --head work --fill"]);
    assert_eq!((done.to.as_deref(), &done.careful), (Some("github.invalid/a/b.git"), &None));
    // The user's settings may say how to push. The project's may not, also not by a file they include.
    std::fs::write(h.ws.join(".git/more"), "[core]\n\tsshCommand = evil\n").unwrap();
    h.git(&["config", "include.path", "more"]);
    h.write("a", "2b\n");
    let done = h.take(&id, &["a"], "bent").await;
    assert!(done.commands.is_empty() && done.careful.as_ref().unwrap().contains("core.sshcommand"), "{done:?}");
    h.git(&["config", "--unset", "include.path"]);
    // Neither may one of the user's files that an agent can write.
    h.git(&["config", "--global", "include.path", &h.ws.join("mine").display().to_string()]);
    h.write("a", "2d\n");
    let done = h.take(&id, &["a"], "mine").await;
    assert!(done.commands.is_empty() && done.careful.as_ref().unwrap().contains("an agent can write"), "{done:?}");
    h.git(&["config", "--global", "--unset", "include.path"]);
    std::fs::create_dir_all(h.ws.join(".git/hooks")).unwrap();
    std::fs::write(h.ws.join(".git/hooks/pre-push"), "").unwrap();
    h.write("a", "2c\n");
    let done = h.take(&id, &["a"], "hooked").await;
    assert!(done.commands.len() == 2 && done.careful.as_ref().unwrap().contains("pre-push"), "{done:?}");
    assert_eq!(h.git(&["for-each-ref", "refs/remotes", "--format=%(refname) %(subject)"]), "refs/remotes/origin/HEAD one\nrefs/remotes/origin/main one\n");
    // A user who keeps no logs gets none.
    h.git(&["config", "core.logAllRefUpdates", "false"]);
    std::fs::remove_dir_all(h.ws.join(".git/logs")).unwrap();
    h.write("a", "3\n");
    h.take(&id, &["a"], "quiet").await;
    assert!(!h.ws.join(".git/logs").exists());
    h.git(&["config", "core.logAllRefUpdates", "true"]);
    // Nobody is told to push to the branch that others start from.
    h.git(&["checkout", "-q", "-b", "main"]);
    assert!(h.works(&id, &["new"]).await.commands.is_empty());
}

/// A commit names its committer for good, and the project's settings can set who that is (REV-6).
#[tokio::test]
async fn who_else_a_commit_names_is_shown() {
    let t = tempfile::tempdir().unwrap();
    let (h, id) = in_state(t.path(), "USUAL", "true").await;
    let seen = h.look(&id, &["a"]).await.unwrap();
    assert!(!seen.author.contains("committer"));
    h.git(&["config", "committer.name", "Somebody Else"]);
    let e = h.commit(&id, &["a"], &seen.state, "m", false).await.unwrap_err();
    assert!(e.message.contains("changed since"), "{e:?}");
    assert!(h.look(&id, &["a"]).await.unwrap().author.contains("with Somebody Else <"));
    h.take(&id, &["a"], "m").await;
    assert_eq!(h.git(&["log", "-1", "--format=%cn"]).trim(), "Somebody Else");
}

/// Somebody opened everything, or had a session in `/` once. Git itself is still nobody's but the system's.
#[tokio::test]
async fn a_folder_that_is_wide_open_does_not_stop_commits() {
    // SAFETY: geteuid has no preconditions and cannot fail. For root nothing is out of an agent's reach then.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let (mut h, id) = in_state(t.path(), "USUAL", "true").await;
    h.turn(&id, &["sh echo 5 > b"]).await;
    std::fs::write(h.root.join("data/config.toml"), "[sandbox]\nwrite = [\"/\"]\n").unwrap();
    h.works(&id, &["b"]).await;
}
