//! What every [`Store`] must do. A backend's own tests call [`check`].

use std::sync::Arc;

use super::Store;

/// Run every check, panicking on the first that fails. Each call of `open` must return a new
/// handle on the same storage, as a second process would have.
pub fn check(open: &dyn Fn() -> Arc<dyn Store>) {
    records(open);
    bad_keys(open);
    logs(open);
    one_writer(open);
    deletion(open);
    locks(open);
    concurrent_puts(open);
}

fn records(open: &dyn Fn() -> Arc<dyn Store>) {
    let (a, b) = (open(), open());
    assert_eq!(a.get("conf/x.json").unwrap(), None);
    assert_eq!(a.list("conf").unwrap(), Vec::<String>::new());
    a.put("conf/x.json", b"one").unwrap();
    a.put("conf/x.json", b"two\0\xff").unwrap();
    a.put("conf/deep/y.bin", b"").unwrap();
    assert_eq!(b.get("conf/x.json").unwrap().as_deref(), Some(&b"two\0\xff"[..]), "bytes come back unchanged");
    assert_eq!(b.get("conf/deep/y.bin").unwrap().as_deref(), Some(&b""[..]), "an empty record exists");
    assert_eq!(b.list("conf").unwrap(), ["deep", "x.json"]);
    assert_eq!(b.list("conf/x.json").unwrap(), Vec::<String>::new());
    assert_eq!(b.get("conf/deep").unwrap(), None, "what only has records below it is none itself");
    a.put("conf/deeper/y.bin", b"z").unwrap();
    a.put("conf/deeper/more/y.bin", b"no").unwrap();
    assert_eq!(b.get_below("conf", "y.bin").unwrap(), [("deep".to_string(), vec![]), ("deeper".to_string(), b"z".to_vec())]);
    assert!(b.delete("conf/x.json").unwrap());
    assert!(!a.delete("conf/x.json").unwrap());
    assert_eq!(a.get("conf/x.json").unwrap(), None);
}

fn bad_keys(open: &dyn Fn() -> Arc<dyn Store>) {
    let s = open();
    for key in ["", "/etc/passwd", "a//b", "../x", "a/../b", "a/.hidden", "a\\b", "a b", "a/"] {
        assert!(s.get(key).is_err() && s.put(key, b"x").is_err() && s.delete(key).is_err() && s.list(key).is_err(), "{key:?}");
        assert!(s.try_lock(key).is_err(), "{key:?}");
        assert!(s.read_log(&stewpot_protocol::SessionId(key.into())).is_err(), "{key:?}");
    }
}

fn logs(open: &dyn Fn() -> Arc<dyn Store>) {
    let (a, b) = (open(), open());
    let id = crate::ids::new_session_id();
    assert!(a.read_log(&id).unwrap().is_empty());
    let (mut w, lines) = a.open_log(&id).unwrap().expect("a new log opens");
    assert!(lines.is_empty());
    w.append(1, r#"{"text":"héllo"}"#).unwrap();
    assert!(w.append(1, "again").is_err(), "an entry cannot be replaced");
    assert!(w.append(3, "gap").is_err(), "entries have no gaps");
    w.append(2, "two").unwrap();
    w.sync().unwrap();
    assert_eq!(b.read_log(&id).unwrap(), [r#"{"text":"héllo"}"#, "two"], "readers see the log while it is open");
    assert!(b.list("sessions").unwrap().contains(&id.0));
    drop(w);
    let (mut w, lines) = b.open_log(&id).unwrap().expect("the log opens again");
    assert_eq!(lines.len(), 2);
    w.append(3, "three").unwrap();
    let more: Vec<String> = (4..=1000).map(|n| n.to_string()).collect();
    w.append_all(4, &more).unwrap();
    assert!(w.append_all(4, &more).is_err() && w.append_all(1002, &more).is_err());
    w.append(1001, "last").unwrap();
    let all = a.read_log(&id).unwrap();
    assert!(all.len() == 1001 && all[2] == "three" && all[3..1000] == more && all[1000] == "last");
}

fn one_writer(open: &dyn Fn() -> Arc<dyn Store>) {
    let (a, b) = (open(), open());
    let id = crate::ids::new_session_id();
    let first = a.open_log(&id).unwrap();
    assert!(first.is_some());
    assert!(b.open_log(&id).unwrap().is_none(), "a second writer is refused");
    assert!(b.open_log(&crate::ids::new_session_id()).unwrap().is_some(), "other logs are free");
    drop(first);
    assert!(b.open_log(&id).unwrap().is_some());
}

fn deletion(open: &dyn Fn() -> Arc<dyn Store>) {
    let (a, b) = (open(), open());
    let (id, other) = (crate::ids::new_session_id(), crate::ids::new_session_id());
    let key = |id: &stewpot_protocol::SessionId, name: &str| format!("sessions/{}/{name}", id.0);
    a.open_log(&other).unwrap().unwrap().0.append(1, "keep").unwrap();
    a.put(&key(&other, "meta.json"), b"keep").unwrap();
    let (mut w, _) = a.open_log(&id).unwrap().unwrap();
    w.append(1, "one").unwrap();
    a.put(&key(&id, "meta.json"), b"x").unwrap();
    a.put(&key(&id, "deep/er.bin"), b"x").unwrap();
    assert!(!b.delete_session(&id).unwrap(), "not while someone writes it");
    assert_eq!((b.read_log(&id).unwrap().len(), b.get(&key(&id, "meta.json")).unwrap().is_some()), (1, true));
    drop(w);
    assert!(b.delete_session(&id).unwrap());
    assert!(a.read_log(&id).unwrap().is_empty() && a.get(&key(&id, "meta.json")).unwrap().is_none());
    assert!(a.get(&key(&id, "deep/er.bin")).unwrap().is_none() && !a.list("sessions").unwrap().contains(&id.0));
    assert!(a.delete_session(&id).unwrap(), "deleting again is fine");
    assert!(a.delete_session(&stewpot_protocol::SessionId("../x".into())).is_err());
    assert_eq!((a.read_log(&other).unwrap().len(), a.get(&key(&other, "meta.json")).unwrap().is_some()), (1, true));
}

fn locks(open: &dyn Fn() -> Arc<dyn Store>) {
    let (a, b) = (open(), open());
    let held = a.try_lock("conf-lock").unwrap();
    assert!(held.is_some());
    assert!(b.try_lock("conf-lock").unwrap().is_none());
    assert!(b.try_lock("conf-other").unwrap().is_some());
    drop(held);
    // A program that another test starts just now has the lock until it runs.
    assert!((0..100).any(|_| b.try_lock("conf-lock").unwrap().is_some() || { std::thread::sleep(std::time::Duration::from_millis(20)); false }));
}

/// What a store that keeps large records elsewhere must do as well.
pub fn check_large(open: &dyn Fn() -> Arc<dyn Store>) {
    let (a, b) = (open(), open());
    let big = |n: u8| vec![n; 3 << 20];
    let id = crate::ids::new_session_id();
    let blob = format!("sessions/{}/checkpoints/cp/0.bin", id.0);
    a.put("artifacts/large/v1", &big(1)).unwrap();
    a.put("artifacts/large/v2", &big(2)).unwrap();
    a.put(&blob, &big(3)).unwrap();
    assert!(b.get("artifacts/large/v1").unwrap().unwrap() == big(1) && b.get(&blob).unwrap().unwrap() == big(3));
    assert_eq!(b.list("artifacts/large").unwrap(), ["v1", "v2"]);
    b.put("artifacts/large/v1", &big(4)).unwrap();
    assert!(a.get("artifacts/large/v1").unwrap().unwrap() == big(4));
    assert!(b.delete_session(&id).unwrap());
    assert_eq!(a.get(&blob).unwrap(), None);
    for v in ["artifacts/large/v1", "artifacts/large/v2"] {
        assert!(a.delete(v).unwrap() && !b.delete(v).unwrap());
        assert_eq!(b.get(v).unwrap(), None);
    }
    assert_eq!(a.inspect(false).unwrap(), Vec::<String>::new());
}

/// Writers of one record at once: the result is always one of the values, whole.
fn concurrent_puts(open: &dyn Fn() -> Arc<dyn Store>) {
    let reader = open();
    reader.put("conf/race", &[0; 4096]).unwrap();
    std::thread::scope(|scope| {
        for n in 1..=4u8 {
            let s = open();
            scope.spawn(move || (0..50).for_each(|_| s.put("conf/race", &[n; 4096]).unwrap()));
        }
        for _ in 0..200 {
            let got = reader.get("conf/race").unwrap().expect("the record never disappears");
            assert!(got.len() == 4096 && got.iter().all(|b| *b == got[0]), "a reader saw a mix of two writes");
        }
    });
}
