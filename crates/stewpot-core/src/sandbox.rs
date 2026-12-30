//! The `Sandbox` interface (SBX-1) and the process runner every subprocess goes through.
//!
//! A backend rewrites a command so it runs confined to a profile. The runner then
//! starts it in its own process group with an allowlisted environment (SEC-3),
//! enforces the timeout by killing the whole tree (TMR-2), and caps output (SBX-6).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Network access for a sandboxed command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetworkAccess {
    /// No network.
    None,
    /// Only these hosts, through a filtering proxy (SBX-5).
    Hosts(Vec<String>),
    /// Any host.
    Any,
}

/// CPU, memory, time and output limits (SBX-6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceLimits {
    /// Processor seconds of the command and all it starts.
    pub cpu_secs: Option<u64>,
    /// Bytes of memory of the command and all it starts.
    pub memory_bytes: Option<u64>,
    /// Processes at once.
    pub processes: Option<u64>,
    /// The scratchpads it may write to, with limits of their own.
    pub scratch: Vec<crate::scratch::Pad>,
    /// Files that must not come to be, as the sandbox cannot close what is not there. The command ends when one does.
    pub absent: Vec<PathBuf>,
    /// Wall-clock timeout.
    pub wall: Duration,
    /// The longest time that a call may ask for.
    pub longest: Duration,
    /// Bytes of output kept.
    pub max_output: usize,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        ResourceLimits {
            cpu_secs: None,
            memory_bytes: None,
            processes: None,
            scratch: vec![],
            absent: vec![],
            wall: Duration::from_secs(120),
            longest: Duration::from_secs(600),
            max_output: 256 * 1024,
        }
    }
}

impl ResourceLimits {
    /// Without a time of its own a command does not get more than it may ask for.
    pub(crate) fn within(mut self) -> Self {
        self.wall = self.wall.min(self.longest);
        self
    }
}

/// What a sandboxed command may touch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxProfile {
    /// Readable roots. Empty means the whole file system is readable, minus `deny_paths`.
    pub read_roots: Vec<PathBuf>,
    /// Writable roots (SBX-3: the workspace and the scratch root by default).
    pub write_roots: Vec<PathBuf>,
    /// Those of the roots that were followed to where they lead. If one leads elsewhere by now, somebody put a link
    /// there after it was checked, and nothing is run.
    pub fixed: Vec<PathBuf>,
    /// Paths neither readable nor writable, from the deny list (POL-5).
    pub deny_paths: Vec<PathBuf>,
    /// Denied patterns of paths and hosts. Nothing else here opens what they close.
    pub denied: crate::denied::Denied,
    /// Places inside `deny_paths` that are open after all, and whether for writing too. A denied
    /// path inside one of them stays denied.
    pub exceptions: Vec<(PathBuf, bool)>,
    /// Network access.
    pub network: NetworkAccess,
    /// Credentials the backend's proxy adds to the command's requests. The command never has them.
    pub credentials: Option<crate::credentials::CredentialAccess>,
    /// Where the backend's proxy writes down the hosts it refused. With it, a command that may reach
    /// no host gets a proxy too.
    pub refused: Option<Refused>,
    /// Where the backend's proxy writes down the hosts it connected the command to. A command with
    /// open network does not go through the proxy, so this says nothing about it.
    pub reached: Option<Reached>,
    /// Limits.
    pub limits: ResourceLimits,
}

impl SandboxProfile {
    /// Whether the network is open without a proxy between. With a denied host it never is: only the
    /// proxy can tell which host a command asks for.
    pub fn open_network(&self) -> bool {
        self.network == NetworkAccess::Any && !self.denied.any_host()
    }
}

/// Hosts that the proxy refused to one program, and the proxy itself, which ends with it.
#[derive(Clone, Default)]
pub struct Refused(std::sync::Arc<std::sync::Mutex<RefusedInner>>);

#[derive(Default)]
struct RefusedInner {
    hosts: std::collections::BTreeSet<String>,
    by: std::collections::BTreeSet<(String, String)>,
    kept: Option<Box<dyn std::any::Any + Send>>,
    told: Option<Told>,
}

/// Who is told of a host.
type Told = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

impl Refused {
    fn inner(&self) -> std::sync::MutexGuard<'_, RefusedInner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Write down a host. A program can ask for any name, so there is a limit.
    pub fn add(&self, host: &str) {
        let mut i = self.inner();
        let plain = !host.is_empty() && host.len() <= 253 && host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_:".contains(&b));
        if plain && i.hosts.len() < 10 {
            i.hosts.insert(host.to_string());
        }
    }

    /// Write down that a host was reached. Unlike [`Self::add`] this always leaves a trace: a name
    /// that is not a plain one is noted as "another host".
    pub fn reached(&self, host: &str) {
        let before = self.hosts().len();
        self.add(host);
        if before == self.hosts().len() && !self.hosts().iter().any(|h| h == host) {
            self.inner().hosts.insert("another host".into());
        }
        // Without the lock, as who is told can ask for the hosts.
        let told = self.inner().told.clone();
        if let Some(tell) = told {
            self.hosts().iter().for_each(|h| tell(h));
        }
    }

    /// Say it to `tell` at once when a host is reached, before anything comes back from there.
    pub fn tell(&self, tell: impl Fn(&str) + Send + Sync + 'static) {
        self.inner().told = Some(std::sync::Arc::new(tell));
    }

    /// Write down that a host was refused, and the rule that did it.
    pub fn refused(&self, host: &str, rule: &str) {
        let mut i = self.inner();
        if i.by.len() < 10 {
            i.by.insert((host.chars().filter(|c| !c.is_control()).take(253).collect(), rule.to_string()));
        }
    }

    /// What [`Self::refused`] wrote down.
    pub fn refusals(&self) -> Vec<(String, String)> {
        self.inner().by.iter().cloned().collect()
    }

    /// The hosts so far.
    pub fn hosts(&self) -> Vec<String> {
        self.inner().hosts.iter().cloned().collect()
    }

    /// The command is over: its proxy ends.
    pub fn release(&self) {
        let proxy = self.inner().kept.take();
        drop(proxy);
    }

    /// Keep `x` until the program is started again or forgotten.
    pub fn keep(&self, x: impl std::any::Any + Send) {
        let before = self.inner().kept.replace(Box::new(x));
        drop(before);
    }
}

/// Hosts the proxy connected one command to.
pub type Reached = Refused;


impl std::fmt::Debug for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Refused").field(&self.hosts()).finish()
    }
}

impl PartialEq for Refused {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Refused {}

/// A command to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    /// Program.
    pub program: String,
    /// Arguments.
    pub args: Vec<String>,
    /// Working directory.
    pub cwd: PathBuf,
    /// The complete environment. Nothing is inherited (SEC-3).
    pub env: BTreeMap<String, String>,
    /// Bytes written to stdin, then closed.
    pub stdin: Option<Vec<u8>>,
    /// Ends what goes on when the command is killed, such as a container. Only a sandbox sets it: this runs outside.
    pub after_kill: Option<Box<CommandSpec>>,
}

/// A sandbox error.
#[derive(Clone, Debug, thiserror::Error)]
#[error("sandbox: {0}")]
pub struct SandboxError(pub String);

/// An isolation backend.
pub trait Sandbox: Send + Sync {
    /// Backend name: `none`, `seatbelt`, `bubblewrap`, `container`, …
    fn name(&self) -> &str;

    /// True when this backend actually confines commands. `none` returns false.
    fn is_enforcing(&self) -> bool;

    /// The program of the user that does it, if it is one. Agents may not change it.
    fn program(&self) -> Option<&std::path::Path> {
        None
    }

    /// Whether a command that is stopped still needs something done before it is over (`CommandSpec::after_kill`).
    fn ends_later(&self) -> bool {
        false
    }

    /// Rewrite `cmd` so it runs confined to `profile`.
    fn wrap(&self, cmd: CommandSpec, profile: &SandboxProfile) -> Result<CommandSpec, SandboxError>;
}

/// Longest wait for what `CommandSpec::after_kill` starts.
pub(crate) const AFTER_KILL: Duration = Duration::from_secs(20);

/// Why nothing runs outside a sandbox when the administrator limited the network.
pub const UNHELD: &str = "the administrator of this computer limited which hosts may be reached, and only a sandbox can hold a program to that; there is none here, so it was not started";

/// The `none` backend: runs commands as they are and says so (SBX-7).
#[derive(Clone, Copy, Debug, Default)]
pub struct NoSandbox;

impl Sandbox for NoSandbox {
    fn name(&self) -> &str {
        "none"
    }
    fn is_enforcing(&self) -> bool {
        false
    }
    fn wrap(&self, cmd: CommandSpec, profile: &SandboxProfile) -> Result<CommandSpec, SandboxError> {
        if profile.denied.network.administered() {
            return Err(SandboxError(UNHELD.into()));
        }
        Ok(cmd)
    }
}

/// Environment variables passed to subprocesses by default (SEC-3).
pub const DEFAULT_ENV_ALLOWLIST: &[&str] = &[
    "PATH", "HOME", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "TMPDIR", "TZ",
    "SYSTEMROOT", "COMSPEC", "PATHEXT", "WINDIR", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP",
];

/// Build an environment from the current process, keeping only allowlisted names.
pub fn allowlisted_env(extra_allowed: &[String]) -> BTreeMap<String, String> {
    keep_allowed(std::env::vars(), extra_allowed, cfg!(windows))
}

/// Windows does not tell `Path` from `PATH`, and uses the first. There a kept variable gets the
/// name on the list, so that the rest of the code finds it.
fn keep_allowed(vars: impl Iterator<Item = (String, String)>, extra: &[String], any_case: bool) -> BTreeMap<String, String> {
    let same = |a: &str, k: &str| if any_case { a.eq_ignore_ascii_case(k) } else { a == k };
    vars.filter_map(|(k, v)| {
        let listed = DEFAULT_ENV_ALLOWLIST.iter().copied().chain(extra.iter().map(String::as_str)).find(|a| same(a, &k))?;
        Some((listed.to_string(), v))
    })
    .collect()
}

/// What a command produced.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecOutput {
    /// Exit code, if it exited normally.
    pub status: Option<i32>,
    /// Captured stdout and stderr, interleaved in arrival order, capped.
    pub output: String,
    /// True when output passed the cap and was cut.
    pub truncated: bool,
    /// Total bytes produced.
    pub total_bytes: usize,
    /// True when the wall-clock limit passed and the tree was killed.
    pub timed_out: bool,
    /// True when cancelled.
    pub cancelled: bool,
    /// The limit it went over, for which it was ended.
    pub over: Option<crate::limits::Over>,
}

#[cfg(unix)]
pub(crate) fn kill_tree(pid: u32) {
    // The child leads its own process group, so a negative PID reaches every descendant. 0 would
    // mean our own group, and 1 every process of the user.
    let Some(group) = i32::try_from(pid).ok().filter(|p| *p > 1) else { return };
    // SAFETY: libc::kill has no memory-safety preconditions.
    unsafe {
        libc::kill(-group, libc::SIGKILL);
    }
}

#[cfg(not(unix))]
pub(crate) fn kill_tree(pid: u32) {
    let _ = std::process::Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Run a command to completion, enforcing the profile's limits.
///
/// Output chunks are also sent to `chunks` as they arrive, when given.
pub async fn run_command(
    cmd: &CommandSpec,
    limits: &ResourceLimits,
    cancel: &CancellationToken,
    chunks: Option<mpsc::UnboundedSender<String>>,
) -> std::io::Result<ExecOutput> {
    run_command_waiting(cmd, limits, cancel, chunks, &|| Duration::ZERO).await
}

/// [`run_command`], where the time `waited` tells does not count.
pub(crate) async fn run_command_waiting(
    cmd: &CommandSpec,
    limits: &ResourceLimits,
    cancel: &CancellationToken,
    chunks: Option<mpsc::UnboundedSender<String>>,
    waited: &(dyn Fn() -> Duration + Send + Sync),
) -> std::io::Result<ExecOutput> {
    let Some(tx) = chunks else { return run_streams(cmd, limits, cancel, None, waited, |_, _| {}).await };
    // Of stdout and stderr, the start of a character whose rest has not come yet.
    let mut cut = [vec![], vec![]];
    let sink = |is_err: bool, bytes: &[u8]| {
        let text = whole(&mut cut[usize::from(is_err)], bytes);
        if !text.is_empty() {
            let _ = tx.send(text);
        }
    };
    let out = run_streams(cmd, limits, cancel, None, waited, sink).await;
    for rest in cut.iter().filter(|c| !c.is_empty()) {
        let _ = tx.send(String::from_utf8_lossy(rest).into_owned());
    }
    out
}

/// Text from bytes that may end within a character. What is cut off waits in `cut`.
fn whole(cut: &mut Vec<u8>, bytes: &[u8]) -> String {
    cut.extend_from_slice(bytes);
    let from = cut.len().saturating_sub(3);
    // The last character start in reach, if the character it begins is not complete.
    let end = (from..cut.len()).rev().find(|&i| cut[i] & 0xC0 != 0x80).filter(|&i| {
        let len = match cut[i] {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => 1,
        };
        i + len > cut.len()
    });
    let rest = cut.split_off(end.unwrap_or(cut.len()));
    String::from_utf8_lossy(&std::mem::replace(cut, rest)).into_owned()
}

/// Wait until nothing is left of a group that was ended, for half a second at most. The system ends
/// programs a moment after it is told to, and one that was just being started may not have heard of it.
#[cfg(unix)]
pub async fn gone(pid: u32) {
    let Some(group) = i32::try_from(pid).ok().filter(|p| *p > 1) else { return };
    for _ in 0..100 {
        // SAFETY: libc::kill has no memory-safety preconditions.
        if unsafe { libc::kill(-group, libc::SIGKILL) } != 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// There are no groups to wait for.
#[cfg(not(unix))]
pub async fn gone(_: u32) {}

/// Have a program begin in a session of its own, which also is a group that can be ended as a whole. It then has no
/// terminal: in that of the user it could read what is typed, and type.
#[cfg(unix)]
pub fn own_session(c: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: a system call that is safe after a fork, and needs no memory.
    unsafe {
        c.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
}

/// Kills a process and all it started when dropped.
struct Group(u32, #[allow(dead_code)] crate::left_over::Note);

impl Drop for Group {
    fn drop(&mut self) {
        kill_tree(self.0);
    }
}

/// Like [`run_command`], giving each piece of output to `sink` with whether it came from stderr.
/// With `linger`, a process left in the background that keeps the output open is waited for only
/// that long after the command itself ended, and then the call counts as timed out.
pub(crate) async fn run_streams(
    cmd: &CommandSpec,
    limits: &ResourceLimits,
    cancel: &CancellationToken,
    linger: Option<Duration>,
    waited: &(dyn Fn() -> Duration + Send + Sync),
    mut sink: impl FnMut(bool, &[u8]),
) -> std::io::Result<ExecOutput> {
    let mut c = tokio::process::Command::new(&cmd.program);
    c.args(&cmd.args)
        .current_dir(&cmd.cwd)
        .env_clear()
        .envs(&cmd.env)
        .stdin(if cmd.stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        own_session(c.as_std_mut());
        // `watch` below ends a command that uses too much. This is for a process it lost sight of:
        // one that left the group after its parent ended.
        let cpu = limits.cpu_secs.map(|s| s.saturating_add(60));
        // SAFETY: only system calls that are safe after a fork, on values that need no memory.
        unsafe {
            c.pre_exec(move || {
                if let Some(s) = cpu {
                    let r = libc::rlimit { rlim_cur: s as libc::rlim_t, rlim_max: s as libc::rlim_t };
                    libc::setrlimit(libc::RLIMIT_CPU, &r);
                }
                #[cfg(target_os = "linux")]
                {
                    // If memory runs out, the kernel ends this and not Stewpot.
                    let f = libc::open(c"/proc/self/oom_score_adj".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                    if f >= 0 {
                        libc::write(f, c"500".as_ptr().cast(), 3);
                        libc::close(f);
                    }
                }
                Ok(())
            });
        }
    }
    let pads = limits.scratch.clone();
    let before = tokio::task::spawn_blocking(move || pads.iter().map(|p| p.before()).collect::<Vec<_>>()).await.unwrap_or_default();
    let mut child = c.spawn()?;
    let pid = child.id().unwrap_or(0);
    // What the command started goes with it, however this ends (STB-11). An interrupted call is
    // dropped in the middle, and then only the command itself would be killed.
    let _group = Group(pid, crate::left_over::note(child.id()));

    if let (Some(input), Some(mut stdin)) = (cmd.stdin.clone(), child.stdin.take()) {
        tokio::spawn(async move {
            let _ = stdin.write_all(&input).await;
        });
    }

    let (tx, mut rx) = mpsc::unbounded_channel::<(bool, Vec<u8>)>();
    for (is_err, stream) in [child.stdout.take().map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
                   child.stderr.take().map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>)]
        .into_iter()
        .enumerate()
        .filter_map(|(i, s)| Some((i == 1, s?)))
    {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut s = stream;
            let mut buf = vec![0u8; 8192];
            loop {
                match s.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send((is_err, buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }
    drop(tx);

    let mut out = ExecOutput::default();
    let mut kept: Vec<u8> = Vec::new();
    let due = tokio::time::Instant::now() + limits.wall;
    let deadline = tokio::time::sleep_until(due);
    let over = std::sync::Arc::new(std::sync::OnceLock::new());
    let watch = crate::limits::watch(pid, limits, before, over.clone());
    tokio::pin!(deadline, watch);
    let mut streams_done = false;
    let mut exited = None;
    let status = loop {
        tokio::select! {
            chunk = rx.recv(), if !streams_done => match chunk {
                Some((is_err, bytes)) => {
                    out.total_bytes += bytes.len();
                    sink(is_err, &bytes);
                    let room = limits.max_output.saturating_sub(kept.len());
                    if room < bytes.len() {
                        out.truncated = true;
                    }
                    kept.extend_from_slice(&bytes[..room.min(bytes.len())]);
                }
                None if exited.is_some() => break exited.flatten(),
                None => streams_done = true,
            },
            st = child.wait(), if exited.is_none() && (streams_done || linger.is_some()) => {
                let code = st.ok().and_then(|s| s.code());
                if streams_done {
                    break code;
                }
                exited = Some(code);
                let end = tokio::time::Instant::now() + linger.unwrap_or_default();
                if end < deadline.deadline() {
                    deadline.as_mut().reset(end);
                }
            }
            _ = &mut deadline => {
                // The user took part of that time to answer.
                let later = waited();
                if !later.is_zero() && due + later > tokio::time::Instant::now() {
                    deadline.as_mut().reset(due + later);
                    continue;
                }
                kill_tree(pid);
                let _ = child.wait().await;
                gone(pid).await;
                out.timed_out = true;
                break None;
            }
            _ = &mut watch => {
                let _ = child.wait().await;
                gone(pid).await;
                break None;
            }
            _ = cancel.cancelled() => {
                kill_tree(pid);
                let _ = child.wait().await;
                gone(pid).await;
                out.cancelled = true;
                break None;
            }
        }
    };
    out.over = over.get().copied().or(crate::limits::undo(&limits.absent));
    if let Some(end) = cmd.after_kill.as_ref().filter(|_| out.timed_out || out.cancelled || out.over.is_some()) {
        let mut c = tokio::process::Command::new(&end.program);
        c.args(&end.args).current_dir(&end.cwd).env_clear().envs(&end.env).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        // Whatever is done next, such as putting files back, must not meet it.
        let _ = tokio::time::timeout(AFTER_KILL, async { c.spawn()?.wait().await }).await;
    }
    out.status = status.filter(|_| out.over.is_none());
    out.output = String::from_utf8_lossy(&kept).into_owned();
    Ok(out)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn windows_names_are_found_in_any_case() {
        let vars = || [("Path", "p"), ("SystemRoot", "r"), ("My_Tool", "t"), ("OPENAI_API_KEY", "k")].map(|(k, v)| (k.to_string(), v.to_string())).into_iter();
        let extra = ["MY_TOOL".to_string()];
        let got: Vec<_> = keep_allowed(vars(), &extra, true).into_iter().collect();
        assert_eq!(got, [("MY_TOOL", "t"), ("PATH", "p"), ("SYSTEMROOT", "r")].map(|(k, v)| (k.to_string(), v.to_string())));
        assert!(keep_allowed(vars(), &extra, false).is_empty(), "elsewhere the case counts");
    }


    fn sh(script: &str) -> CommandSpec {
        CommandSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: std::env::temp_dir(),
            env: allowlisted_env(&[]),
            stdin: None,
            after_kill: None,
        }
    }

    /// Nothing would hold it to the lists (NET-3).
    #[test]
    fn without_a_sandbox_nothing_runs_past_the_administrators_lists() {
        use crate::reach::{By, Network};
        let blocks = |by| Network::default().with(by, None, &["evil.test".into()]).unwrap();
        let mut p = SandboxProfile {
            fixed: vec![],
            read_roots: vec![],
            write_roots: vec![],
            deny_paths: vec![],
            denied: Default::default(),
            exceptions: vec![],
            network: NetworkAccess::Any,
            credentials: None,
            refused: None,
            reached: None,
            limits: Default::default(),
        };
        assert!(NoSandbox.wrap(sh("true"), &p).is_ok());
        p.denied.network = blocks(By::Administrator);
        assert!(NoSandbox.wrap(sh("true"), &p).unwrap_err().to_string().contains("administrator"));
        p.denied.network = Network::shut("line 2");
        assert!(NoSandbox.wrap(sh("true"), &p).is_err());
        p.denied.network = blocks(By::User);
        assert!(NoSandbox.wrap(sh("true"), &p).is_ok());
    }

    #[tokio::test]
    async fn runs_and_captures() {
        let out = run_command(&sh("echo hi; echo err >&2; exit 3"), &ResourceLimits::default(), &CancellationToken::new(), None)
            .await
            .unwrap();
        assert_eq!(out.status, Some(3));
        assert!(out.output.contains("hi") && out.output.contains("err"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_has_no_terminal_of_the_user() {
        let ask = "python3 -c 'import os; print(os.getsid(0) == os.getppid() == os.getpgid(0))'; : < /dev/tty && echo has one";
        let out = run_command(&sh(ask), &ResourceLimits::default(), &CancellationToken::new(), None).await.unwrap();
        assert!(out.output.contains("True") && !out.output.contains("has one"), "{}", out.output);
    }

    #[tokio::test]
    async fn timeout_kills_tree() {
        let limits = ResourceLimits { wall: Duration::from_millis(300), ..Default::default() };
        let start = std::time::Instant::now();
        let out = run_command(&sh("sleep 30 & sleep 30; echo never"), &limits, &CancellationToken::new(), None)
            .await
            .unwrap();
        assert!(out.timed_out);
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(!out.output.contains("never"));
    }

    #[tokio::test]
    async fn caps_output() {
        let limits = ResourceLimits { max_output: 100, ..Default::default() };
        let out = run_command(&sh("yes x | head -c 10000"), &limits, &CancellationToken::new(), None).await.unwrap();
        assert!(out.truncated);
        assert_eq!(out.output.len(), 100);
        assert_eq!(out.total_bytes, 10000);
    }

    #[tokio::test]
    async fn environment_is_not_inherited() {
        std::env::set_var("STEWPOT_TEST_SECRET", "hunter2");
        let out = run_command(&sh("echo ${STEWPOT_TEST_SECRET:-unset}"), &ResourceLimits::default(), &CancellationToken::new(), None)
            .await
            .unwrap();
        assert!(out.output.contains("unset"));
    }

    #[test]
    fn characters_cut_in_two_are_put_together() {
        let text = "aé日本🍲 end";
        for size in 1..7 {
            let mut cut = vec![];
            let out: String = text.as_bytes().chunks(size).map(|b| whole(&mut cut, b)).collect();
            assert_eq!((out.as_str(), cut.len()), (text, 0), "pieces of {size}");
        }
        let mut cut = vec![];
        assert_eq!(whole(&mut cut, &[b'a', 0xFF, b'b']), "a\u{FFFD}b", "what is no text does not wait");
        assert_eq!(whole(&mut cut, &[0xE6, 0x97]), "");
        assert_eq!(cut.len(), 2);
    }
}
