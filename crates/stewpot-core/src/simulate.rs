//! What other rules would have done with calls that were made (CLD-59). Each call is planned and judged twice, by the rules
//! that count now and by the changed ones. Nothing runs, and no rule changes.

use std::sync::{Arc, Weak};

use serde_json::Value;
use stewpot_policy as policy;
use stewpot_protocol::*;

use crate::agent::describe;
use crate::engine::ClientCtx;
use crate::runtime::Runtime;
use crate::session::{lock, IntoProtocol, Session, SessionMeta};
use crate::tool::{policy_capabilities, to_action};

const SESSIONS: u32 = 20;
const MAX_SESSIONS: u32 = 200;
/// Most calls that are judged, the newest sessions first.
const MAX_CALLS: u64 = 20_000;
/// Most calls that are named.
const MAX_NAMED: usize = 200;
/// Characters shown of a call.
const SHOWN: usize = 300;

/// The folder itself and what is in it, but not `/w/app-secrets` for `/w/app`.
fn there(text: &str, from: &str, to: &str) -> String {
    let mut parts = text.split(from);
    let mut out = parts.next().unwrap_or_default().to_string();
    for p in parts {
        out.push_str(if p.starts_with(|c: char| c.is_alphanumeric() || "-_.~+@".contains(c)) { from } else { to });
        out.push_str(p);
    }
    out
}

/// The input of a call in another copy of the project, as if it had been made here.
fn moved(v: &mut Value, from: &str, to: &str) {
    match v {
        Value::String(s) => *s = there(s, from, to),
        Value::Array(a) => a.iter_mut().for_each(|v| moved(v, from, to)),
        Value::Object(o) => o.values_mut().for_each(|v| moved(v, from, to)),
        _ => {}
    }
}

fn folder(m: &SessionMeta) -> &str {
    m.copy.as_ref().map_or(&m.workspace, |c| &c.path)
}

pub(crate) async fn simulate(rt: &Arc<Runtime>, client: &ClientCtx, p: PolicySimulateParams) -> Result<PolicySimulateResult, RpcError> {
    let s = crate::dispatch::live_session(rt, client, &p.session_id).await?;
    let sessions = p.sessions.unwrap_or(SESSIONS);
    if sessions == 0 || sessions > MAX_SESSIONS {
        return Err(RpcError::invalid_params(format!("sessions must be from 1 to {MAX_SESSIONS}")));
    }
    if p.deny.is_empty() && p.allow.is_empty() && p.without.is_empty() && p.mode.is_none() {
        return Err(RpcError::invalid_params("name a rule to add or to leave out, or another mode"));
    }
    let new = crate::session::changed_policy(rt, &s, &p)?;
    let (rt, client) = (rt.clone(), client.clone());
    let (old, here) = (lock(&s.live).policy.clone(), lock(&s.meta).clone());
    // It reads whole logs. The session is not held meanwhile: one that is closed could not be opened again.
    let s = Arc::downgrade(&s);
    tokio::task::spawn_blocking(move || judge(&rt, &client, &s, (&old, &new), &here, sessions as usize)).await.map_err(|e| RpcError::internal(e.to_string()))?
}

fn judge(rt: &Runtime, client: &ClientCtx, s: &Weak<Session>, (old, new): (&policy::Policy, &policy::Policy), here: &SessionMeta, sessions: usize) -> Result<PolicySimulateResult, RpcError> {
    let mut out = PolicySimulateResult::default();
    let same = |m: &SessionMeta| m.workspace == here.workspace && client.may_see(&m.owner, &m.session_id);
    for m in rt.all_meta().into_iter().filter(same) {
        let Ok(events) = rt.events(&m.session_id) else { continue };
        // One without calls says nothing, such as that of `stewpot simulate` itself.
        if !events.iter().any(|e| matches!(e.kind, EventKind::ToolRequested { .. })) {
            continue;
        }
        if out.sessions as usize == sessions {
            break;
        }
        out.sessions += 1;
        for e in events {
            let EventKind::ToolRequested { tool, mut input, .. } = e.kind else { continue };
            if out.calls + out.skipped >= MAX_CALLS {
                return Ok(out);
            }
            if folder(&m) != folder(here) {
                moved(&mut input, folder(&m), folder(here));
            }
            let s = s.upgrade().filter(|s| !lock(&s.meta).closed).ok_or_else(|| RpcError::conflict("the session was closed meanwhile"))?;
            let Some((was, now, reason, rule)) = twice(&s, old, new, &tool, &input) else {
                out.skipped += 1;
                continue;
            };
            out.calls += 1;
            count(&mut out.before, was);
            count(&mut out.after, now);
            if was == now {
                continue;
            }
            out.changed += 1;
            if out.items.len() < MAX_NAMED {
                let text = ["command", "path", "url"].iter().find_map(|k| input.get(*k)?.as_str()).map_or_else(|| input.to_string(), String::from);
                out.items.push(SimulatedCall { session_id: m.session_id.clone(), seq: e.seq, tool, call: text.chars().take(SHOWN).collect(), was, now, rule, reason });
            }
        }
    }
    Ok(out)
}

/// What both make of a call. Nothing if its tool is gone or does not take it any more.
fn twice(s: &Session, old: &policy::Policy, new: &policy::Policy, tool: &str, input: &Value) -> Option<(DecisionKind, DecisionKind, String, Option<String>)> {
    let tool = crate::agent::resolve_tool(s, tool)?;
    let spec = tool.spec();
    let plan = tool.plan(input, &s.env).ok()?;
    let action = to_action("simulate", &spec.name, &plan, &spec.capabilities);
    let caps = policy_capabilities(&spec.capabilities, &s.env);
    let by = |pol: &policy::Policy| {
        let person = plan.person.clone().filter(|_| pol.mode() != policy::Mode::Dangerous).map(|why| policy::HookVerdict { name: spec.name.clone(), outcome: policy::HookOutcome::Ask(why) });
        let asks: Vec<_> = crate::schedule::verdict(s, pol.mode(), &spec, input).into_iter().chain(person).collect();
        describe(&policy::decide(pol, &caps, &action, &asks), pol.mode().into_protocol())
    };
    let ((was, ..), (now, _, rule, reason)) = (by(old), by(new));
    Some((was, now, reason, rule))
}

/// Why the rules refuse a call, or why there can be none, for something the user starts without a model.
pub(crate) fn refused(s: &Session, tool: &str, input: &Value) -> Option<String> {
    let policy = lock(&s.live).policy.clone();
    match twice(s, &policy, &policy, tool, input) {
        None => Some(format!("this session has no {tool}")),
        Some((DecisionKind::Rejected, _, why, _)) => Some(why),
        _ => None,
    }
}

fn count(c: &mut DecisionCounts, d: DecisionKind) {
    *match d {
        DecisionKind::Approved => &mut c.approved,
        DecisionKind::Rejected => &mut c.rejected,
        DecisionKind::NeedsUser => &mut c.needs_user,
        DecisionKind::NeedsReview => &mut c.needs_review,
    } += 1;
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_paths_of_the_folder_move() {
        let there = |t: &str| super::there(t, "/w/app", "/c/1");
        assert_eq!(there("cat /w/app/a '/w/app' /w/app-secrets/key /w/app.old"), "cat /c/1/a '/c/1' /w/app-secrets/key /w/app.old");
        assert_eq!((there("/w/app").as_str(), there("notes.txt").as_str()), ("/c/1", "notes.txt"));
    }
}
