//! The Linux Bubblewrap backend (`bubblewrap`).
//!
//! The command is wrapped as `bwrap <options> -- <program> <args...>`:
//!
//! - `--die-with-parent --new-session --unshare-all`, plus `--share-net` when the network is
//!   `Any` or `Hosts`.
//! - Reads: `--ro-bind / /` when `read_roots` is empty; otherwise `--ro-bind-try` of the
//!   system directories and each read root.
//! - `--dev /dev --proc /proc`.
//! - Writes: `--bind` of each write root (which must exist).
//! - `deny_paths` (POL-5), mounted last so they cover the binds: an existing directory gets an
//!   empty read-only `--tmpfs`; an existing file gets `--ro-bind /dev/null`. A deny path that
//!   does not exist when the command starts has nothing to hide and is skipped. Writable parent
//!   directories of a denied path are bound onto themselves so they cannot be renamed.
//! - `--chdir` to the command's working directory.
//!
//! With `Hosts`, the whole `bwrap` command runs through `nsenter` inside a private network
//! namespace where the filtering proxy's port is the only thing to connect to (see `netns`).
//! `--share-net` then shares that namespace, not the host's, so ignoring `HTTP(S)_PROXY` gets a
//! command nowhere (SBX-5). When the namespace cannot be created, the command does not run.
//!
//! Unless the network is `Any`, a seccomp filter also refuses Unix sockets, which no network
//! namespace covers and which could reach the likes of Docker (see `seccomp`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use stewpot_core::sandbox::{CommandSpec, NetworkAccess, Sandbox, SandboxError, SandboxProfile};

use crate::paths::canonicalize_lossy;
use crate::proxy::{HostFilterProxy, ProxyPool};

/// System directories bound read-only when `read_roots` is non-empty.
const SYSTEM_READ_PATHS: &[&str] =
    &["/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/etc", "/opt", "/nix/store", "/run/current-system"];

/// Find `bwrap` on the PATH of this process.
pub fn find_bwrap() -> Option<PathBuf> {
    find_program("bwrap")
}

/// Find a program on the PATH of this process.
pub(crate) fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|c| c.is_file())
}

/// Variables that the loader, the C library or a shell acts on by itself.
fn loads_code(name: &str) -> bool {
    const PREFIXES: &[&str] = &["LD_", "BASH_", "GLIBC_", "MALLOC_", "GCONV_", "NLSPATH", "LOCPATH", "HOSTALIASES"];
    PREFIXES.iter().any(|p| name.starts_with(p)) || matches!(name, "ENV" | "SHELLOPTS" | "BASHOPTS" | "PS4" | "IFS")
}

fn path_string(p: &Path) -> Result<String, SandboxError> {
    p.to_str()
        .map(str::to_string)
        .ok_or_else(|| SandboxError(format!("non-UTF-8 path cannot be sandboxed: {}", p.display())))
}

/// The Bubblewrap backend. See the module docs.
///
/// Like [`SeatbeltSandbox`](crate::SeatbeltSandbox), it starts one egress proxy per distinct
/// host set from its [`ProxyPool`] on first use.
#[derive(Clone, Debug)]
pub struct BubblewrapSandbox {
    bwrap: PathBuf,
    proxies: Arc<ProxyPool>,
}

impl BubblewrapSandbox {
    /// A backend using the `bwrap` found on PATH, or `None` when there is none.
    pub fn detect() -> Option<Self> {
        find_bwrap().map(Self::with_program)
    }

    /// A backend using the `bwrap` at `program`, with its own proxy pool.
    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        BubblewrapSandbox { bwrap: program.into(), proxies: Arc::new(ProxyPool::new()) }
    }

    /// Use `pool` for egress proxies.
    pub fn with_proxy_pool(mut self, pool: Arc<ProxyPool>) -> Self {
        self.proxies = pool;
        self
    }

    /// The `bwrap` program this backend runs.
    pub fn program(&self) -> &Path {
        &self.bwrap
    }

    /// The `bwrap` arguments (everything after the program name) for `cmd` under `profile`.
    pub fn build_args(&self, cmd: &CommandSpec, profile: &SandboxProfile) -> Result<Vec<String>, SandboxError> {
        let mut a: Vec<String> = ["--die-with-parent", "--new-session", "--unshare-all"].map(String::from).to_vec();
        let net = match &profile.network {
            NetworkAccess::Any => true,
            NetworkAccess::Hosts(h) => !h.is_empty() || profile.credentials.is_some() || profile.refused.is_some(),
            NetworkAccess::None => profile.credentials.is_some() || profile.refused.is_some(),
        };
        if net {
            a.push("--share-net".into());
        }

        if profile.read_roots.is_empty() {
            a.extend(["--ro-bind", "/", "/"].map(String::from));
        } else {
            let mut roots: Vec<String> = SYSTEM_READ_PATHS.iter().map(|s| s.to_string()).collect();
            for r in &profile.read_roots {
                roots.push(path_string(&canonicalize_lossy(r)?)?);
            }
            for r in roots {
                a.extend(["--ro-bind-try".to_string(), r.clone(), r]);
            }
        }
        a.extend(["--dev", "/dev", "--proc", "/proc"].map(String::from));

        let mut write_roots = Vec::new();
        for w in &profile.write_roots {
            let w = canonicalize_lossy(w)?;
            if !w.exists() {
                return Err(SandboxError(format!("write root does not exist: {}", w.display())));
            }
            let s = path_string(&w)?;
            a.extend(["--bind".to_string(), s.clone(), s]);
            write_roots.push(w);
        }

        // Sorted so a parent comes before its children. A path below a denied directory is
        // already hidden, and mounting over it inside the read-only tmpfs would fail.
        let mut denies = BTreeSet::new();
        for d in &profile.deny_paths {
            let d = canonicalize_lossy(d)?;
            if d.exists() {
                denies.insert(d);
            }
        }
        let mut open = BTreeMap::new();
        for (e, write) in &profile.exceptions {
            let e = canonicalize_lossy(e)?;
            // One that is not inside a denied path needs nothing here.
            if e.exists() && e.ancestors().any(|p| denies.contains(p)) {
                open.insert(e, *write);
            }
        }
        // The exception was asked for by name.
        denies.retain(|d| !open.contains_key(d));
        let all = denies.clone();
        // Below a denied path everything is hidden already, unless an exception lies between.
        denies.retain(|d| match d.ancestors().skip(1).find(|p| all.contains(*p) || open.contains_key(*p)) {
            Some(p) => open.contains_key(p),
            None => true,
        });

        // A mount point cannot be renamed, but its parent directories can, which would leave
        // the denied path under a new name for the next command. Pin each writable parent by
        // making it a mount point as well.
        let mut pins = BTreeSet::new();
        for d in &denies {
            let parents = d.ancestors().skip(1);
            pins.extend(
                parents
                    .filter(|p| write_roots.iter().any(|w| p.starts_with(w)) && !write_roots.iter().any(|w| w == p))
                    .map(Path::to_path_buf),
            );
        }
        for p in &pins {
            let s = path_string(p)?;
            a.extend(["--bind".to_string(), s.clone(), s]);
        }

        // A path before what is inside it. Folders that hold an exception become read-only at the
        // end, as its mount point has to be made in them first.
        let mut later = vec![];
        let mut mounts: Vec<(&PathBuf, Option<bool>)> = denies.iter().map(|d| (d, None)).chain(open.iter().map(|(e, w)| (e, Some(*w)))).collect();
        mounts.sort();
        for (d, how) in mounts {
            let s = path_string(d)?;
            match how {
                Some(write) => a.extend([if write { "--bind" } else { "--ro-bind" }.to_string(), s.clone(), s]),
                None if !d.is_dir() => a.extend(["--ro-bind".to_string(), "/dev/null".to_string(), s]),
                None => {
                    a.extend(["--tmpfs".to_string(), s.clone()]);
                    if open.keys().any(|e| e.starts_with(d)) {
                        later.push(s);
                    } else {
                        a.extend(["--remount-ro".to_string(), s]);
                    }
                }
            }
        }
        for s in later {
            a.extend(["--remount-ro".to_string(), s]);
        }

        a.extend(["--chdir".to_string(), path_string(&cmd.cwd)?, "--".to_string(), cmd.program.clone()]);
        a.extend(cmd.args.iter().cloned());
        Ok(a)
    }
}

impl Sandbox for BubblewrapSandbox {
    fn name(&self) -> &str {
        "bubblewrap"
    }

    fn is_enforcing(&self) -> bool {
        true
    }

    fn wrap(&self, cmd: CommandSpec, profile: &SandboxProfile) -> Result<CommandSpec, SandboxError> {
        let hosts = matches!(&profile.network, NetworkAccess::Hosts(h) if !h.is_empty());
        let mut profile = profile.clone();
        if !hosts && find_program("nsenter").is_none() {
            // Without it there is only no network at all, and nobody to say what was refused.
            profile.refused = None;
        }
        let profile = &profile;
        let mut args = self.build_args(&cmd, profile)?;
        let mut program = path_string(&self.bwrap)?;
        #[cfg(target_os = "linux")]
        if profile.network != NetworkAccess::Any {
            args.splice(0..0, ["--seccomp".to_string(), "3".to_string()]);
        }
        let mut env = cmd.env;
        // The programs below run outside the sandbox. These could make them load or run something, so
        // only the program inside gets them.
        for k in env.keys().filter(|k| loads_code(k)).cloned().collect::<Vec<_>>() {
            let v = env.remove(&k).unwrap_or_default();
            args.splice(0..0, ["--setenv".to_string(), k, v]);
        }
        let isolated = profile.network != NetworkAccess::Any;
        let proxy = match (&profile.credentials, &profile.network) {
            (Some(c), network) => Some(HostFilterProxy::start_for(network, c, profile.reached.as_ref(), isolated)?),
            (None, NetworkAccess::Hosts(h)) if profile.refused.is_some() || profile.reached.is_some() && !h.is_empty() => {
                Some(HostFilterProxy::start_noting(h, profile, true)?)
            }
            (None, NetworkAccess::Hosts(h)) if h.is_empty() => None,
            (None, NetworkAccess::Hosts(h)) => Some(self.proxies.get_isolated(h)?),
            (None, NetworkAccess::None) => profile.refused.as_ref().map(|_| HostFilterProxy::start_noting(&[], profile, true)).transpose()?,
            (None, NetworkAccess::Any) => None,
        };
        if let Some(proxy) = proxy {
            env.remove("NO_PROXY");
            env.remove("no_proxy");
            env.extend(proxy.proxy_env());
            if isolated {
                let pid = proxy.netns_pid().ok_or_else(|| SandboxError("the egress proxy is not isolated".into()))?;
                let nsenter = find_program("nsenter")
                    .ok_or_else(|| SandboxError("limiting network hosts needs `nsenter` (util-linux)".into()))?;
                let mut outer: Vec<String> =
                    ["--user", "--net", "--preserve-credentials", "--target"].map(String::from).to_vec();
                outer.extend([pid.to_string(), "--".into(), program]);
                outer.append(&mut args);
                program = path_string(&nsenter)?;
                args = outer;
            }
        }
        #[cfg(target_os = "linux")]
        if profile.network != NetworkAccess::Any {
            let filter =
                crate::seccomp::filter_path().map_err(|e| SandboxError(format!("cannot create seccomp filter: {e}")))?;
            // `sh` only opens the filter as descriptor 3; everything else is passed through as is.
            let mut outer: Vec<String> = ["-c", r#"exec 3<"$0" && exec "$@""#].map(String::from).to_vec();
            outer.extend([filter, program]);
            outer.append(&mut args);
            program = "/bin/sh".into();
            args = outer;
        }
        Ok(CommandSpec { program, args, cwd: cmd.cwd, env, stdin: cmd.stdin })
    }
}

// Profile tests use POSIX paths; these backends only run on macOS and Linux.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use stewpot_core::sandbox::ResourceLimits;

    fn cmd() -> CommandSpec {
        CommandSpec {
            program: "cat".into(),
            args: vec!["a b".into()],
            cwd: "/work".into(),
            env: BTreeMap::new(),
            stdin: None,
        }
    }

    fn profile(network: NetworkAccess) -> SandboxProfile {
        SandboxProfile {
            credentials: None,
            exceptions: vec![],
            refused: None,
            reached: None,
            read_roots: vec![],
            write_roots: vec![],
            deny_paths: vec![],
            network,
            limits: ResourceLimits::default(),
        }
    }

    fn pos(args: &[String], needle: &[&str]) -> Option<usize> {
        args.windows(needle.len()).position(|w| w.iter().zip(needle).all(|(a, b)| a == b))
    }

    #[test]
    fn base_argv_without_network() {
        let sb = BubblewrapSandbox::with_program("/usr/bin/bwrap");
        let a = sb.build_args(&cmd(), &profile(NetworkAccess::None)).unwrap();
        assert_eq!(
            a,
            [
                "--die-with-parent", "--new-session", "--unshare-all", "--ro-bind", "/", "/", "--dev", "/dev", "--proc",
                "/proc", "--chdir", "/work", "--", "cat", "a b"
            ]
        );
    }

    #[test]
    fn network_shared_only_for_any_or_hosts() {
        let sb = BubblewrapSandbox::with_program("/usr/bin/bwrap");
        let any = sb.build_args(&cmd(), &profile(NetworkAccess::Any)).unwrap();
        assert!(any.contains(&"--share-net".to_string()));
        let hosts = sb.build_args(&cmd(), &profile(NetworkAccess::Hosts(vec!["a.com".into()]))).unwrap();
        assert!(hosts.contains(&"--share-net".to_string()));
        let empty = sb.build_args(&cmd(), &profile(NetworkAccess::Hosts(vec![]))).unwrap();
        assert!(!empty.contains(&"--share-net".to_string()));
    }

    #[test]
    fn write_roots_and_denies_are_mounted_in_order() {
        let ws = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(ws.path()).unwrap();
        std::fs::create_dir(root.join("secrets")).unwrap();
        std::fs::write(root.join(".env"), "X=1").unwrap();
        let mut p = profile(NetworkAccess::None);
        p.write_roots = vec![ws.path().to_path_buf()];
        p.deny_paths = vec![ws.path().join("secrets"), ws.path().join(".env"), ws.path().join("missing")];
        let sb = BubblewrapSandbox::with_program("/usr/bin/bwrap");
        let a = sb.build_args(&cmd(), &p).unwrap();
        let r = root.to_str().unwrap();
        let s = root.join("secrets");
        let s = s.to_str().unwrap();
        let e = root.join(".env");
        let e = e.to_str().unwrap();
        let bind = pos(&a, &["--bind", r, r]).expect("write root bound");
        let tmpfs = pos(&a, &["--tmpfs", s, "--remount-ro", s]).expect("deny dir hidden");
        let null = pos(&a, &["--ro-bind", "/dev/null", e]).expect("deny file hidden");
        assert!(pos(&a, &["--ro-bind", "/", "/"]).unwrap() < bind);
        assert!(bind < tmpfs && bind < null);
        assert!(!a.iter().any(|x| x.ends_with("missing")));
    }

    #[test]
    fn read_roots_replace_the_root_bind() {
        let mut p = profile(NetworkAccess::None);
        p.read_roots = vec![PathBuf::from("/nonexistent-src")];
        let a = BubblewrapSandbox::with_program("bwrap").build_args(&cmd(), &p).unwrap();
        assert!(pos(&a, &["--ro-bind", "/", "/"]).is_none());
        assert!(pos(&a, &["--ro-bind-try", "/usr", "/usr"]).is_some());
        assert!(pos(&a, &["--ro-bind-try", "/nonexistent-src", "/nonexistent-src"]).is_some());
    }

    #[test]
    fn missing_write_root_is_an_error() {
        let mut p = profile(NetworkAccess::None);
        p.write_roots = vec![PathBuf::from("/nonexistent-stewpot-root")];
        assert!(BubblewrapSandbox::with_program("bwrap").build_args(&cmd(), &p).is_err());
    }

    #[test]
    fn wrap_runs_bwrap_directly_with_any_network() {
        let sb = BubblewrapSandbox::with_program("/usr/bin/bwrap");
        let w = sb.wrap(cmd(), &profile(NetworkAccess::Any)).unwrap();
        assert_eq!(w.program, "/usr/bin/bwrap");
        assert!(!w.env.contains_key("HTTPS_PROXY"));
        assert_eq!(w.args.last().map(String::as_str), Some("a b"));
    }

    #[cfg(target_os = "linux")]
    mod linux {
        use super::*;
        use stewpot_core::sandbox::{allowlisted_env, run_command};
        use tokio_util::sync::CancellationToken;

        #[tokio::test]
        async fn confines_writes_when_bwrap_is_installed() {
            let Some(sb) = BubblewrapSandbox::detect() else {
                eprintln!("bwrap not installed; skipping");
                return;
            };
            let ws = tempfile::tempdir().unwrap();
            let other = tempfile::tempdir().unwrap();
            let mut p = profile(NetworkAccess::None);
            p.write_roots = vec![ws.path().to_path_buf()];
            let run = |path: PathBuf| {
                let sb = sb.clone();
                let p = p.clone();
                async move {
                    let c = CommandSpec {
                        program: "touch".into(),
                        args: vec![path.to_string_lossy().into_owned()],
                        cwd: std::env::temp_dir(),
                        env: allowlisted_env(&[]),
                        stdin: None,
                    };
                    let w = sb.wrap(c, &p).unwrap();
                    run_command(&w, &p.limits, &CancellationToken::new(), None).await.unwrap()
                }
            };
            let inside = run(ws.path().join("ok")).await;
            if inside.status != Some(0) {
                eprintln!("bwrap cannot run here (user namespaces disabled?): {}", inside.output);
                return;
            }
            assert!(ws.path().join("ok").exists());
            let outside = run(other.path().join("no")).await;
            assert_ne!(outside.status, Some(0));
            assert!(!other.path().join("no").exists());
        }
    }
}
