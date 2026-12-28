//! Logs, records and locks in a Postgres database.
//!
//! Everything goes over one connection. The locks belong to it: the database frees them when it
//! ends, so a program that dies holds nothing, and what arrives over the connection arrives while
//! the locks are held.
//!
//! When the connection is lost, the database may or may not have done what was asked last. So the
//! new connection first makes sure that the old one is out of the way:
//!
//! 1. Each lock is taken again. Beside it the database keeps a token of its last holder. If the
//!    token is still ours, nobody had the lock meanwhile, and it gets a new token. If not, the lock
//!    is lost for good, and everything done under it is refused from then on.
//! 2. An entry is written only together with a check of the token. So once the new token is there,
//!    nothing that is still on its way over the old connection can be written.
//! 3. Then the log tells whether the last entry arrived. If it did, it is not written twice. If it
//!    was reported as not saved, it is taken out before the next one gets its number.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::task::{Context, Poll};
use std::time::Duration;

use sha2::{Digest, Sha256};
use stewpot_core::config::PostgresToml;
use stewpot_core::store::{check_key, LogWriter, OpenedLog, Store, StoreLock};
use stewpot_protocol::SessionId;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::Mutex;
use tokio::time::{timeout, Instant};
use tokio_postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect};
use tokio_postgres::{Client, Socket};
use tokio_rustls::rustls;
use tokio_rustls::rustls::pki_types::pem::PemObject;

use crate::{cause, is_here, wait, Secret, PATIENCE};

/// Tables of this version. A later one that changes them counts up.
const VERSION: i32 = 1;
/// How long the database may take for one statement.
const ANSWER: Duration = Duration::from_secs(30);
/// The same for reading, which can bring a long log over a slow line. If the other side is gone,
/// the system notices that much earlier, because it asks for signs of life.
const READING: Duration = Duration::from_secs(300);
/// How long a log may be held by a connection that is just ending.
const HELD: Duration = Duration::from_millis(500);
/// Lines written in one statement.
const LINES: usize = 500;

/// Why something did not work.
enum Fail {
    /// The connection is of no use. What was asked may have been done.
    Away(String),
    /// The database said no, and did nothing.
    Refused(io::Error),
}

impl From<tokio_postgres::Error> for Fail {
    fn from(e: tokio_postgres::Error) -> Self {
        if let Some(db) = e.as_db_error() {
            let code = db.code().code();
            // Going down, starting, full, or just turned into a read-only copy.
            if code.starts_with("08") || ["57P01", "57P02", "57P03", "57P05", "53300", "25006"].contains(&code) {
                return Fail::Away(db.message().to_string());
            }
            // Only the message: the details can hold what was written.
            let kind = if code.starts_with("28") { io::ErrorKind::PermissionDenied } else { io::ErrorKind::Other };
            return Fail::Refused(io::Error::new(kind, db.message().to_string()));
        }
        let why = cause(&e);
        let text = why.to_string();
        let io = why.downcast_ref::<io::Error>();
        // A certificate that is not trusted comes as an I/O error with a TLS error in it.
        let tls = why.is::<rustls::Error>() || io.and_then(|i| i.get_ref()).is_some_and(|i| i.is::<rustls::Error>());
        if tls {
            Fail::Refused(io::Error::new(io::ErrorKind::PermissionDenied, format!("no secure connection: {text}")))
        } else if e.is_closed() || io.is_some() {
            Fail::Away(text)
        } else {
            Fail::Refused(io::Error::other(text))
        }
    }
}

type Done<T> = Result<T, Fail>;

/// A lock or a log this store holds.
struct Held {
    /// What the database may have as our token. More than one while it is not known whether the
    /// last change of it arrived.
    tokens: Vec<String>,
    lost: bool,
}

struct Link {
    client: Client,
    /// Appends to a log. Prepared once, so that an event is a single round trip.
    append: tokio_postgres::Statement,
    /// Process of the database behind this connection, and when it started.
    server: (i32, String),
}

#[derive(Default)]
struct State {
    link: Option<Link>,
    /// The connection before, until it is certain that it ended.
    before: Option<(i32, String)>,
    /// Whether the tables were found or made.
    ready: bool,
    held: HashMap<String, Held>,
}

struct Inner {
    host: String,
    config: tokio_postgres::Config,
    /// How to encrypt; `None` only on this computer.
    tls: Option<Arc<rustls::ClientConfig>>,
    schema: String,
    place: String,
    password: Secret,
    state: Mutex<State>,
    fault: StdMutex<Option<String>>,
}

/// See the module's description.
pub struct PostgresStore(Arc<Inner>);

fn token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn lost(name: &str) -> io::Error {
    let what = match name.split_once(':') {
        Some(("log", id)) => format!("session {id}"),
        _ => "what this one was in charge of".into(),
    };
    io::Error::new(io::ErrorKind::PermissionDenied, format!("the connection to the database was lost, and another Stewpot has taken over {what}. Nothing more is written here"))
}

impl PostgresStore {
    /// The database named in the config. Nothing is connected yet.
    pub fn new(at: &PostgresToml) -> Result<Self, String> {
        let schema = at.schema.clone().unwrap_or_else(|| "stewpot".into());
        let plain = |s: &str| s.len() <= 63 && s.starts_with(|c: char| c.is_ascii_lowercase()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !plain(&schema) || schema.starts_with("pg_") {
            return Err("storage.postgres.schema can have small letters, digits and '_', and starts with a letter".into());
        }
        if at.host.is_empty() || at.host.contains(['@', ',']) || at.host.contains("://") {
            return Err("storage.postgres.host must be only a host name; user, port and database have their own settings".into());
        }
        let socket = at.host.starts_with('/');
        let port = at.port.unwrap_or(5432);
        let tls = if at.ca_file.is_some() || !(socket || is_here(&at.host)) { Some(Arc::new(tls_config(at.ca_file.as_deref())?)) } else { None };
        let mut config = tokio_postgres::Config::new();
        config
            .host(&at.host)
            .port(port)
            .dbname(&at.database)
            .user(&at.user)
            .application_name("stewpot")
            .connect_timeout(Duration::from_secs(5))
            .keepalives_idle(Duration::from_secs(20))
            .keepalives_interval(Duration::from_secs(5))
            .keepalives_retries(3)
            .ssl_mode(if tls.is_some() { tokio_postgres::config::SslMode::Require } else { tokio_postgres::config::SslMode::Disable });
        Ok(PostgresStore(Arc::new(Inner {
            host: at.host.clone(),
            config,
            tls,
            place: format!("Postgres at {}{} (database {}, schema {schema})", at.host, if socket { String::new() } else { format!(":{port}") }, at.database),
            schema,
            password: Secret::new(at.password_file.as_deref(), &["STEWPOT_POSTGRES_PASSWORD"]),
            state: Mutex::default(),
            fault: StdMutex::default(),
        })))
    }
}

#[allow(deprecated)] // ring::default_provider: deprecated only for lacking PQ key exchange.
fn tls_config(ca: Option<&str>) -> Result<rustls::ClientConfig, String> {
    let mut roots = rustls::RootCertStore::empty();
    match ca {
        // Only this one: a database with its own authority has no use for the public ones.
        Some(p) => {
            let bad = |e: String| format!("{p}: {e}");
            for c in rustls::pki_types::CertificateDer::pem_file_iter(p).map_err(|e| bad(e.to_string()))? {
                roots.add(c.map_err(|e| bad(e.to_string()))?).map_err(|e| bad(e.to_string()))?;
            }
            if roots.is_empty() {
                return Err(bad("there is no certificate in it".into()));
            }
        }
        None => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
    }
    rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map(|b| b.with_root_certificates(roots).with_no_client_auth())
        .map_err(|e| e.to_string())
}

/// Encrypts the connection. The certificate has to be valid for the host in the config.
struct Tls(Arc<rustls::ClientConfig>);
struct TlsTo(Arc<rustls::ClientConfig>, rustls::pki_types::ServerName<'static>);
struct Encrypted(tokio_rustls::client::TlsStream<Socket>);

impl MakeTlsConnect<Socket> for Tls {
    type Stream = Encrypted;
    type TlsConnect = TlsTo;
    type Error = rustls::pki_types::InvalidDnsNameError;
    fn make_tls_connect(&mut self, host: &str) -> Result<TlsTo, Self::Error> {
        Ok(TlsTo(self.0.clone(), rustls::pki_types::ServerName::try_from(host.to_string())?))
    }
}

impl TlsConnect<Socket> for TlsTo {
    type Stream = Encrypted;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<Encrypted>> + Send>>;
    fn connect(self, s: Socket) -> Self::Future {
        Box::pin(async move { tokio_rustls::TlsConnector::from(self.0).connect(self.1, s).await.map(Encrypted) })
    }
}

impl tokio_postgres::tls::TlsStream for Encrypted {
    fn channel_binding(&self) -> ChannelBinding {
        ChannelBinding::none()
    }
}

impl AsyncRead for Encrypted {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Encrypted {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

impl Inner {
    /// Number of the lock `name`. Such locks are numbered for the whole database, so the schema is
    /// part of it.
    fn lock_number(&self, name: &str) -> i64 {
        let h = Sha256::digest(format!("stewpot\0{}\0{name}", self.schema));
        i64::from_be_bytes([h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]])
    }

    async fn connect_to(&self, config: &tokio_postgres::Config) -> Result<Client, tokio_postgres::Error> {
        // The task ends when the client is dropped, and takes the connection with it.
        Ok(match &self.tls {
            Some(tls) => {
                let (client, link) = config.connect(Tls(tls.clone())).await?;
                tokio::spawn(link);
                client
            }
            None => {
                let (client, link) = config.connect(tokio_postgres::NoTls).await?;
                tokio::spawn(link);
                client
            }
        })
    }

    /// Open a connection and set it up.
    async fn connect(&self) -> Done<(Client, (i32, String))> {
        let mut config = self.config.clone();
        // Not needed for a socket that knows its user, so a missing one is only an error if asked for.
        let password = self.password.read();
        if let Ok(p) = &password {
            config.password(&p[0]);
        }
        let explain = |f: Fail| match (f, &password) {
            // The database asks for one, or refuses the sign-in.
            (Fail::Refused(e), Err(p)) => Fail::Refused(io::Error::new(p.kind(), format!("{e}: {p}"))),
            (f, _) => f,
        };
        // One address after the other, by hand: the library would report only what the last one said,
        // and hide that the first refused the password.
        let mut each = vec![];
        if self.host.starts_with('/') {
            each.push(config);
        } else {
            // An answer that will not change by asking again.
            let refused = |r: stewpot_core::reach::Refusal| {
                stewpot_core::reach::log(&r, "Stewpot");
                Fail::Refused(io::Error::new(io::ErrorKind::PermissionDenied, r.why))
            };
            let network = stewpot_core::reach::network();
            network.name(&self.host).map_err(refused)?;
            let found = tokio::net::lookup_host((self.host.as_str(), 0)).await.map_err(|e| Fail::Away(format!("the host was not found: {e}")))?;
            for a in found {
                network.address(&self.host, a.ip()).map_err(refused)?;
                let mut c = config.clone();
                c.hostaddr(a.ip());
                each.push(c);
            }
        }
        let mut client = Err(Fail::Away("the host has no address".into()));
        for c in each {
            client = self.connect_to(&c).await.map_err(|e| explain(e.into()));
            if !matches!(client, Err(Fail::Away(_))) {
                break;
            }
        }
        let client = client?;
        let refuse = |why: &str| Err(Fail::Refused(io::Error::other(why.to_string())));
        let r = client
            .query_one(
                "SELECT pg_catalog.current_setting('server_version_num')::pg_catalog.int4, pg_catalog.current_setting('server_encoding'), \
                 pg_catalog.pg_is_in_recovery(), pg_catalog.pg_backend_pid(), \
                 coalesce((SELECT backend_start::pg_catalog.text FROM pg_catalog.pg_stat_activity WHERE pid = pg_catalog.pg_backend_pid()), '')",
                &[],
            )
            .await?;
        if r.get::<_, i32>(0) < 140_000 {
            return refuse("it is too old; Postgres 14 or later is needed");
        }
        if r.get::<_, String>(1) != "UTF8" {
            return refuse("the database does not use UTF-8. Make one with: CREATE DATABASE ... ENCODING 'UTF8' TEMPLATE template0");
        }
        if r.get::<_, bool>(2) {
            return Err(Fail::Away("it is a read-only copy of another database".into()));
        }
        // An answer means that it is on disk. A dead client is noticed soon, which frees its locks.
        client
            .batch_execute(
                "SET search_path = pg_catalog; SET client_min_messages = warning; SET statement_timeout = '5min'; SET lock_timeout = '10s'; \
                 SET idle_session_timeout = 0; SET idle_in_transaction_session_timeout = '30s'; \
                 SET tcp_keepalives_idle = 20; SET tcp_keepalives_interval = 5; SET tcp_keepalives_count = 3; SET tcp_user_timeout = '30s'; \
                 SELECT set_config('synchronous_commit', 'on', false) WHERE current_setting('synchronous_commit') <> 'remote_apply'",
            )
            .await?;
        Ok((client, (r.get(3), r.get(4))))
    }

    /// Make the tables, if they are not there.
    async fn prepare(&self, c: &Client) -> Done<()> {
        let s = &self.schema;
        let there: bool = c.query_one("SELECT to_regclass($1) IS NOT NULL", &[&format!("{s}.about")]).await?.get(0);
        if !there {
            let has: bool = c.query_one("SELECT to_regnamespace($1) IS NOT NULL", &[s]).await?.get(0);
            // Asking to make a schema needs the right to, even when it is there.
            let schema = if has { String::new() } else { format!("CREATE SCHEMA IF NOT EXISTS {s};") };
            let made = c
                .batch_execute(&format!(
                    "BEGIN; SELECT pg_advisory_xact_lock({}); {schema}
                     CREATE TABLE IF NOT EXISTS {s}.about (version int4 NOT NULL);
                     INSERT INTO {s}.about SELECT {VERSION} WHERE NOT EXISTS (SELECT 1 FROM {s}.about);
                     CREATE TABLE IF NOT EXISTS {s}.holders (name text COLLATE \"C\" PRIMARY KEY, token text NOT NULL, last int8 NOT NULL DEFAULT 0);
                     CREATE TABLE IF NOT EXISTS {s}.logs (session text COLLATE \"C\", seq int8, line text NOT NULL, PRIMARY KEY (session, seq));
                     CREATE TABLE IF NOT EXISTS {s}.records (key text COLLATE \"C\" PRIMARY KEY, value bytea NOT NULL);
                     COMMIT",
                    self.lock_number("setup")
                ))
                .await;
            if let Err(e) = made {
                let _ = c.batch_execute("ROLLBACK").await;
                return Err(e.into());
            }
        }
        let version: i32 = c.query_one(&format!("SELECT version FROM {s}.about"), &[]).await?.get(0);
        if version != VERSION {
            return Err(Fail::Refused(io::Error::other(format!("the tables in schema {s} are of version {version}, and this Stewpot knows {VERSION}. Use the one that made them"))));
        }
        Ok(())
    }

    /// Have a connection, with everything held before held again or known to be lost.
    async fn ready(&self, st: &mut State) -> Done<()> {
        if let Some(l) = st.link.take() {
            if !l.client.is_closed() {
                st.link = Some(l);
                return Ok(());
            }
            st.before = Some(l.server);
        }
        let (client, server) = self.connect().await?;
        if !st.ready {
            self.prepare(&client).await?;
            st.ready = true;
        }
        let s = &self.schema;
        let append = client
            .prepare(&format!(
                "WITH w AS (UPDATE {s}.holders SET last = last + $4 WHERE name = $1 AND token = $2 AND last = $3 RETURNING 1) \
                 INSERT INTO {s}.logs (session, seq, line) SELECT $5, $3 + u.n, u.line FROM w, unnest($6::text[]) WITH ORDINALITY u(line, n)"
            ))
            .await?;
        let link = Link { client, append, server };
        if let Some((pid, start)) = &st.before {
            // It may not have noticed yet that nobody is there any more.
            let q = "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE pid = $1 AND backend_start::text = $2";
            if let Err(e) = link.client.query(q, &[pid, start]).await {
                tracing_free(e)?;
            }
        }
        for (name, h) in st.held.iter_mut().filter(|(_, h)| !h.lost) {
            let until = Instant::now() + Duration::from_secs(5);
            let mut have = false;
            while !have {
                have = link.client.query_one("SELECT pg_try_advisory_lock($1)", &[&self.lock_number(name)]).await?.get(0);
                if !have && Instant::now() > until {
                    break;
                }
                if !have {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            if !have {
                let q = format!("SELECT 1 FROM {}.holders WHERE name = $1 AND token = ANY($2)", self.schema);
                if link.client.query_opt(&q, &[name, &h.tokens]).await?.is_some() {
                    return Err(Fail::Away("the connection before has not ended yet".into()));
                }
                h.lost = true;
                continue;
            }
            let new = token();
            h.tokens.push(new.clone());
            let q = format!("UPDATE {}.holders SET token = $2 WHERE name = $1 AND token = ANY($3)", self.schema);
            if link.client.execute(&q, &[name, &new, &h.tokens]).await? == 1 {
                h.tokens = vec![new];
            } else {
                h.lost = true;
                link.client.execute("SELECT pg_advisory_unlock($1)", &[&self.lock_number(name)]).await?;
            }
        }
        st.before = None;
        st.link = Some(link);
        Ok(())
    }

    /// Give the connection up. Whatever it was asked last may still happen, until the next one is ready.
    fn drop_link(st: &mut State) {
        if let Some(l) = st.link.take() {
            st.before = Some(l.server);
        }
    }

    /// Refuse what belongs to a lock that was lost.
    fn may(st: &State, key: &str) -> io::Result<()> {
        let hit = st.held.iter().find(|(n, h)| {
            h.lost && match n.strip_prefix("log:") {
                Some(id) => key.strip_prefix("sessions/").and_then(|k| k.strip_prefix(id)).is_some_and(|k| k.is_empty() || k.starts_with('/')),
                None => true,
            }
        });
        hit.map_or(Ok(()), |(n, _)| Err(lost(n)))
    }

    /// Do `op`, on a new connection if this one is lost, until it is done or [`PATIENCE`] is over.
    /// `op` learns whether it may have been done already, and gets `limit` for one try.
    async fn run<T>(&self, st: &mut State, key: &str, limit: Duration, op: impl AsyncFn(&Client, bool) -> Done<T>) -> io::Result<T> {
        let until = self.patience();
        let mut again = false;
        loop {
            let why = match self.ready_in_time(st).await {
                Err(f) => f,
                Ok(()) => {
                    Self::may(st, key)?;
                    let Some(l) = &st.link else { continue };
                    let done = timeout(limit, op(&l.client, again)).await.unwrap_or_else(|_| Err(Fail::Away("no answer in time".into())));
                    match done {
                        Ok(v) => {
                            self.set_fault(None);
                            return Ok(v);
                        }
                        Err(f) => {
                            again = true;
                            f
                        }
                    }
                }
            };
            self.settle(st, why, until).await?;
        }
    }

    async fn ready_in_time(&self, st: &mut State) -> Done<()> {
        timeout(ANSWER, self.ready(st)).await.unwrap_or_else(|_| Err(Fail::Away("no answer in time".into())))
    }

    /// After a failure: an error for the caller, or a pause before the next try.
    async fn settle(&self, st: &mut State, f: Fail, until: Instant) -> io::Result<()> {
        match f {
            Fail::Refused(e) => {
                self.set_fault(None);
                Err(io::Error::new(e.kind(), format!("{}: {e}", self.place)))
            }
            Fail::Away(why) => {
                Self::drop_link(st);
                if Instant::now() > until {
                    let why = format!("{} does not answer: {why}", self.place);
                    self.set_fault(Some(why.clone()));
                    return Err(io::Error::new(io::ErrorKind::NotConnected, why));
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok(())
            }
        }
    }

    /// Until when to go on trying. Once it is known that the database is away, those who wait in
    /// line do not each find out by themselves.
    fn patience(&self) -> Instant {
        let known = self.fault.lock().unwrap_or_else(|p| p.into_inner()).is_some();
        Instant::now() + if known { Duration::ZERO } else { PATIENCE }
    }

    fn set_fault(&self, why: Option<String>) {
        *self.fault.lock().unwrap_or_else(|p| p.into_inner()) = why;
    }

    /// Take `name` for this store. For a log, how many entries it has comes back too.
    async fn hold(&self, st: &mut State, name: &str, patience: Duration) -> io::Result<Option<i64>> {
        if st.held.contains_key(name) {
            return Ok(None);
        }
        let new = token();
        let took = self
            .run(st, "", ANSWER, async |c, _| {
                let until = Instant::now() + patience;
                while !c.query_one("SELECT pg_try_advisory_lock($1)", &[&self.lock_number(name)]).await?.get::<_, bool>(0) {
                    if Instant::now() >= until {
                        return Ok(None);
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                let q = format!("INSERT INTO {}.holders AS h (name, token) VALUES ($1, $2) ON CONFLICT (name) DO UPDATE SET token = $2 RETURNING h.last", self.schema);
                match c.query_one(&q, &[&name, &new]).await {
                    Ok(r) => Ok(Some(r.get::<_, i64>(0))),
                    // Without the row, the lock must not stay either: end the connection.
                    Err(e) => Err(Fail::Away(match Fail::from(e) {
                        Fail::Away(w) => w,
                        Fail::Refused(e) => e.to_string(),
                    })),
                }
            })
            .await?;
        if took.is_some() {
            st.held.insert(name.into(), Held { tokens: vec![new], lost: false });
        }
        Ok(took)
    }

    async fn release(&self, name: &str) {
        let mut st = self.state.lock().await;
        let held = st.held.remove(name).is_some_and(|h| !h.lost);
        let Some(l) = st.link.as_ref().filter(|_| held) else { return };
        let n = self.lock_number(name);
        if !matches!(timeout(Duration::from_secs(5), l.client.execute("SELECT pg_advisory_unlock($1)", &[&n])).await, Ok(Ok(_))) {
            // The end of the connection frees it.
            Self::drop_link(&mut st);
        }
    }

    /// The keys below `prefix`, as a range.
    fn below(prefix: &str) -> (String, String) {
        // '0' comes right after '/'.
        (format!("{prefix}/"), format!("{prefix}0"))
    }
}

/// Ending the old connection is a help, not a must: without the right to, its locks end with it.
fn tracing_free(e: tokio_postgres::Error) -> Done<()> {
    match Fail::from(e) {
        Fail::Refused(_) => Ok(()),
        away => Err(away),
    }
}

/// A held lock.
struct Lock(Arc<Inner>, String);

impl StoreLock for Lock {}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = wait(|| async {
            self.0.release(&self.1).await;
            Ok(())
        });
    }
}

struct Log {
    lock: Lock,
    session: String,
    /// Entries in the log that were reported as saved.
    last: i64,
    /// Written, but the answer never came.
    unsure: Option<Vec<String>>,
}

impl Log {
    /// Write `lines` after the last entry.
    async fn write(&mut self, lines: &[String]) -> io::Result<()> {
        let inner = &self.lock.0;
        let mut st = inner.state.lock().await;
        let until = inner.patience();
        let n = lines.len() as i64;
        loop {
            let done = match inner.ready_in_time(&mut st).await {
                Err(f) => Err(f),
                Ok(()) => {
                    let (Some(l), Some(h)) = (&st.link, st.held.get(&self.lock.1)) else { continue };
                    if h.lost {
                        return Err(lost(&self.lock.1));
                    }
                    let mine = &h.tokens[0];
                    if self.unsure.is_some() {
                        // The new token is in place, so what was under way arrived by now, or never will.
                        match timeout(ANSWER, self.find_out(&l.client, mine, lines)).await.unwrap_or_else(|_| Err(Fail::Away("no answer in time".into()))) {
                            Ok(found) => {
                                self.unsure = None;
                                if found {
                                    self.last += n;
                                    inner.set_fault(None);
                                    return Ok(());
                                }
                            }
                            Err(f) => {
                                inner.settle(&mut st, f, until).await?;
                                continue;
                            }
                        }
                    }
                    let sent = timeout(ANSWER, l.client.execute(&l.append, &[&self.lock.1, mine, &self.last, &n, &self.session, &lines])).await;
                    sent.map_err(|_| Fail::Away("no answer in time".into())).and_then(|r| r.map_err(Fail::from))
                }
            };
            match done {
                Ok(rows) if rows as i64 == n => {
                    self.last += n;
                    inner.set_fault(None);
                    return Ok(());
                }
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("{}: the log of session {} is not as it was left. Was the database replaced by an older copy?", inner.place, self.session),
                    ));
                }
                Err(f) => {
                    // Also when there was no connection to send it over: asking does no harm.
                    if matches!(f, Fail::Away(_)) && st.link.is_some() {
                        self.unsure = Some(lines.to_vec());
                    }
                    inner.settle(&mut st, f, until).await?;
                }
            }
        }
    }

    /// After a lost answer: whether `lines` are in the log now. Lines of an earlier call, which was
    /// told that they are not saved, are taken out.
    async fn find_out(&self, c: &Client, mine: &String, lines: &[String]) -> Done<bool> {
        let s = &self.lock.0.schema;
        let Some(unsure) = &self.unsure else { return Ok(false) };
        let q = format!("SELECT line FROM {s}.logs WHERE session = $1 AND seq > $2 ORDER BY seq");
        let there: Vec<String> = c.query(&q, &[&self.session, &self.last]).await?.iter().map(|r| r.get(0)).collect();
        if there.is_empty() {
            return Ok(false);
        }
        if there == lines {
            return Ok(true);
        }
        if there != *unsure {
            return Err(Fail::Refused(io::Error::new(io::ErrorKind::InvalidData, format!("the log of session {} holds something else", self.session))));
        }
        let q = format!(
            "WITH w AS (UPDATE {s}.holders SET last = $3 WHERE name = $1 AND token = $2 RETURNING 1) \
             DELETE FROM {s}.logs WHERE session = $4 AND seq > $3 AND EXISTS (SELECT 1 FROM w)"
        );
        c.execute(&q, &[&self.lock.1, mine, &self.last, &self.session]).await?;
        Ok(false)
    }
}

impl LogWriter for Log {
    fn append(&mut self, seq: u64, line: &str) -> io::Result<()> {
        self.append_all(seq, &[line.to_string()])
    }

    fn append_all(&mut self, seq: u64, lines: &[String]) -> io::Result<()> {
        if seq != self.last as u64 + 1 {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("expected entry {}, got {seq}", self.last + 1)));
        }
        lines.chunks(LINES).try_for_each(|part| wait(|| self.write(part)))
    }

    fn sync(&mut self) -> io::Result<()> {
        // Each entry was on disk before it was reported as saved.
        Ok(())
    }
}

impl Store for PostgresStore {
    fn name(&self) -> &str {
        "postgres"
    }

    fn place(&self) -> String {
        self.0.place.clone()
    }

    fn private_files(&self) -> Vec<PathBuf> {
        self.0.password.file.iter().cloned().collect()
    }

    fn secrets(&self) -> Vec<String> {
        self.0.password.known()
    }

    fn fault(&self) -> Option<String> {
        self.0.fault.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn open_log(&self, id: &SessionId) -> io::Result<Option<OpenedLog>> {
        check_key(&id.0)?;
        let name = format!("log:{}", id.0);
        let Some(last) = wait(|| async { self.0.hold(&mut *self.0.state.lock().await, &name, HELD).await })? else { return Ok(None) };
        // From here on, dropping it frees the log.
        let lock = Lock(self.0.clone(), name);
        let lines = self.read_log(id)?;
        if lines.len() as i64 != last {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{}: session {} should have {last} entries, and has {}", self.0.place, id.0, lines.len())));
        }
        Ok(Some((Box::new(Log { lock, session: id.0.clone(), last, unsure: None }), lines)))
    }

    fn log_is_held(&self, id: &SessionId) -> io::Result<bool> {
        check_key(&id.0)?;
        let name = format!("log:{}", id.0);
        let free = wait(|| async { self.0.hold(&mut *self.0.state.lock().await, &name, HELD).await })?;
        Ok(free.map(|_| Lock(self.0.clone(), name)).is_none())
    }

    fn read_log(&self, id: &SessionId) -> io::Result<Vec<String>> {
        check_key(&id.0)?;
        let q = format!("SELECT line FROM {}.logs WHERE session = $1 ORDER BY seq", self.0.schema);
        wait(|| async {
            let mut st = self.0.state.lock().await;
            self.0.run(&mut st, "", READING, async |c, _| Ok(c.query(&q, &[&id.0]).await?.iter().map(|r| r.get(0)).collect())).await
        })
    }

    fn delete_session(&self, id: &SessionId) -> io::Result<bool> {
        check_key(&id.0)?;
        let (s, name) = (&self.0.schema, format!("log:{}", id.0));
        let (from, to) = Inner::below(&format!("sessions/{}", id.0));
        let q = format!(
            "WITH h AS (DELETE FROM {s}.holders WHERE name = $1), l AS (DELETE FROM {s}.logs WHERE session = $2) \
             DELETE FROM {s}.records WHERE key >= $3 AND key < $4"
        );
        wait(|| async {
            if self.0.hold(&mut *self.0.state.lock().await, &name, HELD).await?.is_none() {
                return Ok(false);
            }
            let done = {
                let mut st = self.0.state.lock().await;
                self.0.run(&mut st, "", ANSWER, async |c, _| Ok(c.execute(&q, &[&name, &id.0, &from, &to]).await?)).await
            };
            self.0.release(&name).await;
            done.map(|_| true)
        })
    }

    fn get(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        check_key(key)?;
        let q = format!("SELECT value FROM {}.records WHERE key = $1", self.0.schema);
        wait(|| async {
            let mut st = self.0.state.lock().await;
            self.0.run(&mut st, key, READING, async |c, _| Ok(c.query_opt(&q, &[&key]).await?.map(|r| r.get(0)))).await
        })
    }

    fn put(&self, key: &str, bytes: &[u8]) -> io::Result<()> {
        check_key(key)?;
        let q = format!("INSERT INTO {}.records (key, value) VALUES ($1, $2) ON CONFLICT (key) DO UPDATE SET value = $2", self.0.schema);
        wait(|| async {
            let mut st = self.0.state.lock().await;
            // Enough for a slow line: 50 kB a second.
            let limit = ANSWER + Duration::from_secs(bytes.len() as u64 / 50_000);
            // Doing it twice is the same as once.
            self.0.run(&mut st, key, limit, async |c, _| Ok(c.execute(&q, &[&key, &bytes]).await?)).await.map(drop)
        })
    }

    fn delete(&self, key: &str) -> io::Result<bool> {
        check_key(key)?;
        let q = format!("DELETE FROM {}.records WHERE key = $1", self.0.schema);
        wait(|| async {
            let mut st = self.0.state.lock().await;
            self.0
                .run(&mut st, key, ANSWER, async |c, again| match c.execute(&q, &[&key]).await? {
                    // Ours may have been the one that deleted it. Whoever deletes something to claim
                    // it must not be told that it was gone, nor that it is theirs.
                    0 if again => Err(Fail::Refused(io::Error::other(format!("the connection was lost while {key} was deleted; it is gone now")))),
                    n => Ok(n > 0),
                })
                .await
        })
    }

    fn list(&self, prefix: &str) -> io::Result<Vec<String>> {
        check_key(prefix)?;
        let (s, (from, to)) = (&self.0.schema, Inner::below(prefix));
        let logs = if prefix == "sessions" { format!("UNION SELECT substr(name, 5) FROM {s}.holders WHERE name LIKE 'log:%'") } else { String::new() };
        let q = format!("SELECT split_part(substr(key, length($1::text) + 1), '/', 1) FROM {s}.records WHERE key >= $1::text AND key < $2 {logs}");
        let mut names: Vec<String> = wait(|| async {
            let mut st = self.0.state.lock().await;
            self.0.run(&mut st, "", READING, async |c, _| Ok(c.query(&q, &[&from, &to]).await?.iter().map(|r| r.get(0)).collect())).await
        })?;
        names.sort();
        names.dedup();
        Ok(names)
    }

    fn get_below(&self, tree: &str, name: &str) -> io::Result<Vec<(String, Vec<u8>)>> {
        check_key(&format!("{tree}/{name}"))?;
        let (from, to) = Inner::below(tree);
        // The rest of the key must be one more component and the name.
        let q = format!(
            "SELECT split_part(substr(key, length($1::text) + 1), '/', 1), value FROM {}.records \
             WHERE key >= $1::text AND key < $2 AND substr(key, length($1::text) + 1 + strpos(substr(key, length($1::text) + 1), '/')) = $3 \
             AND strpos(substr(key, length($1::text) + 1), '/') > 0 ORDER BY key",
            self.0.schema
        );
        let mut all: Vec<(String, Vec<u8>)> = wait(|| async {
            let mut st = self.0.state.lock().await;
            self.0.run(&mut st, "", READING, async |c, _| Ok(c.query(&q, &[&from, &to, &name]).await?.iter().map(|r| (r.get(0), r.get(1))).collect())).await
        })?;
        all.sort();
        Ok(all)
    }

    fn inspect(&self, _clean: bool) -> io::Result<Vec<String>> {
        let s = &self.0.schema;
        let q = format!(
            "SELECT substr(h.name, 5), h.last, count(l.seq), coalesce(max(l.seq), 0) FROM {s}.holders h LEFT JOIN {s}.logs l ON l.session = substr(h.name, 5) \
             WHERE h.name LIKE 'log:%' GROUP BY h.name, h.last HAVING count(l.seq) <> h.last OR coalesce(max(l.seq), 0) <> h.last"
        );
        wait(|| async {
            let mut st = self.0.state.lock().await;
            self.0
                .run(&mut st, "", READING, async |c, _| {
                    let bad = c.query(&q, &[]).await?;
                    let mut out: Vec<String> = bad.iter().map(|r| format!("session {} should have {} entries, and has {}", r.get::<_, String>(0), r.get::<_, i64>(1), r.get::<_, i64>(2))).collect();
                    for (name, why) in [("fsync", "a power cut can lose what was saved"), ("full_page_writes", "a power cut can damage the database")] {
                        if c.query_one("SELECT current_setting($1)", &[&name]).await?.get::<_, String>(0) == "off" {
                            out.push(format!("the database runs with {name} = off: {why}"));
                        }
                    }
                    Ok(out)
                })
                .await
        })
    }

    fn try_lock(&self, name: &str) -> io::Result<Option<Box<dyn StoreLock>>> {
        check_key(name)?;
        let name = format!("lock:{name}");
        let got = wait(|| async { self.0.hold(&mut *self.0.state.lock().await, &name, Duration::ZERO).await })?;
        Ok(got.map(|_| Box::new(Lock(self.0.clone(), name)) as Box<dyn StoreLock>))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn at(host: &str, port: u16) -> PostgresToml {
        PostgresToml { host: host.into(), port: Some(port), database: "d".into(), user: "u".into(), schema: None, password_file: None, ca_file: None }
    }

    fn pem(t: &tempfile::TempDir, text: &str) -> Option<String> {
        let p = t.path().join("ca.pem");
        std::fs::write(&p, text).unwrap();
        Some(p.display().to_string())
    }

    /// A server that never gets further than being asked for encryption, so there is no database
    /// in these two: they show that nothing is sent when there is no secure connection.
    fn asked_for_encryption(answer: impl FnOnce(std::net::TcpStream) -> Vec<u8> + Send + 'static) -> (u16, std::thread::JoinHandle<Vec<u8>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut ask = [0; 8];
            c.read_exact(&mut ask).unwrap();
            assert_eq!(ask, [0, 0, 0, 8, 4, 210, 22, 47], "it asks for encryption first");
            answer(c)
        });
        (port, t)
    }

    #[test]
    fn without_encryption_nothing_is_sent() {
        let t = tempfile::tempdir().unwrap();
        let ca = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap().cert.pem();
        let (port, server) = asked_for_encryption(|mut c| {
            c.write_all(b"N").unwrap();
            let mut rest = vec![];
            let _ = c.read_to_end(&mut rest);
            rest
        });
        let s = PostgresStore::new(&PostgresToml { ca_file: pem(&t, &ca), ..at("localhost", port) }).unwrap();
        let e = s.reach().unwrap_err().to_string();
        assert!(e.contains("does not support TLS"), "{e}");
        assert!(server.join().unwrap().is_empty());
    }

    #[test]
    fn an_unknown_certificate_gets_no_password() {
        let t = tempfile::tempdir().unwrap();
        let new = || rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let theirs = new();
        #[allow(deprecated)]
        let tls = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![theirs.cert.der().clone()], rustls::pki_types::PrivatePkcs8KeyDer::from(theirs.key_pair.serialize_der()).into())
            .unwrap();
        let (port, server) = asked_for_encryption(move |mut c| {
            c.write_all(b"S").unwrap();
            let mut tls = rustls::StreamOwned::new(rustls::ServerConnection::new(Arc::new(tls)).unwrap(), c);
            let mut got = vec![];
            let _ = tls.read_to_end(&mut got);
            got
        });
        let s = PostgresStore::new(&PostgresToml { ca_file: pem(&t, &new().cert.pem()), ..at("localhost", port) }).unwrap();
        let e = s.reach().unwrap_err();
        assert!(e.kind() == io::ErrorKind::PermissionDenied && e.to_string().contains("no secure connection"), "{e}");
        assert!(server.join().unwrap().is_empty());
    }

    #[test]
    fn a_database_that_is_away_is_an_error_after_a_while() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let s = PostgresStore::new(&at("127.0.0.1", port)).unwrap();
        let time = |s: &PostgresStore| {
            let start = Instant::now();
            assert!(s.get("agents.json").unwrap_err().to_string().contains("does not answer"));
            start.elapsed()
        };
        assert!(s.fault().is_none());
        assert!(time(&s) >= PATIENCE);
        assert!(s.fault().unwrap().contains(&format!("127.0.0.1:{port}")));
        assert!(time(&s) < PATIENCE / 2, "the next one knows it already");
    }

    #[test]
    fn settings_are_checked() {
        let tls = |host: &str| PostgresStore::new(&at(host, 1)).unwrap().0.tls.is_some();
        assert!(tls("db.example.org") && tls("10.0.0.1") && !tls("localhost") && !tls("::1") && !tls("/var/run/postgresql"));
        for host in ["", "u:pw@db", "postgres://db", "a,b"] {
            let e = PostgresStore::new(&at(host, 1)).err().unwrap();
            assert!(!e.contains("pw"), "{e}");
        }
        for schema in ["", "Big", "a;b", "a\"b", "pg_x", "1a"] {
            assert!(PostgresStore::new(&PostgresToml { schema: Some(schema.into()), ..at("localhost", 1) }).is_err(), "{schema}");
        }
        let t = tempfile::tempdir().unwrap();
        assert!(PostgresStore::new(&PostgresToml { ca_file: pem(&t, "nothing"), ..at("db", 1) }).is_err());
    }
}
