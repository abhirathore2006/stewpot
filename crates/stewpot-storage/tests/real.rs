//! Against a real Postgres and a real S3-compatible service, which CI starts (`storage` in
//! `.github/workflows/ci.yml`). Without them these tests do nothing, and say so.
//!
//! | Variable | |
//! |---|---|
//! | `STEWPOT_TEST_POSTGRES` | `host:port/database/user`; the password is in `STEWPOT_POSTGRES_PASSWORD` |
//! | `STEWPOT_TEST_POSTGRES_CA` | authority of the server's certificate, a file |
//! | `STEWPOT_TEST_S3` | `url bucket`; the keys are in the usual variables |
//! | `STEWPOT_TEST_POSTGRES_CONTAINER`, `STEWPOT_TEST_S3_CONTAINER` | killed and started again |
//! | `STEWPOT_REQUIRE_STORAGE` | fail, rather than skip, without all of them |

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use stewpot_core::config::{PostgresToml, S3Toml};
use stewpot_core::eventlog::{read_events, EventLog, EventMeta};
use stewpot_core::store::{self, conformance, FileStore, Options, SplitStore, Store};
use stewpot_core::EngineConfig;
use stewpot_protocol::{EventKind, SessionId};
use stewpot_storage::{PostgresStore, S3};

/// One at a time: some of them kill the servers.
fn alone() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|p| p.into_inner())
}

fn var(name: &str) -> Option<String> {
    let v = std::env::var(name).ok().filter(|v| !v.is_empty());
    if v.is_none() {
        assert!(std::env::var_os("STEWPOT_REQUIRE_STORAGE").is_none(), "{name} is not set");
        eprintln!("skipped: {name} is not set");
    }
    v
}

fn postgres() -> Option<PostgresToml> {
    let v = var("STEWPOT_TEST_POSTGRES")?;
    let (at, rest) = v.split_once('/').unwrap();
    let ((host, port), (database, user)) = (at.split_once(':').unwrap(), rest.split_once('/').unwrap());
    let schema = Some(format!("t_{}", uuid::Uuid::new_v4().simple()));
    Some(PostgresToml { host: host.into(), port: port.parse().ok(), database: database.into(), user: user.into(), schema, password_file: None, ca_file: None })
}

fn s3() -> Option<S3Toml> {
    let v = var("STEWPOT_TEST_S3")?;
    let (url, bucket) = v.split_once(' ').unwrap();
    let prefix = Some(format!("tests/{}", uuid::Uuid::new_v4().simple()));
    Some(S3Toml { url: url.into(), bucket: bucket.into(), region: None, prefix, keys_file: None, ca_file: None })
}

fn pg(at: &PostgresToml) -> Arc<dyn Store> {
    Arc::new(PostgresStore::new(at).unwrap())
}

fn both(at: &PostgresToml, o: &S3Toml) -> Arc<dyn Store> {
    Arc::new(SplitStore::new(pg(at), Arc::new(S3::new(o).unwrap())))
}

fn key(id: &SessionId, name: &str) -> String {
    format!("sessions/{}/{name}", id.0)
}

fn new_id() -> SessionId {
    stewpot_core::ids::new_session_id()
}

/// A line to the server that can be slow, silent or cut.
struct Line {
    port: u16,
    /// Bytes still let through from the server; then every connection is cut. Negative: all.
    answers: Arc<AtomicI64>,
    /// The same towards the server.
    asks: Arc<AtomicI64>,
    delay: Arc<AtomicU64>,
    /// Once this went to the server, no answer comes back, and nobody can connect again.
    last_words: Arc<Mutex<Option<Vec<u8>>>>,
    /// New connections are closed at once.
    down: Arc<AtomicBool>,
    /// Nothing gets through, but nothing is closed either.
    silent: Arc<AtomicBool>,
    open: Arc<Mutex<Vec<TcpStream>>>,
}

impl Line {
    fn to(at: &mut PostgresToml) -> Line {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let line = Line {
            port: l.local_addr().unwrap().port(),
            answers: Arc::new(AtomicI64::new(-1)),
            asks: Arc::new(AtomicI64::new(-1)),
            delay: Default::default(),
            last_words: Default::default(),
            down: Default::default(),
            silent: Default::default(),
            open: Default::default(),
        };
        let last_words = line.last_words.clone();
        let to = (at.host.clone(), at.port.unwrap());
        (at.host, at.port) = ("127.0.0.1".into(), Some(line.port));
        let (answers, asks, delay, down, silent, open) = (line.answers.clone(), line.asks.clone(), line.delay.clone(), line.down.clone(), line.silent.clone(), line.open.clone());
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                if down.load(SeqCst) {
                    continue;
                }
                let Ok(s) = TcpStream::connect((to.0.as_str(), to.1)) else { continue };
                for x in [&c, &s] {
                    x.set_nodelay(true).unwrap();
                    open.lock().unwrap().push(x.try_clone().unwrap());
                }
                for (asking, mut from, mut to, left) in [(true, c.try_clone().unwrap(), s.try_clone().unwrap(), asks.clone()), (false, s, c, answers.clone())] {
                    let (delay, silent, answers, down, last_words) = (delay.clone(), silent.clone(), answers.clone(), down.clone(), last_words.clone());
                    std::thread::spawn(move || {
                        let mut b = [0; 16 * 1024];
                        while let Ok(n @ 1..) = from.read(&mut b) {
                            std::thread::sleep(Duration::from_millis(delay.load(SeqCst)));
                            while silent.load(SeqCst) {
                                std::thread::sleep(Duration::from_millis(20));
                            }
                            let mut words = last_words.lock().unwrap();
                            if asking && words.as_ref().is_some_and(|w| b[..n].windows(w.len()).any(|x| x == w)) {
                                *words = None;
                                down.store(true, SeqCst);
                                answers.store(0, SeqCst);
                            }
                            drop(words);
                            let may = left.load(SeqCst);
                            let pass = if may < 0 { n } else { n.min(may as usize) };
                            if to.write_all(&b[..pass]).is_err() {
                                break;
                            }
                            if may >= 0 {
                                left.store(may - pass as i64, SeqCst);
                                if pass < n || may == pass as i64 {
                                    left.store(-1, SeqCst);
                                    break;
                                }
                            }
                        }
                        let _ = (from.shutdown(Shutdown::Both), to.shutdown(Shutdown::Both));
                    });
                }
            }
        });
        line
    }

    fn cut(&self) {
        self.open.lock().unwrap().drain(..).for_each(|s| _ = s.shutdown(Shutdown::Both));
    }
}

#[test]
fn postgres_does_what_every_store_must() {
    let _one = alone();
    let Some(at) = postgres() else { return };
    conformance::check(&|| pg(&at));
    assert_eq!(pg(&at).inspect(false).unwrap(), Vec::<String>::new());
}

#[test]
fn with_object_storage_they_do_too() {
    let _one = alone();
    let (Some(at), Some(o)) = (postgres(), s3()) else { return };
    conformance::check(&|| both(&at, &o));
    conformance::check_large(&|| both(&at, &o));
    let t = tempfile::tempdir().unwrap();
    let o = S3Toml { prefix: Some("tests/files".into()), ..o };
    let files = || Arc::new(SplitStore::new(Arc::new(FileStore::new(t.path())), Arc::new(S3::new(&o).unwrap()))) as Arc<dyn Store>;
    conformance::check(&files);
    conformance::check_large(&files);
}

/// More objects than one page of a listing holds.
#[test]
fn long_listings_are_complete() {
    let _one = alone();
    let Some(o) = s3() else { return };
    let s = S3::new(&o).unwrap();
    use stewpot_core::store::Objects;
    std::thread::scope(|t| {
        for w in 0..8 {
            let s = &s;
            t.spawn(move || (0..150).for_each(|n| s.put(&format!("many/{w}-{n:03}"), b"x").unwrap()));
        }
    });
    let all = s.list("many/").unwrap();
    assert_eq!(all.len(), 1200);
    assert!(all.is_sorted() && all[0] == "many/0-000");
}

/// The first writer loses its connection, a second takes the log over, and the first comes back.
#[test]
fn an_old_writer_cannot_write_any_more() {
    let _one = alone();
    let Some(at) = postgres() else { return };
    let mut through = at.clone();
    let line = Line::to(&mut through);
    let (a, b) = (pg(&through), pg(&at));
    let (id, free) = (new_id(), new_id());
    let (mut old, _) = a.open_log(&id).unwrap().unwrap();
    let (mut other, _) = a.open_log(&free).unwrap().unwrap();
    old.append(1, "one").unwrap();
    assert!(b.open_log(&id).unwrap().is_none());

    line.down.store(true, SeqCst);
    line.cut();
    let until = Instant::now() + Duration::from_secs(20);
    let (mut new, lines) = loop {
        if let Some(l) = b.open_log(&id).unwrap() {
            break l;
        }
        assert!(Instant::now() < until, "the lock of a lost connection stays");
    };
    assert_eq!(lines, ["one"]);
    new.append(2, "two").unwrap();
    line.down.store(false, SeqCst);

    let e = old.append(2, "forked").unwrap_err().to_string();
    assert!(e.contains("another Stewpot has taken over"), "{e}");
    assert!(a.put(&key(&id, "meta.json"), b"old").is_err(), "nor its records");
    // Everything else goes on, also when the new one is gone.
    other.append(1, "still mine").unwrap();
    a.put("agents.json", b"[]").unwrap();
    drop(new);
    assert!(old.append(2, "forked").is_err());
    drop(old);
    assert_eq!(b.read_log(&id).unwrap(), ["one", "two"]);
    let (mut again, lines) = a.open_log(&id).unwrap().unwrap();
    assert_eq!(lines.len(), 2);
    again.append(3, "three").unwrap();
}

/// What a service writes under its lock is refused once another service has that lock.
#[test]
fn a_service_that_lost_its_lock_changes_nothing() {
    let _one = alone();
    let Some(at) = postgres() else { return };
    let mut through = at.clone();
    let line = Line::to(&mut through);
    let (a, b) = (pg(&through), pg(&at));
    let held = a.try_lock("scheduler").unwrap().unwrap();
    line.cut();
    // Nobody was faster: it goes on as if nothing had happened.
    a.put("schedules.json", b"[1]").unwrap();
    assert!(b.try_lock("scheduler").unwrap().is_none());

    line.down.store(true, SeqCst);
    line.cut();
    let until = Instant::now() + Duration::from_secs(20);
    let theirs = loop {
        if let Some(l) = b.try_lock("scheduler").unwrap() {
            break l;
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(50));
    };
    line.down.store(false, SeqCst);
    assert!(a.put("schedules.json", b"[2]").is_err());
    assert!(a.reach().is_err(), "so its health check fails");
    assert_eq!(b.get("schedules.json").unwrap().unwrap(), b"[1]");
    drop(theirs);
    assert!(a.put("schedules.json", b"[2]").is_err(), "for good");
    drop(held);
    a.put("schedules.json", b"[2]").unwrap();
}

/// The connection is cut after every number of bytes, in both directions. What was reported as
/// saved is there once and in order, and nothing else is.
#[test]
fn a_cut_line_loses_and_invents_nothing() {
    let _one = alone();
    let Some(mut at) = postgres() else { return };
    let direct = at.clone();
    let line = Line::to(&mut at);
    let s = pg(&at);
    let id = new_id();
    let (mut log, _) = s.open_log(&id).unwrap().unwrap();
    let mut saved: Vec<String> = vec![];
    for (n, side) in (0..120).flat_map(|n| [(n, &line.answers), (n * 5, &line.asks)]) {
        side.store(n, SeqCst);
        let text = format!("{{\"entry\":{}}}", saved.len());
        log.append(saved.len() as u64 + 1, &text).unwrap();
        saved.push(text);
    }
    line.answers.store(-1, SeqCst);
    line.asks.store(-1, SeqCst);
    assert_eq!(pg(&direct).read_log(&id).unwrap(), saved);

    // Written, but the answer is lost and nobody can be asked: that is reported as not saved. The
    // entry that then takes its number is the one that counts.
    for keep_going in [false, true] {
        *line.last_words.lock().unwrap() = Some(b"lost".to_vec());
        let e = log.append(saved.len() as u64 + 1, "lost").unwrap_err().to_string();
        assert!(e.contains("does not answer") && s.fault().is_some(), "{e}");
        let there = pg(&direct).read_log(&id).unwrap();
        assert_eq!(there.last().unwrap(), "lost", "this test wants the case that it did arrive");
        line.down.store(false, SeqCst);
        if keep_going {
            // The very same entry again is not written twice.
            log.append(saved.len() as u64 + 1, "lost").unwrap();
            saved.push("lost".into());
        } else {
            log.append(saved.len() as u64 + 1, "after").unwrap();
            saved.push("after".into());
        }
        assert_eq!(pg(&direct).read_log(&id).unwrap(), saved);
        assert_eq!(s.fault(), None);
    }

    // Records and locks over the same bad line.
    for n in 0..80 {
        line.answers.store(n, SeqCst);
        s.put("conf/x", n.to_string().as_bytes()).unwrap();
        line.answers.store(n, SeqCst);
        assert_eq!(s.get("conf/x").unwrap().unwrap(), n.to_string().as_bytes());
        line.answers.store(n, SeqCst);
        let l = s.try_lock("conf").unwrap().expect("nobody else has it");
        drop(l);
        line.answers.store(n, SeqCst);
        match s.delete("conf/x") {
            Ok(true) => {}
            Ok(false) => panic!("it was there"),
            Err(e) => assert!(e.to_string().contains("it is gone now"), "{e}"),
        }
        line.answers.store(-1, SeqCst);
        assert_eq!(pg(&direct).get("conf/x").unwrap(), None);
    }
    drop(log);
    assert!(pg(&direct).open_log(&id).unwrap().is_some());
}

#[test]
fn a_slow_line_is_only_slow_and_a_silent_one_is_an_error() {
    let _one = alone();
    let Some(mut at) = postgres() else { return };
    let line = Line::to(&mut at);
    line.delay.store(150, SeqCst);
    let store = pg(&at);
    let log = EventLog::open(store.clone(), new_id()).unwrap();
    for n in 0..10 {
        log.append(EventKind::InputAdded { text: n.to_string(), attachments: vec![] }, EventMeta::default()).unwrap();
    }
    store.put("artifacts/a/v1", &vec![7; 4 << 20]).unwrap();
    assert!(store.get("artifacts/a/v1").unwrap().unwrap() == vec![7; 4 << 20]);
    assert_eq!(read_events(&*store, log.session_id()).unwrap().len(), 10);

    line.delay.store(0, SeqCst);
    line.silent.store(true, SeqCst);
    let start = Instant::now();
    let e = log.append(EventKind::InputAdded { text: "silence".into(), attachments: vec![] }, EventMeta::default()).unwrap_err().to_string();
    assert!(e.contains("does not answer") && start.elapsed() < Duration::from_secs(90), "{e} after {:?}", start.elapsed());
    line.silent.store(false, SeqCst);
    log.append(EventKind::InputAdded { text: "back".into(), attachments: vec![] }, EventMeta::default()).unwrap();
    assert_eq!(read_events(&*store, log.session_id()).unwrap().len(), 11);
}

fn docker(args: &[&str]) {
    let o = std::process::Command::new("docker").args(args).output().unwrap();
    assert!(o.status.success(), "docker {args:?}: {}", String::from_utf8_lossy(&o.stderr));
}

/// `docker kill` in the middle of writing, several times.
#[test]
fn a_killed_database_keeps_what_was_saved() {
    let _one = alone();
    let (Some(at), Some(container)) = (postgres(), var("STEWPOT_TEST_POSTGRES_CONTAINER")) else { return };
    let s = pg(&at);
    let log = EventLog::open(s.clone(), new_id()).unwrap();
    let (stop, done) = (AtomicBool::new(false), AtomicU64::new(0));
    let mut saved = vec![];
    std::thread::scope(|t| {
        t.spawn(|| {
            for round in 1..=3 {
                while done.load(SeqCst) < round * 40 {
                    std::thread::sleep(Duration::from_millis(1));
                }
                docker(&["kill", "-s", "KILL", &container]);
                std::thread::sleep(Duration::from_secs(if round == 3 { 14 } else { 1 }));
                docker(&["start", &container]);
            }
            stop.store(true, SeqCst);
        });
        let mut failed = 0;
        for n in 0.. {
            let after = stop.load(SeqCst);
            match log.append(EventKind::InputAdded { text: n.to_string(), attachments: vec![] }, EventMeta::default()) {
                Ok(e) => {
                    saved.push(e);
                    done.fetch_add(1, SeqCst);
                    if after {
                        break;
                    }
                }
                Err(_) => failed += 1,
            }
        }
        assert!(failed > 0, "the last time it is away for longer than anyone waits");
    });
    assert!(saved.len() > 120);
    let there = read_events(&*pg(&at), log.session_id()).unwrap();
    assert_eq!(there.iter().map(|e| &e.hash).collect::<Vec<_>>(), saved.iter().map(|e| &e.hash).collect::<Vec<_>>());
}

#[test]
fn a_killed_object_storage_keeps_what_was_saved() {
    let _one = alone();
    let (Some(at), Some(o), Some(container)) = (postgres(), s3(), var("STEWPOT_TEST_S3_CONTAINER")) else { return };
    let s = both(&at, &o);
    let (stop, big) = (AtomicBool::new(false), |n: u32| vec![n as u8; 100_000]);
    let mut saved = vec![];
    std::thread::scope(|t| {
        t.spawn(|| {
            for pause in [1, 14] {
                std::thread::sleep(Duration::from_secs(1));
                docker(&["kill", "-s", "KILL", &container]);
                std::thread::sleep(Duration::from_secs(pause));
                docker(&["start", &container]);
            }
            stop.store(true, SeqCst);
        });
        let mut failed = 0;
        for n in 0.. {
            let after = stop.load(SeqCst);
            match s.put(&format!("artifacts/a/v{n}"), &big(n)) {
                Ok(()) => {
                    saved.push(n);
                    if after {
                        break;
                    }
                }
                Err(e) => {
                    assert!(e.to_string().contains("does not answer"), "{e}");
                    assert!(s.get(&format!("artifacts/a/v{n}")).unwrap().is_none(), "a record that was not saved is not there");
                    failed += 1;
                }
            }
        }
        assert!(failed > 0);
    });
    for n in saved {
        assert!(s.get(&format!("artifacts/a/v{n}")).unwrap().unwrap() == big(n), "{n}");
    }
}

fn private(t: &tempfile::TempDir, name: &str, text: &str) -> Option<String> {
    let p = t.path().join(name);
    std::fs::write(&p, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    Some(p.display().to_string())
}

#[test]
fn a_wrong_password_is_said_at_once_and_not_repeated() {
    let _one = alone();
    let (Some(at), Some(o)) = (postgres(), s3()) else { return };
    let t = tempfile::tempdir().unwrap();
    let start = Instant::now();
    let file = private(&t, "password", "made-up-password\n");
    let wrong = PostgresToml { password_file: file.clone(), ..at.clone() };
    let s = pg(&wrong);
    let e = s.reach().unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "{e}");
    assert!(e.to_string().contains("password") && !e.to_string().contains("made-up"), "{e}");
    assert_eq!(s.secrets(), ["made-up-password"], "so that it is hidden elsewhere");
    assert!(!format!("{:?}", s.place()).contains("made-up"));
    // The right one in the same file works without a restart.
    private(&t, "password", &std::env::var("STEWPOT_POSTGRES_PASSWORD").unwrap());
    s.reach().unwrap();
    assert!(pg(&PostgresToml { database: "not_there".into(), ..at }).reach().unwrap_err().to_string().contains("does not exist"));

    let wrong = S3Toml { keys_file: private(&t, "keys", "made-up-id\nmade-up-secret\n"), ..o.clone() };
    let e = SplitStore::new(Arc::new(FileStore::new(t.path())), Arc::new(S3::new(&wrong).unwrap())).reach().unwrap_err();
    assert!(e.kind() == std::io::ErrorKind::PermissionDenied && !e.to_string().contains("made-up"), "{e}");
    let id = std::env::var("STEWPOT_S3_ACCESS_KEY_ID").unwrap();
    let wrong = S3Toml { keys_file: private(&t, "keys", &format!("{id}\nmade-up-secret\n")), ..o.clone() };
    assert!(both(&postgres().unwrap(), &wrong).reach().unwrap_err().to_string().contains("SignatureDoesNotMatch"));
    let e = both(&postgres().unwrap(), &S3Toml { bucket: "not-there".into(), ..o }).reach().unwrap_err();
    assert!(e.to_string().contains("NoSuchBucket"), "{e}");
    assert!(start.elapsed() < Duration::from_secs(9), "none of this is tried again and again");
}

#[test]
fn over_tls_only_with_the_right_authority() {
    let _one = alone();
    let (Some(at), Some(ca)) = (postgres(), var("STEWPOT_TEST_POSTGRES_CA")) else { return };
    let with = |ca: String, host: &str| pg(&PostgresToml { ca_file: Some(ca), host: host.into(), ..at.clone() });
    let s = with(ca.clone(), "localhost");
    s.put("conf/x", b"secret").unwrap();
    let (mut log, _) = s.open_log(&new_id()).unwrap().unwrap();
    log.append(1, "one").unwrap();
    let e = with(ca, "127.0.0.1").reach().unwrap_err().to_string();
    assert!(e.contains("no secure connection"), "the certificate is for another name: {e}");
    let t = tempfile::tempdir().unwrap();
    let another = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let e = with(private(&t, "ca", &another.cert.pem()).unwrap(), "localhost").reach().unwrap_err().to_string();
    assert!(e.contains("no secure connection"), "{e}");
}

/// The log of a session from before events had an epoch.
fn old_session(s: &dyn Store, n: usize) -> SessionId {
    let id = new_id();
    let (mut log, _) = s.open_log(&id).unwrap().unwrap();
    let mut prev = String::new();
    for seq in 1..=(n % 7 + 2) {
        let head = format!(r#"{{"session_id":"{id}","seq":{seq},"ts":"2026-01-01T00:00:00Z","provenance":"user","#);
        let kind = format!(r#""type":"input.added","text":"héllo \"hash\":\"x\", {n} {seq}"}}"#);
        prev = hex::encode(Sha256::digest(format!("{prev}\n{head}{kind}")));
        log.append(seq as u64, &format!(r#"{head}"hash":"{prev}",{kind}"#)).unwrap();
    }
    s.put(&key(&id, "meta.json"), format!("{{\"n\":{n}}}").as_bytes()).unwrap();
    if n.is_multiple_of(3) {
        s.put(&key(&id, "checkpoints/cp/0.bin"), &vec![n as u8; 100_000]).unwrap();
        s.put(&key(&id, "checkpoints/cp/manifest.json"), b"{}").unwrap();
    }
    id
}

/// 46 sessions from files to the database and object storage, with the line cut on the way, and back.
#[test]
fn a_move_there_and_back() {
    let _one = alone();
    let (Some(at), Some(o)) = (postgres(), s3()) else { return };
    let t = tempfile::tempdir().unwrap();
    let files = |n: &str| Arc::new(FileStore::new(t.path().join(n))) as Arc<dyn Store>;
    let (first, back) = (files("first"), files("back"));
    let ids: Vec<SessionId> = (0..46).map(|n| old_session(&*first, n)).collect();
    for (k, v) in [("agents.json", "[1]"), ("schedules.json", "{}"), ("artifacts/a/meta.json", "{}"), ("webhooks/h/e", "body"), ("calls/2026-01-01/k.json", "{}")] {
        first.put(k, v.as_bytes()).unwrap();
    }
    first.put("artifacts/a/v1", &vec![9; 3 << 20]).unwrap();

    let mut bad = at.clone();
    let line = Line::to(&mut bad);
    let progress = |done: usize, _: usize| {
        if done == 20 {
            line.down.store(true, SeqCst);
            line.cut();
        }
    };
    let cut = store::move_to(&first, &both(&bad, &o), &Options { progress: Some(&progress), ..Default::default() }, || panic!("switched"));
    assert!(cut.unwrap_err().to_string().contains("does not answer"));
    line.down.store(false, SeqCst);
    // The old place is as usable as before, and is used before the next try.
    let more = EventLog::open(first.clone(), ids[3].clone()).unwrap();
    more.append(EventKind::SessionClosed {}, EventMeta::default()).unwrap();
    drop(more);
    let refused = EventLog::open(both(&at, &o), ids[0].clone()).err().unwrap().to_string();
    assert!(refused.contains("only a part"), "{refused}");

    let there = both(&bad, &o);
    let m = store::move_to(&first, &there, &Options::default(), || Ok(())).unwrap();
    assert_eq!(m.sessions, 46);
    let there = both(&at, &o);
    let c = store::check(&*there, false).unwrap();
    assert_eq!((c.sessions, c.events, c.problems), (46, m.events, vec![]));
    let log = EventLog::open(there.clone(), ids[5].clone()).unwrap();
    log.append(EventKind::SessionClosed {}, EventMeta::default()).unwrap();
    drop(log);

    store::move_to(&there, &back, &Options::default(), || Ok(())).unwrap();
    for id in &ids {
        let (was, is) = (first.read_log(id).unwrap(), back.read_log(id).unwrap());
        assert!(is.starts_with(&was) && is.len() - was.len() == usize::from(*id == ids[5]));
        read_events(&*back, id).unwrap();
        for k in ["meta.json", "checkpoints/cp/0.bin", "checkpoints/cp/manifest.json"] {
            assert!(first.get(&key(id, k)).unwrap() == back.get(&key(id, k)).unwrap(), "{k}");
        }
    }
    for k in ["agents.json", "schedules.json", "artifacts/a/meta.json", "artifacts/a/v1", "webhooks/h/e", "calls/2026-01-01/k.json"] {
        assert!(first.get(k).unwrap() == back.get(k).unwrap(), "{k}");
    }
    assert!(EventLog::open(there, ids[0].clone()).err().unwrap().to_string().contains("only an old copy"));
}

#[test]
fn a_backup_goes_from_any_store_to_any_store() {
    let _one = alone();
    let (Some(at), Some(o)) = (postgres(), s3()) else { return };
    let t = tempfile::tempdir().unwrap();
    let cfg = |dir: &str, store: Arc<dyn Store>| {
        let mut c = EngineConfig::from_home();
        (c.data_dir, c.store) = (t.path().join(dir), Some(store));
        std::fs::create_dir_all(&c.data_dir).unwrap();
        c
    };
    let from = both(&at, &o);
    let ids: Vec<SessionId> = (0..4).map(|n| old_session(&*from, n)).collect();
    from.put("artifacts/a/v1", &vec![5; 200_000]).unwrap();
    let mut tar = vec![];
    stewpot_core::backup::backup(&cfg("a", from.clone()), "me", false, &mut tar).unwrap();
    let files: Arc<dyn Store> = Arc::new(FileStore::new(t.path().join("b")));
    let database = both(&postgres().unwrap(), &s3().unwrap());
    for (dir, to) in [("b", files), ("c", database)] {
        let r = stewpot_core::backup::restore(&cfg(dir, to.clone()), &tar[..], false).unwrap();
        assert_eq!(r.manifest.sessions(), 4);
        for id in &ids {
            assert_eq!(to.read_log(id).unwrap(), from.read_log(id).unwrap());
        }
        assert!(to.get("artifacts/a/v1").unwrap() == from.get("artifacts/a/v1").unwrap());
        assert!(to.get(&key(&ids[0], "checkpoints/cp/0.bin")).unwrap().unwrap() == vec![0; 100_000]);
        let e = stewpot_core::backup::restore(&cfg(dir, to), &tar[..], false).unwrap_err().to_string();
        assert!(e.contains("already holds"), "{e}");
    }
}
