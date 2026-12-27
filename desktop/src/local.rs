//! The user's own Stewpot, on this computer: finding the service, or starting it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use rand::Rng;
use stewpot_auth::TokenIssuer;
use url::Url;

const PORT: u16 = 7343;
const ANSWER: Duration = Duration::from_secs(5);
const START: Duration = Duration::from_secs(30);

/// Same as `stewpot` itself.
pub fn data_dir() -> PathBuf {
    match std::env::var_os("STEWPOT_DATA_DIR").filter(|d| !d.is_empty()) {
        Some(d) => std::path::absolute(&d).unwrap_or(d.into()),
        None => stewpot_protocol::folders::Folders::mine(&home()).data().into(),
    }
}

pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// A service this app started. It ends with the app.
pub struct Service(Child);

impl Service {
    /// Ask it to stop, and wait: a running turn finishes its step first.
    pub fn stop(mut self) {
        for patience in [Duration::from_secs(20), Duration::from_secs(5)] {
            self.ask();
            let until = Instant::now() + patience;
            while Instant::now() < until {
                if !matches!(self.0.try_wait(), Ok(None)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }

    #[cfg(unix)]
    #[allow(unsafe_code)]
    fn ask(&self) {
        // SAFETY: the child was not waited for yet, so its number still belongs to it.
        unsafe { libc::kill(self.0.id() as libc::pid_t, libc::SIGTERM) };
    }

    #[cfg(not(unix))]
    fn ask(&mut self) {
        let _ = self.0.kill();
    }
}

/// `GET` from a service on this computer. Returns the status and the body.
fn get(origin: &str, path: &str) -> Result<(u16, String)> {
    let url = Url::parse(origin)?;
    let mut last = anyhow!("{origin} has no address");
    for at in url.socket_addrs(|| None)? {
        // `localhost` can be made to point elsewhere.
        if !at.ip().is_loopback() {
            bail!("{origin} is not on this computer");
        }
        match get_at(at, &origin[origin.find("://").map_or(0, |i| i + 3)..], path) {
            Ok(r) => return Ok(r),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn get_at(at: SocketAddr, host: &str, path: &str) -> Result<(u16, String)> {
    let mut s = TcpStream::connect_timeout(&at, ANSWER)?;
    s.set_read_timeout(Some(ANSWER))?;
    s.set_write_timeout(Some(ANSWER))?;
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes())?;
    let mut got = vec![];
    s.take(256 * 1024).read_to_end(&mut got)?;
    let text = String::from_utf8_lossy(&got);
    let (head, body) = text.split_once("\r\n\r\n").context("no answer of a web server")?;
    let status = head.split(' ').nth(1).and_then(|s| s.parse().ok()).context("no answer of a web server")?;
    Ok((status, body.to_string()))
}

/// Whether the user's own service answers at `origin`, and not another program, or that of another
/// user, on the port it used before.
pub fn is_ours(issuer: &TokenIssuer, origin: &str) -> bool {
    let nonce = format!("{:032x}", rand::rngs::OsRng.gen::<u128>());
    let Ok((200, body)) = get(origin, &format!("/auth/proof/{nonce}")) else { return false };
    let said = serde_json::from_str::<serde_json::Value>(&body).unwrap_or_default();
    said["proof"].as_str() == Some(&issuer.proof_of(origin, &nonce))
}

/// The address of the user's running service, if there is one.
pub fn running(data: &Path) -> Option<String> {
    // Asking must not make a data folder.
    if !data.join("auth").is_dir() {
        return None;
    }
    let url = crate::places::address(&stewpot_auth::web_url(data).ok()??).ok()?.origin;
    let issuer = TokenIssuer::open(data).ok()?;
    is_ours(&issuer, &url).then_some(url)
}

/// The address of the user's service, if it was last run for other devices too.
pub fn public(data: &Path) -> Option<String> {
    let url = data.join("auth").is_dir().then(|| stewpot_auth::web_url(data).ok()?)??;
    Some(crate::places::address(&url).ok()?.origin).filter(|u| u.starts_with("https://"))
}

/// Folders where programs are, beyond the few that a program started from the desktop is told.
fn more_paths() -> Vec<PathBuf> {
    let h = home();
    let all = [h.join(".cargo/bin"), h.join(".local/bin"), "/opt/homebrew/bin".into(), "/usr/local/bin".into()];
    all.into_iter().filter(|p| p.is_dir()).collect()
}

/// The `stewpot` program: the one that came with this app, or else the installed one.
pub fn program() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("STEWPOT_BIN").filter(|p| !p.is_empty()) {
        return Some(p.into());
    }
    let name = format!("stewpot{}", std::env::consts::EXE_SUFFIX);
    let beside = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.to_path_buf()));
    let path = std::env::var_os("PATH").unwrap_or_default();
    find(&name, beside.into_iter().chain(std::env::split_paths(&path)).chain(more_paths()))
}

fn find(name: &str, folders: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    // A relative folder in PATH could be anywhere.
    folders.into_iter().filter(|f| f.is_absolute()).map(|f| f.join(name)).find(|p| p.is_file())
}

/// The port of the service before, because browsers that are signed in know it; or the usual one;
/// or any.
fn port(before: Option<&str>) -> u16 {
    let old = before.and_then(|u| Url::parse(u).ok()).filter(crate::places::is_here).and_then(|u| u.port());
    let free = |p: &u16| TcpListener::bind(("127.0.0.1", *p)).is_ok();
    old.into_iter().chain([PORT]).find(free).unwrap_or(0)
}

/// Start the service, and wait until it answers.
pub fn start(program: &Path, data: &Path) -> Result<(Service, String)> {
    let before = stewpot_auth::web_url(data).ok().flatten();
    let mut paths: Vec<PathBuf> = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    for p in more_paths() {
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    let mut c = Command::new(program);
    c.args(["service", "--web", &format!("127.0.0.1:{}", port(before.as_deref()))]);
    c.env("STEWPOT_DATA_DIR", data).env("PATH", std::env::join_paths(paths)?).current_dir(home());
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = c.spawn().with_context(|| format!("could not start {}", program.display()))?;
    let (tx, rx) = mpsc::channel();
    if let Some(e) = child.stderr.take() {
        // Read to the end, or the service would wait for someone to do it.
        std::thread::spawn(move || {
            for l in BufReader::new(e).lines().map_while(Result::ok) {
                let _ = tx.send(l);
            }
        });
    }
    let service = Service(child);
    match wait(&rx) {
        Ok(url) => {
            let issuer = TokenIssuer::open(data)?;
            if is_ours(&issuer, &url) {
                return Ok((service, url));
            }
            service.stop();
            bail!("the service started, but does not answer at {url}. Is `stewpot` as new as this app?")
        }
        Err(e) => {
            service.stop();
            Err(e)
        }
    }
}

/// Wait until the service says that it runs, and where.
fn wait(rx: &mpsc::Receiver<String>) -> Result<String> {
    let until = Instant::now() + START;
    let (mut url, mut said) = (None, vec![]);
    loop {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(l) => {
                if let Some(u) = l.strip_prefix("web app on ").and_then(|r| r.split(';').next()) {
                    url = Some(crate::places::address(u).map_err(|e| anyhow!(e))?.origin);
                }
                if l.starts_with("stewpot service running") {
                    return url.context("the service has no web app");
                }
                said.push(l);
            }
            Err(e) => {
                let last = said.split_off(said.len().saturating_sub(5)).join("\n");
                let what = if e == mpsc::RecvTimeoutError::Timeout { "did not start in time" } else { "stopped at once" };
                bail!("the service {what}. {last}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers each connection with what `f` makes of the path.
    fn server(f: impl Fn(&str, &str) -> String + Send + 'static) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", l.local_addr().unwrap());
        let me = origin.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut line = String::new();
                BufReader::new(s.try_clone().unwrap()).read_line(&mut line).unwrap();
                let body = f(&me, line.split(' ').nth(1).unwrap());
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\n\r\n{body}").as_bytes());
            }
        });
        origin
    }

    #[test]
    fn only_the_users_own_service_is_used() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("data");
        assert!(running(&data).is_none() && !data.exists(), "asking leaves nothing behind");
        let issuer = TokenIssuer::open(&data).unwrap();
        assert_eq!(running(&data), None);
        let keys = TokenIssuer::open(&data).unwrap();
        let proof = move |origin: &str, path: &str| format!("{{\"proof\":\"{}\"}}", keys.proof_of(origin, path.rsplit('/').next().unwrap()));
        let real = server(proof);
        stewpot_auth::set_web_url(&data, &real).unwrap();
        assert_eq!(running(&data), Some(real.clone()));
        // Another program on the port, also one that passes the question on to the real service.
        let passes_on = server(move |_, path| get(&real, path).unwrap().1);
        let other_user = TokenIssuer::open(&t.path().join("other")).unwrap();
        let foreign = server(move |o, path| format!("{{\"proof\":\"{}\"}}", other_user.proof_of(o, path.rsplit('/').next().unwrap())));
        for url in [server(|_, _| "{\"proof\":true}".into()), server(|_, _| "<title>Stewpot</title>".into()), foreign, passes_on, "http://127.0.0.1:1".into()] {
            assert!(!is_ours(&issuer, &url));
            stewpot_auth::set_web_url(&data, &url).unwrap();
            assert_eq!(running(&data), None);
        }
        assert_eq!(public(&data), None);
        stewpot_auth::set_web_url(&data, "https://pot.example.com").unwrap();
        assert_eq!(public(&data).as_deref(), Some("https://pot.example.com"));
        // Not even asked.
        assert_eq!(get("http://192.0.2.1:80", "/").unwrap_err().to_string(), "http://192.0.2.1:80 is not on this computer");
    }

    #[test]
    fn a_free_port_is_chosen() {
        // Another program may take a port right after it is given back, but not every time.
        let kept = (0..10).any(|_| {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let taken = l.local_addr().unwrap().port();
            assert_ne!(port(Some(&format!("http://127.0.0.1:{taken}"))), taken);
            drop(l);
            port(Some(&format!("http://127.0.0.1:{taken}"))) == taken
        });
        assert!(kept, "a free port was never chosen");
        assert_ne!(port(Some("https://pot.example.com:8443")), 8443);
    }

    #[test]
    fn the_program_beside_the_app_comes_first() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        for d in [&a, &b] {
            std::fs::create_dir(d).unwrap();
            std::fs::write(d.join("stewpot"), "").unwrap();
        }
        assert_eq!(find("stewpot", ["rel".into(), t.path().into(), a.clone(), b]), Some(a.join("stewpot")));
        assert_eq!(find("stewpot", [t.path().to_path_buf()]), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_service_that_cannot_start_says_why_and_a_started_one_is_stopped() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let program = |name: &str, text: &str| {
            let p = t.path().join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{text}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        let e = start(&program("no", "echo 'no model key' >&2; exit 1"), t.path()).map(|_| ()).unwrap_err().to_string();
        assert!(e.contains("stopped at once") && e.contains("no model key"), "{e}");
        let mark = t.path().join("ended");
        let text = format!("trap 'echo x > {}; exit' TERM\necho 'web app on http://127.0.0.1:1; sign' >&2; echo 'stewpot service running' >&2\nwhile :; do sleep 0.1; done", mark.display());
        let e = start(&program("lies", &text), t.path()).map(|_| ()).unwrap_err().to_string();
        assert!(e.contains("does not answer") && mark.exists(), "{e}");
    }
}
