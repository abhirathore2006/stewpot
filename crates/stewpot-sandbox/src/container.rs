//! Commands in a container each, of Docker or Podman (SBX-1). With a runtime such as gVisor or Kata, the kernel that a
//! command talks to is not that of this computer either (CLD-23).
//!
//! The command sees the files of the image and the places it may use, each at its own path. It gets no network, or all
//! of it: a container is not held to some hosts, so a command that may reach only those is not started.

use std::path::{Path, PathBuf};

use stewpot_core::sandbox::{allowlisted_env, CommandSpec, NetworkAccess, Sandbox, SandboxError, SandboxProfile};

use crate::bubblewrap::path_string;
use crate::paths::canonicalize_lossy;
use crate::program::{try_out, May, Places};
use crate::seatbelt::make_parents;

/// Which container a command gets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Container {
    /// The image. It has to be here already: nothing is fetched.
    pub image: String,
    /// `docker` or `podman`, or the whole path of one. Without it, the first of them that is there.
    pub program: Option<String>,
    /// What runs the container in place of the usual one, such as `runsc` or `kata`.
    pub runtime: Option<String>,
}

/// More mounts than this take the system too long.
const MOST_MOUNTS: usize = 1000;

/// What the client needs to find its service. Nothing of it reaches the command.
const CLIENT_ENV: &[&str] = &["DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_CONFIG", "DOCKER_CERT_PATH", "DOCKER_TLS_VERIFY", "CONTAINER_HOST", "XDG_RUNTIME_DIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME"];

/// Holds the variables of the command until the client has read them. Arguments would be visible to everybody.
const VARS: &str = "STEWPOT_CONTAINER_VARS";

/// Ends the container when its client or Stewpot is gone. Neither tells the container when it is killed. So this waits outside of the group that is killed, with nothing of the command's open.
const WATCH: &str = r#"while kill -0 "$1" && kill -0 "$4"; do sleep 1; done; "$2" rm -f "$3"; sleep 2; "$2" rm -f "$3""#;

/// `$1` is the watch, `$2` the name of the container, and what follows starts it. The subshell in between ends at once, so the watch
/// is no child of the client, whose children are ended with it.
const START: &str = r#"watch=$1 name=$2; shift 2
vars=$STEWPOT_CONTAINER_VARS; unset STEWPOT_CONTAINER_VARS
if command -v setsid; then (setsid /bin/sh -c "$watch" watch $$ "$1" "$name" $PPID &)
else (set -m; /bin/sh -c "$watch" watch $$ "$1" "$name" $PPID &)
fi >/dev/null 2>&1 </dev/null
exec "$@" 9<<E
$vars
E
"#;

/// Runs each command in a container of its own.
#[derive(Clone, Debug)]
pub struct ContainerSandbox {
    program: PathBuf,
    container: Container,
    /// An empty file that covers closed ones.
    empty: std::sync::Arc<tempfile::NamedTempFile>,
    /// The user that the command is, as options. What it writes then belongs to the user of Stewpot.
    user: Vec<String>,
    /// Podman fills an empty folder with what it covers, unless it is told not to. Docker does not know that option.
    podman: bool,
}

impl ContainerSandbox {
    /// A sandbox of containers, if a trial shows that it holds. The error is for people.
    pub fn open(container: Container) -> Result<Self, String> {
        let mut sb = Self::untried(container)?;
        let image = &sb.container.image;
        let program = sb.program.display();
        let said = sb.ask(&["image", "inspect", "--format", "{{.Id}}", image])?;
        if !said.status.success() {
            let why = String::from_utf8_lossy(&said.stderr).trim().chars().take(500).collect::<String>();
            return Err(format!("the container image {image} is not used. If it is not here yet, get it with `{program} pull {image}`. {program} said: {why}"));
        }
        (sb.user, sb.podman) = sb.whom()?;
        try_out(&sb).map_err(|why| format!("containers of {image} are not used as the sandbox, because {why}"))?;
        Ok(sb)
    }

    fn untried(container: Container) -> Result<Self, String> {
        let plain = |s: &str, more: &str| s.starts_with(|c: char| c.is_ascii_alphanumeric()) && s.chars().all(|c| c.is_ascii_alphanumeric() || more.contains(c));
        if !plain(&container.image, "._-/:@") {
            return Err(format!("{:?} is not the name of a container image", container.image));
        }
        if let Some(r) = container.runtime.as_ref().filter(|r| !plain(r, "._-")) {
            return Err(format!("{r:?} is not the name of a container runtime"));
        }
        let program = match container.program.as_deref() {
            Some(p) if Path::new(p).is_absolute() => Some(PathBuf::from(p)),
            Some(p @ ("docker" | "podman")) => find(p),
            Some(p) => return Err(format!("the container program {p:?} is neither docker nor podman nor a whole path")),
            None => find("docker").or_else(|| find("podman")),
        };
        let program = program.filter(|p| p.is_file()).ok_or("there is no docker or podman here to run containers with")?;
        let empty = tempfile::NamedTempFile::new().map_err(|e| format!("cannot make an empty file: {e}"))?;
        Ok(ContainerSandbox { program, container, empty: empty.into(), user: vec![], podman: false })
    }

    /// What the client says to `args`.
    fn ask(&self, args: &[&str]) -> Result<std::process::Output, String> {
        std::process::Command::new(&self.program).args(args).env_clear().envs(client_env()).stdin(std::process::Stdio::null()).output().map_err(|e| format!("{} does not start: {e}", self.program.display()))
    }

    /// The options for the user in the container, and whether this is Podman.
    #[cfg(unix)]
    fn whom(&self) -> Result<(Vec<String>, bool), String> {
        use std::os::unix::fs::MetadataExt;
        let me = self.empty.as_file().metadata().map_err(|e| e.to_string())?;
        let user = format!("--user={}:{}", me.uid(), me.gid());
        let says = |format: &str| self.ask(&["info", "--format", format]).map(|o| (o.status.success(), String::from_utf8_lossy(&o.stdout).trim().to_string()));
        // Only Podman knows this one.
        match says("{{.Host.Security.Rootless}}")? {
            (true, t) if t == "true" => return Ok((vec!["--userns=keep-id".into(), user], true)),
            (true, _) => return Ok((vec![user], true)),
            _ => {}
        }
        // Without root, Docker's root is the user outside.
        let (_, options) = says("{{.SecurityOptions}}")?;
        Ok((vec![if options.contains("rootless") { "--user=0:0".into() } else { user }], false))
    }

    #[cfg(not(unix))]
    fn whom(&self) -> Result<(Vec<String>, bool), String> {
        Err("containers are not a sandbox on this system yet".into())
    }

    /// The arguments for the client, up to the command.
    fn options(&self, name: &str, cmd: &CommandSpec, profile: &SandboxProfile) -> Result<Vec<String>, SandboxError> {
        let network = match &profile.network {
            _ if profile.open_network() && !profile.denied.network.administered() => "bridge",
            NetworkAccess::Hosts(h) if h.is_empty() => "none",
            NetworkAccess::None => "none",
            _ => return Err(SandboxError("a container cannot be held to some hosts, only to none, so nothing was started. Use the sandbox of the system for that".into())),
        };
        let mut a: Vec<String> = ["run", "--rm", "--interactive", "--init", "--pull=never", "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges", "--tmpfs=/tmp", "--env-file=/dev/fd/9", "--entrypoint="].map(String::from).to_vec();
        a.extend([format!("--name={name}"), format!("--network={network}"), format!("--workdir={}", path_string(&cmd.cwd)?)]);
        if let Some(r) = &self.container.runtime {
            a.push(format!("--runtime={r}"));
        }
        a.extend(self.user.iter().cloned());
        let limits = &profile.limits;
        a.extend(limits.memory_bytes.map(|b| format!("--memory={b}")));
        // Its first process is not one of the command's.
        a.extend(limits.processes.map(|n| format!("--pids-limit={}", n.saturating_add(1))));
        a.extend(limits.cpu_secs.map(|s| format!("--ulimit=cpu={s}")));

        let places = Places::of(profile)?;
        let mut listed = places.listed();
        for p in places.stay(&listed) {
            listed.entry(p).or_insert(May::Write);
        }
        let empty = self.empty.path().canonicalize().map_err(|e| SandboxError(format!("the empty file is gone: {e}")))?;
        let mut shown: Vec<&PathBuf> = vec![];
        // A folder comes before what is in it.
        for (p, may) in listed.iter().filter(|(p, _)| p.exists()) {
            if *may == May::Nothing && !shown.iter().any(|s| p.starts_with(s)) {
                // The container does not have it anyway.
                continue;
            }
            shown.push(p);
            a.push(format!("--mount={}", match may {
                May::Write => mount(&["type=bind", &from(p)?, &to(p)?]),
                May::Read => mount(&["type=bind", &from(p)?, &to(p)?, "readonly"]),
                May::Nothing if p.is_dir() && self.podman => mount(&["type=tmpfs", &to(p)?, "tmpfs-mode=0555", "notmpcopyup"]),
                May::Nothing if p.is_dir() => mount(&["type=tmpfs", &to(p)?, "tmpfs-mode=0555"]),
                May::Nothing => mount(&["type=bind", &from(&empty)?, &to(p)?, "readonly"]),
            }));
        }
        if shown.len() > MOST_MOUNTS {
            return Err(SandboxError(format!("the command may use or is refused {} places, more than the {MOST_MOUNTS} that a container is given, so nothing was run", shown.len())));
        }
        a.push(self.container.image.clone());
        Ok(a)
    }

    /// The variables of the command, one on each line.
    fn vars(cmd: &CommandSpec, profile: &SandboxProfile) -> Result<String, SandboxError> {
        let ours = allowlisted_env(&[]);
        let seen = |v: &str| canonicalize_lossy(Path::new(v)).is_ok_and(|v| profile.write_roots.iter().any(|w| canonicalize_lossy(w).is_ok_and(|w| v.starts_with(w))));
        let mut out = String::new();
        let mut home = false;
        for (k, v) in &cmd.env {
            match k.as_str() {
                // The image has its own programs and folders.
                "PATH" | "SHELL" if ours.get(k) == Some(v) => continue,
                "HOME" | "TMPDIR" | "TMP" | "TEMP" if !seen(v) => continue,
                "HOME" => home = true,
                _ => {}
            }
            if k.contains(['\n', '\r', '=']) || k.starts_with('#') || k.chars().any(char::is_whitespace) || v.contains(['\n', '\r', '\0']) {
                return Err(SandboxError(format!("the variable {k:?} has a line break or a name that a container cannot be given, so nothing was started")));
            }
            out.push_str(&format!("{k}={v}\n"));
        }
        if !home {
            out.push_str("HOME=/tmp\n");
        }
        Ok(out)
    }
}

/// The whole path of a program that is installed.
fn find(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let more = ["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"].map(PathBuf::from);
    std::env::split_paths(&path).chain(more).filter(|d| d.is_absolute()).map(|d| d.join(name)).find(|p| p.is_file())
}

fn client_env() -> std::collections::BTreeMap<String, String> {
    allowlisted_env(&CLIENT_ENV.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

fn from(p: &Path) -> Result<String, SandboxError> {
    Ok(format!("src={}", path_string(p)?))
}

fn to(p: &Path) -> Result<String, SandboxError> {
    Ok(format!("dst={}", path_string(p)?))
}

/// The options of a mount are a line of CSV, so a comma in a path is no end of it.
fn mount(parts: &[&str]) -> String {
    let quoted = |p: &&str| if p.contains([',', '"']) { format!("\"{}\"", p.replace('"', "\"\"")) } else { p.to_string() };
    parts.iter().map(quoted).collect::<Vec<_>>().join(",")
}

impl Sandbox for ContainerSandbox {
    fn ends_later(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "container"
    }

    fn is_enforcing(&self) -> bool {
        true
    }

    fn program(&self) -> Option<&Path> {
        Some(&self.program)
    }

    fn wrap(&self, cmd: CommandSpec, profile: &SandboxProfile) -> Result<CommandSpec, SandboxError> {
        crate::program::out_of_reach(&self.program, profile)?;
        make_parents(profile)?;
        let name = format!("stewpot-{:032x}", rand::random::<u128>());
        let vars = Self::vars(&cmd, profile)?;
        let mut args = vec!["-c".to_string(), START.into(), "stewpot".into(), WATCH.into(), name.clone(), path_string(&self.program)?];
        args.extend(self.options(&name, &cmd, profile)?);
        args.push(cmd.program);
        args.extend(cmd.args);
        let mut env = client_env();
        let end = CommandSpec { program: path_string(&self.program)?, args: vec!["rm".into(), "-f".into(), name], cwd: "/".into(), env: env.clone(), stdin: None, after_kill: None };
        env.insert(VARS.into(), vars.trim_end().into());
        // Another shell may not let a job have a group of its own without a terminal.
        let shell = if Path::new("/bin/bash").exists() { "/bin/bash" } else { "/bin/sh" };
        Ok(CommandSpec { program: shell.into(), args, cwd: "/".into(), env, stdin: cmd.stdin, after_kill: Some(Box::new(end)) })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;
    use stewpot_core::sandbox::{run_command, ResourceLimits};
    use tokio_util::sync::CancellationToken;

    /// A client that writes down how it was started, and then does as `run` says.
    fn client(dir: &Path, run: &str) -> ContainerSandbox {
        let file = dir.join("client");
        std::fs::write(&file, format!("#!/bin/sh\nd={}\nif [ \"$1\" = rm ]; then env > \"$d/rm-env-$3\"; echo \"$3\" >> \"$d/removed\"; exit; fi\nprintf '%s\\n' \"$@\" > \"$d/args\"; cat /dev/fd/9 > \"$d/vars\"; env > \"$d/env\"\n{run}\n", dir.display())).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        ContainerSandbox::untried(Container { image: "debian:stable".into(), program: Some(file.display().to_string()), runtime: Some("runsc".into()) }).unwrap()
    }

    fn profile(write: &[&Path]) -> SandboxProfile {
        SandboxProfile {
            fixed: vec![],
            credentials: None,
            exceptions: vec![],
            refused: None,
            reached: None,
            read_roots: vec![],
            write_roots: write.iter().map(|p| p.to_path_buf()).collect(),
            deny_paths: vec![],
            denied: Default::default(),
            network: NetworkAccess::None,
            limits: ResourceLimits::default(),
        }
    }

    fn cmd(cwd: &Path, env: &[(&str, &str)]) -> CommandSpec {
        CommandSpec { program: "/bin/echo".into(), args: vec!["two words".into(), "$HOME".into()], cwd: cwd.into(), env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), stdin: Some(b"in".to_vec()), after_kill: None }
    }

    fn folders() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("tool")).unwrap();
        std::fs::create_dir_all(root.join("a, b/deep/shut")).unwrap();
        std::fs::write(root.join("a, b/key"), "secret").unwrap();
        (dir, root.join("tool"), root.join("a, b"))
    }

    #[tokio::test]
    async fn a_command_gets_a_container_with_its_places() {
        let (_dir, tool, ws) = folders();
        let sb = client(&tool, "cat; exit 7");
        let mut p = profile(&[&ws]);
        p.deny_paths = vec![ws.join("deep/shut"), ws.join("key"), tool.join("elsewhere"), "/etc".into()];
        p.limits.memory_bytes = Some(1 << 40);
        let run = sb.wrap(cmd(&ws, &[("TOKEN", "it's $HOME `x`"), ("LD_PRELOAD", "/evil"), ("HOME", "/home/me")]), &p).unwrap();
        let out = run_command(&run, &p.limits, &CancellationToken::new(), None).await.unwrap();
        assert_eq!((out.status, out.output.as_str()), (Some(7), "in"));
        let args = std::fs::read_to_string(tool.join("args")).unwrap();
        let shown = |p: &Path| p.display().to_string();
        let empty = sb.empty.path().canonicalize().unwrap();
        for want in [
            "--network=none".to_string(),
            "--runtime=runsc".into(),
            "--read-only".into(),
            "--cap-drop=ALL".into(),
            format!("--memory={}", 1u64 << 40),
            format!("--workdir={}", shown(&ws)),
            format!("--mount=type=bind,\"src={0}\",\"dst={0}\"", shown(&ws)),
            // What lies above something closed is held in place.
            format!("--mount=type=bind,\"src={0}\",\"dst={0}\"", shown(&ws.join("deep"))),
            format!("--mount=type=tmpfs,\"dst={}\",tmpfs-mode=0555", shown(&ws.join("deep/shut"))),
            format!("--mount=type=bind,src={},\"dst={}\",readonly", shown(&empty), shown(&ws.join("key"))),
        ] {
            assert!(args.lines().any(|l| l == want), "{want}\n{args}");
        }
        assert!(args.ends_with("debian:stable\n/bin/echo\ntwo words\n$HOME\n"), "{args}");
        let podman = ContainerSandbox { podman: true, ..sb.clone() }.options("x", &cmd(&ws, &[]), &p).unwrap();
        assert!(podman.iter().any(|a| a.ends_with(",tmpfs-mode=0555,notmpcopyup")), "{podman:?}");
        // What the container does not have needs no cover.
        assert_eq!(args.matches("--mount").count(), 4, "{args}");
        // The variables are for the command alone, and nobody sees them among the arguments.
        assert_eq!(std::fs::read_to_string(tool.join("vars")).unwrap(), "LD_PRELOAD=/evil\nTOKEN=it's $HOME `x`\nHOME=/tmp\n");
        let env = std::fs::read_to_string(tool.join("env")).unwrap();
        assert!(!env.contains("TOKEN") && !env.contains("evil") && !args.contains("TOKEN"), "{env}{args}");
    }

    #[test]
    fn a_container_does_not_do_what_it_cannot_hold() {
        let (_dir, tool, ws) = folders();
        let sb = client(&tool, "");
        let said = |p: &SandboxProfile, env: &[(&str, &str)]| sb.wrap(cmd(&ws, env), p).map(|_| String::new()).unwrap_or_else(|e| e.0);
        let mut p = profile(&[&ws]);
        assert_eq!(said(&p, &[]), "");
        p.network = NetworkAccess::Hosts(vec!["example.com".into()]);
        assert!(said(&p, &[]).contains("cannot be held to some hosts"));
        p.network = NetworkAccess::None;
        assert!(said(&p, &[("A", "one\nB=two")]).contains("line break"));
        // Whoever can write to the client is not held by it, also where only a link on the way to it is theirs.
        assert!(said(&profile(&[&tool]), &[]).contains("could be changed by one"));
        let (way, away) = (ws.join("way"), tempfile::tempdir().unwrap());
        std::os::unix::fs::symlink(tool.join("client"), &way).unwrap();
        std::os::unix::fs::symlink(&way, away.path().join("docker")).unwrap();
        let linked = ContainerSandbox { program: away.path().join("docker"), ..sb.clone() };
        assert!(linked.wrap(cmd(&ws, &[]), &profile(&[&ws])).unwrap_err().0.contains("could be changed by one"));
        assert!(linked.wrap(cmd(&ws, &[]), &profile(&[&tool])).unwrap_err().0.contains("could be changed by one"));
        // Or a link in place of one of its folders.
        std::os::unix::fs::symlink(&tool, ws.join("tools")).unwrap();
        let linked = ContainerSandbox { program: ws.join("tools/client"), ..sb.clone() };
        assert!(linked.wrap(cmd(&ws, &[]), &profile(&[&ws])).unwrap_err().0.contains("could be changed by one"));
        assert!(linked.wrap(cmd(&ws, &[]), &profile(&[])).is_ok());
        let open = |image: &str, program: &str, runtime: Option<&str>| ContainerSandbox::untried(Container { image: image.into(), program: Some(program.into()), runtime: runtime.map(String::from) }).unwrap_err();
        assert!(open("--privileged", "docker", None).contains("not the name of a container image"));
        assert!(open("debian", "docker", Some("a b")).contains("container runtime"));
        assert!(open("debian", "bin/docker", None).contains("whole path"));
    }

    #[tokio::test]
    async fn a_container_ends_with_its_client() {
        let (_dir, tool, ws) = folders();
        let sb = client(&tool, "sleep 60");
        let mut p = profile(&[&ws]);
        // Counting what a command uses finds processes by their parents, and ends those.
        p.limits.memory_bytes = Some(1 << 40);
        p.limits.wall = Duration::from_secs(2);
        let run = sb.wrap(cmd(&ws, &[]), &p).unwrap();
        let name = run.args[4].clone();
        let begun = std::time::Instant::now();
        let out = run_command(&run, &p.limits, &CancellationToken::new(), None).await.unwrap();
        assert!(out.timed_out && begun.elapsed() < Duration::from_secs(10), "the watch holds nothing of the command open");
        // It is gone already when the call returns: files that are put back next are not written over.
        // The watch may have said it as well by now.
        let said = std::fs::read_to_string(tool.join("removed")).unwrap_or_default();
        assert!(!said.is_empty() && said.lines().all(|l| l == name), "{said:?} {name}");
        // Without anybody to say so, as when Stewpot is killed, the watch sees to it.
        std::fs::remove_file(tool.join("removed")).unwrap();
        let run = sb.wrap(cmd(&ws, &[("TOKEN", "abc")]), &p).unwrap();
        let name = run.args[4].clone();
        let mut stewpot = std::process::Command::new("/bin/sh").args(["-c", "\"$@\" & wait", "sh", &run.program]).args(&run.args).env_clear().envs(&run.env).stdin(std::process::Stdio::null()).spawn().unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let removed = || std::fs::read_to_string(tool.join("removed")).is_ok_and(|t| t.lines().any(|l| l == name));
        assert!(!removed());
        stewpot.kill().unwrap();
        stewpot.wait().unwrap();
        for _ in 0..100 {
            if removed() {
                // The watch runs as long as the command, and anybody could look at its variables.
                let env = std::fs::read_to_string(tool.join(format!("rm-env-{name}"))).unwrap();
                assert!(env.contains("PATH") && !env.contains("TOKEN"), "{env}");
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the container was left behind");
    }
}
