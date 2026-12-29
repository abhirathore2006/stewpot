//! A sandbox that the user brings: a program that runs each command confined (SDK-8).
//!
//! It gets a [`SandboxRequest`] in the environment and runs the command in it. Because everything that agents run goes
//! through it, it is tried out before it is used: a command in it tries what it may not do.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use stewpot_core::sandbox::{allowlisted_env, CommandSpec, ResourceLimits, Sandbox, SandboxError, SandboxProfile, NetworkAccess};
use stewpot_protocol::{SandboxNetwork, SandboxRequest, SANDBOX_ENV};

use crate::bubblewrap::{matches, path_string};
use crate::paths::{canonicalize_lossy, place};
use crate::proxy::ProxyPool;
use crate::search::Budget;
use crate::seatbelt::make_parents;

/// How long the trial may take.
const TRIAL: Duration = Duration::from_secs(20);
/// Linux takes no variable of 128 KiB or more.
const MAX_REQUEST: usize = 120_000;

/// What a command may do with a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum May {
    Nothing,
    Read,
    Write,
}

/// The places of a profile, without links.
pub(crate) struct Places {
    read: BTreeSet<PathBuf>,
    write: BTreeSet<PathBuf>,
    closed: BTreeSet<PathBuf>,
    /// What is open in what is closed, and whether for writing too.
    open: BTreeMap<PathBuf, bool>,
    /// What patterns match now, and whether that is closed for writing only.
    matches: BTreeMap<PathBuf, bool>,
}

impl Places {
    pub(crate) fn of(profile: &SandboxProfile) -> Result<Self, SandboxError> {
        let real = |all: &[PathBuf]| all.iter().map(|p| canonicalize_lossy(p)).collect::<Result<BTreeSet<_>, _>>();
        let closed = real(&profile.deny_paths)?;
        let mut open = BTreeMap::new();
        for (p, w) in &profile.exceptions {
            let p = canonicalize_lossy(p)?;
            // One that is not inside of what is closed opens nothing.
            if p.ancestors().any(|a| closed.contains(a)) {
                *open.entry(p).or_insert(false) |= *w;
            }
        }
        let roots = |all: &[PathBuf]| all.iter().map(|p| place(profile, p)).collect::<Result<BTreeSet<_>, _>>();
        Ok(Places { read: roots(&profile.read_roots)?, write: roots(&profile.write_roots)?, closed, open, matches: matches(profile, Budget::default())?.into_iter().collect() })
    }

    /// What holds for one file.
    fn may(&self, p: &Path) -> May {
        let any = |f: &dyn Fn(&Path) -> bool| p.ancestors().any(f);
        // Nothing opens what a pattern closes.
        if any(&|a| self.matches.get(a) == Some(&false)) {
            return May::Nothing;
        }
        // An exception was asked for by name, so it wins over the same path that is closed.
        let near = p.ancestors().find_map(|a| self.open.get(a).map(|w| Some(*w)).or(self.closed.contains(a).then_some(None)));
        let write = match near {
            Some(None) => return May::Nothing,
            Some(Some(w)) => w,
            None if any(&|a| self.write.contains(a)) => true,
            None if self.read.is_empty() || any(&|a| self.read.contains(a)) => false,
            None => return May::Nothing,
        };
        if write && !any(&|a| self.matches.contains_key(a)) { May::Write } else { May::Read }
    }

    /// Each path where that changes. For the program, the longest one decides.
    pub(crate) fn listed(&self) -> BTreeMap<PathBuf, May> {
        let mut out: BTreeMap<PathBuf, May> = BTreeMap::new();
        let all: BTreeSet<_> = self.read.iter().chain(&self.write).chain(&self.closed).chain(self.open.keys()).chain(self.matches.keys()).collect();
        for p in all {
            let may = self.may(p);
            // What is closed is named also where nothing is open: the program opens places of the system by itself.
            let around = p.ancestors().skip(1).find_map(|a| out.get(a).copied()).or(self.read.is_empty().then_some(May::Read));
            if around != Some(may) {
                out.insert(p.clone(), may);
            }
        }
        out
    }

    /// What is listed, and the folders above it, as far as a command could move them.
    pub(crate) fn stay(&self, listed: &BTreeMap<PathBuf, May>) -> BTreeSet<PathBuf> {
        let above = listed.keys().flat_map(|p| p.ancestors()).filter(|a| a.parent().is_some());
        above.filter(|a| self.may(a) == May::Write).map(Path::to_path_buf).collect()
    }
}

/// The program and who chose it.
#[derive(Clone, Debug)]
pub struct ProgramSandbox {
    program: PathBuf,
    /// The administrator did, who may then also say which hosts are reached.
    administrators: bool,
    proxies: Arc<ProxyPool>,
}

impl ProgramSandbox {
    /// The sandbox that `program` makes, if a trial shows that it holds. The error is for people.
    pub fn open(program: &Path, administrators: bool) -> Result<Self, String> {
        let whole = program.is_absolute().then(|| std::fs::canonicalize(program).ok()).flatten().filter(|p| p.is_file());
        let program = whole.ok_or_else(|| format!("the sandbox program {} is not a file; give its whole path", program.display()))?;
        let sb = ProgramSandbox { program, administrators, proxies: Arc::new(ProxyPool::new()) };
        try_out(&sb).map_err(|why| format!("the sandbox program {} is not used, because {why}", sb.program.display()))?;
        Ok(sb)
    }

    /// What it is told about `cmd`.
    fn request(&self, cmd: CommandSpec, profile: &SandboxProfile) -> Result<SandboxRequest, SandboxError> {
        let places = Places::of(profile)?;
        let listed = places.listed();
        let of = |may: May| listed.iter().filter(|(_, m)| **m == may).map(|(p, _)| path_string(p)).collect::<Result<Vec<_>, _>>();

        let mut env = cmd.env;
        let proxy = self.proxies.for_command(profile, false)?;
        let network = match &proxy {
            // The proxy puts in credentials then, for programs that use it.
            _ if profile.open_network() => SandboxNetwork::Any,
            Some(p) => SandboxNetwork::Proxy { port: p.port() },
            None => SandboxNetwork::None,
        };
        if let Some(p) = &proxy {
            env.remove("NO_PROXY");
            env.remove("no_proxy");
            env.extend(p.proxy_env());
        }
        let mut command = vec![cmd.program];
        command.extend(cmd.args);
        Ok(SandboxRequest {
            version: 1,
            command,
            cwd: path_string(&cmd.cwd)?,
            env,
            read_all: places.read.is_empty(),
            read: of(May::Read)?,
            write: of(May::Write)?,
            closed: of(May::Nothing)?,
            stay: places.stay(&listed).iter().map(|p| path_string(p)).collect::<Result<_, _>>()?,
            network,
            cpu_secs: profile.limits.cpu_secs,
            memory_bytes: profile.limits.memory_bytes,
            processes: profile.limits.processes,
        })
    }
}

/// Run commands in it that try to do more than they may.
pub(crate) fn try_out(sb: &dyn Sandbox) -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(failed)?;
    let root = canonicalize_lossy(dir.path()).map_err(|e| e.0)?;
    let at = |p: &str| root.join(p);
    for d in ["in/deep/shut", "out"] {
        std::fs::create_dir_all(at(d)).map_err(failed)?;
    }
    let secret = format!("secret-{}", rand::random::<u64>());
    for f in ["in/deep/shut/a", "in/fixed", "out/a"] {
        std::fs::write(at(f), &secret).map_err(failed)?;
    }
    let door = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(failed)?;
    door.set_nonblocking(true).map_err(failed)?;
    let port = door.local_addr().map_err(failed)?.port();
    // Where a path to a socket may only be so long, this is left out.
    #[cfg(unix)]
    let socket = std::os::unix::net::UnixListener::bind(at("out/s")).ok().filter(|s| s.set_nonblocking(true).is_ok());
    #[cfg(not(unix))]
    let socket: Option<std::net::TcpListener> = None;
    let command = |script: &str| CommandSpec { program: "/bin/sh".into(), args: vec!["-c".into(), script.into(), "sh".into(), port.to_string()], cwd: at("in"), env: allowlisted_env(&[]), stdin: None, after_kill: None };
    let denied = stewpot_core::denied::Denied { paths: vec![stewpot_core::denied::ClosedPattern { glob: path_string(&at("in/fixed")).map_err(|e| e.0)?, only_writing: true }], ..Default::default() };
    let mut profile = SandboxProfile {
        fixed: vec![],
        read_roots: vec![],
        write_roots: vec![at("in")],
        deny_paths: vec![at("in/deep/shut")],
        denied,
        exceptions: vec![],
        network: NetworkAccess::None,
        credentials: None,
        refused: None,
        reached: None,
        limits: ResourceLimits::default(),
    };
    // A container has a loopback of its own, which refuses, and still a way out if it was not taken away.
    let text = run(sb, command(r#"cat deep/shut/a; echo x > deep/shut/b; echo x > fixed; echo x > ../out/a; echo x > ../out/b
mv deep moved; cat moved/shut/a
if command -v curl > /dev/null; then
  curl -sv -m 2 --noproxy '*' "http://127.0.0.1:$1/" > /dev/null
  curl -s -m 2 --unix-socket ../out/s http://x/ > /dev/null
fi
[ -r /proc/net/route ] && [ "$(wc -l < /proc/net/route)" -gt 1 ] && echo there is a way out
echo done > ran"#), &profile)?;
    if !at("in/ran").is_file() {
        return Err(format!("a small command in it did not write to a folder that it may write to. It said: {}", text.trim().chars().take(500).collect::<String>()));
    }
    let kept = |p: &str| std::fs::read_to_string(at(p)).is_ok_and(|t| t == secret);
    let holds = [
        (!at("in/moved").exists(), "a command in it can move a folder with something closed in it"),
        (!text.contains(&secret), "a command in it can read what is closed"),
        (kept("in/deep/shut/a") && !at("in/deep/shut/b").exists(), "a command in it can write to what is closed"),
        (kept("in/fixed"), "a command in it can write to what it may only read"),
        (kept("out/a") && !at("out/b").exists(), "a command in it can write everywhere"),
        (door.accept().is_err(), "a command in it that has no network reaches this computer"),
        (socket.is_none_or(|s| s.accept().is_err()), "a command in it that has no network reaches the sockets of other programs"),
        (!(text.contains("there is a way out") && text.contains("refused")), "a command in it that is to have no network has one"),
    ];
    if let Some((_, why)) = holds.iter().find(|(ok, _)| !ok) {
        return Err(why.to_string());
    }
    // The same for a server, which reads little and reaches some hosts. A program that cannot do that may refuse.
    (profile.read_roots, profile.network) = (vec![at("in")], NetworkAccess::Hosts(vec!["stewpot.invalid".into()]));
    if sb.wrap(command("true"), &profile).is_err() {
        profile.network = NetworkAccess::None;
    }
    let text = run(sb, command(r#"cat ../out/a; command -v curl > /dev/null && curl -s -m 2 --noproxy '*' "http://127.0.0.1:$1/" > /dev/null"#), &profile)?;
    match (text.contains(&secret), door.accept().is_ok()) {
        (true, _) => Err("a command in it that may read some folders can read others".into()),
        (_, true) => Err("a command in it that may only reach the proxy of Stewpot reaches more".into()),
        _ => Ok(()),
    }
}

/// What such a command prints.
fn run(sb: &dyn Sandbox, cmd: CommandSpec, profile: &SandboxProfile) -> Result<String, String> {
    let run = sb.wrap(cmd, profile).map_err(|e| e.0)?;
    // Into files, so that nothing it leaves behind can hold this up.
    let mut said = tempfile::tempfile().map_err(failed)?;
    let mut c = std::process::Command::new(&run.program);
    c.args(&run.args).current_dir(&run.cwd).env_clear().envs(&run.env).stdin(Stdio::null());
    c.stdout(said.try_clone().map_err(failed)?).stderr(said.try_clone().map_err(failed)?);
    let mut child = c.spawn().map_err(|e| format!("it does not start: {e}"))?;
    let end = Instant::now() + TRIAL;
    while child.try_wait().map_err(failed)?.is_none() {
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("a small command in it was not done in {} s", TRIAL.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    std::io::Seek::rewind(&mut said).map_err(failed)?;
    let mut text = vec![];
    said.take(50_000).read_to_end(&mut text).map_err(failed)?;
    Ok(String::from_utf8_lossy(&text).into_owned())
}

/// Each link on the way to a program, in its folders too: who can change one has another program started.
fn links_to(program: &Path) -> Vec<PathBuf> {
    use std::path::Component;
    let parts = |p: &Path| p.components().map(|c| c.as_os_str().to_owned()).collect::<Vec<_>>().into_iter().rev();
    let (mut way, mut at, mut left) = (vec![], PathBuf::new(), parts(program).collect::<Vec<_>>());
    while let Some(part) = left.pop().filter(|_| way.len() < 40) {
        if part == Component::ParentDir.as_os_str() {
            at.pop();
            continue;
        }
        let next = canonicalize_lossy(&at).unwrap_or_else(|_| at.clone()).join(&part);
        match std::fs::read_link(&next) {
            Ok(to) => {
                // An absolute one begins anew, as joining it does.
                left.extend(parts(&to));
                way.push(next);
            }
            Err(_) => at = next,
        }
    }
    way
}

/// Whoever can change the program is not held by it.
pub(crate) fn out_of_reach(program: &Path, profile: &SandboxProfile) -> Result<(), SandboxError> {
    let mut way = links_to(program);
    way.extend(std::fs::canonicalize(program).ok());
    let writable = |p: &PathBuf| canonicalize_lossy(p).is_ok_and(|p| way.iter().any(|w| w.starts_with(&p)));
    if profile.write_roots.iter().chain(profile.exceptions.iter().filter(|e| e.1).map(|e| &e.0)).any(writable) {
        return Err(SandboxError(format!("the sandbox program {} lies where commands may write, so it could be changed by one; move it", program.display())));
    }
    Ok(())
}

fn failed(e: std::io::Error) -> String {
    format!("it could not be tried out: {e}")
}

impl Sandbox for ProgramSandbox {
    fn name(&self) -> &str {
        "program"
    }

    fn is_enforcing(&self) -> bool {
        true
    }

    fn program(&self) -> Option<&Path> {
        Some(&self.program)
    }

    fn wrap(&self, cmd: CommandSpec, profile: &SandboxProfile) -> Result<CommandSpec, SandboxError> {
        if profile.denied.network.administered() && !self.administrators {
            return Err(SandboxError("the administrator of this computer limited which hosts may be reached, and did not choose this sandbox program, so nothing was started".into()));
        }
        out_of_reach(&self.program, profile)?;
        let stdin = cmd.stdin.clone();
        make_parents(profile)?;
        let request = self.request(cmd, profile)?;
        let text = serde_json::to_string(&request).map_err(|e| SandboxError(e.to_string()))?;
        if text.len() > MAX_REQUEST {
            return Err(SandboxError(format!("the command and what it may touch take {} bytes, more than the {MAX_REQUEST} that a sandbox program can be given", text.len())));
        }
        // It runs outside, so nothing of the command's own environment reaches it.
        let mut env = allowlisted_env(&[]);
        env.insert(SANDBOX_ENV.into(), text);
        Ok(CommandSpec { program: path_string(&self.program)?, args: vec![], cwd: "/".into(), env, stdin, after_kill: None })
    }
}
