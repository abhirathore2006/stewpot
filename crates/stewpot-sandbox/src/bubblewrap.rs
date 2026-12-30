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
//! - Denied patterns (POL-5): everything they match when the command starts is found and hidden in the
//!   same way, or bound read-only for a rule about writing. A mount needs something to cover, so a
//!   file that appears while the command runs is not covered until the next one. When not every
//!   match can be found, the command does not run.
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

use crate::paths::{canonicalize_lossy, place};
use crate::proxy::ProxyPool;
use crate::search::{find, Budget};

/// System directories bound read-only when `read_roots` is non-empty.
const SYSTEM_READ_PATHS: &[&str] =
    &["/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/etc", "/opt", "/nix/store", "/run/current-system"];

/// Find `bwrap` on the PATH of this process.
pub fn find_bwrap() -> Option<PathBuf> {
    find_program("bwrap")
}

/// Find a program that makes the sandbox: where the system keeps it, else on the PATH of this process.
pub(crate) fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    find_in(name, &["/usr/bin", "/bin", "/usr/local/bin", "/run/current-system/sw/bin"], &path, std::env::current_dir().ok().as_deref())
}

/// A folder of PATH in the project, such as `node_modules/.bin`, does not count: the agent could put its own there.
fn find_in(name: &str, system: &[&str], path: &std::ffi::OsStr, project: Option<&Path>) -> Option<PathBuf> {
    let project = project.and_then(|p| p.canonicalize().ok());
    let outside = |c: &PathBuf| c.is_absolute() && c.canonicalize().is_ok_and(|c| !project.as_ref().is_some_and(|p| c.starts_with(p)));
    system.iter().map(|d| Path::new(d).join(name)).find(|c| c.is_file())
        .or_else(|| std::env::split_paths(path).map(|d| d.join(name)).filter(|c| c.is_file()).find(outside))
}

/// Variables that the loader, the C library or a shell acts on by itself.
fn loads_code(name: &str) -> bool {
    const PREFIXES: &[&str] = &["LD_", "BASH_", "GLIBC_", "MALLOC_", "GCONV_", "NLSPATH", "LOCPATH", "HOSTALIASES"];
    PREFIXES.iter().any(|p| name.starts_with(p)) || matches!(name, "ENV" | "SHELLOPTS" | "BASHOPTS" | "PS4" | "IFS")
}

pub(crate) fn path_string(p: &Path) -> Result<String, SandboxError> {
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
                roots.push(path_string(&place(profile, r)?)?);
            }
            for r in roots {
                a.extend(["--ro-bind-try".to_string(), r.clone(), r]);
            }
        }
        a.extend(["--dev", "/dev", "--proc", "/proc"].map(String::from));

        let mut write_roots = Vec::new();
        for w in &profile.write_roots {
            let w = place(profile, w)?;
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

        let matches = matches(profile, Budget::default())?;
        // Nothing opens what a pattern closes, or what is in it.
        let shut = |p: &Path| p.ancestors().any(|a| matches.get(a) == Some(&false));
        denies.retain(|d| !shut(d));
        open.retain(|e, _| !shut(e));
        for (e, write) in open.iter_mut() {
            *write &= !e.ancestors().any(|a| matches.contains_key(a));
        }
        // What is in a denied folder is hidden with it, unless an exception lies between.
        let hidden = |p: &Path| p.ancestors().skip(1).find(|a| denies.contains(*a) || open.contains_key(*a)).is_some_and(|a| denies.contains(a));
        let writable = |p: &Path| write_roots.iter().any(|w| p.starts_with(w)) || p.ancestors().any(|a| open.get(a) == Some(&true));
        let patterns: Vec<(PathBuf, bool)> =
            matches.iter().filter(|(p, only_writing)| !denies.contains(*p) && !open.contains_key(*p) && !hidden(p) && (!**only_writing || writable(p))).map(|(p, w)| (p.clone(), *w)).collect();

        // A mount point cannot be renamed, but its parent directories can, which would leave
        // the denied path under a new name for the next command. Pin each writable parent by
        // making it a mount point as well.
        let mut pins = BTreeSet::new();
        for d in denies.iter().chain(patterns.iter().map(|p| &p.0)) {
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
        mounts.extend(patterns.iter().map(|(p, only_writing)| (p, only_writing.then_some(false))));
        // An exception that can be written is mounted over the pins, so it gets its own.
        let there: BTreeMap<_, _> = mounts.iter().copied().collect();
        let mut held = BTreeSet::new();
        for d in there.keys() {
            let between: Vec<_> = d.ancestors().skip(1).take_while(|a| !there.contains_key(&a.to_path_buf())).map(Path::to_path_buf).collect();
            let above = between.last().unwrap_or(d).parent().map(Path::to_path_buf);
            if above.is_some_and(|a| there.get(&a) == Some(&Some(true))) {
                held.extend(between);
            }
        }
        mounts.extend(held.iter().map(|p| (p, Some(true))));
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

/// The most matches of patterns that are hidden one by one.
const MOST_MATCHES: usize = 2000;

/// What denied patterns match now, and whether that is closed for writing only. An error when not all
/// of it can be found or hidden: a command would then read what a rule closes.
pub(crate) fn matches(profile: &SandboxProfile, budget: Budget) -> Result<BTreeMap<PathBuf, bool>, SandboxError> {
    if profile.denied.paths.is_empty() {
        return Ok(BTreeMap::new());
    }
    let whole = [PathBuf::from("/")];
    let mut shown = [profile.read_roots.as_slice(), profile.write_roots.as_slice()].concat();
    shown.extend(profile.exceptions.iter().map(|e| e.0.clone()));
    let skip = [&["/dev", "/proc", "/sys"], SYSTEM_READ_PATHS].concat();
    let found = find(&profile.denied, if profile.read_roots.is_empty() { &whole } else { &shown }, &skip, budget)?;
    let advice = "Name a smaller place in the rule, such as `workspace/*.env`, or name the files without `*`";
    if let Some(glob) = found.unfinished {
        return Err(SandboxError(format!("the deny rule for {glob} cannot be enforced here, so nothing was run: there is too much to look through, or a folder that cannot be read. {advice}")));
    }
    if found.matches.len() > MOST_MATCHES {
        return Err(SandboxError(format!("the deny rules match {} files, more than the {MOST_MATCHES} that can be hidden from a command, so nothing was run. {advice}", found.matches.len())));
    }
    Ok(found.matches)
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
        if !profile.open_network() {
            args.splice(0..0, ["--seccomp".to_string(), "3".to_string()]);
        }
        let mut env = cmd.env;
        // The programs below run outside the sandbox. These could make them load or run something, so
        // only the program inside gets them.
        for k in env.keys().filter(|k| loads_code(k)).cloned().collect::<Vec<_>>() {
            let v = env.remove(&k).unwrap_or_default();
            args.splice(0..0, ["--setenv".to_string(), k, v]);
        }
        let isolated = !profile.open_network();
        let proxy = self.proxies.for_command(profile, isolated)?;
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
        if !profile.open_network() {
            let filter =
                crate::seccomp::filter_path().map_err(|e| SandboxError(format!("cannot create seccomp filter: {e}")))?;
            // `sh` only opens the filter as descriptor 3; everything else is passed through as is.
            let mut outer: Vec<String> = ["-c", r#"exec 3<"$0" && exec "$@""#].map(String::from).to_vec();
            outer.extend([filter, program]);
            outer.append(&mut args);
            program = "/bin/sh".into();
            args = outer;
        }
        Ok(CommandSpec { program, args, cwd: cmd.cwd, env, stdin: cmd.stdin, after_kill: None })
    }
}

// Profile tests use POSIX paths; these backends only run on macOS and Linux.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use stewpot_core::sandbox::ResourceLimits;

    /// What makes the sandbox runs outside it, so the project must not bring it.
    #[test]
    fn no_program_of_the_project_makes_the_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        let folder = |n: &str| {
            let d = dir.path().join(n);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("bwrap"), "").unwrap();
            d
        };
        let (system, own, theirs) = (folder("system"), folder("own"), folder("project/node_modules/.bin"));
        let project = dir.path().join("project");
        let path = std::env::join_paths([Path::new("."), &theirs, &own]).unwrap();
        let find = |system: &[&str], path: &std::ffi::OsStr| find_in("bwrap", system, path, Some(&project));
        assert_eq!(find(&[system.to_str().unwrap()], &path), Some(system.join("bwrap")));
        assert_eq!(find(&["/nowhere"], &path), Some(own.join("bwrap")));
        assert_eq!(find(&[], theirs.as_os_str()), None);
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&theirs, &link).unwrap();
            assert_eq!(find(&[], link.as_os_str()), None);
        }
    }

    fn cmd() -> CommandSpec {
        CommandSpec {
            program: "cat".into(),
            args: vec!["a b".into()],
            cwd: "/work".into(),
            env: BTreeMap::new(),
            stdin: None,
            after_kill: None,
        }
    }

    fn profile(network: NetworkAccess) -> SandboxProfile {
        SandboxProfile {
            fixed: vec![],
            credentials: None,
            exceptions: vec![],
            refused: None,
            reached: None,
            read_roots: vec![],
            write_roots: vec![],
            deny_paths: vec![],
            denied: Default::default(),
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
    fn patterns_are_looked_up_in_exceptions_too() {
        let t = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(t.path()).unwrap();
        std::fs::create_dir_all(at.join("closed/tool")).unwrap();
        std::fs::write(at.join("closed/tool/a.key"), "").unwrap();
        let mut p = profile(NetworkAccess::None);
        p.read_roots = vec!["/usr".into()];
        p.exceptions = vec![(at.join("closed/tool"), true)];
        p.denied.paths = vec![stewpot_core::denied::ClosedPattern { glob: format!("{}/closed/tool/*.key", at.display()), only_writing: false }];
        assert!(matches(&p, Budget::default()).unwrap().contains_key(&at.join("closed/tool/a.key")));
    }

    #[test]
    fn what_is_closed_in_an_exception_stays_where_it_is() {
        let t = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(t.path()).unwrap();
        std::fs::create_dir_all(at.join("closed/tool/prod/deep")).unwrap();
        std::fs::write(at.join("closed/tool/prod/deep/key"), "").unwrap();
        let s = |p: &str| at.join(p).display().to_string();
        let mut p = profile(NetworkAccess::None);
        p.deny_paths = vec![at.join("closed"), at.join("closed/tool/prod/deep/key")];
        for write in [true, false] {
            p.exceptions = vec![(at.join("closed/tool"), write)];
            let args = BubblewrapSandbox::with_program("/usr/bin/bwrap").build_args(&cmd(), &p).unwrap();
            let bind = |f: &str| pos(&args, &["--bind", &s(f), &s(f)]);
            let key = pos(&args, &["--ro-bind", "/dev/null", &s("closed/tool/prod/deep/key")]).unwrap();
            if write {
                let order = ["closed/tool", "closed/tool/prod", "closed/tool/prod/deep"].map(|f| bind(f).unwrap());
                assert!(order.is_sorted() && order[2] < key, "{args:?}");
            } else {
                assert!(bind("closed/tool/prod").is_none(), "nothing is opened by it: {args:?}");
            }
        }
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
                        after_kill: None,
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
