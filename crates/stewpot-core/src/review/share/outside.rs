//! Git and `gh` with the user's own sign-in, so outside the sandbox (REV-12).
//!
//! Nothing of the project may choose what runs here or where it goes. So they work in a folder that is
//! made new for each time, with a repository that has only the settings written here and borrows the
//! project's objects. The user's own settings of Git count, those of the project never do.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::net::ToSocketAddrs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use stewpot_protocol::RpcError;

use super::super::commit::repo::{Repo, Scoped};
use super::super::failed;
use super::super::theirs::{words, Theirs};
use super::address::{rewritten, Address};
use crate::runtime::Runtime;
use crate::sandbox::{allowlisted_env, run_streams, CommandSpec, ResourceLimits};

/// Bytes kept of what a program says.
const MAX_SAID: usize = 8 << 20;
/// Bytes kept of its complaints.
const MAX_COMPLAINT: usize = 64 * 1024;

/// What the server is asked for, as errors and the rewriting of addresses depend on it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum For {
    /// To push commits of the project there.
    Push,
    /// To get a commit from there, such as one with a plugin.
    Get,
}

impl For {
    fn no(self, why: impl std::fmt::Display) -> RpcError {
        failed(format!("Stewpot does not {} here: {why}", if self == For::Push { "push" } else { "get anything" }))
    }
}

/// What a program said.
pub(super) struct Said {
    /// `None` when it took too long, or was ended.
    pub status: Option<i32>,
    /// Its answer: the start, or the end if that was asked for.
    pub out: Vec<u8>,
    /// Whether some of the answer is missing.
    pub cut: bool,
    pub err: String,
    pub late: bool,
}

/// The folders of the user's `PATH` that are in none of these places.
fn folders(rt: &Runtime, theirs: &Theirs) -> OsString {
    let path = rt.cfg.path.clone().or_else(|| std::env::var_os("PATH")).unwrap_or_default();
    let fine = |d: &PathBuf| d.is_absolute() && theirs.has(d).is_none();
    std::env::join_paths(std::env::split_paths(&path).filter(fine)).unwrap_or_default()
}

/// Hold a server to the lists of the administrator and the user, before anything is started. The program
/// looks the name up again itself, so an address that changes in between is not noticed.
fn allowed(host: &str, port: u16, proxied: bool) -> Result<(), RpcError> {
    let lists = crate::reach::network();
    let refused = |r: stewpot_policy::network::Refusal| {
        crate::reach::log(&r, "Git or gh");
        RpcError::forbidden(r.to_string())
    };
    match lists.name(host).map_err(refused)? {
        true => Ok(()),
        false if proxied => Err(RpcError::forbidden(format!("the network settings allow or block {host} by its address, which cannot be checked when a proxy looks it up"))),
        false => {
            let found: Vec<_> = (host, port).to_socket_addrs().map_err(|e| failed(format!("{host} was not found: {e}")))?.collect();
            found.iter().try_for_each(|a| lists.address(host, a.ip())).map_err(refused)
        }
    }
}

/// The proxies that these programs would use.
fn proxies(env: &BTreeMap<String, String>, users: &[Scoped]) -> Vec<String> {
    let set = users.iter().filter(|s| s.key.starts_with("http.") && s.key.ends_with(".proxy")).filter_map(|s| s.value.clone());
    let named = env.iter().filter(|(k, _)| k.to_ascii_lowercase().ends_with("_proxy") && !k.eq_ignore_ascii_case("no_proxy")).map(|(_, v)| v.clone());
    set.chain(named).filter(|p| !p.is_empty()).collect()
}

fn proxy_host(p: &str) -> Option<String> {
    let u = if p.contains("://") { url::Url::parse(p) } else { url::Url::parse(&format!("http://{p}")) };
    u.ok()?.host_str().map(String::from)
}

/// Settings of the user that say how Git reaches a server. Such ones can count for some folders only, as
/// with `includeIf`, so those that count in the project are taken along.
fn reaches(key: &str) -> bool {
    ["core.sshcommand", "core.gitproxy", "core.askpass"].contains(&key) || ["credential.", "url.", "http.", "https.", "ssh."].iter().any(|g| key.starts_with(g))
}

/// The command line that Git makes of a setting, if it is one that starts something.
fn command(key: &str, value: &str) -> Option<String> {
    let v = value.trim();
    match key {
        // `corp` stands for `git credential-corp`.
        k if k.starts_with("credential.") && k.ends_with(".helper") => Some(if v.is_empty() || v.starts_with(['!', '/']) { v.into() } else { format!("git-credential-{v}") }),
        "core.sshcommand" | "core.gitproxy" | "core.askpass" => Some(v.into()),
        k if k.starts_with("alias.credential-") => Some(if v.starts_with('!') { v.into() } else { format!("git-{v}") }),
        _ => None,
    }
}

/// A setting as a line for a configuration file.
fn line(key: &str, value: Option<&str>) -> Option<String> {
    let quoted = |v: &str| format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\t', "\\t"));
    let (group, name) = key.rsplit_once('.')?;
    let head = match group.split_once('.') {
        Some((g, below)) if !below.contains(['\n', '\0']) => format!("[{g} \"{}\"]", below.replace('\\', "\\\\").replace('"', "\\\"")),
        Some(_) => return None,
        None => format!("[{group}]"),
    };
    Some(match value {
        Some(v) => format!("{head}\n\t{name} = {}\n", quoted(v)),
        None => format!("{head}\n\t{name}\n"),
    })
}

/// The settings of the private repository. They come after the user's, so they win.
fn config(address: &Address, long: bool, taken: &str) -> String {
    let url = &address.url;
    let format = if long { ("1", "[extensions]\n\tobjectformat = sha256\n") } else { ("0", "") };
    format!(
        "[core]\n\trepositoryformatversion = {}\n\tbare = true\n\thooksPath = /dev/null\n\tfsmonitor = false\n\tcommitGraph = false\n\tmultiPackIndex = false\n\
         \t# Else Git asks the project's repository for its branches, and works there for that.\n\talternateRefsCommand = true\n{}\
         [pack]\n\tuseBitmaps = false\n[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n\
         [push]\n\tgpgSign = false\n\tfollowTags = false\n\trecurseSubmodules = no\n\tpushOption =\n\
         [fetch]\n\trecurseSubmodules = false\n\twriteCommitGraph = false\n[credential]\n\tinteractive = false\n{taken}\
         [http]\n\tfollowRedirects = false\n[http \"{url}\"]\n\tfollowRedirects = false\n[url \"{url}\"]\n\tinsteadOf = {url}\n\tpushInsteadOf = {url}\n",
        format.0, format.1
    )
}

/// Git, `gh` and a folder of their own.
pub(super) struct Outside<'r> {
    rt: &'r Runtime,
    to: For,
    /// The private folder, which goes with the repository it is part of.
    pub dir: PathBuf,
    env: BTreeMap<String, String>,
    git: PathBuf,
    /// Or why it is not started.
    gh: Result<Option<PathBuf>, String>,
    ssh: Option<PathBuf>,
    /// Where Git and what it starts look for programs: its own folder first, then the `PATH`.
    path: OsString,
    theirs: Theirs,
    /// The user's settings that count.
    users: Vec<Scoped>,
}

impl<'r> Outside<'r> {
    /// Make the folder below that of `repo`, and find the programs. Outside the sandbox
    /// it only asks Git where its own programs are.
    pub fn new(rt: &'r Runtime, repo: &Repo<'_>, to: For) -> Result<Outside<'r>, RpcError> {
        let dir = repo.tmp.0.join("outside");
        for d in ["", "objects", "objects/info", "refs", "refs/heads"] {
            fs::create_dir(dir.join(d)).map_err(failed)?;
        }
        fs::write(dir.join("HEAD"), "ref: refs/heads/none\n").map_err(failed)?;
        fs::write(dir.join("objects/info/alternates"), format!("{}\n", repo.common.join("objects").display())).map_err(failed)?;
        let theirs = repo.open_to_agents();
        let path = folders(rt, &theirs);
        let no = |why: String| to.no(why);
        let git = theirs.program("git", &path).map_err(no)?.ok_or_else(|| failed("Git is not installed, or only in folders where an agent can write, such as those that `[sandbox] write` opens"))?;
        let gh = theirs.program("gh", &path);
        // What sign-in helpers need: where the user's files are, and the way to an agent or a keychain
        // that runs already. A token in a variable is not passed on.
        let mut env = allowlisted_env(&["SSH_AUTH_SOCK", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy", "NO_PROXY", "no_proxy", "SSL_CERT_FILE", "SSL_CERT_DIR"].map(String::from));
        for k in ["TERM", "SHELL"] {
            env.remove(k);
        }
        env.insert("PATH".into(), path.to_string_lossy().into_owned());
        env.insert("LC_ALL".into(), "C".into());
        env.insert("HOME".into(), rt.cfg.home.display().to_string());
        // Said for this user, not for another home folder.
        if dirs::home_dir().as_ref() == Some(&rt.cfg.home) {
            for k in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS", "GH_CONFIG_DIR"] {
                env.extend(std::env::var(k).ok().map(|v| (k.to_string(), v)));
            }
        }
        let said = run(&dir, &git, &["--exec-path"], env.clone(), None, 30, false)?;
        let own = PathBuf::from(String::from_utf8_lossy(&said.out).trim());
        if said.status != Some(0) || !own.is_absolute() {
            return Err(failed("Git does not say where its own programs are"));
        }
        if let Some(why) = theirs.has(&own) {
            return Err(no(format!("Git's own programs are in {}", theirs.says(&own, why))));
        }
        let path = std::env::join_paths(std::iter::once(own).chain(std::env::split_paths(&path))).map_err(failed)?;
        // Git starts these by their names. A program of the user's may start ssh as well.
        for name in ["git", "git-remote-https"] {
            theirs.program(name, &path).map_err(no)?;
        }
        let ssh = theirs.program("ssh", &path).map_err(no)?;
        // The user's settings as they count for the project, and here. Those that only count there are
        // taken along. Git reads the files again each time, so none may be where an agent can write.
        let users = |from: &Path| -> Result<Vec<Scoped>, RpcError> {
            let all = repo.scoped(from)?;
            if let Some(why) = repo.users_in_reach(&all, &theirs) {
                return Err(to.no(why));
            }
            // Programs and files that they name, such as a helper for the sign-in.
            for s in all.iter().filter(|s| !s.is_projects() && (reaches(&s.key) && !s.key.starts_with("url.") || s.key.starts_with("alias.credential-"))) {
                let v = s.value.as_deref().unwrap_or_default();
                if let Some(at) = theirs.named(v, &rt.cfg.home).or_else(|| theirs.started(&command(&s.key, v)?, &path)) {
                    return Err(to.no(format!("{} in your own Git settings names {at}", stewpot_protocol::file_shown(&s.key))));
                }
            }
            Ok(all.into_iter().filter(|s| !s.is_projects() && (reaches(&s.key) || s.key.starts_with("remote.") || s.key.starts_with("hook."))).collect())
        };
        // The same for what `gh` reads by itself. For ssh see `goes`.
        let config = env.get("XDG_CONFIG_HOME").map_or_else(|| rt.cfg.home.join(".config"), PathBuf::from);
        let gh_config = env.get("GH_CONFIG_DIR").map_or_else(|| config.join("gh"), PathBuf::from);
        let others = [gh_config.join("config.yml"), gh_config.join("hosts.yml")];
        if let Some(at) = others.iter().find_map(|f| Some(theirs.says(f, theirs.has(f)?))) {
            return Err(to.no(format!("the settings of gh are, or can be, in {at}")));
        }
        let there = users(&repo.own)?;
        fs::write(dir.join("config"), "[core]\n\trepositoryformatversion = 0\n\tbare = true\n").map_err(failed)?;
        let here = users(&dir)?;
        let users = match there.len() == here.len() && there.iter().zip(&here).all(|(a, b)| (&a.key, &a.value) == (&b.key, &b.value)) {
            true => there,
            // They come after those that count here anyway, so the last one of each is that of the project.
            false => there.into_iter().map(|s| Scoped { scope: "taken".into(), ..s }).collect(),
        };
        Ok(Outside { rt, to, dir, env, git, gh, ssh, path, theirs, users })
    }

    pub fn git_is(&self) -> String {
        self.git.display().to_string()
    }

    pub fn gh_is(&self) -> Option<String> {
        self.gh.as_ref().ok()?.as_ref().map(|g| g.display().to_string())
    }

    /// The program for ssh, or the user's own command as it is written when that is none on the `PATH`.
    pub fn ssh_is(&self) -> Option<String> {
        let own = self.ssh().map(|c| (c, words(c).into_iter().next().unwrap_or_default()));
        match own {
            Some((c, first)) => Some(self.theirs.program(&first, &self.path).ok().flatten().map_or_else(|| stewpot_protocol::file_shown(c), |p| p.display().to_string())),
            None => self.ssh.as_ref().map(|s| s.display().to_string()),
        }
    }

    /// Where an address of the project leads with the user's settings, if a push may go there.
    pub fn goes(&self, url: &str) -> Result<Address, RpcError> {
        let no = |why: String| RpcError::conflict(if self.to == For::Push { format!("Stewpot does not push to the address of the remote origin: {why}") } else { format!("Stewpot gets nothing from {}: {why}", stewpot_protocol::file_shown(url)) });
        let address = Address::parse(&rewritten(url, &self.users, self.to).map_err(no)?).map_err(no)?;
        // For Git an address is the name of a remote as well, which can have another address for pushes.
        if let Some(s) = self.users.iter().find(|s| s.key.starts_with(&format!("remote.{}.", address.url))) {
            return Err(no(format!("your own Git settings have {}, which says something else for it", stewpot_protocol::file_shown(&s.key))));
        }
        if address.ssh {
            if let Some(why) = super::ssh::wrong(self.ssh(), &self.rt.cfg.home, &self.theirs, &self.path) {
                return Err(no(why));
            }
            if self.ssh().is_none() && self.ssh.is_none() {
                return Err(no("ssh is not installed, or only in folders where an agent can write".into()));
            }
        }
        let lists = crate::reach::network();
        if lists.is_open() {
            return Ok(address);
        }
        let proxies = if address.ssh { vec![] } else { self.proxied()? };
        allowed(&address.host, address.port.unwrap_or(if address.ssh { 22 } else { 443 }), !proxies.is_empty())?;
        if address.ssh && self.ssh().is_some() {
            return Err(RpcError::forbidden("the network settings limit which hosts may be reached, and Stewpot cannot hold the ssh command of your Git settings (core.sshCommand) to that"));
        }
        Ok(address)
    }

    /// The proxies, which have to be allowed as well.
    fn proxied(&self) -> Result<Vec<String>, RpcError> {
        let proxies = proxies(&self.env, &self.users);
        for p in &proxies {
            let host = proxy_host(p).ok_or_else(|| RpcError::forbidden("the proxy that is set cannot be checked against the network settings"))?;
            allowed(&host, 443, false)?;
        }
        Ok(proxies)
    }

    /// The user's own command for ssh.
    fn ssh(&self) -> Option<&str> {
        self.users.iter().rfind(|s| s.key == "core.sshcommand").and_then(|s| s.value.as_deref()).filter(|v| !v.trim().is_empty())
    }

    /// Write the settings for this address down, also over what Git itself wrote there.
    pub fn settle(&self, address: &Address, long: bool) -> Result<(), RpcError> {
        let taken = self.users.iter().filter(|s| s.scope == "taken" && reaches(&s.key) && !s.key.starts_with("url.")).filter_map(|s| line(&s.key, s.value.as_deref())).collect::<String>();
        // Newer versions of Git know hooks that are settings.
        let hooks = self.users.iter().filter_map(|s| s.key.strip_prefix("hook.")?.strip_suffix(".command")).filter_map(|n| line(&format!("hook.{n}.enabled"), Some("false"))).collect::<String>();
        fs::write(self.dir.join("config"), config(address, long, &(taken + &hooks))).map_err(failed)
    }

    /// The same as `git`, but ended when what it stores is more than this many bytes. The server decides how
    /// much it sends.
    pub fn git_within(&self, address: &Address, args: &[&str], wall: u64, most: u64) -> Result<Said, RpcError> {
        let (cancel, done) = (tokio_util::sync::CancellationToken::new(), std::sync::atomic::AtomicBool::new(false));
        let there = self.dir.join("objects");
        let said = std::thread::scope(|s| {
            s.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    if size(&there) > most {
                        cancel.cancel();
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
            let said = self.git_until(address, args, wall, &cancel);
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            said
        })?;
        if cancel.is_cancelled() || size(&there) > most {
            return Err(failed(format!("the repository at {} is larger than {} MB, which Stewpot does not get", address.host, most >> 20)));
        }
        Ok(said)
    }

    /// Run Git. No hook, no question, only https and ssh.
    pub fn git(&self, address: &Address, args: &[&str], wall: u64) -> Result<Said, RpcError> {
        self.git_until(address, args, wall, &Default::default())
    }

    fn git_until(&self, address: &Address, args: &[&str], wall: u64, cancel: &tokio_util::sync::CancellationToken) -> Result<Said, RpcError> {
        let mut env = self.env.clone();
        let set = [
            ("GIT_DIR", self.dir.display().to_string()),
            ("GIT_ALLOW_PROTOCOL", "https:ssh".into()),
            ("GIT_TERMINAL_PROMPT", "0".into()),
            ("GIT_ASKPASS", String::new()),
            ("SSH_ASKPASS", String::new()),
            ("SSH_ASKPASS_REQUIRE", "never".into()),
            ("GCM_INTERACTIVE", "never".into()),
            ("GIT_NO_REPLACE_OBJECTS", "1".into()),
            ("GIT_NO_LAZY_FETCH", "1".into()),
            ("GIT_OPTIONAL_LOCKS", "0".into()),
        ];
        env.extend(set.map(|(k, v)| (k.to_string(), v)));
        env.extend(self.rt_git());
        // Another program than ssh may not know these options. For that `ssh::wrong` looks at the sockets.
        let found = self.ssh.as_ref().map_or("ssh".into(), |s| format!("'{}'", s.display().to_string().replace('\'', "'\\''")));
        let own = self.ssh().unwrap_or(&found);
        if super::ssh::is_ssh(own) {
            // It leaves no connection open that outlives this, and takes none that is open: who made the
            // socket could play the server. Of `-o` the first counts, which can be the user's, but `-S` wins
            // over all before it. The user's ssh settings can lead a name
            // elsewhere, so with lists of hosts it has to be the one that was checked.
            let held = if crate::reach::network().is_open() { String::new() } else { format!(" -oHostName={} -oProxyCommand=none", address.host) };
            env.insert("GIT_SSH_COMMAND".into(), format!("{own} -oBatchMode=yes -oControlMaster=no -oControlPath=none -Snone{held}"));
        }
        run_until(&self.dir, &self.git, args, env, None, wall, false, cancel)
    }

    /// Which files of the user's Git reads.
    fn rt_git(&self) -> BTreeMap<String, String> {
        let real = dirs::home_dir().as_ref() == Some(&self.rt.cfg.home);
        ["GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM", "GIT_CONFIG_NOSYSTEM"].into_iter().filter(|_| real).filter_map(|k| Some((k.to_string(), std::env::var(k).ok()?))).collect()
    }

    /// Ask GitHub through `gh`. `tail`: keep the end of the answer and not its start.
    pub fn hub(&self, host: &str, method: &str, path: &str, body: Option<Vec<u8>>, tail: bool) -> Result<Said, RpcError> {
        let Some(gh) = self.gh.as_ref().map_err(|why| failed(format!("Stewpot does not start gh: {why}")))? else {
            return Err(RpcError::conflict(format!("GitHub's own program gh is needed for pull requests, and it is not installed, or not where programs are looked for. Install it from https://cli.github.com, and sign in with `gh auth login --hostname {host}`")));
        };
        if !crate::reach::network().is_open() {
            let proxied = !self.proxied()?.is_empty();
            // The log of a check comes from where GitHub keeps them, after a redirect.
            let hosts: &[&str] = match (host == "github.com", tail) {
                (true, false) => &["api.github.com"],
                (true, true) => &["api.github.com", "results-receiver.actions.githubusercontent.com", "productionresultssa0.blob.core.windows.net"],
                _ => &[],
            };
            hosts.iter().chain([&host]).try_for_each(|h| allowed(h, 443, proxied))?;
        }
        let mut env = self.env.clone();
        for (k, v) in [("GH_PROMPT_DISABLED", "1"), ("GH_NO_UPDATE_NOTIFIER", "1"), ("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1"), ("GH_TELEMETRY", "false"), ("GH_PAGER", "cat"), ("NO_COLOR", "1")] {
            env.insert(k.into(), v.into());
        }
        let mut args = vec!["api", "--hostname", host, "--method", method, "--header", "Accept: application/vnd.github+json", path];
        if body.is_some() {
            args.extend(["--input", "-"]);
        }
        run(&self.dir, gh, &args, env, body, 60, tail)
    }
}

/// Bytes of the files below a folder. One that goes meanwhile counts nothing.
fn size(dir: &Path) -> u64 {
    let all = fs::read_dir(dir).into_iter().flatten().flatten();
    all.map(|e| e.metadata().map_or(0, |m| if m.is_dir() { size(&e.path()) } else { m.len() })).sum()
}

/// Run one of them in the private folder.
fn run(dir: &Path, program: &Path, args: &[&str], env: BTreeMap<String, String>, stdin: Option<Vec<u8>>, wall: u64, tail: bool) -> Result<Said, RpcError> {
    run_until(dir, program, args, env, stdin, wall, tail, &Default::default())
}

#[allow(clippy::too_many_arguments)]
fn run_until(dir: &Path, program: &Path, args: &[&str], env: BTreeMap<String, String>, stdin: Option<Vec<u8>>, wall: u64, tail: bool, cancel: &tokio_util::sync::CancellationToken) -> Result<Said, RpcError> {
    let spec = CommandSpec { program: program.display().to_string(), args: args.iter().map(|a| a.to_string()).collect(), cwd: dir.into(), env, stdin };
    let limits = ResourceLimits { wall: Duration::from_secs(wall), max_output: 0, ..Default::default() };
    let (mut out, mut err, mut cut) = (vec![], vec![], false);
    let sink = |is_err: bool, b: &[u8]| {
        let (to, most) = if is_err { (&mut err, MAX_COMPLAINT) } else { (&mut out, MAX_SAID) };
        if tail && !is_err {
            to.extend_from_slice(b);
            if to.len() > 2 * MAX_SAID {
                to.drain(..to.len() - MAX_SAID);
                cut = true;
            }
            return;
        }
        let room = most - to.len();
        cut |= !is_err && b.len() > room;
        to.extend_from_slice(&b[..b.len().min(room)]);
    };
    // Without `linger`, a helper that stays in the background would be waited for.
    let ran = run_streams(&spec, &limits, cancel, Some(Duration::from_secs(5)), &|| Duration::ZERO, sink);
    let r = tokio::runtime::Handle::current().block_on(ran).map_err(|e| failed(format!("{} could not be started: {e}", program.display())))?;
    Ok(Said { status: r.status, out, cut, err: String::from_utf8_lossy(&err).into_owned(), late: r.timed_out })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_is_written_so_that_git_reads_the_same() {
        assert_eq!(line("core.sshcommand", Some("ssh -i \"a b\"")).unwrap(), "[core]\n\tsshcommand = \"ssh -i \\\"a b\\\"\"\n");
        assert_eq!(line("credential.https://x.test.helper", Some("")).unwrap(), "[credential \"https://x.test\"]\n\thelper = \"\"\n");
        assert_eq!(line("http.x\ny.proxy", Some("")), None);
    }

    #[test]
    fn a_proxy_is_a_way_out_as_well() {
        let env = BTreeMap::from([("https_proxy".to_string(), "proxy.test:3128".to_string()), ("NO_PROXY".into(), "x".into())]);
        let users = [Scoped { scope: "global".into(), file: "".into(), key: "http.https://a.test.proxy".into(), value: Some("http://me:x@other.test:1".into()) }];
        let hosts: Vec<_> = proxies(&env, &users).iter().filter_map(|p| proxy_host(p)).collect();
        assert_eq!(hosts, ["other.test", "proxy.test"]);
    }
}
