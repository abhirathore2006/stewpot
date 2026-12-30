//! The macOS Seatbelt backend (`seatbelt`).
//!
//! The command is wrapped as `/usr/bin/sandbox-exec -p <profile> -- <program> <args...>`
//! with an SBPL profile generated from the [`SandboxProfile`]:
//!
//! - `(deny default)`, then the process, sysctl, IPC and Mach services ordinary CLI tools
//!   need. Mach services are listed one by one: a blanket `mach-lookup` would let a command
//!   resolve names through `mDNSResponder` (a DNS exfiltration channel) or ask other daemons
//!   to act for it.
//! - The arguments and environment of other processes, which macOS otherwise shows to every
//!   process of the same user, are out of reach. That takes both denies below, `process-info*`
//!   written out although it is the default, and `kern.procargs`: either one alone does nothing
//!   (macOS 26.2). This is not documented, so a test tries the theft.
//! - Reads: everything when `read_roots` is empty; otherwise the read roots, the write roots,
//!   the program and the system locations binaries and the dynamic linker need. Metadata
//!   (`stat`) stays readable everywhere so path resolution works.
//! - Writes: only under `write_roots`, plus `/dev/null`, `/dev/zero`, `/dev/tty`,
//!   `/dev/dtracehelper`, `/dev/stdout`, `/dev/stderr`, `/dev/fd/*` and pseudo-terminals.
//!   No temporary directory is writable by default: put the scratch root (SCR-2) in
//!   `write_roots` and point `TMPDIR` at it.
//! - `deny_paths` (POL-5): `(deny file-read* file-write* process-exec ...)` placed after every
//!   allow, so the deny wins. The ancestors of a deny path cannot be renamed or deleted,
//!   which would otherwise move the protected file out from under the rule.
//! - Denied patterns (POL-5) become regular expressions, after everything else, so nothing opens
//!   what they match. That covers files made later. Seatbelt compares paths without regard to
//!   letter case and to how accents are written. The folders above each match that is there
//!   now cannot be renamed, as above. When there is too much to look through, no folder that a
//!   match may be in can be renamed or deleted.
//! - Network: `None` denies all network; `Any` allows all; `Hosts` allows only outbound
//!   connections to the loopback port of a [`HostFilterProxy`](crate::HostFilterProxy) and
//!   sets `HTTP(S)_PROXY`/`ALL_PROXY` (both cases) in the command environment.
//!
//! All paths are canonicalized (`/var` → `/private/var`, `/tmp` → `/private/tmp`), because
//! Seatbelt matches the resolved path. Deny paths are matched both canonical and as written.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use stewpot_core::sandbox::{CommandSpec, NetworkAccess, Sandbox, SandboxError, SandboxProfile};

use crate::paths::{canonicalize_lossy, place, rule_forms};
use crate::proxy::ProxyPool;
use crate::search::{find, Budget};

/// Location of `sandbox-exec` on macOS.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// System locations readable when `read_roots` is non-empty.
const SYSTEM_READ_PATHS: &[&str] = &[
    "/bin",
    "/sbin",
    "/usr",
    "/System",
    "/Library",
    "/private/etc",
    "/private/var/db/timezone",
    "/private/var/db/dyld",
    "/private/var/select",
    "/dev",
    "/opt/homebrew",
    "/Applications/Xcode.app",
    "/Library/Developer/CommandLineTools",
];

/// Mach services every profile may look up.
const BASE_MACH_SERVICES: &[&str] = &[
    "com.apple.system.opendirectoryd.libinfo",
    "com.apple.system.notification_center",
    "com.apple.system.logger",
    "com.apple.logd",
    "com.apple.diagnosticd",
    "com.apple.PowerManagement.control",
];

/// Extra Mach services for certificate validation when talking to the network (proxy or any).
const TLS_MACH_SERVICES: &[&str] = &[
    "com.apple.SecurityServer",
    "com.apple.trustd",
    "com.apple.trustd.agent",
    "com.apple.ocspd",
];

/// Extra Mach services for name resolution and network configuration (network `Any` only).
const NET_MACH_SERVICES: &[&str] = &[
    "com.apple.dnssd.service",
    "com.apple.mDNSResponder",
    "com.apple.networkd",
    "com.apple.SystemConfiguration.configd",
    "com.apple.SystemConfiguration.DNSConfiguration",
    "com.apple.nehelper",
    "com.apple.nesessionmanager.content-filter",
];

/// Quote `s` as an SBPL string literal, escaping `\` and `"`.
///
/// Control characters are refused rather than escaped: no legitimate path needs them and the
/// profile language's handling of them is not documented.
pub fn sbpl_string(s: &str) -> Result<String, SandboxError> {
    if let Some(c) = s.chars().find(|c| c.is_control()) {
        return Err(SandboxError(format!("control character {:?} in sandbox path {s:?}", c)));
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '\\' || c == '"' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    Ok(out)
}

fn path_str(p: &Path) -> Result<&str, SandboxError> {
    p.to_str().ok_or_else(|| SandboxError(format!("non-UTF-8 path cannot be sandboxed: {}", p.display())))
}

fn subpath(p: &Path) -> Result<String, SandboxError> {
    Ok(format!("(subpath {})", sbpl_string(path_str(p)?)?))
}

fn literal(p: &Path) -> Result<String, SandboxError> {
    Ok(format!("(literal {})", sbpl_string(path_str(p)?)?))
}

/// The regular expression for what a denied pattern matches, and for what lies in it.
fn regex(glob: &str) -> Result<String, SandboxError> {
    let mut out = String::from("^");
    for c in glob.chars() {
        match c {
            // Also over a line break in a name.
            '*' => out.push_str("(.|[^ -~])*"),
            // Characters outside ASCII are several bytes, and `é` can be two characters.
            '?' => out.push_str("(.|[^ -~])[^ -~]*"),
            // Would end the text of the expression.
            '"' => out.push('.'),
            c if c.is_control() => return Err(SandboxError(format!("control character {c:?} in the denied pattern {glob:?}"))),
            c if ".+()[]{}|^$\\".contains(c) => out.extend(['\\', c]),
            c => out.push(c),
        }
    }
    Ok(format!("(regex #\"{out}(/|$)\")"))
}

/// All that may be written.
fn written(profile: &SandboxProfile) -> impl Iterator<Item = &PathBuf> {
    profile.write_roots.iter().chain(profile.exceptions.iter().filter(|e| e.1).map(|e| &e.0))
}

/// Make the folders above a missing place that lies in another one that may be written. A command could otherwise
/// prepare such a folder elsewhere, with a link in it, and move it there: only what exists can be held in place.
pub(crate) fn make_parents(profile: &SandboxProfile) -> Result<(), SandboxError> {
    let all = written(profile).map(|p| canonicalize_lossy(p)).collect::<Result<Vec<_>, _>>()?;
    for p in all.iter().filter(|p| !p.exists() && all.iter().any(|o| o != *p && (o.is_dir() || o.parent().is_some_and(Path::is_dir)) && p.starts_with(o))) {
        let Some(d) = p.parent().filter(|d| !d.exists()) else { continue };
        match std::fs::create_dir_all(d) {
            // A file is in the way, and is held there.
            Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => {}
            r => r.map_err(|e| SandboxError(format!("cannot make {}: {e}", d.display())))?,
        }
    }
    Ok(())
}

/// Only terminals that the command made itself. In the user's others it could read what is typed, and type.
const TERMINALS: &str = "(deny file-read-data (regex #\"^/dev/ttys[0-9]+$\"))\n\
    (allow file-read-data file-write* (require-all (regex #\"^/dev/ttys[0-9]+$\") (extension \"com.apple.sandbox.pty\")))\n\
    (allow file-ioctl (regex #\"^/dev/ttys[0-9]+$\"))\n";

/// Rules for denied patterns. They are the last ones.
fn closed_patterns(profile: &SandboxProfile, budget: Budget) -> Result<String, SandboxError> {
    let mut p = String::new();
    let fits: Vec<_> = profile.denied.paths.iter().filter(|c| c.glob.starts_with(['/', '*', '?'])).collect();
    for c in &fits {
        let what = if c.only_writing { "file-write*" } else { "file-read* file-write* process-exec" };
        p.push_str(&format!("(deny {what} {})\n", regex(&c.glob)?));
    }
    let written: Vec<_> = written(profile).cloned().collect();
    if fits.is_empty() || written.is_empty() {
        return Ok(p);
    }
    // Only what can be written can be renamed.
    let found = find(&profile.denied, &written, &[], budget)?;
    let mut above = std::collections::BTreeSet::new();
    for m in found.matches.keys() {
        above.extend(m.ancestors().skip(1).filter(|a| a.parent().is_some()).map(Path::to_path_buf));
    }
    if !above.is_empty() {
        let rules: Vec<_> = above.iter().map(|a| literal(a)).collect::<Result<_, _>>()?;
        p.push_str(&format!("(deny file-write-unlink\n  {})\n", rules.join("\n  ")));
    }
    if found.unfinished.is_some() {
        for c in fits {
            let below = subpath(&canonicalize_lossy(Path::new(c.below()))?)?;
            p.push_str(&format!("(deny file-write-unlink (require-all (vnode-type DIRECTORY) {below}))\n"));
        }
    }
    Ok(p)
}

fn mach_rule(services: &[&str]) -> String {
    let names: Vec<String> = services.iter().map(|s| format!("(global-name \"{s}\")")).collect();
    format!("(allow mach-lookup {})\n", names.join(" "))
}

/// Find `program` the way `execvp` would, using the PATH from the command environment.
fn resolve_program(cmd: &CommandSpec) -> Option<PathBuf> {
    let p = Path::new(&cmd.program);
    if p.is_absolute() {
        return Some(p.to_path_buf());
    }
    if cmd.program.contains('/') {
        return Some(cmd.cwd.join(p));
    }
    let path = cmd.env.get("PATH")?;
    std::env::split_paths(path).map(|d| d.join(p)).find(|c| c.is_file())
}

/// Generate the SBPL profile for `cmd` under `profile`.
///
/// `proxy_port` is the loopback port of the egress proxy; it is used only when the network
/// is `Hosts` with at least one host. `Hosts` with no port, or with no hosts, is treated as
/// `None`.
pub fn build_profile(profile: &SandboxProfile, cmd: &CommandSpec, proxy_port: Option<u16>) -> Result<String, SandboxError> {
    let mut p = String::from("(version 1)\n(deny default)\n");
    p.push_str(
        "(allow process-exec)\n\
         (allow process-fork)\n\
         (allow signal (target same-sandbox))\n\
         (deny process-info*)\n\
         (allow process-info* (target same-sandbox))\n\
         (allow sysctl-read)\n\
         (deny sysctl-read (sysctl-name-prefix \"kern.procargs\"))\n\
         (allow pseudo-tty)\n\
         (allow ipc-posix-sem)\n\
         (allow ipc-posix-shm-read* (ipc-posix-name \"apple.shm.notification_center\"))\n\
         (allow iokit-open (iokit-registry-entry-class \"RootDomainUserClient\"))\n",
    );
    p.push_str(&mach_rule(BASE_MACH_SERVICES));

    // Reads.
    if profile.read_roots.is_empty() {
        p.push_str("(allow file-read*)\n");
    } else {
        p.push_str("(allow file-read-metadata)\n");
        let mut rules = vec!["(literal \"/\")".to_string()];
        for s in SYSTEM_READ_PATHS {
            rules.push(subpath(Path::new(s))?);
        }
        for r in profile.read_roots.iter().chain(&profile.write_roots) {
            let at = place(profile, r)?;
            rules.push(subpath(&at)?);
            if at != *r {
                rules.push(subpath(r)?);
            }
        }
        // Of a server (`refused`), somebody else may have named the program, so that opens nothing.
        if let Some(prog) = resolve_program(cmd).filter(|_| profile.refused.is_none()) {
            for f in rule_forms(&prog)? {
                rules.push(literal(&f)?);
            }
        }
        p.push_str(&format!("(allow file-read*\n  {})\n", rules.join("\n  ")));
    }

    // Writes.
    p.push_str(
        "(allow file-write* file-ioctl\n  \
         (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/tty\") (literal \"/dev/dtracehelper\")\n  \
         (literal \"/dev/stdout\") (literal \"/dev/stderr\") (literal \"/dev/ptmx\")\n  \
         (regex #\"^/dev/fd/[0-9]+$\"))\n",
    );
    p.push_str(TERMINALS);
    if !profile.write_roots.is_empty() {
        let mut rules = Vec::new();
        for w in &profile.write_roots {
            rules.push(subpath(&place(profile, w)?)?);
        }
        p.push_str(&format!("(allow file-write*\n  {})\n", rules.join("\n  ")));
    }

    // Network.
    let hosts_port = match &profile.network {
        NetworkAccess::Hosts(h) if !h.is_empty() => proxy_port,
        // The proxy lets through what a credential fits, also when no host is allowed.
        NetworkAccess::Hosts(_) | NetworkAccess::None if profile.credentials.is_some() || profile.refused.is_some() => proxy_port,
        NetworkAccess::Any if !profile.open_network() => proxy_port,
        _ => None,
    };
    match (&profile.network, hosts_port) {
        (NetworkAccess::Any, _) if profile.open_network() => {
            p.push_str("(allow network*)\n(allow system-socket)\n");
            p.push_str(&mach_rule(TLS_MACH_SERVICES));
            p.push_str(&mach_rule(NET_MACH_SERVICES));
        }
        (_, Some(port)) => {
            p.push_str("(deny network*)\n");
            p.push_str(&format!("(allow network-outbound (remote ip \"localhost:{port}\"))\n"));
            p.push_str(&mach_rule(TLS_MACH_SERVICES));
            // Programs such as `uv` read the system's proxy settings from it, and crash without. It
            // resolves no names and changes nothing for a program that is not root.
            p.push_str(&mach_rule(&["com.apple.SystemConfiguration.configd"]));
        }
        _ => p.push_str("(deny network*)\n"),
    }

    // Denies last, so they override every allow above.
    if !profile.deny_paths.is_empty() {
        let mut rules = Vec::new();
        for d in &profile.deny_paths {
            for f in rule_forms(d)? {
                rules.push(subpath(&f)?);
            }
        }
        p.push_str(&format!("(deny file-read* file-write* process-exec\n  {})\n", rules.join("\n  ")));
    }

    // What is open inside a denied folder, then what is denied inside that. The last rule wins.
    let mut nested: Vec<(PathBuf, Option<bool>)> = vec![];
    for (e, write) in &profile.exceptions {
        nested.extend(rule_forms(e)?.into_iter().map(|f| (f, Some(*write))));
    }
    for d in profile.deny_paths.iter().filter(|_| !profile.exceptions.is_empty()) {
        nested.extend(rule_forms(d)?.into_iter().map(|f| (f, None)));
    }
    // A path before what is inside it; of one path, the exception last, as it was asked for by name.
    nested.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    for (path, open) in nested {
        let to = subpath(&path)?;
        p.push_str(&match open {
            None => format!("(deny file-read* file-write* process-exec {to})\n"),
            Some(false) => format!("(allow file-read* process-exec {to})\n"),
            Some(true) => format!("(allow file-read* file-write* process-exec {to})\n"),
        });
    }
    // Programs such as Git look at each folder on the way to a file. They are told that these are there, as on
    // Linux, and nothing of what is in them.
    let mut above = std::collections::BTreeSet::new();
    for (e, _) in &profile.exceptions {
        for f in rule_forms(e)? {
            above.extend(f.ancestors().skip(1).filter(|a| a.parent().is_some()).map(Path::to_path_buf));
        }
    }
    if !above.is_empty() {
        let rules: Vec<_> = above.iter().map(|p| literal(p)).collect::<Result<_, _>>()?;
        p.push_str(&format!("(allow file-read-metadata\n  {})\n", rules.join("\n  ")));
    }
    p.push_str(&closed_patterns(profile, Budget::default())?);
    // What may be written stays where it is, and so does what is closed. With a link in place of the first, the next
    // command that gets this folder would get what the link leads to; the second would be open under another name.
    // On Linux these are mount points, which nothing can move. This comes after all that opens something.
    let mut stay = std::collections::BTreeSet::new();
    for place in written(profile).chain(&profile.deny_paths) {
        for f in rule_forms(place)? {
            stay.extend(f.ancestors().filter(|a| a.parent().is_some()).map(Path::to_path_buf));
        }
    }
    if !stay.is_empty() {
        let rules: Vec<_> = stay.iter().map(|p| literal(p)).collect::<Result<_, _>>()?;
        let rules = rules.join("\n  ");
        // One that is not there yet can be made, but not as a link.
        p.push_str(&format!("(deny file-write-unlink\n  {rules})\n(deny file-write-create (require-all (vnode-type SYMLINK) (require-any\n  {rules})))\n"));
    }
    Ok(p)
}

/// The Seatbelt backend. See the module docs.
///
/// Profiles with `NetworkAccess::Hosts` need an egress proxy. The sandbox owns a
/// [`ProxyPool`]: the first `wrap` with a given host set starts one proxy for it (on its own
/// thread, so `wrap` stays synchronous and works with or without a tokio runtime) and later
/// calls with the same set reuse it. Proxies stop when the last clone of the pool is dropped.
/// Share one pool between backends with [`SeatbeltSandbox::with_proxy_pool`].
#[derive(Clone, Debug)]
pub struct SeatbeltSandbox {
    exec: PathBuf,
    proxies: Arc<ProxyPool>,
}

impl Default for SeatbeltSandbox {
    fn default() -> Self {
        Self::new()
    }
}

impl SeatbeltSandbox {
    /// A Seatbelt backend using `/usr/bin/sandbox-exec` and its own proxy pool.
    pub fn new() -> Self {
        Self::with_proxy_pool(Arc::new(ProxyPool::new()))
    }

    /// A Seatbelt backend that takes egress proxies from `pool`.
    pub fn with_proxy_pool(pool: Arc<ProxyPool>) -> Self {
        SeatbeltSandbox { exec: PathBuf::from(SANDBOX_EXEC), proxies: pool }
    }

    /// True on macOS when `/usr/bin/sandbox-exec` exists.
    pub fn is_available() -> bool {
        cfg!(target_os = "macos") && Path::new(SANDBOX_EXEC).is_file()
    }

    /// The proxy pool this backend uses for `Hosts` profiles.
    pub fn proxy_pool(&self) -> &Arc<ProxyPool> {
        &self.proxies
    }
}

impl Sandbox for SeatbeltSandbox {
    fn name(&self) -> &str {
        "seatbelt"
    }

    fn is_enforcing(&self) -> bool {
        true
    }

    fn wrap(&self, cmd: CommandSpec, profile: &SandboxProfile) -> Result<CommandSpec, SandboxError> {
        if !self.exec.is_file() {
            return Err(SandboxError(format!("{} not found; the seatbelt backend needs macOS", self.exec.display())));
        }
        let proxy = self.proxies.for_command(profile, false)?;
        make_parents(profile)?;
        let sbpl = build_profile(profile, &cmd, proxy.as_ref().map(|p| p.port()))?;
        let mut env = cmd.env;
        if let Some(proxy) = &proxy {
            env.remove("NO_PROXY");
            env.remove("no_proxy");
            env.extend(proxy.proxy_env());
        }
        let mut args = vec!["-p".to_string(), sbpl, "--".to_string(), cmd.program];
        args.extend(cmd.args);
        Ok(CommandSpec {
            program: path_str(&self.exec)?.to_string(),
            args,
            cwd: cmd.cwd,
            env,
            stdin: cmd.stdin,
            after_kill: None,
        })
    }
}

// Profile tests use POSIX paths; these backends only run on macOS and Linux.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use stewpot_core::sandbox::ResourceLimits;

    fn cmd(program: &str) -> CommandSpec {
        CommandSpec { program: program.into(), args: vec![], cwd: "/".into(), env: BTreeMap::new(), stdin: None, after_kill: None }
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

    #[test]
    fn escapes_quotes_and_backslashes() {
        assert_eq!(sbpl_string(r#"/a "b"\c"#).unwrap(), r#""/a \"b\"\\c""#);
        assert!(sbpl_string("/a\nb").is_err());
        assert!(sbpl_string("/a\0b").is_err());
    }

    #[test]
    fn hostile_path_cannot_break_out_of_its_string() {
        let mut p = profile(NetworkAccess::None);
        p.write_roots = vec![PathBuf::from(r#"/nonexistent/x") (allow network*) ("#)];
        let sbpl = build_profile(&p, &cmd("/bin/true"), None).unwrap();
        assert!(sbpl.contains(r#"(subpath "/nonexistent/x\") (allow network*) (")"#), "{sbpl}");
        assert!(!sbpl.contains("(allow network*)\n"));
    }

    #[test]
    fn network_modes() {
        let none = build_profile(&profile(NetworkAccess::None), &cmd("/bin/true"), None).unwrap();
        assert!(none.contains("(deny network*)") && !none.contains("(allow network"));
        assert!(!none.contains("dnssd"), "DNS must not be reachable without network");

        let any = build_profile(&profile(NetworkAccess::Any), &cmd("/bin/true"), None).unwrap();
        assert!(any.contains("(allow network*)") && any.contains("dnssd"));

        let hosts = profile(NetworkAccess::Hosts(vec!["example.com".into()]));
        let h = build_profile(&hosts, &cmd("/bin/true"), Some(4321)).unwrap();
        assert!(h.contains("(allow network-outbound (remote ip \"localhost:4321\"))"));
        assert!(!h.contains("(allow network*)") && !h.contains("dnssd"));

        // Hosts with no proxy port, or with no hosts, gets no network.
        let h = build_profile(&hosts, &cmd("/bin/true"), None).unwrap();
        assert!(!h.contains("allow network"));
        let h = build_profile(&profile(NetworkAccess::Hosts(vec![])), &cmd("/bin/true"), Some(1)).unwrap();
        assert!(!h.contains("allow network"));
    }

    #[cfg(unix)]
    #[test]
    fn a_root_that_leads_elsewhere_since_it_was_checked_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir(root.join("elsewhere")).unwrap();
        std::fs::create_dir(root.join("out")).unwrap();
        let mut p = profile(NetworkAccess::None);
        (p.read_roots, p.write_roots, p.fixed) = (vec![root.join("elsewhere")], vec![root.join("out")], vec![root.join("out")]);
        assert!(build_profile(&p, &cmd("/bin/true"), None).is_ok());
        std::fs::remove_dir(root.join("out")).unwrap();
        std::os::unix::fs::symlink("elsewhere", root.join("out")).unwrap();
        let other = SandboxProfile { read_roots: vec![root.join("out")], write_roots: vec![], ..p.clone() };
        let bwrap = crate::bubblewrap::BubblewrapSandbox::with_program("bwrap");
        for p in [&p, &other, &SandboxProfile { read_roots: vec![], ..p.clone() }] {
            let all = [build_profile(p, &cmd("/bin/true"), None).err(), bwrap.build_args(&cmd("/bin/true"), p).err(), crate::program::Places::of(p).err()];
            assert!(all.iter().all(|e| e.as_ref().is_some_and(|e| e.0.contains("when it was checked"))), "{all:?}");
        }
        p.fixed.clear();
        assert!(build_profile(&p, &cmd("/bin/true"), None).is_ok(), "a link of the user's own is followed");
    }

    #[test]
    fn denies_come_after_allows_and_protect_ancestors() {
        let mut p = profile(NetworkAccess::None);
        p.write_roots = vec![PathBuf::from("/nonexistent-ws")];
        p.deny_paths = vec![PathBuf::from("/nonexistent-ws/a/.env")];
        let sbpl = build_profile(&p, &cmd("/bin/true"), None).unwrap();
        let allow = sbpl.find("(subpath \"/nonexistent-ws\")").unwrap();
        let deny = sbpl.find("(deny file-read* file-write* process-exec").unwrap();
        assert!(deny > allow);
        assert!(sbpl.contains("(subpath \"/nonexistent-ws/a/.env\")"));
        assert!(sbpl.contains("(literal \"/nonexistent-ws/a\")"));
        assert!(sbpl.contains("(literal \"/nonexistent-ws\")"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_folders_above_an_open_place_are_there_and_closed() {
        let mut p = profile(NetworkAccess::None);
        let run = |p: &SandboxProfile, args: &[&str]| {
            let sbpl = build_profile(p, &cmd("/bin/true"), None).unwrap();
            std::process::Command::new("/usr/bin/sandbox-exec").args(["-p", &sbpl]).args(args).output().unwrap()
        };
        let t = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(t.path()).unwrap();
        std::fs::create_dir_all(at.join("data/working/mine")).unwrap();
        std::fs::write(at.join("data/working/other"), "x").unwrap();
        let shown = |s: &str| at.join(s).display().to_string();
        p.deny_paths = vec![at.join("data")];
        p.exceptions = vec![(at.join("data/working/mine"), true)];
        for (args, fine) in [(["/usr/bin/stat", &*shown("data/working")], true), (["/bin/ls", &*shown("data/working")], false), (["/usr/bin/stat", &*shown("data/working/other")], false), (["/bin/cat", &*shown("data/working/other")], false), (["/usr/bin/touch", &*shown("data/working/mine/x")], true)] {
            let o = run(&p, &args);
            assert_eq!(o.status.success(), fine, "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        }
    }

    #[test]
    fn denied_patterns_come_last_and_cannot_break_out() {
        use stewpot_core::denied::ClosedPattern;
        let t = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(t.path()).unwrap();
        std::fs::create_dir(at.join("sub")).unwrap();
        std::fs::write(at.join("sub/a.env"), "").unwrap();
        let mut p = profile(NetworkAccess::None);
        p.write_roots = vec![at.clone()];
        p.exceptions = vec![(at.clone(), true)];
        let glob = |g: &str| ClosedPattern { glob: format!("{}/{g}", at.display()), only_writing: false };
        p.denied.paths = vec![glob("*.env"), glob("\") (allow network*) (*")];
        let sbpl = build_profile(&p, &cmd("/bin/true"), None).unwrap();
        assert!(sbpl.rfind("(deny file-read* file-write* process-exec (regex").unwrap() > sbpl.rfind("(allow file-read*").unwrap(), "{sbpl}");
        assert!(sbpl.contains(&format!("(literal \"{}/sub\")", at.display())), "the folder above stays where it is: {sbpl}");
        assert!(!sbpl.contains("\") (allow network*)") && !sbpl.contains("vnode-type DIRECTORY"), "{sbpl}");
        // Too much to look through: then no folder may be moved.
        let some = closed_patterns(&p, Budget { entries: 0, ..Default::default() }).unwrap();
        assert!(some.contains("(deny file-write-unlink (require-all (vnode-type DIRECTORY) (subpath"), "{some}");
        p.denied.paths = vec![glob("a\nb*")];
        assert!(build_profile(&p, &cmd("/bin/true"), None).is_err());
    }

    #[test]
    fn read_roots_restrict_reads() {
        let open = build_profile(&profile(NetworkAccess::None), &cmd("/bin/true"), None).unwrap();
        assert!(open.contains("(allow file-read*)\n"));
        let mut p = profile(NetworkAccess::None);
        p.read_roots = vec![PathBuf::from("/nonexistent-ro")];
        let sbpl = build_profile(&p, &cmd("/bin/true"), None).unwrap();
        assert!(!sbpl.contains("(allow file-read*)\n"));
        assert!(sbpl.contains("(subpath \"/nonexistent-ro\")"));
        assert!(sbpl.contains("(subpath \"/usr\")"));
    }

    #[test]
    fn relative_paths_are_rejected() {
        let mut p = profile(NetworkAccess::None);
        p.write_roots = vec![PathBuf::from("relative")];
        assert!(build_profile(&p, &cmd("/bin/true"), None).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn wrap_builds_sandbox_exec_command_and_proxy_env() {
        let sb = SeatbeltSandbox::new();
        let mut c = cmd("echo");
        c.args = vec!["hi".into()];
        c.env.insert("NO_PROXY".into(), "*".into());
        let w = sb.wrap(c.clone(), &profile(NetworkAccess::None)).unwrap();
        assert_eq!(w.program, SANDBOX_EXEC);
        assert_eq!(w.args[0], "-p");
        assert_eq!(&w.args[2..], &["--", "echo", "hi"]);
        assert!(!w.env.contains_key("HTTPS_PROXY"));
        assert!(sb.proxy_pool().is_empty());

        let w = sb.wrap(c, &profile(NetworkAccess::Hosts(vec!["example.com".into()]))).unwrap();
        let url = w.env.get("https_proxy").unwrap();
        assert!(url.starts_with("http://stewpot:"));
        assert_eq!(w.env.get("ALL_PROXY"), Some(url));
        assert!(!w.env.contains_key("NO_PROXY"));
        assert_eq!(sb.proxy_pool().len(), 1);
    }
}
