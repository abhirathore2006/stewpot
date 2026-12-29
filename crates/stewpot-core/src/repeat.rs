//! Idempotency keys (PROTO-12, CLD-4): a call sent twice under one key happens once.
//!
//! What was asked under a key, as a hash, and the answer are kept in the store for a day, so they
//! outlive a restart. A record belongs to one owner, method and token limit. It is written before
//! the call runs: one without an answer tells that Stewpot stopped in the middle.
//!
//! `docs/repeating-calls.md` says for every call why it needs a key or not.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stewpot_protocol::{ErrorCode, RpcError, SessionId};

use crate::engine::ClientCtx;
use crate::ids::{now, parse_time, sha256_hex};
use crate::runtime::Runtime;
use crate::session::lock;
use crate::store;

/// Longest key taken.
pub(crate) const MAX_KEY: usize = 200;
/// How long a key is known.
const KEEP: time::Duration = time::Duration::hours(24);
/// Records, one folder for each day (UTC). Not part of a backup: a copy has not seen these calls.
const CALLS: &str = "calls";
/// The answer of a call about a session is with the session, so that it is encrypted and deleted as that is.
pub(crate) const IN_SESSION: &str = "/calls/";

/// What to do with a key that was seen before.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// Give the first answer. When Stewpot stopped in the middle, nobody knows whether it happened.
    Once,
    /// Give the first answer. When Stewpot stopped in the middle, do it again: that changes nothing
    /// a second time.
    Again,
    /// Answers something that waits under an ID. Try again first, as a restarted service may be
    /// waiting still; if nothing waits, give the first answer.
    Settles,
    /// The call looks after its key itself. Only see that the same thing is asked.
    Own,
}

fn kind(method: &str) -> Option<Kind> {
    Some(match method {
        "session/create" | "turn/send" => Kind::Own,
        "approval/respond" | "question/respond" | "tool/result" => Kind::Settles,
        "turn/steer" | "message/send" | "session/fork" | "session/replay" | "session/rewind" | "schedule/run" | "shared_task/add" | "memory/undo" | "review/comment" | "review/send" | "attempt/start" | "evaluation/start" | "evaluation/add_task" | "snapshot/create" | "snapshot/restore" => Kind::Once,
        m if stewpot_protocol::KEYED.contains(&m) => Kind::Again,
        _ => return None,
    })
}

#[derive(Serialize, Deserialize)]
struct Call {
    /// Hash of what was asked. The key is part of it, so short contents cannot be guessed from it.
    request: String,
    at: String,
    #[serde(default)]
    result: Option<Value>,
    /// The session that has the result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    with: Option<SessionId>,
}

/// Calls that run now, and the day old records were last removed.
#[derive(Default)]
pub(crate) struct Calls {
    running: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    cleaned: Mutex<String>,
}

fn day(t: time::OffsetDateTime) -> String {
    t.date().to_string()
}

/// The session that a call is about, if the answer can be kept there.
fn session(rt: &Runtime, method: &str, params: &Value) -> Option<SessionId> {
    let id = SessionId(params["session_id"].as_str().filter(|_| method != "session/delete")?.into());
    rt.meta(&id).map(|m| m.session_id)
}

fn answer(session: &SessionId, day: &str, id: &str) -> String {
    format!("sessions/{}{IN_SESSION}{day}_{id}.json", session.0)
}

/// Remove the older ones of a session.
fn clean_in(rt: &Runtime, session: &SessionId) -> std::io::Result<()> {
    let (at, keep) = (format!("sessions/{}{}", session.0, IN_SESSION.trim_end_matches('/')), day(time::OffsetDateTime::now_utc() - KEEP));
    rt.store.list(&at)?.iter().filter(|f| **f < keep).try_for_each(|f| rt.store.delete(&format!("{at}/{f}")).map(drop))
}

fn known(rt: &Runtime, id: &str) -> Option<Call> {
    let t = time::OffsetDateTime::now_utc();
    let find = |t| store::get_json::<Call>(&*rt.store, &format!("{CALLS}/{}/{id}.json", day(t)));
    let mut c = find(t).or_else(|| find(t - KEEP)).filter(|c| parse_time(&c.at).is_some_and(|at| t - at < KEEP))?;
    if let Some(s) = &c.with {
        // Gone with its session: then nobody knows the answer.
        c.result = store::get_json(&*rt.store, &answer(s, &c.at[..10], id));
    }
    Some(c)
}

/// Remove the records of all days but today and yesterday. Does nothing when it did so today.
pub(crate) fn clean(rt: &Runtime) {
    let t = time::OffsetDateTime::now_utc();
    let today = day(t);
    if std::mem::replace(&mut *lock(&rt.calls.cleaned), today.clone()) == today {
        return;
    }
    let keep = day(t - KEEP);
    let clean = || -> std::io::Result<()> {
        for d in rt.store.list(CALLS)?.into_iter().filter(|d| *d < keep) {
            for f in rt.store.list(&format!("{CALLS}/{d}"))? {
                rt.store.delete(&format!("{CALLS}/{d}/{f}"))?;
            }
        }
        Ok(())
    };
    if let Err(e) = clean() {
        tracing::warn!("could not remove old idempotency keys: {e}");
    }
}

/// Take the key out of `params`, if this method has one.
pub(crate) fn key(method: &str, params: &mut Value) -> Result<Option<String>, RpcError> {
    let Some(kind) = kind(method) else { return Ok(None) };
    let key = match params.get("idempotency_key") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(k)) if !k.is_empty() && k.len() <= MAX_KEY => k.clone(),
        _ => return Err(RpcError::invalid_params(format!("an idempotency key is a text of 1 to {MAX_KEY} bytes"))),
    };
    if let Some(p) = params.as_object_mut().filter(|_| kind != Kind::Own) {
        p.remove("idempotency_key");
    }
    Ok(Some(key))
}

/// Run a call, unless it ran under this key already. It ends even when the client has left, so the
/// client finds the answer when it is back.
pub(crate) async fn once(rt: &Arc<Runtime>, client: &ClientCtx, method: &str, key: String, params: Value) -> Result<Value, RpcError> {
    let (rt, client, method) = (rt.clone(), client.clone(), method.to_string());
    tokio::spawn(async move { run(&rt, &client, &method, &key, params).await }).await.unwrap_or_else(|_| Err(RpcError::internal("the call failed")))
}

async fn run(rt: &Arc<Runtime>, client: &ClientCtx, method: &str, key: &str, params: Value) -> Result<Value, RpcError> {
    let kind = kind(method).unwrap_or(Kind::Once);
    // The key of a turn counts in its session only.
    let within = if method == "turn/send" { params["session_id"].clone() } else { Value::Null };
    // The sessions of an agent change with its subagents.
    let bound = client.agent.as_ref().map_or(json!(client.sessions), |a| json!({"agent": a}));
    let id = sha256_hex(json!([client.owner, bound, method, within, key]).to_string().as_bytes());
    let request = sha256_hex(json!([key, method, params]).to_string().as_bytes());
    // The same call may be running still.
    let turn = lock(&rt.calls.running).entry(id.clone()).or_default().clone();
    let held = turn.lock().await;
    let result = keyed(rt, client, method, kind, &id, request, params).await;
    drop(held);
    let mut running = lock(&rt.calls.running);
    // One is ours, one is the map's.
    if Arc::strong_count(&turn) == 2 {
        running.remove(&id);
    }
    result
}

async fn keyed(rt: &Arc<Runtime>, client: &ClientCtx, method: &str, kind: Kind, id: &str, request: String, params: Value) -> Result<Value, RpcError> {
    clean(rt);
    let of = session(rt, method, &params);
    let call = || crate::dispatch::dispatch(rt, client, method, params);
    let before = known(rt, id);
    if before.as_ref().is_some_and(|b| b.request != request) {
        return Err(RpcError::conflict("this idempotency key was used for something else"));
    }
    match before.map(|b| b.result) {
        Some(Some(first)) if kind == Kind::Settles => {
            return match call().await {
                Err(e) if e.kind() == ErrorCode::NotFound => Ok(first),
                r => r,
            }
        }
        Some(Some(first)) => return Ok(first),
        Some(None) if kind == Kind::Once => {
            return Err(RpcError::conflict("Stewpot stopped during this call, so it may or may not have happened. Check before you repeat it with a new key"))
        }
        _ => {}
    }
    let mut c = Call { request, at: now(), result: None, with: None };
    let at = format!("{CALLS}/{}/{id}.json", &c.at[..10]);
    let save = |c: &Call| serde_json::to_vec(c).map_err(std::io::Error::from).and_then(|b| rt.store.put(&at, &b));
    save(&c).map_err(|e| RpcError::internal(format!("could not note the idempotency key, so nothing was done: {e}")))?;
    let result = call().await;
    // Attempts begin with what was asked for.
    let of = of.or_else(|| Some(SessionId(result.as_ref().ok().filter(|_| method == "attempt/start")?.pointer("/attempts/0/session/session_id")?.as_str()?.into())));
    // A session is deleted before this or after it, not in between.
    let open = rt.open_lock.lock().await;
    let noted = match &result {
        Ok(_) if kind == Kind::Own => Ok(()),
        Ok(v) => match of {
            None => {
                c.result = Some(v.clone());
                save(&c)
            }
            // Deleted meanwhile: nothing of it comes back.
            Some(s) if rt.meta(&s).is_none() => Ok(()),
            Some(s) => {
                if let Err(e) = clean_in(rt, &s) {
                    tracing::warn!("could not remove old answers: {e}");
                }
                let kept = serde_json::to_vec(v).map_err(std::io::Error::from).and_then(|b| rt.store.put(&answer(&s, &c.at[..10], id), &b));
                c.with = Some(s);
                kept.and_then(|()| save(&c))
            }
        },
        // Refused, so the key is free again.
        Err(_) => rt.store.delete(&at).map(drop),
    };
    if let Err(e) = noted {
        tracing::error!("could not note the end of a call: {e}");
    }
    drop(open);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_keyed_method_exists_and_changes_something() {
        for m in stewpot_protocol::KEYED {
            let info = stewpot_protocol::method_info(m).unwrap_or_else(|| panic!("{m}"));
            assert!(info.scope.is_some_and(|s| s != stewpot_protocol::Scope::ReadEvents), "{m}");
            assert!(kind(m).is_some_and(|k| k != Kind::Own), "{m}");
        }
        for m in ["approval/respond", "tool/result", "turn/steer", "message/send", "session/fork", "session/rewind", "schedule/run", "shared_task/add", "memory/undo"] {
            assert!(stewpot_protocol::KEYED.contains(&m), "{m}");
        }
        assert!(kind("session/list").is_none() && kind("notification/set").is_none());
    }
}
