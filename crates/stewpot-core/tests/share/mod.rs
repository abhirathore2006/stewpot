//! A project, a server of its own behind a stand-in `ssh`, and a stand-in `gh`. Nothing here leaves this
//! computer: both programs come first on the path that the engine gets, and no address is a real one.
#![allow(dead_code)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_core::provider::{DeltaSink, ModelProvider, ModelRequest, ModelResponse, ProviderError, ProviderRegistry};
use stewpot_core::*;
use stewpot_protocol::*;
use tokio::sync::mpsc;

/// Answers at once, but for a request with "wait" in it, which it never answers.
struct Says;

#[async_trait]
impl ModelProvider for Says {
    fn id(&self) -> &str {
        "fake"
    }
    async fn complete(&self, req: &ModelRequest, _: &DeltaSink) -> Result<ModelResponse, ProviderError> {
        if req.messages.iter().any(|m| m.text().contains("wait")) {
            std::future::pending::<()>().await;
        }
        Ok(ModelResponse { message: Message::assistant_text("done"), stop_reason: StopReason::EndTurn, usage: Usage::default(), model: req.model.clone() })
    }
}

/// Runs what Git asks for on the "server": a folder. Writes down how it was called.
pub const SSH: &str = r#"#!/bin/sh
{ for a in "$@"; do printf '%s\n' "$a"; done; echo "in $(pwd)"; env; echo; } >> "$HOME/ssh.log"
host=; last=
for a in "$@"; do host=$last; last=$a; done
command=${last%% *}; at=${last#*\'}; at=${at%\'}
[ -f "$HOME/before-ssh" ] && sh "$HOME/before-ssh" "$command"
cd "$HOME/../servers/${host#*@}" || exit 255
exec git "${command#git-}" "${at#/}"
"#;

/// Answers from files that are named after what is asked. Writes down how it was called.
const GH: &str = r#"#!/bin/sh
{ for a in "$@"; do printf '%s\n' "$a"; done; echo "in $(pwd)"; env; echo; } >> "$HOME/gh.log"
for a in "$@"; do [ "$a" = "--input" ] && cat > "$HOME/gh.body"; done
[ -f "$HOME/gh.exit" ] && { cat "$HOME/gh.says" >&2; exit "$(cat "$HOME/gh.exit")"; }
for a in "$@"; do case "$a" in repos/*) asked=$a;; esac; done
case "$*" in *"--method POST"*) f=opened;; *check-runs*) f=runs;; *status*) f=status;; *logs*) f=log;; *) f=pulls;; esac
echo "$asked" >> "$HOME/gh.asked"
cat "$HOME/gh.$f"
"#;

pub struct H {
    pub engine: Engine,
    pub client: ClientCtx,
    pub rx: mpsc::UnboundedReceiver<Notification>,
    pub ws: PathBuf,
    pub root: PathBuf,
}

pub fn script(at: &Path, text: &str) {
    std::fs::write(at, text).unwrap();
    std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A branch `work` with one commit more than the server's `main`, which has two.
pub fn at(root: &Path) -> H {
    let h = bare(root);
    h.sh("git init -q -b main .; echo 1 > a; mkdir d; echo 1 > d/x; git add .; git commit -qm zero; echo 2 > a; git commit -qam one
        git clone -q --bare . \"$SERVER\"; git remote add origin git@github.invalid:a/b.git
        git checkout -q -b work; echo 3 > a; git commit -qam 'Say three' -m 'As two is not enough.'");
    h.pulls(&json!([]));
    h
}

/// The same without a repository.
pub fn bare(root: &Path) -> H {
    let root = &std::fs::canonicalize(root).unwrap();
    let ws = root.join("ws");
    for d in ["ws", "home", "bin", "servers/git", "servers/github.invalid/a"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::write(root.join("home/.gitconfig"), "[user]\n\tname = Ada\n\temail = ada@example.org\n").unwrap();
    script(&root.join("bin/ssh"), SSH);
    script(&root.join("bin/gh"), GH);
    // Only these, so that no program is found that is signed in somewhere.
    std::fs::create_dir_all(root.join("tools")).unwrap();
    let usual: Vec<_> = std::env::split_paths(&std::env::var_os("PATH").unwrap()).collect();
    for t in ["git", "sh", "env", "cat", "touch", "true"] {
        let at = usual.iter().map(|d| d.join(t)).find(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)).unwrap_or_else(|| panic!("{t} is missing"));
        std::os::unix::fs::symlink(at, root.join("tools").join(t)).unwrap();
    }
    let mut cfg = EngineConfig::from_home();
    (cfg.data_dir, cfg.scratch_dir, cfg.home, cfg.copies_dir) = (root.join("data"), root.join("scratch"), root.join("home"), root.join("copies"));
    cfg.path = Some(std::env::join_paths([root.join("bin"), root.join("tools")]).unwrap());
    let mut reg = ProviderRegistry::new();
    reg.add(Arc::new(Says));
    reg.set_default("fake", "m1");
    cfg.providers = reg;
    let engine = Engine::new(cfg).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let client = ClientCtx { client_id: "c_test".into(), owner: "tester".into(), scopes: Scope::ALL.to_vec(), sessions: None, agent: None, capabilities: Default::default(), outbound: tx };
    H { engine, client, rx, ws, root: root.clone() }
}

impl H {
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.engine.handle(&self.client, method, params).await
    }

    pub async fn create(&self) -> String {
        self.create_with(json!({})).await
    }

    pub async fn create_with(&self, extra: Value) -> String {
        let mut p = json!({"workspace": self.ws.display().to_string(), "acknowledge_no_sandbox": true, "mode": "dangerous"});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        self.call("session/create", p).await.unwrap()["session_id"].as_str().unwrap().to_string()
    }

    pub fn home(&self, f: &str) -> PathBuf {
        self.root.join("home").join(f)
    }

    /// The bare repository on the server.
    pub fn server(&self) -> PathBuf {
        self.root.join("servers/github.invalid/a/b.git")
    }

    /// A script of the test, as the user would run it.
    pub fn sh(&self, script: &str) -> String {
        let mut c = std::process::Command::new("sh");
        for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("GIT_")) {
            c.env_remove(k);
        }
        let o = c.args(["-ec", script]).current_dir(&self.ws).env("HOME", self.root.join("home")).env("SERVER", self.server()).env("GIT_CONFIG_NOSYSTEM", "1").env_remove("XDG_CONFIG_HOME").output().unwrap();
        assert!(o.status.success(), "{script}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    /// What the server's branches name.
    pub fn branches(&self) -> String {
        self.sh("git -C \"$SERVER\" for-each-ref --format='%(refname:short) %(subject)'")
    }

    pub fn pulls(&self, v: &Value) {
        std::fs::write(self.home("gh.pulls"), v.to_string()).unwrap();
    }

    pub fn log(&self, f: &str) -> String {
        std::fs::read_to_string(self.home(f)).unwrap_or_default()
    }

    pub fn params(&self, id: &str) -> PushParams {
        PushParams { session_id: SessionId(id.into()), ..Default::default() }
    }

    pub async fn look(&self, p: &PushParams) -> Result<PushPreview, RpcError> {
        self.look_as(self.client.clone(), p).await
    }

    pub async fn look_as(&self, client: ClientCtx, p: &PushParams) -> Result<PushPreview, RpcError> {
        let (engine, p) = (self.engine.clone(), p.clone());
        tokio::task::spawn_blocking(move || engine.push_preview(&client, &p)).await.unwrap()
    }

    pub async fn push(&self, p: &PushParams) -> Result<PushDone, RpcError> {
        self.push_as(self.client.clone(), p).await
    }

    pub async fn push_as(&self, client: ClientCtx, p: &PushParams) -> Result<PushDone, RpcError> {
        let (engine, p) = (self.engine.clone(), p.clone());
        tokio::task::spawn_blocking(move || engine.push(&client, &p)).await.unwrap()
    }

    /// Look, and push that.
    pub async fn take(&self, p: &PushParams) -> PushDone {
        let state = self.look(p).await.unwrap().state;
        self.push(&PushParams { state, ..p.clone() }).await.unwrap()
    }

    pub async fn checks(&self, id: &str) -> Result<PullState, RpcError> {
        let (engine, client, id) = (self.engine.clone(), self.client.clone(), SessionId(id.into()));
        tokio::task::spawn_blocking(move || engine.pull_checks(&client, &id)).await.unwrap()
    }

    /// Neither a look nor a push does it, for this reason, and the server has what it had.
    pub async fn refused(&self, id: &str, with: &str) {
        let before = self.branches();
        for e in [self.look(&self.params(id)).await.map(|p| format!("{p:?}")), self.push(&self.params(id)).await.map(|p| format!("{p:?}"))] {
            let said = e.expect_err("not refused").message;
            assert!(said.contains(with), "{with}: {said}");
        }
        assert_eq!(self.branches(), before);
        let left: Vec<_> = std::fs::read_dir(self.root.join("scratch")).unwrap().flatten().map(|e| e.file_name()).filter(|n| n.to_string_lossy().starts_with("commit")).collect();
        assert!(left.is_empty(), "{left:?}");
    }

    pub fn events(&self, id: &str) -> Vec<Event> {
        self.engine.events_with_subagents(&self.client, &SessionId(id.into())).unwrap()
    }
}

/// A pull request as GitHub describes it.
pub fn pull(commit: &str, state: &str) -> Value {
    json!({"number": 7, "title": "Say\u{202e} three", "state": state, "draft": false, "merged_at": null, "html_url": "https://github.invalid/a/b/pull/7",
        "head": {"ref": "work", "sha": commit, "repo": {"full_name": "a/b"}}, "base": {"ref": "main"}})
}
