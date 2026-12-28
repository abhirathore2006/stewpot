//! What the tests of the Rust SDK share: a real `stewpot`, and calls of its functions by their names.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use stewpot::{Client, Error, Session, SpawnOptions};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};

pub mod calls;

pub const BINARY: &str = env!("CARGO_BIN_EXE_stewpot");

/// What a call gave: its result as JSON, or a session to go on with.
#[allow(clippy::large_enum_variant)] // A few at a time, in tests.
pub enum Got {
    Value(Value),
    Session(Session),
}

pub type Out = Result<Got, Error>;

pub fn give<T: Serialize>(r: Result<T, Error>) -> Out {
    Ok(Got::Value(serde_json::to_value(r?)?))
}

/// The only parameter of a function, which a scenario gives alone or by its name.
pub fn one<T: DeserializeOwned>(params: &Value, name: &str) -> Result<T, Error> {
    let v = if params.is_object() { &params[name] } else { params };
    Ok(serde_json::from_value(v.clone())?)
}

/// The parameters of a function. One given alone is the one that is needed.
pub fn whole<T: DeserializeOwned>(params: Value, needed: &str) -> Result<T, Error> {
    let v = match params {
        Value::Null => json!({}),
        Value::String(_) => json!({needed: params}),
        v => v,
    };
    Ok(serde_json::from_value(v)?)
}

/// The functions that are written by hand.
pub async fn by_hand(client: &Client, session: Option<&Session>, name: &str, params: Value) -> Out {
    let sessions = client.sessions();
    match (session, name) {
        (None, "sessions.create") => sessions.create(whole(params, "workspace")?).await.map(Got::Session),
        (None, "sessions.resume") => sessions.resume(whole(params, "session_id")?).await.map(Got::Session),
        (None, "sessions.fork") => sessions.fork(whole(params, "session_id")?).await.map(Got::Session),
        (Some(s), "fork") => {
            let mut params = params;
            params["session_id"] = json!(s.id());
            s.fork(whole(params, "session_id")?).await.map(Got::Session)
        }
        (Some(s), "send") => give(s.send(one::<String>(&params, "text")?, None).await),
        (Some(s), "steer") => give(s.steer(one::<String>(&params, "text")?).await),
        (Some(s), "interrupt") => give(s.interrupt().await),
        (Some(s), "set_mode") => give(s.set_mode(one(&params, "mode")?).await),
        (Some(s), "set_model") => give(s.set_model(one::<String>(&params, "model")?).await),
        (Some(s), "close") => give(s.close().await),
        (Some(s), "delete") => give(s.delete().await),
        _ => panic!("there is no function {name}"),
    }
}

/// The options for folders, so that nothing is written outside `dir`.
pub fn folders(dir: &Path) -> Vec<String> {
    ["scratch", "copies"].iter().flat_map(|f| [format!("--{f}-dir"), dir.join(f).display().to_string()]).collect()
}

pub fn script(dir: &Path, steps: &Value) -> PathBuf {
    let p = dir.join("model.json");
    std::fs::write(&p, json!({"steps": steps}).to_string()).unwrap();
    p
}

/// A core of its own, over stdio.
pub async fn spawn(dir: &Path, steps: &Value) -> Client {
    let opts = SpawnOptions { binary: Some(BINARY.into()), args: folders(dir), fake_model: Some(script(dir, steps)), data_dir: Some(dir.join("data")), ..Default::default() };
    Client::spawn(opts).await.unwrap()
}

/// Passes bytes on, until it is told to cut the connection or to lose what the service says.
#[derive(Clone, Default)]
pub struct Relay {
    pub port: u16,
    pub deaf: Arc<AtomicBool>,
    pub refuse: Arc<AtomicBool>,
    open: Arc<Mutex<Vec<tokio::task::AbortHandle>>>,
}

impl Relay {
    async fn start(target: u16) -> Relay {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let r = Relay { port: l.local_addr().unwrap().port(), ..Default::default() };
        let me = r.clone();
        tokio::spawn(async move {
            while let Ok((c, _)) = l.accept().await {
                if me.refuse.load(Ordering::SeqCst) {
                    continue;
                }
                let task = tokio::spawn(me.clone().pass(c, target)).abort_handle();
                me.open.lock().unwrap().push(task);
            }
        });
        r
    }

    async fn pass(self, mut c: TcpStream, target: u16) {
        let mut s = TcpStream::connect(("127.0.0.1", target)).await.unwrap();
        let (mut up, mut down) = ([0; 8192], [0; 8192]);
        loop {
            tokio::select! {
                n = c.read(&mut up) => {
                    let Ok(n @ 1..) = n else { return };
                    // The service only answers to its own address.
                    let head = String::from_utf8_lossy(&up[..n]).into_owned();
                    let line = format!("127.0.0.1:{}", self.port);
                    let sent = if head.starts_with("GET ") && head.contains(&line) { s.write_all(head.replace(&line, &format!("127.0.0.1:{target}")).as_bytes()).await } else { s.write_all(&up[..n]).await };
                    if sent.is_err() {
                        return;
                    }
                }
                n = s.read(&mut down) => {
                    let Ok(n @ 1..) = n else { return };
                    if !self.deaf.load(Ordering::SeqCst) && c.write_all(&down[..n]).await.is_err() {
                        return;
                    }
                }
            }
        }
    }

    pub fn cut(&self) {
        self.open.lock().unwrap().drain(..).for_each(|t| t.abort());
    }
}

/// A service with a relay before it.
/// Where a folder really is, written as Stewpot writes it, also on Windows.
pub fn real(p: &Path) -> PathBuf {
    let p = p.canonicalize().unwrap();
    p.to_str().and_then(|s| s.strip_prefix(r"\\?\")).map(PathBuf::from).unwrap_or(p)
}

pub struct Pot {
    pub dir: tempfile::TempDir,
    pub port: u16,
    pub token: String,
    pub relay: Relay,
    options: Vec<String>,
    child: Child,
}

impl Pot {
    pub async fn start(steps: &Value, options: &[&str]) -> Pot {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("ws")).unwrap();
        let port = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        let options: Vec<String> = options.iter().map(|o| o.to_string()).collect();
        let child = serve(dir.path(), port, steps, &options).await;
        let relay = Relay::start(port).await;
        let mut pot = Pot { dir, port, token: String::new(), relay, options, child };
        let said = pot.run(&["token", "issue", "--preset", "admin"]).await;
        pot.token = said.split_whitespace().find(|w| w.len() >= 30).unwrap().to_string();
        pot
    }

    pub fn ws(&self) -> PathBuf {
        real(self.dir.path()).join("ws")
    }

    pub fn url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.relay.port)
    }

    pub async fn run(&self, args: &[&str]) -> String {
        let o = Command::new(BINARY).args(args).args(base(self.dir.path())).output().await.unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    }

    /// Kill the service, and start it with another script.
    pub async fn restart(&mut self, steps: &Value) {
        self.child.kill().await.unwrap();
        self.child = serve(self.dir.path(), self.port, steps, &self.options).await;
    }
}

fn base(dir: &Path) -> Vec<String> {
    [vec!["--data-dir".to_string(), dir.join("data").display().to_string()], folders(dir)].concat()
}

async fn serve(dir: &Path, port: u16, steps: &Value, options: &[String]) -> Child {
    let mut child = Command::new(BINARY)
        .args(["service", "--ws", &format!("127.0.0.1:{port}"), "--fake-model"])
        .arg(script(dir, steps))
        .args(options)
        .args(base(dir))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let up = async {
        while let Some(l) = lines.next_line().await.unwrap() {
            if l.contains("service running") {
                return;
            }
        }
        panic!("the service did not start");
    };
    tokio::time::timeout(Duration::from_secs(20), up).await.expect("the service did not start in time");
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    child
}

pub async fn until(cond: impl Fn() -> bool) {
    for _ in 0..1000 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("it did not happen in time");
}
