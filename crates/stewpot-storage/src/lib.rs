//! Stewpot's state outside this computer (CLD-33): logs, records and locks in a Postgres database,
//! and large things in an S3-compatible service.
//!
//! Which of them is used is chosen under `[storage]` in the config, and `docs/storage.md`
//! describes it for users. Files stay the default.

#![warn(missing_docs)]
#![forbid(unsafe_code)]

use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use stewpot_core::config::{PostgresToml, S3Toml};
use stewpot_core::interfaces::Backends;
use stewpot_core::store::{Objects, Store};
use tokio::runtime::{Builder, Handle, Runtime, RuntimeFlavor};

mod postgres;
mod s3;

pub use postgres::PostgresStore;
pub use s3::S3;

/// Opens the databases and object storage named in the config.
pub struct Remote;

impl Backends for Remote {
    fn postgres(&self, at: &PostgresToml) -> Result<Arc<dyn Store>, String> {
        Ok(Arc::new(PostgresStore::new(at)?))
    }

    fn s3(&self, at: &S3Toml) -> Result<Arc<dyn Objects>, String> {
        Ok(Arc::new(S3::new(at)?))
    }
}

/// How long a call goes on trying when the other side does not answer.
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);

/// Run a future to its end. A store is not async: it is called from everywhere, also while locks
/// are held. Connections live in a runtime of their own, so they outlast the one that asks.
fn wait<T: Send, F: Future<Output = io::Result<T>>>(f: impl FnOnce() -> F + Send) -> io::Result<T> {
    static OWN: OnceLock<Result<Runtime, String>> = OnceLock::new();
    let own = OWN.get_or_init(|| Builder::new_multi_thread().worker_threads(2).thread_name("storage").enable_all().build().map_err(|e| e.to_string()));
    let own = own.as_ref().map_err(|e| io::Error::other(e.clone()))?;
    match Handle::try_current().map(|h| h.runtime_flavor()) {
        Err(_) => own.block_on(f()),
        // Lets the other tasks of this thread go on elsewhere.
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(|| own.block_on(f())),
        Ok(_) => std::thread::scope(|s| s.spawn(|| own.block_on(f())).join()).unwrap_or_else(|_| Err(io::Error::other("the storage call failed"))),
    }
}

/// Something secret in a file only its owner can read, or in environment variables.
struct Secret {
    file: Option<PathBuf>,
    vars: &'static [&'static str],
    /// As last read, to be kept out of sessions and telemetry.
    known: Mutex<Vec<String>>,
}

impl Secret {
    fn new(file: Option<&str>, vars: &'static [&'static str]) -> Self {
        Secret { file: file.map(PathBuf::from), vars, known: Mutex::new(vec![]) }
    }

    /// The values: lines of the file, or one for each variable. Read anew each time, so a changed
    /// password works without a restart.
    fn read(&self) -> io::Result<Vec<String>> {
        let bad = |why: String| io::Error::new(io::ErrorKind::PermissionDenied, why);
        let values: Vec<String> = match &self.file {
            Some(p) => {
                let at = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", p.display()));
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if std::fs::metadata(p).map_err(at)?.permissions().mode() & 0o077 != 0 {
                        return Err(bad(format!("others can read {}; run: chmod 600 {0}", p.display())));
                    }
                }
                std::fs::read_to_string(p).map_err(at)?.lines().map(|l| l.trim_end_matches('\r').to_string()).collect()
            }
            None => self.vars.iter().map(|v| std::env::var(v).unwrap_or_default()).collect(),
        };
        if values.len() < self.vars.len() || values.iter().take(self.vars.len()).any(String::is_empty) {
            return Err(bad(match &self.file {
                Some(p) => format!("{} must have {} line(s)", p.display(), self.vars.len()),
                None => format!("{} must be set, or a file with it named in the config", self.vars.join(" and ")),
            }));
        }
        *self.known.lock().unwrap_or_else(|p| p.into_inner()) = values.clone();
        Ok(values)
    }

    fn known(&self) -> Vec<String> {
        let known = self.known.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if known.is_empty() { self.read().unwrap_or_default() } else { known }
    }
}

/// The innermost cause of an error; the outer ones only say that something failed.
fn cause<'a>(e: &'a (dyn std::error::Error + 'static)) -> &'a (dyn std::error::Error + 'static) {
    let mut at = e;
    while let Some(next) = at.source() {
        at = next;
    }
    at
}

/// Whether a host, by itself and without a lookup, is this computer.
fn is_here(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    host == "localhost" || bare.parse::<std::net::IpAddr>().is_ok_and(|a| a.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_can_be_made_from_anywhere() {
        let call = || wait(|| async { tokio::time::sleep(std::time::Duration::from_millis(1)).await; Ok(7) }).unwrap();
        assert_eq!(call(), 7);
        assert_eq!(Builder::new_multi_thread().build().unwrap().block_on(async { tokio::spawn(async move { call() }).await.unwrap() }), 7);
        let one = Builder::new_current_thread().build().unwrap();
        assert_eq!(one.block_on(async { call() }), 7);
        assert_eq!(one.block_on(async { tokio::task::spawn_blocking(call).await.unwrap() }), 7);
    }

    #[test]
    fn secrets_come_from_private_files() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("keys");
        let s = Secret::new(p.to_str(), &["A", "B"]);
        assert!(s.read().is_err() && s.known().is_empty());
        std::fs::write(&p, "one\r\ntwo\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
            let e = s.read().unwrap_err().to_string();
            assert!(e.contains("chmod 600") && !e.contains("one"), "{e}");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(s.known(), ["one", "two"]);
        std::fs::write(&p, "one\n").unwrap();
        assert!(s.read().unwrap_err().to_string().contains("2 line(s)"));
        assert!(Secret::new(None, &["STEWPOT_TEST_NOT_SET"]).read().unwrap_err().to_string().contains("STEWPOT_TEST_NOT_SET"));
        assert!(is_here("localhost") && is_here("127.0.0.1") && is_here("[::1]") && is_here("::1"));
        assert!(!is_here("localhost.example.org") && !is_here("10.0.0.1") && !is_here("db"));
    }
}
