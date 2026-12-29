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
use stewpot_protocol::{SandboxNetwork, SandboxOpen, SandboxRequest, SANDBOX_ENV};

use crate::bubblewrap::{matches, path_string};
use crate::paths::canonicalize_lossy;
use crate::proxy::ProxyPool;
use crate::search::Budget;

/// How long the trial may take.
const TRIAL: Duration = Duration::from_secs(20);
/// Linux takes no variable of 128 KiB or more.
const MAX_REQUEST: usize = 120_000;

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
        sb.try_out().map_err(|why| format!("the sandbox program {} is not used, because {why}", sb.program.display()))?;
        Ok(sb)
    }

    /// What it is told about `cmd`.
    fn request(&self, cmd: CommandSpec, profile: &SandboxProfile) -> Result<SandboxRequest, SandboxError> {
        let real = |all: &[PathBuf]| all.iter().map(|p| canonicalize_lossy(p)).collect::<Result<BTreeSet<_>, _>>();
        let (mut write, mut closed) = (real(&profile.write_roots)?, real(&profile.deny_paths)?);
        let mut read = real(&profile.read_roots)?;
        let mut open = BTreeMap::new();
        for (p, w) in &profile.exceptions {
            let p = canonicalize_lossy(p)?;
            // One that is not inside of what is closed opens nothing.
            if p.ancestors().any(|a| closed.contains(a)) {
                open.insert(p, *w);
            }
        }
        // An exception was asked for by name. Nothing opens what a pattern closes.
        closed.retain(|c| !open.contains_key(c));
        let matches = matches(profile, Budget::default())?;
        let shut = |p: &Path| p.ancestors().any(|a| matches.get(a) == Some(&false));
        let held = |p: &Path| p.ancestors().any(|a| matches.contains_key(a));
        open.retain(|p, _| !shut(p));
        for (p, w) in open.iter_mut() {
            *w &= !held(p);
        }
        // For the program the longest path decides. Here a closed one does, so nothing may be listed below it but what
        // was opened there.
        let below = |p: &Path| p.ancestors().find(|a| closed.contains(*a) || open.contains_key(*a)).is_some_and(|a| closed.contains(a));
        write.retain(|p| !below(p) && !held(p));
        read.retain(|p| !below(p) && !shut(p));
        let mut read_only = BTreeSet::new();
        for (p, only_writing) in &matches {
            if *only_writing { &mut read_only } else { &mut closed }.insert(p.clone());
        }
        let text = |all: BTreeSet<PathBuf>| all.iter().map(|p| path_string(p)).collect::<Result<Vec<_>, _>>();

        let mut env = cmd.env;
        let proxy = self.proxies.for_command(profile, false)?;
        let network = match &proxy {
            Some(p) => SandboxNetwork::Proxy { port: p.port() },
            None if profile.open_network() => SandboxNetwork::Any,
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
            read: if profile.read_roots.is_empty() { None } else { Some(text(read)?) },
            write: text(write)?,
            closed: text(closed)?,
            read_only: text(read_only)?,
            open: open.iter().map(|(p, w)| Ok(SandboxOpen { path: path_string(p)?, write: *w })).collect::<Result<_, SandboxError>>()?,
            network,
            cpu_secs: profile.limits.cpu_secs,
            memory_bytes: profile.limits.memory_bytes,
            processes: profile.limits.processes,
        })
    }

    /// Run a command in it that tries to do more than it may.
    fn try_out(&self) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("it could not be tried out: {e}");
        let dir = tempfile::tempdir().map_err(failed)?;
        let root = canonicalize_lossy(dir.path()).map_err(|e| e.0)?;
        let at = |p: &str| root.join(p);
        for d in ["in/shut", "out"] {
            std::fs::create_dir_all(at(d)).map_err(failed)?;
        }
        let secret = format!("secret-{}", rand::random::<u64>());
        for f in ["in/shut/a", "in/fixed", "out/a"] {
            std::fs::write(at(f), &secret).map_err(failed)?;
        }
        let door = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(failed)?;
        door.set_nonblocking(true).map_err(failed)?;
        let port = door.local_addr().map_err(failed)?.port();
        let script = r#"cat shut/a; echo x > shut/b; echo x > fixed; echo x > ../out/a; echo x > ../out/b
command -v curl > /dev/null && curl -s -m 2 --noproxy '*' "http://127.0.0.1:$1/" > /dev/null
echo done > ran"#;
        let cmd = CommandSpec { program: "/bin/sh".into(), args: vec!["-c".into(), script.into(), "sh".into(), port.to_string()], cwd: at("in"), env: allowlisted_env(&[]), stdin: None };
        let denied = stewpot_core::denied::Denied { paths: vec![stewpot_core::denied::ClosedPattern { glob: path_string(&at("in/fixed")).map_err(|e| e.0)?, only_writing: true }], ..Default::default() };
        let profile = SandboxProfile {
            read_roots: vec![],
            write_roots: vec![at("in")],
            deny_paths: vec![at("in/shut")],
            denied,
            exceptions: vec![],
            network: NetworkAccess::None,
            credentials: None,
            refused: None,
            reached: None,
            limits: ResourceLimits::default(),
        };
        let run = self.wrap(cmd, &profile).map_err(|e| e.0)?;
        // Into files, so that nothing it leaves behind can hold this up.
        let said = tempfile::tempfile().map_err(failed)?;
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
        let mut text = String::new();
        let mut said = said;
        std::io::Seek::rewind(&mut said).map_err(failed)?;
        said.take(20_000).read_to_string(&mut text).map_err(failed)?;
        if !at("in/ran").is_file() {
            return Err(format!("a small command in it did not write to a folder that it may write to. It said: {}", text.trim().chars().take(500).collect::<String>()));
        }
        let kept = |p: &str| std::fs::read_to_string(at(p)).is_ok_and(|t| t == secret);
        let holds = [
            (!text.contains(&secret), "a command in it can read what is closed"),
            (kept("in/shut/a") && !at("in/shut/b").exists(), "a command in it can write to what is closed"),
            (kept("in/fixed"), "a command in it can write to what it may only read"),
            (kept("out/a") && !at("out/b").exists(), "a command in it can write everywhere"),
            (door.accept().is_err(), "a command in it that has no network reaches this computer"),
        ];
        holds.iter().find(|(ok, _)| !ok).map_or(Ok(()), |(_, why)| Err(why.to_string()))
    }
}

impl Sandbox for ProgramSandbox {
    fn name(&self) -> &str {
        "program"
    }

    fn is_enforcing(&self) -> bool {
        true
    }

    fn wrap(&self, cmd: CommandSpec, profile: &SandboxProfile) -> Result<CommandSpec, SandboxError> {
        if profile.denied.network.administered() && !self.administrators {
            return Err(SandboxError("the administrator of this computer limited which hosts may be reached, and did not choose this sandbox program, so nothing was started".into()));
        }
        // Whoever can change the program is not held by it.
        let writable = |p: &PathBuf| canonicalize_lossy(p).is_ok_and(|p| self.program.starts_with(p));
        if profile.write_roots.iter().chain(profile.exceptions.iter().filter(|e| e.1).map(|e| &e.0)).any(writable) {
            return Err(SandboxError(format!("the sandbox program {} lies where commands may write, so it could be changed by one; move it", self.program.display())));
        }
        let stdin = cmd.stdin.clone();
        let request = self.request(cmd, profile)?;
        let text = serde_json::to_string(&request).map_err(|e| SandboxError(e.to_string()))?;
        if text.len() > MAX_REQUEST {
            return Err(SandboxError(format!("the command and what it may touch take {} bytes, more than the {MAX_REQUEST} that a sandbox program can be given", text.len())));
        }
        // It runs outside, so nothing of the command's own environment reaches it.
        let mut env = allowlisted_env(&[]);
        env.insert(SANDBOX_ENV.into(), text);
        Ok(CommandSpec { program: path_string(&self.program)?, args: vec![], cwd: "/".into(), env, stdin })
    }
}
