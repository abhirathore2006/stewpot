//! stdio transport: the server is a child process speaking newline-delimited
//! JSON-RPC on stdin/stdout. Its environment is built from an allowlist plus the
//! spec's `env`, never inherited whole (SEC-3).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, watch};
use tokio_util::codec::{FramedRead, LinesCodec, LinesCodecError};

use stewpot_core::confine::ServerRun;
#[cfg(unix)]
use stewpot_core::limits::{end_all, ended, watch_calls};
use stewpot_core::limits::{kill_group, Calls, on_lasting_thread, Over};
use stewpot_core::sandbox::CommandSpec;
use stewpot_protocol::McpServerSpec;

use super::progress::Told;
use super::{CloseReason, Transport};
use crate::error::McpError;
use crate::jsonrpc::{self, Incoming, MAX_MESSAGE_BYTES};

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;
type Stdin = Arc<tokio::sync::Mutex<Option<ChildStdin>>>;

const STDERR_TAIL_LINES: usize = 20;
/// Answers to requests of the server that wait to be written.
const MAX_REPLIES: usize = 64;

/// A server running as a child process.
pub(crate) struct StdioTransport {
    stdin: Stdin,
    pending: Pending,
    closed_tx: Arc<watch::Sender<Option<CloseReason>>>,
    child: Arc<tokio::sync::Mutex<Option<Child>>>,
    pid: Option<u32>,
    shutting_down: Arc<AtomicBool>,
    told: Told,
    calls: Arc<Calls>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Removes a pending entry when the request future finishes or is dropped.
struct PendingGuard {
    pending: Pending,
    id: u64,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        lock(&self.pending).remove(&self.id);
    }
}

async fn write_line(stdin: &Stdin, msg: &Value) -> Result<(), McpError> {
    let mut line = serde_json::to_vec(msg).map_err(|e| McpError::Protocol(e.to_string()))?;
    line.push(b'\n');
    let mut guard = stdin.lock().await;
    let w = guard.as_mut().ok_or_else(|| McpError::Closed("stdin is closed".into()))?;
    w.write_all(&line).await.map_err(|e| McpError::Closed(format!("write to server failed: {e}")))?;
    w.flush().await.map_err(|e| McpError::Closed(format!("write to server failed: {e}")))
}

impl StdioTransport {
    /// Start `command`, the one of `spec`, with exactly `env` as its environment, as `run` says.
    pub(crate) fn spawn(spec: &McpServerSpec, command: &str, env: BTreeMap<String, String>, run: &ServerRun) -> Result<Self, McpError> {
        let mut start = CommandSpec {
            program: command.into(),
            args: spec.args.clone(),
            cwd: spec.cwd.clone().unwrap_or_default().into(),
            env,
            stdin: None,
            after_kill: None,
        };
        if let Some(seal) = &run.seal {
            seal.check().map_err(McpError::Spawn)?;
        }
        if let Some(sandbox) = run.sandbox.clone() {
            let own = spec.env.clone();
            start = on_lasting_thread(move || sandbox.wrap(start, &own)).map_err(McpError::Spawn)?.map_err(|e| McpError::Spawn(format!("{command}: {e}")))?;
        }
        let mut cmd = Command::new(&start.program);
        cmd.args(&start.args)
            .env_clear()
            .envs(&start.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if !start.cwd.as_os_str().is_empty() {
            cmd.current_dir(&start.cwd);
        }
        #[cfg(unix)]
        stewpot_core::sandbox::own_session(cmd.as_std_mut());
        let mut child = on_lasting_thread(move || cmd.spawn()).map_err(McpError::Spawn)?.map_err(|e| McpError::Spawn(format!("{command}: {e}")))?;
        let pid = child.id();
        let stdin = child.stdin.take().ok_or_else(|| McpError::Spawn("no stdin pipe".into()))?;
        let stdout = child.stdout.take().ok_or_else(|| McpError::Spawn("no stdout pipe".into()))?;
        let stderr = child.stderr.take();

        let stdin: Stdin = Arc::new(tokio::sync::Mutex::new(Some(stdin)));
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let (closed_tx, _) = watch::channel(None);
        let closed_tx = Arc::new(closed_tx);
        let child = Arc::new(tokio::sync::Mutex::new(Some(child)));
        let shutting_down = Arc::new(AtomicBool::new(false));
        let told = Told::default();
        let calls: Arc<Calls> = Arc::default();
        let tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        // Set before the server is ended, as its end may be noticed first.
        let over: Arc<OnceLock<Over>> = Arc::default();

        // Its end is noticed also when something it started keeps the pipe open, and that something
        // then ends too. So does a server that uses too much.
        #[cfg(unix)]
        if let Some(pid) = pid {
            let (over, limits, mut done) = (over.clone(), run.limits.clone(), closed_tx.subscribe());
            let calls = calls.clone();
            let note = stewpot_core::left_over::note(Some(pid));
            tokio::spawn(async move {
                let _note = note;
                let gone = async {
                    while !ended(pid) {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                };
                tokio::select! {
                    _ = gone => kill_group(pid),
                    _ = watch_calls(pid, &limits, calls, over) => {}
                    _ = done.wait_for(Option::is_some) => {}
                }
            });
        }

        // Ends when all of its error output was read.
        let said_all = stderr.map(|stderr| {
            let tail = tail.clone();
            let name = command.to_string();
            tokio::spawn(async move {
                let mut lines = FramedRead::new(stderr, LinesCodec::new_with_max_length(64 * 1024));
                while let Some(item) = lines.next().await {
                    match item {
                        Ok(line) => {
                            tracing::debug!(server = %name, "stderr: {}", jsonrpc::truncate(&line, 500));
                            let mut t = lock(&tail);
                            if t.len() == STDERR_TAIL_LINES {
                                t.pop_front();
                            }
                            t.push_back(jsonrpc::truncate(&line, 500));
                        }
                        Err(LinesCodecError::MaxLineLengthExceeded) => continue,
                        Err(_) => break,
                    }
                }
            })
        });

        {
            let pending = pending.clone();
            let stdin = stdin.clone();
            let closed_tx = closed_tx.clone();
            let child = child.clone();
            let shutting_down = shutting_down.clone();
            let told = told.clone();
            let replies = Arc::new(tokio::sync::Semaphore::new(MAX_REPLIES));
            tokio::spawn(async move {
                let mut lines = FramedRead::new(stdout, LinesCodec::new_with_max_length(MAX_MESSAGE_BYTES));
                let mut io_error = None;
                while let Some(item) = lines.next().await {
                    let line = match item {
                        Ok(l) => l,
                        Err(LinesCodecError::MaxLineLengthExceeded) => {
                            tracing::warn!("MCP server sent a message over {MAX_MESSAGE_BYTES} bytes; dropped");
                            continue;
                        }
                        Err(LinesCodecError::Io(e)) => {
                            io_error = Some(e.to_string());
                            break;
                        }
                    };
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    let Ok(v) = serde_json::from_str::<Value>(line) else {
                        tracing::debug!("MCP server wrote a non-JSON line: {}", jsonrpc::truncate(line, 200));
                        continue;
                    };
                    for msg in jsonrpc::unbatch(v) {
                        match jsonrpc::classify(msg) {
                            Incoming::Response { id, body } => {
                                if let Some(tx) = lock(&pending).remove(&id) {
                                    let _ = tx.send(body);
                                }
                            }
                            Incoming::Request { id, method } => {
                                let reply = jsonrpc::reply_to_server_request(&id, &method);
                                // One that asks and does not read gets no more answers than this.
                                let Ok(place) = replies.clone().try_acquire_owned() else { continue };
                                let stdin = stdin.clone();
                                tokio::spawn(async move {
                                    let _place = place;
                                    let _ = write_line(&stdin, &reply).await;
                                });
                            }
                            Incoming::Notification { method, params } => told.notified(&method, &params),
                            Incoming::Unknown => tracing::debug!("MCP server sent an unrecognised message"),
                        }
                    }
                }
                let reason = if shutting_down.load(Ordering::SeqCst) {
                    CloseReason { intentional: true, message: "shut down".into() }
                } else {
                    let mut status = None;
                    #[cfg(unix)]
                    if let Some(pid) = pid {
                        for _ in 0..25 {
                            if ended(pid) {
                                kill_group(pid);
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    }
                    if let Some(c) = child.lock().await.as_mut() {
                        status = tokio::time::timeout(Duration::from_millis(500), c.wait()).await.ok().and_then(Result::ok);
                    }
                    let mut message = match (status, io_error) {
                        (Some(s), _) => format!("server exited ({s})"),
                        (None, Some(e)) => format!("reading from server failed: {e}"),
                        (None, None) => "server closed its output".into(),
                    };
                    // Its last words may still be in the pipe. Something it left behind can hold that open.
                    if let Some(said_all) = said_all {
                        let _ = tokio::time::timeout(Duration::from_secs(1), said_all).await;
                    }
                    let t = lock(&tail);
                    if !t.is_empty() {
                        // The last lines, and before them those that name an error: a stack may follow.
                        let said: Vec<&str> = t.iter().map(String::as_str).filter(|l| !l.trim().is_empty()).collect();
                        let end = said.len().saturating_sub(3);
                        let telling = said[..end].iter().filter(|l| l.to_ascii_lowercase().contains("error")).take(2);
                        let last: Vec<&str> = telling.chain(&said[end..]).copied().collect();
                        message.push_str("; stderr: ");
                        message.push_str(&last.join(" | "));
                    }
                    drop(t);
                    if let Some(over) = over.get() {
                        message = over.to_string();
                    }
                    CloseReason { intentional: false, message }
                };
                // Set the flag before draining, so a request registered after the drain sees it.
                closed_tx.send_if_modified(|c| {
                    if c.is_none() {
                        *c = Some(reason);
                        true
                    } else {
                        false
                    }
                });
                lock(&pending).clear();
            });
        }

        Ok(StdioTransport { stdin, pending, closed_tx, child, pid, shutting_down, told, calls })
    }

    fn close_message(&self) -> String {
        self.closed_tx.borrow().as_ref().map(|r| r.message.clone()).unwrap_or_else(|| "connection closed".into())
    }

    /// Write to the server. When it is gone, the reason is how it ended and what it said last, which
    /// are known a little later, and not that a pipe is broken.
    async fn write(&self, msg: &Value) -> Result<(), McpError> {
        let Err(e) = write_line(&self.stdin, msg).await else { return Ok(()) };
        let mut closed = self.closed_tx.subscribe();
        let known = matches!(tokio::time::timeout(Duration::from_secs(3), closed.wait_for(Option::is_some)).await, Ok(Ok(_)));
        Err(if known { McpError::Closed(self.close_message()) } else { e })
    }
}

#[async_trait]
impl Transport for StdioTransport {
    fn told(&self) -> &Told {
        &self.told
    }

    async fn request(&self, id: u64, msg: Value) -> Result<Value, McpError> {
        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(id, tx);
        let _guard = PendingGuard { pending: self.pending.clone(), id };
        // Not what only asks after work that goes on, which would begin its time anew.
        let asks = msg["method"].as_str().is_some_and(|m| m == "ping" || m.starts_with("tasks/"));
        let _call = (!asks).then(|| self.calls.begin());
        if self.closed_tx.borrow().is_some() {
            return Err(McpError::Closed(self.close_message()));
        }
        self.write(&msg).await?;
        rx.await.map_err(|_| McpError::Closed(self.close_message()))
    }

    async fn notify(&self, msg: Value) -> Result<(), McpError> {
        if self.closed_tx.borrow().is_some() {
            return Err(McpError::Closed(self.close_message()));
        }
        self.write(&msg).await
    }

    fn closed(&self) -> watch::Receiver<Option<CloseReason>> {
        self.closed_tx.subscribe()
    }

    async fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        // Closing stdin asks the server to exit (the stdio shutdown sequence).
        // One that does not read may have a writer wait for ever, who then keeps it until the server is gone.
        if let Ok(mut stdin) = tokio::time::timeout(Duration::from_secs(1), self.stdin.lock()).await {
            stdin.take();
        }
        if let Some(mut c) = self.child.lock().await.take() {
            #[cfg(unix)]
            if let Some(pid) = self.pid.filter(|_| c.id().is_some()) {
                let polite = tokio::time::Instant::now() + Duration::from_secs(2);
                while !ended(pid) && tokio::time::Instant::now() < polite {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                // Also what it started, which need not have noticed.
                let _ = tokio::task::spawn_blocking(move || end_all(pid)).await;
            }
            if tokio::time::timeout(Duration::from_secs(2), c.wait()).await.is_err() {
                let _ = c.kill().await;
            }
        }
        self.closed_tx.send_if_modified(|c| {
            if c.is_none() {
                *c = Some(CloseReason { intentional: true, message: "shut down".into() });
                true
            } else {
                false
            }
        });
        lock(&self.pending).clear();
    }

    fn pid(&self) -> Option<u32> {
        self.pid
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_request_has_its_own_processor_time_and_asking_after_work_has_none() {
        // A second for each line that it reads.
        let work = r#"while read line; do (ulimit -t 1; while :; do :; done) 2>/dev/null; id=${line##*\"id\":}; echo "{\"jsonrpc\":\"2.0\",\"id\":${id%%[,\}]*},\"result\":{}}"; done"#;
        let spec: McpServerSpec = serde_json::from_value(serde_json::json!({"name": "a", "command": "/bin/sh", "args": ["-c", work]})).unwrap();
        let limits = stewpot_core::sandbox::ResourceLimits { cpu_secs: Some(3), ..Default::default() };
        for (method, lasts) in [("resources/read", true), ("tasks/get", false)] {
            let t = StdioTransport::spawn(&spec, "/bin/sh", BTreeMap::new(), &ServerRun { limits: limits.clone(), ..Default::default() }).unwrap();
            let mut all = Ok(Value::Null);
            for id in 1..=6 {
                all = t.request(id, serde_json::json!({"jsonrpc": "2.0", "method": method, "id": id})).await;
                if all.is_err() {
                    break;
                }
            }
            assert_eq!(all.is_ok(), lasts, "{method}: {all:?}");
            t.shutdown().await;
        }
    }

    #[tokio::test]
    async fn one_that_ends_before_it_is_written_to_still_says_why() {
        let spec: McpServerSpec = serde_json::from_value(serde_json::json!({
            "name": "a", "command": "/bin/sh", "args": ["-c", "exec 0<&-; echo ready; sleep 1; echo 'no key was given' >&2; exit 3"]
        }))
        .unwrap();
        let t = StdioTransport::spawn(&spec, "/bin/sh", BTreeMap::new(), &ServerRun::default()).unwrap();
        // Until it does not read any more.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let msg = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});
        assert!(write_line(&t.stdin, &msg).await.is_err(), "it still reads");
        let why = t.request(1, msg).await.unwrap_err().to_string();
        assert!(why.contains("no key was given") && why.contains('3'), "{why}");
    }
}
