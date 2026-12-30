//! Method dispatch. Scopes are already checked by [`Engine::handle`](crate::Engine::handle);
//! handlers check session visibility and the extra rules some methods carry.

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use stewpot_protocol::*;

use crate::agent::{describe, run_turn, TurnOrigin, ClientTool};
use crate::engine::ClientCtx;
use crate::eventlog::EventMeta;
use crate::ids::{new_id, new_session_id, now};
use crate::runtime::Runtime;
use crate::session::{lock, open_session, IntoProtocol, OpenKind, Session, SessionMeta, TurnHandle};
use crate::tool::{to_action, validate_input};

fn params<T: DeserializeOwned>(v: Value) -> Result<T, RpcError> {
    let v = if v.is_null() { Value::Object(Default::default()) } else { v };
    serde_json::from_value(v).map_err(|e| RpcError::invalid_params(e.to_string()))
}

fn ok<T: Serialize>(v: T) -> Result<Value, RpcError> {
    serde_json::to_value(v).map_err(|e| RpcError::internal(e.to_string()))
}

/// A folder as sessions have it: where it really is. A client does not know in which folder Stewpot runs, so one that
/// begins nowhere is a mistake.
fn real(folder: String) -> Result<String, RpcError> {
    match std::path::Path::new(&folder).is_absolute() {
        true => Ok(crate::paths::normalize(std::path::Path::new(&folder)).display().to_string()),
        false => Err(RpcError::invalid_params("the workspace must be the absolute path of a folder")),
    }
}

/// What a client that is limited to some sessions may not do. What comes out of some of these is not among the sessions
/// that it may see, and the others are about more than sessions.
fn is_wider(method: &str) -> bool {
    const METHODS: [&str; 25] = [
        "session/create", "session/fork", "session/replay", "session/rewind", "agent/create", "attempt/start", "copy/apply",
        "copy/discard", "settings/list", "change/list", "plugin/list", "telemetry/get", "theme/list", "theme/get",
        "shared_task/list", "shared_task/add", "shared_task/release", "shared_task/remove", "board/list", "board/get",
        "board/set", "board/move_task", "board/edit_task", "untrusted/list", "untrusted/forget",
    ];
    const GROUPS: [&str; 6] = ["evaluation/", "schedule/", "notification/", "artifact/", "memory/", "snapshot/"];
    METHODS.contains(&method) || GROUPS.iter().any(|g| method.starts_with(g))
}

/// Dispatch one authorised request. Each group is a function of its own: one for all takes so much of the stack that a
/// program with small threads could not have Stewpot inside.
pub async fn dispatch(rt: &Arc<Runtime>, client: &ClientCtx, method: &str, p: Value) -> Result<Value, RpcError> {
    if client.sessions.is_some() && is_wider(method) {
        return Err(RpcError::forbidden("this client is limited to some sessions"));
    }
    match method.split('/').next().unwrap_or_default() {
        "initialize" => Err(RpcError::new(ErrorCode::InvalidRequest, "initialize is handled by the transport")),
        "session" => Box::pin(of_sessions(rt, client, method, p)).await,
        "turn" | "attempt" | "review" | "copy" | "snapshot" | "events" | "attachment" | "approval" | "question" | "message" | "task" => Box::pin(of_work(rt, client, method, p)).await,
        "tool" | "hook" | "panel" | "program" | "mode" | "policy" | "mcp" | "guardrails" | "masking" | "untrusted" | "file" | "scratch" => Box::pin(of_tools(rt, client, method, p)).await,
        "config" | "settings" | "change" | "plugin" | "telemetry" | "flags" | "command" | "theme" | "dictation" | "model" | "context" | "usage" | "external_agent" => Box::pin(of_setup(rt, client, method, p)).await,
        "timer" | "schedule" | "inbox" | "notification" | "agent" | "shared_task" | "board" | "artifact" | "memory" => Box::pin(of_agents(rt, client, method, p)).await,
        "evaluation" => Box::pin(of_evaluation(rt, client, method, p)).await,
        _ => Err(RpcError::new(ErrorCode::MethodNotFound, format!("no method {method}"))),
    }
}

/// For a method that needs others. The rights for them are those of the first one.
pub(crate) fn again(rt: Arc<Runtime>, client: ClientCtx, method: &'static str, p: Value) -> futures::future::BoxFuture<'static, Result<Value, RpcError>> {
    Box::pin(async move { dispatch(&rt, &client, method, p).await })
}

/// Measuring agents on tasks.
async fn of_evaluation(rt: &Arc<Runtime>, client: &ClientCtx, method: &str, p: Value) -> Result<Value, RpcError> {
    use crate::evaluation::service;
    match method {
        "evaluation/start" => ok(service::start(rt, client, params(p)?).await?),
        "evaluation/list" => ok(service::list(rt, client).await?),
        "evaluation/get" => ok(service::get(rt, client, params(p)?)?),
        "evaluation/stop" => {
            service::stop(rt, client, params(p)?)?;
            ok(Empty {})
        }
        "evaluation/add_task" => ok(service::add_task(rt, client, params(p)?).await?),
        "evaluation/delete" => {
            service::delete(rt, client, params(p)?)?;
            ok(Empty {})
        }
        _ => Err(RpcError::new(ErrorCode::MethodNotFound, format!("no method {method}"))),
    }
}

/// What a session is, from its start to its end.
async fn of_sessions(rt: &Arc<Runtime>, client: &ClientCtx, method: &str, p: Value) -> Result<Value, RpcError> {
    match method {
        "session/create" => ok(session_create(rt, client, params(p)?, None).await?),
        "session/resume" => ok(session_resume(rt, client, params(p)?).await?),
        "session/fork" => ok(session_fork(rt, client, params(p)?).await?),
        "session/list" => ok(session_list(rt, client, params(p)?)),
        "session/get" => {
            let r: SessionRef = params(p)?;
            ok(info(rt, client, &r.session_id)?)
        }
        "session/close" => {
            let r: SessionRef = params(p)?;
            session_close(rt, client, &r.session_id).await?;
            ok(Empty {})
        }
        "session/delete" => {
            session_delete(rt, client, &params::<SessionRef>(p)?.session_id).await?;
            ok(Empty {})
        }
        "session/set_model" => {
            let r: SessionSetModelParams = params(p)?;
            if rt.cfg.providers.resolve(&r.model).is_none_or(|(_, m)| m.trim().is_empty()) || r.model.len() > 200 {
                return Err(RpcError::invalid_params(rt.cfg.providers.missing(&r.model)));
            }
            let s = live_session(rt, client, &r.session_id).await?;
            if crate::external_agents::name_in(&lock(&s.meta).model).is_some() {
                return Err(RpcError::conflict("an external agent works in this session; start a new one for a model"));
            }
            approved(rt, &r.model)?;
            s.cfg.admin.check_model(&r.model).map_err(RpcError::forbidden)?;
            let old = std::mem::replace(&mut lock(&s.meta).model, r.model.clone());
            if old != r.model {
                // What a model of a program takes is known for a session.
                let lost = crate::extras::within(rt, &s, || rt.cfg.providers.resolve(&r.model).and_then(|(p, m)| crate::attachments::lost_with(&s, &*p, &m)));
                let what = format!("model: {old} to {}{}", r.model, lost.map(|l| format!("; {l}")).unwrap_or_default());
                s.emit(EventKind::ConfigChanged { what, origin: Origin::Client }, EventMeta::default().with_client(Some(client.client_id.clone())));
                s.save_meta();
            }
            ok(s.info())
        }
        "session/set_reviewer" => {
            let r: SessionSetReviewerParams = params(p)?;
            if let Some(m) = &r.model {
                if rt.cfg.providers.resolve(m).is_none_or(|(_, m)| m.trim().is_empty()) || m.len() > 200 {
                    return Err(RpcError::invalid_params(rt.cfg.providers.missing(m)));
                }
                approved(rt, m)?;
            }
            let s = live_session(rt, client, &r.session_id).await?;
            if s.cfg.admin.locked("reviewer_model") {
                return Err(RpcError::forbidden("the administrator of this computer locked the reviewer's model"));
            }
            if let Some(m) = &r.model {
                s.cfg.admin.check_model(m).map_err(RpcError::forbidden)?;
            }
            let old = {
                let mut m = lock(&s.meta);
                if m.params.reviewer.is_some() {
                    return Err(RpcError::conflict("a connected program reviews in this session"));
                }
                std::mem::replace(&mut m.params.reviewer_model, r.model.clone())
            };
            if old != r.model {
                let name = |m: &Option<String>| m.clone().unwrap_or_else(|| "the usual one".into());
                s.emit(EventKind::ConfigChanged { what: format!("reviewer: {} to {}", name(&old), name(&r.model)), origin: Origin::Client }, EventMeta::default().with_client(Some(client.client_id.clone())));
                s.save_meta();
            }
            ok(s.info())
        }
        "session/set_limits" => {
            let r: SessionSetLimitsParams = params(p)?;
            let s = live_session(rt, client, &r.session_id).await?;
            let below = crate::session::set_limits(rt, &s, client, r)?;
            crate::subagent::hold_below(rt, &s, below).await;
            ok(s.info())
        }
        "session/replay" => ok(session_replay(rt, client, params(p)?).await?),
        "session/ask" => ok(crate::aside::ask(rt, client, params(p)?).await?),
        "session/rewind" => ok(session_rewind(rt, client, params(p)?).await?),
        "session/trace" => {
            let Some(trace) = rt.cfg.trace else { return Err(RpcError::new(ErrorCode::Unavailable, "this Stewpot writes no traces")) };
            let id = params::<SessionRef>(p)?.session_id;
            let (rt, client) = (rt.clone(), client.clone());
            // Reads the whole log.
            let events = tokio::task::spawn_blocking(move || crate::engine::with_subagents(&rt, &client, &id)).await.map_err(|e| RpcError::internal(e.to_string()))??;
            ok(SessionTraceResult { trace: trace(&events) })
        }
        other => Err(RpcError::new(ErrorCode::MethodNotFound, format!("no method {other}"))),
    }
}

/// What sessions do, and what the user says to that.
async fn of_work(rt: &Arc<Runtime>, client: &ClientCtx, method: &str, p: Value) -> Result<Value, RpcError> {
    match method {
        "copy/list" => ok(CopyListResult { copies: crate::copies::copies(rt, client, params::<CopyListParams>(p)?.workspace).await? }),
        "copy/diff" => {
            let r: CopyDiffParams = params(p)?;
            ok(crate::copies::differences(rt, client, &r.copy_id, r.files).await?)
        }
        "copy/apply" => ok(crate::copies::bring_back(rt, client, params(p)?).await?),
        "copy/discard" => {
            let r: CopyDiscardParams = params(p)?;
            crate::copies::discard(rt, client, &r.copy_id, r.unmerged).await?;
            ok(Empty {})
        }
        "snapshot/create" => ok(crate::copies::saved::create(rt, client, params(p)?).await?),
        "snapshot/list" => ok(SnapshotListResult { snapshots: crate::copies::saved::listed(rt, client, params::<SnapshotListParams>(p)?.workspace).await? }),
        "snapshot/diff" => {
            let r: SnapshotDiffParams = params(p)?;
            ok(crate::copies::saved::differences(rt, client, &r.snapshot_id, r.files).await?)
        }
        "snapshot/restore" => ok(crate::copies::saved::restore(rt, client, params(p)?).await?),
        "snapshot/delete" => {
            crate::copies::saved::delete(rt, client, &params::<SnapshotRef>(p)?.snapshot_id).await?;
            ok(Empty {})
        }
        "attempt/start" => ok(crate::attempts::start(rt, client, params(p)?).await?),
        "attempt/list" => ok(crate::attempts::list(rt, client, params(p)?)),
        "attempt/get" => ok(crate::attempts::get(rt, client, params(p)?).await?),
        "attempt/diff" => ok(crate::attempts::diff(rt, client, params(p)?).await?),
        "review/get" => ok(crate::review::get(rt, client, params(p)?).await?),
        "review/comment" => ok(crate::review::comment(rt, client, params(p)?).await?),
        "review/uncomment" => {
            crate::review::uncomment(rt, client, params(p)?).await?;
            ok(Empty {})
        }
        "review/send" => ok(crate::review::send(rt, client, params(p)?).await?),
        "turn/send" => ok(turn_send(rt, client, params(p)?).await?),
        "turn/interrupt" => {
            let r: SessionRef = params(p)?;
            let s = live_session(rt, client, &r.session_id).await?;
            crate::mcp_pages::stop(rt, &s);
            let turn = lock(&s.turn).as_ref().map(|t| {
                t.cancel.cancel();
                t.turn_id.clone()
            });
            if let Some(turn) = turn.filter(|_| !crate::hooks::is_subagent(&s)) {
                let rt = rt.clone();
                // Nobody waits for these: the turn is over either way.
                tokio::spawn(async move {
                    let event = HookEvent::Interrupt { source: "user".into(), reason: "stop".into() };
                    let moment = crate::hooks::Moment { shared: Some(event), subject: vec!["user".into()], ..Default::default() };
                    crate::hooks::fire(&rt, &s, &EventMeta::turn(&turn), &Default::default(), moment).await;
                });
            }
            ok(Empty {})
        }
        "turn/steer" => {
            let r: TurnSteerParams = params(p)?;
            if crate::agents::held(rt, &check_visible(rt, client, &r.session_id)?) {
                return Err(RpcError::conflict("this agent is paused; resume it first"));
            }
            let s = live_session(rt, client, &r.session_id).await?;
            taken(&s, &r.text)?;
            // These words start a turn.
            if !s.at_work().await {
                crate::subagent::may_start(rt, &s).map_err(RpcError::conflict)?;
            }
            let files = crate::attachments::admit(rt, &s, r.attachments).await?;
            {
                // A subagent is closed when its work is done, and what comes after that would be lost.
                let _turn = lock(&s.turn);
                if lock(&s.meta).closed {
                    return Err(RpcError::conflict("the session is closed; resume it first"));
                }
                s.queue_with(r.text, files, client.client_id.clone());
            }
            // The turn may have just ended.
            crate::extras::settle(rt, &s, None);
            ok(Empty {})
        }
        "attachment/read" => {
            let r: AttachmentReadParams = params(p)?;
            check_visible(rt, client, &r.session_id)?;
            ok(crate::attachments::read(rt, &r.session_id, &r.id)?)
        }
        "events/subscribe" => ok(events_subscribe(rt, client, params(p)?).await?),
        "events/read" => {
            let r: EventsReadParams = params(p)?;
            check_visible(rt, client, &r.session_id)?;
            let events = rt.events(&r.session_id).map_err(|e| RpcError::internal(e.to_string()))?.into_iter().filter(|e| e.seq >= r.from_seq);
            let limit = r.limit.unwrap_or(u64::MAX) as usize;
            let places = crate::places::Places::of(rt, client, Some(&r.session_id), None);
            let shown = |e: stewpot_protocol::Event| places.as_ref().map(|p| p.event(&e).into_owned()).unwrap_or(e);
            ok(EventsReadResult { events: events.take(limit).map(shown).collect() })
        }
        "approval/respond" => {
            crate::approvals::respond(rt, client, params(p)?).await?;
            ok(Empty {})
        }
        "approval/list" => ok(ApprovalListResult { approvals: crate::approvals::list(rt, client)? }),
        "approval/preview" => ok(crate::approvals::preview(rt, client, params(p)?).await?),
        "question/respond" => {
            let r: QuestionRespondParams = params(p)?;
            let s = live_session(rt, client, &r.session_id).await?;
            crate::questions::respond(&s, r, &rt.cfg.secrets.known_values()).map_err(|e| match e {
                crate::questions::RespondError::NotOpen => RpcError::not_found("no open question with that ID"),
                crate::questions::RespondError::Unfit(why) => RpcError::invalid_params(why),
            })?;
            ok(Empty {})
        }
        "task/list" => {
            let r: SessionRef = params(p)?;
            let s = live_session(rt, client, &r.session_id).await?;
            ok(TaskListResult { tasks: crate::tasks::list(rt, &s) })
        }
        "task/get" => {
            let r: TaskRef = params(p)?;
            let s = live_session(rt, client, &r.session_id).await?;
            let t = crate::tasks::get(rt, &s, &r.task_id).ok_or_else(|| RpcError::not_found("no such task"))?;
            ok(t)
        }
        "task/start_team" => ok(crate::patterns::start(rt, client, params(p)?).await?),
        "task/cancel" => {
            let r: TaskRef = params(p)?;
            let s = live_session(rt, client, &r.session_id).await?;
            crate::extras::cancel_task(rt, &s, &r.task_id).await?;
            ok(Empty {})
        }
        "message/send" => ok(message_send(rt, client, params(p)?).await?),
        other => Err(RpcError::new(ErrorCode::MethodNotFound, format!("no method {other}"))),
    }
}

/// What sessions may use, and what holds for that.
async fn of_tools(rt: &Arc<Runtime>, client: &ClientCtx, method: &str, p: Value) -> Result<Value, RpcError> {
    match method {
        "tool/register" => {
            let r: ToolRegisterParams = params(p)?;
            let s = live_session(rt, client, &r.session_id).await?;
            let mut spec = r.spec;
            spec.kind = ToolKind::Client;
            crate::tool::compile_schema(&spec.input_schema).map_err(|e| RpcError::invalid_params(format!("input_schema: {e}")))?;
            let tool = Arc::new(ClientTool::new(spec.clone()));
            {
                let mut notes = vec![];
                let mut live = lock(&s.live);
                let current: Vec<_> = live.tools.values().cloned().collect();
                live.tools = crate::session::select_tools(current, vec![tool], None, &mut notes);
            }
            {
                let mut m = lock(&s.meta);
                m.client_tools.retain(|t| t.name != spec.name);
                m.client_tools.push(spec.clone());
            }
            s.save_meta();
            s.emit(
                EventKind::ConfigChanged { what: format!("client tool {} registered", spec.name), origin: Origin::Client },
                EventMeta::default().with_client(Some(client.client_id.clone())),
            );
            ok(Empty {})
        }
        "hook/register" => {
            let r: HookRegisterParams = params(p)?;
            let s = live_session(rt, client, &r.session_id).await?;
            ok(crate::client_hooks::register(&s, r, &client.client_id)?)
        }
        "hook/unregister" => {
            let r: HookUnregisterParams = params(p)?;
            let s = live_session(rt, client, &r.session_id).await?;
            crate::client_hooks::unregister(&s, &r.name, &client.client_id)?;
            ok(Empty {})
        }
        "hook/result" => {
            let r: HookResultParams = params(p)?;
            let s = live_session(rt, client, &r.session_id).await?;
            crate::client_hooks::answer(&s, r)?;
            ok(Empty {})
        }
        "tool/list" => {
            let r: SessionRef = params(p)?;
            let s = live_session(rt, client, &r.session_id).await?;
            let tools = lock(&s.live).tools.values().map(|t| t.spec()).collect();
            ok(ToolListResult { tools })
        }
        "panel/list" => ok(crate::panels::list(rt, client, params(p)?).await?),
        "panel/show" => {
            let r: PanelShowParams = params(p)?;
            ok(crate::panels::show(rt, client, PanelActParams { plugin: r.plugin, name: r.name, session_id: r.session_id, act: String::new(), values: Default::default() }).await?)
        }
        "panel/page" => ok(crate::panels::page(rt, client, params(p)?).await?),
        "panel/act" => {
            let r: PanelActParams = params(p)?;
            if r.act.is_empty() {
                return Err(RpcError::invalid_params("act is empty"));
            }
            ok(crate::panels::show(rt, client, r).await?)
        }
        "program/serve" => {
            rt.clients.serve(client, params(p)?)?;
            ok(Empty {})
        }
        "program/answer" => {
            rt.clients.answer(client, params(p)?)?;
            ok(Empty {})
        }
        "program/stream" => {
            rt.clients.piece(client, params(p)?)?;
            ok(Empty {})
        }
        "program/notify" => Err(crate::programs::not_for_clients()),
        "tool/result" => {
            let r: ToolResultParams = params(p)?;
            let s = live_session(rt, client, &r.session_id).await?;
            let tx = lock(&s.client_calls).remove(&r.call_id).ok_or_else(|| RpcError::not_found("no pending client tool call with that ID"))?;
            let _ = tx.send(crate::tool::ToolResult { output: r.output, is_error: r.is_error, ui: r.ui, ..Default::default() });
            ok(Empty {})
        }
        "mode/set" => {
            let r: ModeSetParams = params(p)?;
            let s = live_session(rt, client, &r.session_id).await?;
            let cur = lock(&s.live).policy.mode().into_protocol();
            crate::subagent::may_have(rt, &s, r.mode).map_err(RpcError::forbidden)?;
            if r.mode.strictness() < cur.strictness() {
                // Loosening needs its own scope (CSEC-9, POL-18).
                if !client.has(Scope::ChangeMode) {
                    return Err(RpcError::forbidden("switching to a less strict mode needs the change_mode scope"));
                }
                check_sandbox_ack(rt, &s, r.mode)?;
            }
            s.set_mode(r.mode, Origin::Client, Some(client.client_id.clone()))?;
            crate::subagent::mode_changed(rt, &s);
            ok(s.info())
        }
        "policy/get" => {
            let r: SessionRef = params(p)?;
            let s = live_session(rt, client, &r.session_id).await?;
            let given: Vec<String> = lock(&s.meta).params.allow.iter().map(|r| format!("{} (Session)", r.id)).collect();
            let live = lock(&s.live);
            ok(PolicyGetResult {
                mode: live.policy.mode().into_protocol(),
                deny: live.deny_rules.iter().map(|r| format!("{} ({:?})", r.id, r.layer)).collect(),
                // With those that were given when the session was made.
                allow: s.cfg.allow.iter().map(|r| format!("{} ({:?})", r.id, r.layer)).chain(given).collect(),
                sandbox: rt.cfg.sandbox.name().to_string(),
                after_untrusted: s.cfg.after_untrusted,
            })
        }
        "policy/simulate" => ok(crate::simulate::simulate(rt, client, params(p)?).await?),
        "policy/explain" => ok(policy_explain(rt, client, params(p)?).await?),
        "file/list" => ok(crate::files::list(rt, client, params(p)?).await?),
        "file/read" => ok(crate::files::read(rt, client, params(p)?).await?),
        "file/find" => ok(crate::files::find(rt, client, params(p)?).await?),
        "scratch/list" => {
            let r: SessionRef = params(p)?;
            let meta = check_visible(rt, client, &r.session_id)?;
            let (root, shared) = (rt.scratch_of(&meta), rt.shared_of(&meta));
            let quota = rt.scratch.clone();
            // Looks at every file.
            let listed = tokio::task::spawn_blocking(move || {
                let (own, l) = (quota.measure(&root), quota.limits);
                let usage = ScratchUsage {
                    bytes: own.bytes,
                    files: own.files,
                    max_bytes: l.bytes,
                    max_files: l.files,
                    total_bytes: quota.all(Some(&root)).iter().map(|(_, u)| u.bytes).sum(),
                    max_total_bytes: l.total,
                };
                let of = |(name, at): (String, std::path::PathBuf)| SharedScratch { name, root: at.display().to_string(), files: crate::scratch::list(&at), bytes: quota.measure(&at).bytes };
                ScratchListResult { root: root.display().to_string(), files: crate::scratch::list(&root), usage: Some(usage), shared: shared.into_iter().map(of).collect() }
            });
            ok(listed.await.map_err(|e| RpcError::internal(e.to_string()))?)
        }
        "scratch/read" => {
            let r: ScratchReadParams = params(p)?;
            let meta = check_visible(rt, client, &r.session_id)?;
            let (root, path) = match r.path.strip_prefix("shared:").and_then(|p| p.split_once('/')) {
                Some((name, path)) => (rt.shared_of(&meta).into_iter().find(|s| s.0 == name).ok_or_else(|| RpcError::not_found("the session has no such shared scratchpad"))?.1, path),
                None => (rt.scratch_of(&meta), r.path.as_str()),
            };
            let bytes = crate::scratch::read(&root, path).ok_or_else(|| RpcError::invalid_params("path escapes the scratchpad"))?;
            let bytes = bytes.map_err(|_| RpcError::not_found("no such scratch file"))?;
            ok(ScratchReadResult { content: String::from_utf8_lossy(&bytes).into_owned() })
        }
        "untrusted/list" => {
            let r: UntrustedListParams = params(p)?;
            let ws = r.workspace.map(|w| crate::paths::normalize(std::path::Path::new(&w)));
            ok(UntrustedListResult { files: crate::untrusted::list(rt, &client.owner, ws.as_deref()) })
        }
        "untrusted/forget" => {
            let r: UntrustedForgetParams = params(p)?;
            let ws = std::path::Path::new(&r.workspace);
            if !ws.is_absolute() {
                return Err(RpcError::invalid_params("the workspace must be an absolute path"));
            }
            let gone = crate::untrusted::forget(rt, &client.owner, &crate::paths::normalize(ws), &r.files);
            ok(UntrustedListResult { files: gone.map_err(|e| RpcError::internal(e.to_string()))? })
        }
        "guardrails/try" => ok(guardrails_try(rt, client, params(p)?).await?),
        "masking/try" => ok(masking_try(rt, client, params(p)?)?),
        "mcp/list" => ok(McpListResult { servers: rt.cfg.mcp.as_ref().map(|m| m.list(&client.owner, client.sessions.as_deref().or(client.agent.as_ref().map(|_| &[][..])))).unwrap_or_default() }),
        "mcp/page" => ok(Box::pin(crate::mcp_pages::page(rt, client, params(p)?)).await?),
        "mcp/page_call" => ok(Box::pin(crate::mcp_pages::call(rt, client, params(p)?)).await?),
        other => Err(RpcError::new(ErrorCode::MethodNotFound, format!("no method {other}"))),
    }
}

/// What is set, and what there is to choose from.
async fn of_setup(rt: &Arc<Runtime>, client: &ClientCtx, method: &str, p: Value) -> Result<Value, RpcError> {
    match method {
        "dictation/get" => ok(crate::dictation::get(rt)),
        "dictation/transcribe" => ok(crate::dictation::transcribe(rt, client, params(p)?).await?),
        "config/get" => {
            let r: SessionRef = params(p)?;
            ok(config_of(&*live_session(rt, client, &r.session_id).await?))
        }
        "config/explain" => {
            let r: SessionRef = params(p)?;
            let s = live_session(rt, client, &r.session_id).await?;
            ok(ConfigExplainResult { items: s.cfg.items.clone(), skipped: s.cfg.skipped.clone() })
        }
        "settings/list" => {
            let r: SettingsListParams = params(p)?;
            let rt = rt.clone();
            ok(tokio::task::spawn_blocking(move || crate::settings::list(&rt, r)).await.map_err(|e| RpcError::internal(e.to_string()))?)
        }
        "change/list" => {
            let r: ChangeListParams = params(p)?;
            let dir = rt.cfg.data_dir.clone();
            ok(tokio::task::spawn_blocking(move || crate::changes::list(&dir, &r)).await.map_err(|e| RpcError::internal(e.to_string()))?.map_err(|e| RpcError::internal(format!("the record of changes cannot be read: {e}")))?)
        }
        "plugin/list" => {
            let rt = rt.clone();
            // It reads every file of every plugin.
            let plugins = tokio::task::spawn_blocking(move || crate::plugins::infos(&rt.cfg)).await.map_err(|e| RpcError::internal(e.to_string()))?;
            ok(PluginListResult { plugins: plugins.map_err(|e| RpcError::internal(e.0))? })
        }
        "telemetry/get" => ok(TelemetryGetResult { to: rt.cfg.telemetry.iter().filter_map(|t| t.target()).collect() }),
        "flags/list" => ok(FlagsListResult { flags: flags::registry().into_iter().chain(rt.config_for(None).plugin_flags.into_iter().map(|f| f.def)).collect() }),
        "command/list" => ok(command_list(rt, client, params(p)?).await?),
        "theme/list" => {
            let rt = rt.clone();
            ok(tokio::task::spawn_blocking(move || crate::themes::list(&rt.cfg.data_dir, &rt.cfg.admin)).await.map_err(|e| RpcError::internal(e.to_string()))?)
        }
        "theme/get" => {
            let (id, rt) = (params::<ThemeGetParams>(p)?.id, rt.clone());
            let found = tokio::task::spawn_blocking(move || crate::themes::get(&rt.cfg.data_dir, &rt.cfg.admin, &id)).await.map_err(|e| RpcError::internal(e.to_string()))?;
            ok(found.map_err(|e| if e.gone() { RpcError::not_found(e.to_string()) } else { RpcError::conflict(e.to_string()) })?.result())
        }
        "model/list" => {
            let mut all = crate::models::list(rt).await;
            all.models.extend(rt.clients.models(&client.owner));
            ok(all)
        }
        "usage/get" => ok(crate::usage::get(rt, client, params(p)?).await?),
        "context/get" => ok(crate::usage::context(rt, client, &params::<SessionRef>(p)?.session_id)?),
        "context/read" => ok(crate::usage::read_context(rt, client, params(p)?)?),
        "context/set" => ok(crate::usage::set_context(rt, client, params(p)?).await?),
        "external_agent/list" => ok(ExternalListResult { agents: crate::external_agents::list(rt).map_err(RpcError::conflict)? }),
        other => Err(RpcError::new(ErrorCode::MethodNotFound, format!("no method {other}"))),
    }
}

/// Agents, and what goes on without the user.
async fn of_agents(rt: &Arc<Runtime>, client: &ClientCtx, method: &str, p: Value) -> Result<Value, RpcError> {
    match method {
        "timer/list" => {
            let r: SessionRef = params(p)?;
            check_visible(rt, client, &r.session_id)?;
            ok(crate::extras::list_timers(rt, &r.session_id))
        }
        "timer/cancel" => {
            let r: TimerCancelParams = params(p)?;
            check_visible(rt, client, &r.session_id)?;
            crate::extras::cancel_timer(rt, &r.session_id, &r.timer_id)?;
            ok(Empty {})
        }
        "schedule/create" | "schedule/update" => ok(crate::extras::schedule_put(rt, client, params(p)?, method == "schedule/create")?),
        "schedule/list" => ok(crate::extras::schedule_list(rt, client)),
        "schedule/preview" => ok(crate::schedule::preview(&params(p)?)?),
        "schedule/delete" => {
            let r: ScheduleRef = params(p)?;
            crate::extras::schedule_delete(rt, client, &r.name)?;
            ok(Empty {})
        }
        "schedule/pause" | "schedule/resume" => {
            let r: ScheduleRef = params(p)?;
            ok(crate::schedule::set_paused(rt, client, &r.name, method == "schedule/pause")?)
        }
        "schedule/run" => {
            let r: ScheduleRef = params(p)?;
            ok(crate::extras::schedule_run_now(rt, client, &r.name).await?)
        }
        "inbox/list" => ok(crate::inbox::list(rt, client)),
        "inbox/seen" => {
            crate::inbox::seen(rt, client, params(p)?)?;
            ok(Empty {})
        }
        "notification/list" => ok(crate::notifications::list(rt, &client.owner)),
        "notification/set" => ok(crate::notifications::set(rt, &client.owner, params(p)?).await?),
        "notification/test" => {
            crate::notifications::test(rt, &client.owner).await?;
            ok(Empty {})
        }
        "notification/watching" => {
            let session = params::<NotificationWatchingParams>(p)?.session_id;
            if let Some(id) = &session {
                check_visible(rt, client, id)?;
            }
            crate::notifications::watching(rt, &client.client_id, session);
            ok(Empty {})
        }
        "agent/create" => ok(crate::agents::create(rt, client, params(p)?).await?),
        "agent/list" => ok(crate::agents::list(rt, client)),
        "agent/get" => ok(crate::agents::get(rt, client, &params::<AgentRef>(p)?.name)?),
        "agent/set_lead" => {
            let r: AgentSetLeadParams = params(p)?;
            ok(crate::agents::lead(rt, client, &r.name, r.lead)?)
        }
        "agent/versions" => ok(crate::agents::versions(rt, client, &params::<AgentVersionsParams>(p)?.name)?),
        "agent/update" => ok(crate::agents::update(rt, client, params(p)?).await?),
        "agent/set_limits" => ok(crate::agents::set_limits(rt, client, params(p)?)?),
        "artifact/list" => {
            let r: ArtifactListParams = params(p)?;
            ok(ArtifactListResult { artifacts: crate::artifacts::list(rt, &client.owner, r.workspace.map(real).transpose()?.as_deref())? })
        }
        "artifact/read" => {
            use base64::Engine as _;
            let r: ArtifactReadParams = params(p)?;
            let (info, version, bytes) = crate::artifacts::read(rt, &client.owner, &r.id, r.version)?;
            ok(ArtifactReadResult { info, version, content: base64::engine::general_purpose::STANDARD.encode(bytes) })
        }
        "artifact/publish" => {
            let r: ArtifactPublishParams = params(p)?;
            ok(crate::artifacts::publish(rt, &client.owner, &r.id, r.version, r.public)?)
        }
        "artifact/unpublish" => ok(crate::artifacts::unpublish(rt, &client.owner, &params::<ArtifactRef>(p)?.id)?),
        "artifact/delete" => {
            crate::artifacts::delete(rt, &client.owner, &params::<ArtifactRef>(p)?.id)?;
            ok(Empty {})
        }
        "memory/list" => ok(memory_list(rt, &client.owner, params(p)?).await?),
        "memory/add" => ok(memory_add(rt, &client.owner, params(p)?, "user").await?),
        "memory/erase" | "memory/undo" => {
            let r: MemoryRef = params(p)?;
            let store = crate::plugins::store_for(rt, &client.owner, std::path::Path::new(&r.workspace), r.agent.as_deref()).map_err(RpcError::internal)?;
            let done = if method == "memory/undo" { store.undo(&r.scope, &r.id).await } else { store.erase(&r.scope, &r.id).await };
            match done {
                Ok(true) => ok(Empty {}),
                Ok(false) => Err(RpcError::not_found(format!("nothing to change for {}/{}", r.scope, r.id))),
                Err(e) => Err(RpcError::invalid_params(e.to_string())),
            }
        }
        "shared_task/list" => {
            let r: SharedTaskListParams = params(p)?;
            ok(SharedTaskListResult { tasks: crate::board::listed(rt, &client.owner, r.workspace.map(real).transpose()?.as_deref()) })
        }
        "shared_task/add" => {
            let mut r: SharedTaskAddParams = params(p)?;
            let from_program = r.from_program;
            let by = if from_program { "a program" } else { "user" };
            r.workspace = real(r.workspace)?;
            r.mode = if r.queue { crate::board::held(client, r.mode) } else { r.mode };
            if let Some(a) = r.assignee.as_deref().filter(|a| crate::messaging::resolve(rt, &client.owner, a).is_none()) {
                return Err(RpcError::not_found(format!("there is no agent {a}")));
            }
            let (t, start) = crate::shared_tasks::add(rt, &client.owner, by, r, from_program)?;
            if start {
                crate::shared_tasks::tell(rt, &client.owner, by, 0, &t).await;
            }
            ok(crate::board::one(rt, &client.owner, &t.id)?)
        }
        "shared_task/release" => ok(crate::shared_tasks::release(rt, &client.owner, None, &params::<SharedTaskRef>(p)?.id, None, |_| true)?),
        "shared_task/remove" => {
            let r: SharedTaskRef = params(p)?;
            crate::board::let_go(rt, &client.owner, &r.id).await?;
            crate::shared_tasks::remove(rt, &client.owner, &r.id)?;
            ok(Empty {})
        }
        "board/list" => ok(crate::board::summaries(rt, &client.owner)),
        "board/get" => ok(crate::board::get(rt, &client.owner, &real(params::<BoardGetParams>(p)?.workspace)?).await?),
        "board/set" => {
            let mut r: BoardSetParams = params(p)?;
            r.workspace = real(r.workspace)?;
            ok(crate::board::set(rt, client, r).await?)
        }
        "board/move_task" => ok(crate::board::put(rt, client, params(p)?).await?),
        "board/edit_task" => ok(crate::board::edit(rt, client, params(p)?)?),
        "agent/team" => ok(crate::team::list(rt, client)),
        "agent/pause" => ok(crate::team::set_state(rt, client, params(p)?, AgentState::Paused).await?),
        "agent/resume" => ok(crate::team::set_state(rt, client, params(p)?, AgentState::Active).await?),
        "agent/stop" => ok(crate::team::set_state(rt, client, params(p)?, AgentState::Stopped).await?),
        "agent/pause_all" => ok(crate::agents::pause_all(rt, client)?),
        "agent/delete" => {
            crate::agents::delete(rt, client, &params::<AgentRef>(p)?.name).await?;
            ok(Empty {})
        }
        other => Err(RpcError::new(ErrorCode::MethodNotFound, format!("no method {other}"))),
    }
}

/// Check the client may see the session (CSEC-12). Unknown and invisible look the same.
pub fn check_visible(rt: &Runtime, client: &ClientCtx, id: &SessionId) -> Result<SessionMeta, RpcError> {
    let m = rt.meta(id).ok_or_else(|| RpcError::not_found("no such session"))?;
    if !client.may_see(&m.owner, id) {
        return Err(RpcError::not_found("no such session"));
    }
    Ok(m)
}

pub(crate) fn info(rt: &Arc<Runtime>, client: &ClientCtx, id: &SessionId) -> Result<SessionInfo, RpcError> {
    let m = check_visible(rt, client, id)?;
    Ok(match rt.live(id) {
        Some(s) => s.info(),
        None => {
            let state = if m.closed { SessionState::Closed } else { SessionState::Idle };
            m.info(state, m.last_seq)
        }
    })
}

/// A live session the client may use, resuming it from disk if needed (SID-3, SID-4).
pub async fn live_session(rt: &Arc<Runtime>, client: &ClientCtx, id: &SessionId) -> Result<Arc<Session>, RpcError> {
    let m = check_visible(rt, client, id)?;
    if let Some(s) = rt.live(id) {
        return Ok(s);
    }
    if m.closed {
        return Err(RpcError::conflict("the session is closed; resume it first"));
    }
    // On the heap: `dispatch` has this in most of its arms, and the stack of a thread may be small.
    Box::pin(resume_inner(rt, client, m, false)).await
}

pub(crate) async fn resume_inner(rt: &Arc<Runtime>, client: &ClientCtx, mut m: SessionMeta, confirm_dangerous: bool) -> Result<Arc<Session>, RpcError> {
    // One that is just being closed is opened again when that is done.
    for _ in 0..100 {
        if !rt.live(&m.session_id).is_some_and(|s| lock(&s.meta).closed) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    // Not under the lock: others can open theirs meanwhile.
    if let Some(name) = m.params.memory.as_ref().filter(|_| rt.cfg.service && rt.live(&m.session_id).is_none()) {
        rt.clients.wait_for_memory(&m.owner, name).await;
    }
    let _g = rt.open_lock.lock().await;
    if let Some(s) = rt.live(&m.session_id) {
        return Ok(s);
    }
    // It may have been closed since it was looked up, with more in it.
    m = rt.meta(&m.session_id).unwrap_or(m);
    (m.closed, m.kept_closed) = (false, false);
    let s = open_session(rt, m, OpenKind::Resume { confirm_dangerous }, Some(client.client_id.clone())).await?;
    crate::subagent::hold(rt, &s);
    crate::untrusted::enter(rt, &s);
    crate::subagent::collect(rt, &s);
    Ok(s)
}

fn config_of(s: &Session) -> ConfigGetResult {
    let m = lock(&s.meta).clone();
    let p = m.params;
    ConfigGetResult { sources: p.config_sources, mode: Some(m.mode), model: Some(m.model), flags: s.flags.clone(), budgets: p.budgets, deny: p.deny, allow: p.allow, peers: p.peers, hears: p.hears }
}

fn check_sandbox_ack(rt: &Runtime, s: &Session, mode: Mode) -> Result<(), RpcError> {
    let acked = lock(&s.meta).params.acknowledge_no_sandbox;
    if matches!(mode, Mode::Auto | Mode::Dangerous) && !rt.cfg.sandbox.is_enforcing() && !acked {
        return Err(RpcError::new(
            ErrorCode::Conflict,
            "no sandbox backend is available; auto and dangerous modes need acknowledge_no_sandbox",
        ));
    }
    Ok(())
}

pub(crate) async fn session_create(rt: &Arc<Runtime>, client: &ClientCtx, mut p: SessionCreateParams, attempt: Option<crate::attempts::AttemptOf>) -> Result<SessionInfo, RpcError> {
    // Such a server is a program that runs on this computer, without a sandbox on Windows, before anyone is
    // asked, or an address inside the network. Who may only send messages cannot bring one, nor can
    // a signed-in browser. Servers from the user's own configuration need nothing.
    if !p.mcp_servers.is_empty() && !client.has(Scope::Administer) {
        return Err(RpcError::forbidden("bringing MCP servers needs the administer scope; add them to the configuration of the computer that runs Stewpot instead"));
    }
    crate::credentials::check(rt, client, &p.credentials)?;
    // An allow rule answers approvals in advance.
    if !p.allow.is_empty() && !client.has(Scope::AnswerApprovals) {
        return Err(RpcError::forbidden("allow rules need the answer_approvals scope"));
    }
    crate::config::check_rules(p.deny.iter().chain(&p.allow)).map_err(RpcError::invalid_params)?;
    may_share(client, &mut p.shared_scratch)?;
    let ws = std::path::Path::new(&p.workspace);
    if !ws.is_absolute() {
        return Err(RpcError::invalid_params("workspace must be an absolute path"));
    }
    if !ws.is_dir() {
        return Err(RpcError::invalid_params("workspace does not exist or is not a directory"));
    }
    let admin = rt.admin().map_err(RpcError::conflict)?;
    let asked_copy = p.own_copy;
    // What the client left out comes from the config files it asked to load.
    if !p.config_sources.is_empty() {
        let env = crate::tool::PlanEnv { workspace: crate::paths::normalize(ws), scratch: rt.cfg.scratch_dir.clone(), shared: Default::default(), home: rt.cfg.home.clone(), project: None };
        let loader = crate::config::Loader { data_dir: &rt.cfg.data_dir, admin: &admin, env: &env };
        let cfg = loader.load(&p.config_sources);
        // A client that may not loosen the mode does not get a looser one from config either.
        p.mode = p.mode.or(cfg.mode.filter(|m| m.strictness() >= Mode::Manual.strictness() || client.has(Scope::ChangeMode)));
        p.model = p.model.or(cfg.model);
        let external = p.model.as_deref().and_then(crate::external_agents::name_in).and_then(|n| cfg.external_agents.agents.get(n));
        p.own_copy = p.own_copy.or((cfg.own_copy || external.is_some_and(|a| a.own_copy)).then_some(true));
        if let Some(b) = cfg.budgets {
            p.budgets.fill_from(&b);
        }
    }
    p.own_copy = Some(admin.own_copy(p.own_copy).or_else(|e| if asked_copy.is_some() { Err(RpcError::forbidden(e)) } else { Ok(admin.cfg.own_copy) })?);
    if let Some(m) = &p.reviewer_model {
        if rt.cfg.providers.resolve(m).is_none() {
            return Err(RpcError::invalid_params(format!("the reviewer: {}", rt.cfg.providers.missing(m))));
        }
    }
    crate::client_parts::check(rt, &client.owner, &p)?;
    // It can allow what nobody else is asked about.
    if p.reviewer.is_some() && !client.has(Scope::ChangeMode) {
        return Err(RpcError::forbidden("choosing a reviewer needs the change_mode scope"));
    }
    let mode = p.mode.unwrap_or(Mode::Manual);
    // Dangerous mode only by explicit client choice with the mode scope (POL-16, CSEC-9).
    if mode.strictness() < Mode::Manual.strictness() && !client.has(Scope::ChangeMode) {
        return Err(RpcError::forbidden("auto and dangerous modes need the change_mode scope"));
    }
    if p.after_untrusted.is_some_and(|v| v != AfterUntrusted::Ask) && !client.has(Scope::ChangeMode) {
        return Err(RpcError::forbidden("after_untrusted needs the change_mode scope, unless it is ask"));
    }
    if p.masking.as_ref().is_some_and(crate::masking::may_loosen) && !client.has(Scope::ChangeMode) {
        return Err(RpcError::forbidden("masking needs the change_mode scope, unless it hides or refuses everywhere"));
    }
    if matches!(mode, Mode::Auto | Mode::Dangerous) && !rt.cfg.sandbox.is_enforcing() && !p.acknowledge_no_sandbox {
        return Err(RpcError::new(
            ErrorCode::Conflict,
            "no sandbox backend is available; auto and dangerous modes need acknowledge_no_sandbox",
        ));
    }
    if p.idempotency_key.as_ref().is_some_and(|k| k.len() > crate::repeat::MAX_KEY) {
        return Err(RpcError::invalid_params("the idempotency key is too long"));
    }
    let workspace = crate::paths::normalize(ws);
    let copy = (p.own_copy == Some(true)).then(|| rt.copies.place(&workspace, None));
    let id = new_session_id();
    let mut meta = SessionMeta {
        by_plugin: None,
        session_id: id.clone(),
        owner: client.owner.clone(),
        name: p.name.clone(),
        agent: p.agent.clone(),
        workspace: workspace.display().to_string(),
        created_at: now(),
        model: String::new(),
        mode,
        parent: None,
        params: p.clone(),
        session_approved: vec![],
        client_tools: vec![],
        client_hooks: vec![],
        closed: false,
        scratch: None,
        unfinished: false,
        goes_on: false,
        answerable: false,
        crashes: 0,
        last_seq: 0,
        copy,
        replay: None,
        untrusted: vec![],
        external_agent: None,
        title: None,
        active_at: None,
        unseen: None,
        copied: None,
        billed: None,
        attempt,
        owes: None,
        kept_closed: false,
        asked_at: None,
        settings_seen: None,
        new_prompt: false,
    };
    // Before the lock: a large project takes a while.
    let prepared = crate::copies::prepare(rt, &meta).await.map_err(RpcError::conflict)?;
    // Held until the session is saved, so of two equal requests only one creates a session.
    let _g = rt.open_lock.lock().await;
    if let Some(key) = &p.idempotency_key {
        let same = |m: &SessionMeta| client.may_see(&m.owner, &m.session_id) && m.params.idempotency_key.as_ref() == Some(key);
        if let Some(m) = rt.all_meta().into_iter().find(same) {
            return info(rt, client, &m.session_id);
        }
    }
    if let Some(name) = &p.name {
        if rt.all_meta().iter().any(|m| m.owner == client.owner && m.name.as_deref() == Some(name)) {
            return Err(RpcError::conflict(format!("a session named {name} already exists")));
        }
    }
    meta.model = p
        .model
        .clone()
        .or_else(|| rt.cfg.providers.default_model())
        .ok_or_else(|| RpcError::invalid_params("no model given and no default model configured"))?;
    approved(rt, &meta.model)?;
    let s = open_session(rt, meta, OpenKind::Create, Some(client.client_id.clone())).await?;
    prepared.taken();
    crate::untrusted::enter(rt, &s);
    Ok(s.info())
}

/// Whether the administrator lets this model be used (NET-4). Every request to one is checked again,
/// which also covers reviewers, subagents and sessions from before.
pub(crate) fn approved(rt: &Runtime, model: &str) -> Result<(), RpcError> {
    if let Some(name) = crate::external_agents::name_in(model) {
        return crate::external_agents::approved(name).map_err(RpcError::forbidden);
    }
    match rt.cfg.providers.resolve(model) {
        Some((p, m)) => crate::reach::model(p.id(), &m).map_err(RpcError::forbidden),
        None => Ok(()),
    }
}

async fn session_resume(rt: &Arc<Runtime>, client: &ClientCtx, p: SessionResumeParams) -> Result<SessionInfo, RpcError> {
    let id = match (&p.session_id, &p.name) {
        (Some(id), _) => id.clone(),
        (None, Some(name)) => rt
            .all_meta()
            .into_iter()
            .find(|m| client.may_see(&m.owner, &m.session_id) && m.name.as_deref() == Some(name))
            .map(|m| m.session_id)
            .ok_or_else(|| RpcError::not_found("no session with that name"))?,
        (None, None) => return Err(RpcError::invalid_params("give session_id or name")),
    };
    let m = check_visible(rt, client, &id)?;
    if p.confirm_dangerous && !client.has(Scope::ChangeMode) {
        return Err(RpcError::forbidden("confirming dangerous mode needs the change_mode scope"));
    }
    // One that is being closed takes nothing more.
    if let Some(s) = rt.live(&id).filter(|s| !lock(&s.meta).closed) {
        return Ok(s.info());
    }
    Ok(resume_inner(rt, client, m, p.confirm_dangerous).await?.info())
}

/// Files of other sessions are there, so it takes who answers for the user to let one in (SCR-8).
fn may_share(client: &ClientCtx, names: &mut Vec<String>) -> Result<(), RpcError> {
    if !names.is_empty() && !client.has(Scope::AnswerApprovals) {
        return Err(RpcError::forbidden("shared scratchpads need the answer_approvals scope"));
    }
    names.sort();
    names.dedup();
    crate::scratch::check_shared(names).map_err(RpcError::invalid_params)
}

async fn session_fork(rt: &Arc<Runtime>, client: &ClientCtx, mut p: SessionForkParams) -> Result<SessionInfo, RpcError> {
    may_share(client, &mut p.shared_scratch)?;
    let mut parent = check_visible(rt, client, &p.session_id)?;
    // Those of the session were given to it alone.
    parent.params.shared_scratch = p.shared_scratch.clone();
    let events = if p.salvage {
        crate::eventlog::read_undamaged(&*rt.store, &p.session_id)
    } else {
        rt.events(&p.session_id)
    }
    .map_err(|e| RpcError::internal(e.to_string()))?;
    let upto = p.from_seq.unwrap_or_else(|| events.last().map(|e| e.seq).unwrap_or(0));
    if upto > events.last().map(|e| e.seq).unwrap_or(0) {
        return Err(RpcError::invalid_params("from_seq is past the end of the log"));
    }
    fork_from(rt, client, &parent, &events, upto, p.own_copy).await
}

async fn fork_from(
    rt: &Arc<Runtime>,
    client: &ClientCtx,
    parent: &SessionMeta,
    events: &[Event],
    upto: u64,
    own_copy: bool,
) -> Result<SessionInfo, RpcError> {
    crate::external_agents::not_repeatable(parent)?;
    let id = new_session_id();
    let mut meta = parent.clone();
    meta.session_id = id.clone();
    // Whoever forks it goes on by themselves.
    meta.by_plugin = None;
    meta.name = None;
    // It would begin at work, where a session that is opened again asks for more: a loose mode needs who may choose one,
    // and dangerous one that is confirmed (SID-11).
    if meta.mode.strictness() < Mode::Manual.strictness() && !client.has(Scope::ChangeMode) || meta.mode == Mode::Dangerous && rt.live(&parent.session_id).is_none() {
        meta.mode = Mode::Manual;
    }
    meta.client_hooks = crate::client_hooks::for_fork(rt, parent)?;
    meta.params.idempotency_key = None;
    // The user gave them to that session, and answered for that one.
    meta.params.credentials = vec![];
    // It knows all that one knew, and is no agent or subagent that others have limits for.
    (meta.params.peers, meta.params.hears) = crate::agents::reach(rt, parent);
    meta.untrusted = vec![];
    meta.session_approved.retain(|a| !a.starts_with(crate::credentials::APPROVED));
    meta.created_at = now();
    meta.closed = false;
    meta.scratch = None;
    meta.unfinished = false;
    meta.answerable = false;
    meta.crashes = 0;
    meta.attempt = None;
    (meta.billed, meta.owes, meta.kept_closed, meta.asked_at) = (None, None, false, None);
    meta.parent = Some(ParentRef { session_id: parent.session_id.clone(), seq: Some(upto), kind: ParentKind::Fork });
    meta.last_seq = 0;
    (meta.unseen, meta.copied) = (None, None);
    let mut prepared = None;
    if own_copy {
        let from = meta.copy.as_ref().map_or(meta.workspace.clone(), |c| c.path.clone());
        meta.copy = Some(rt.copies.place(&crate::paths::normalize(std::path::Path::new(&from)), meta.copy.as_ref()));
        meta.params.own_copy = Some(true);
        prepared = Some(crate::copies::prepare(rt, &meta).await.map_err(RpcError::conflict)?);
    }
    // A fork gets a copy of the scratchpad (SCR-5).
    let (from, pad) = (rt.scratch_of(parent), crate::scratch::Pad { root: rt.cfg.scratch_dir.join(&id.0), quota: rt.scratch.clone() });
    let copied = tokio::task::spawn_blocking(move || {
        pad.take(crate::scratch::usage(&from).bytes, true).map_err(|o| format!("there is no room for a copy of the scratchpad: {}", o.scratch().unwrap_or_default()))?;
        let _ = crate::scratch::copy(&from, &pad.root);
        Ok(())
    });
    copied.await.map_err(|e| RpcError::internal(e.to_string()))?.map_err(|e: String| RpcError::conflict(e))?;
    let _g = rt.open_lock.lock().await;
    let s = open_session(rt, meta, OpenKind::Create, Some(client.client_id.clone())).await?;
    if let Some(p) = prepared {
        p.taken();
    }
    // The files first: an event never refers to one that is not there yet.
    crate::attachments::copy(&*rt.store, &parent.session_id, &id, events.iter().filter(|e| e.seq <= upto)).map_err(|e| RpcError::internal(format!("could not copy the attached files: {e}")))?;
    // Events have other numbers in the copy, and a choice about the context names them.
    let mut numbers = std::collections::HashMap::new();
    for e in events.iter().filter(|e| e.seq <= upto) {
        let kind = match &e.kind {
            EventKind::SessionStarted { .. } | EventKind::ConfigLoaded { .. } => continue,
            EventKind::ContextChanged { seqs, state } => EventKind::ContextChanged { seqs: seqs.iter().filter_map(|n| numbers.get(n).copied()).collect(), state: *state },
            other => other.clone(),
        };
        let copy = s.emit(kind, EventMeta { turn_id: e.turn_id.clone(), call_id: e.call_id.clone(), provenance: Some(e.provenance), client_id: e.client_id.clone(), cause: e.cause.clone() });
        numbers.extend(copy.map(|c| (e.seq, c.seq)));
    }
    lock(&s.meta).copied = Some(s.log.last_seq());
    crate::agent::recover(&s, crate::agent::Cut::Fork);
    // An older log implies marks without holding them.
    let read: Vec<Event> = events.iter().filter(|e| e.seq <= upto).cloned().collect();
    crate::untrusted::marks_in(&read).into_iter().for_each(|m| s.mark(m.kind, &m.name));
    // Its scratch files are those of now, also when it starts from before the untrusted content.
    if !crate::untrusted::marks_in(events).is_empty() {
        crate::untrusted::add_files(&*rt.store, &parent.owner, &s.env.scratch, [s.env.scratch.clone()]);
    }
    let _ = s.log.sync();
    crate::untrusted::enter(rt, &s);
    Ok(s.info())
}

/// Run a recorded session again with changes (TEL-7).
async fn session_replay(rt: &Arc<Runtime>, client: &ClientCtx, p: SessionReplayParams) -> Result<SessionReplayResult, RpcError> {
    use crate::replay;
    crate::config::check_rules(p.deny.iter()).map_err(RpcError::invalid_params)?;
    let of = check_visible(rt, client, &p.session_id)?;
    crate::external_agents::not_repeatable(&of)?;
    if let Some(s) = rt.live(&p.session_id) {
        if s.at_work().await {
            return Err(RpcError::conflict("a turn is running in that session; wait for it"));
        }
    }
    let events = rt.events(&p.session_id).map_err(|e| RpcError::internal(e.to_string()))?;
    let turns = replay::turns_in(&events);
    if turns == 0 {
        return Err(RpcError::invalid_params("the session has no turns to run again"));
    }
    if p.mode == Some(Mode::Dangerous) {
        return Err(RpcError::invalid_params("a replay does not run in dangerous mode"));
    }
    let (mode, contained) = replay::mode(of.mode, p.mode, p.tools);
    if mode.strictness() < Mode::Manual.strictness() && !client.has(Scope::ChangeMode) {
        return Err(RpcError::forbidden("auto mode needs the change_mode scope"));
    }
    if p.tools == ReplayTools::Copy && !rt.cfg.sandbox.is_enforcing() {
        return Err(RpcError::conflict("commands of a replay only run in a sandbox, and there is none here; use tools: record, which runs nothing"));
    }
    let model = p.model.clone().unwrap_or_else(|| of.model.clone());
    if rt.cfg.providers.resolve(&model).is_none() {
        return Err(RpcError::invalid_params(rt.cfg.providers.missing(&model)));
    }
    if let Some((mut p, m)) = rt.cfg.providers.resolve(&model) {
        if crate::client_parts::is_model(&model) {
            p = Arc::new(crate::client_parts::known(rt, &of.owner, &model).ok_or_else(|| RpcError::invalid_params(format!("no connected program serves {model}")))?);
        }
        if let Some(a) = rt.config_for(Some(&of.workspace)).attachments.lost(&*p, &m, events.iter().flat_map(crate::attachments::of_event)) {
            return Err(RpcError::conflict(format!("{model} does not take {}, which is attached in that session, so it would answer something else", a.name)));
        }
    }
    let recorded = replay::figures(&events, &of.model);
    let budgets = replay::budgets(&p.budgets, &of.params.budgets, &recorded);
    if p.preview {
        let session = info(rt, client, &p.session_id)?;
        return Ok(SessionReplayResult { session, turns, recorded, budgets, put_back: vec![], left_out: vec![] });
    }

    let id = new_session_id();
    let upto = events.last().map_or(0, |e| e.seq);
    let mut meta = SessionMeta {
        by_plugin: None,
        session_id: id.clone(),
        owner: of.owner.clone(),
        name: None,
        // Not the agent itself: nothing it is sent, leads or remembers belongs here.
        agent: None,
        workspace: of.workspace.clone(),
        created_at: now(),
        model,
        mode,
        parent: Some(ParentRef { session_id: of.session_id.clone(), seq: Some(upto), kind: ParentKind::Replay }),
        params: of.params.clone(),
        session_approved: vec![],
        client_tools: vec![],
        client_hooks: vec![],
        closed: false,
        scratch: None,
        unfinished: false,
        goes_on: false,
        answerable: false,
        crashes: 0,
        last_seq: 0,
        copy: None,
        replay: Some(replay::ReplayOf { session: of.session_id.clone(), upto, tools: p.tools, current_prompt: p.current_prompt, same_mode: p.mode.is_none() }),
        untrusted: vec![],
        external_agent: None,
        title: None,
        active_at: None,
        unseen: None,
        copied: None,
        billed: None,
        attempt: None,
        owes: None,
        kept_closed: false,
        asked_at: None,
        settings_seen: None,
        new_prompt: false,
    };
    let q = &mut meta.params;
    (q.name, q.agent, q.idempotency_key, q.mode) = (None, None, None, Some(mode));
    (q.mcp_servers, q.credentials) = (vec![], vec![]);
    q.budgets = budgets.clone();
    q.deny.extend(p.deny);
    q.system_prompt = match (p.current_prompt, q.system_prompt.take(), p.instructions) {
        (true, Some(old), Some(new)) => Some(format!("{old}\n\n{new}")),
        (true, old, new) => new.or(old),
        // The recorded prompt has the old text already.
        (false, _, new) => new,
    };
    if contained {
        q.allow.extend(replay::allow_in_copy());
    }
    let mut prepared = None;
    if p.tools == ReplayTools::Copy {
        meta.params.own_copy = Some(true);
        meta.copy = Some(rt.copies.place(&crate::paths::normalize(std::path::Path::new(&of.workspace)), None));
        prepared = Some(crate::copies::prepare(rt, &meta).await.map_err(RpcError::conflict)?);
    } else {
        meta.params.own_copy = Some(false);
    }
    let s = {
        let _g = rt.open_lock.lock().await;
        let s = open_session(rt, meta, OpenKind::Create, Some(client.client_id.clone())).await?;
        if let Some(p) = prepared {
            p.taken();
        }
        crate::untrusted::enter(rt, &s);
        crate::attachments::copy(&*rt.store, &of.session_id, &id, events.iter()).map_err(|e| RpcError::internal(format!("could not copy the attached files: {e}")))?;
        s
    };
    let (put_back, left_out) = match p.tools {
        ReplayTools::Copy => crate::checkpoint::start_again(rt, &s, &of).await.map_err(RpcError::internal)?,
        ReplayTools::Record => Default::default(),
    };
    let out = SessionReplayResult { session: s.info(), turns, recorded, budgets, put_back, left_out };
    if !p.hold {
        tokio::spawn(replay::drive(rt.clone(), s, Some(client.client_id.clone()), p.request, of.model));
    }
    Ok(out)
}

/// Whether the session takes a text, or a masking rule refuses it.
pub(crate) fn taken(s: &Session, text: &str) -> Result<(), RpcError> {
    s.refuses_request(text).map_or(Ok(()), |why| Err(RpcError::forbidden(format!("Not sent: {why}, and a masking rule refuses that. Take it out first."))))
}

/// Show what masking finds in a text or a session (MSK-6).
fn masking_try(rt: &Arc<Runtime>, client: &ClientCtx, p: MaskingTryParams) -> Result<MaskingTryResult, RpcError> {
    let mut workspace = p.workspace.clone();
    let mut events = vec![];
    if let Some(id) = &p.session_id {
        let meta = check_visible(rt, client, id)?;
        workspace = workspace.or(Some(meta.workspace));
        events = rt.events(id).map_err(|e| RpcError::internal(e.to_string()))?;
    }
    let mut cfg = rt.config_for(workspace.as_deref());
    if let Some(m) = &p.masking {
        cfg.choose_masking(m).map_err(RpcError::invalid_params)?;
    }
    if let Some(why) = cfg.broken.or(cfg.unsafe_config) {
        return Err(RpcError::conflict(why));
    }
    let mask = crate::masking::Masker::new(rt.cfg.secrets.clone(), cfg.masking, rt.mask_key);
    let mut all = crate::masking::Counts::new();
    let mut places = vec![];
    for e in events {
        let mut found = crate::masking::Counts::new();
        mask.count_event(&e.kind, &mut found);
        if found.is_empty() {
            continue;
        }
        if places.len() < 200 {
            places.push(MaskingPlace { seq: e.seq, event: e.kind.type_name().into(), found: mask.named(&found) });
        }
        found.into_iter().for_each(|(f, n)| *all.entry(f).or_default() += n);
    }
    if let Some(t) = &p.text {
        mask.count(t, &mut all);
    }
    let text = p.text.map(|t| mask.at(MaskPlace::Stored).text(&t).into_owned());
    Ok(MaskingTryResult { rules: mask.rules().effective(), text, found: mask.named(&all), places })
}

/// Show what the guardrails would do with a text or a session (GRD-5).
async fn guardrails_try(rt: &Arc<Runtime>, client: &ClientCtx, p: GuardrailsTryParams) -> Result<GuardrailsTryResult, RpcError> {
    use crate::guardrails::{dry, Source, What};
    let mut workspace = p.workspace.clone();
    let mut events = vec![];
    if let Some(id) = &p.session_id {
        let meta = check_visible(rt, client, id)?;
        workspace = workspace.or(Some(meta.workspace));
        events = rt.events(id).map_err(|e| RpcError::internal(e.to_string()))?;
    }
    let mut cfg = rt.config_for(workspace.as_deref());
    if let Some(g) = &p.guardrails {
        cfg.guardrails.add(g, Source::Session).map_err(RpcError::invalid_params)?;
    }
    if let Some(why) = cfg.broken.or(cfg.unsafe_config) {
        return Err(RpcError::conflict(why));
    }
    // Without the call only the name tells whether a tool reaches out.
    let outside = |tool: &str| !tool.starts_with("core.");
    // Masking comes first, as in a session.
    let mask = crate::masking::Masker::new(rt.cfg.secrets.clone(), cfg.masking, rt.mask_key);
    let mask = mask.at(MaskPlace::Stored);
    let mut tried = vec![];
    if let Some(t) = &p.text {
        let at = p.at.unwrap_or(GuardMoment::Request);
        let tool = p.tool.as_deref();
        let what = match (at, serde_json::from_str::<Value>(t)) {
            (GuardMoment::Call, Ok(mut input @ Value::Object(_))) => {
                mask.json(&mut input);
                What::Input(input)
            }
            (GuardMoment::Call, _) if tool == Some("core.shell") => What::Input(serde_json::json!({"command": mask.text(t)})),
            _ => What::Text(mask.text(t).into_owned()),
        };
        tried.push(dry(&cfg.guardrails, at, tool.map(|t| (t, outside(t))), what, true).await);
    }
    for e in events {
        let text = |t: &str| What::Text(mask.text(t).into_owned());
        let (at, tool, what, last) = match &e.kind {
            EventKind::TurnStarted { text: t, attachments, .. } | EventKind::InputAdded { text: t, attachments } => match crate::agent::moment_of(e.provenance) {
                Some(at) => {
                    let files = p.session_id.as_ref().map(|id| crate::attachments::for_guardrails(&*rt.store, id, attachments)).unwrap_or_default();
                    (at, None, text(&format!("{t}{files}")), true)
                }
                None => continue,
            },
            EventKind::ToolRequested { tool, input, .. } => {
                let mut input = input.clone();
                mask.json(&mut input);
                (GuardMoment::Call, Some(tool), What::Input(input), true)
            }
            EventKind::ToolFinished { tool, output, .. } => (GuardMoment::Result, Some(tool), text(output), true),
            EventKind::ModelMessage { message, .. } => (GuardMoment::Answer, None, text(&message.text()), message.tool_uses().is_empty()),
            _ => continue,
        };
        if matches!(&what, What::Text(t) if t.trim().is_empty()) {
            continue;
        }
        let mut one = dry(&cfg.guardrails, at, tool.map(|t| (t.as_str(), outside(t))), what, last).await;
        if one.results.iter().any(|r| r.outcome != GuardOutcome::Passed) {
            one.seq = Some(e.seq);
            tried.push(one);
        }
        if tried.len() >= 500 {
            break;
        }
    }
    Ok(GuardrailsTryResult { guardrails: cfg.guardrails.list(), tried })
}

async fn session_rewind(rt: &Arc<Runtime>, client: &ClientCtx, p: SessionRewindParams) -> Result<SessionRewindResult, RpcError> {
    let s = live_session(rt, client, &p.session_id).await?;
    if s.at_work().await {
        return Err(RpcError::conflict("a turn is running"));
    }
    if !p.preview && !lock(&s.around_tasks).is_empty() {
        return Err(RpcError::conflict("a background task that may change files is running; cancel it or wait for it"));
    }
    let done = crate::checkpoint::rewind(rt, &s, p.checkpoint_id.clone(), p.overwrite, p.preview).await.map_err(|e| match e {
        crate::checkpoint::RewindError::Unknown => RpcError::not_found("no such checkpoint"),
        crate::checkpoint::RewindError::Failed(e) => RpcError::internal(e),
    })?;
    let crate::checkpoint::Rewound { owner, seq, files, changes, left_out, undo } = done;
    if p.preview {
        return Ok(SessionRewindResult { files, session: s.info(), changes, left_out, undo });
    }
    let conflicts = changes.iter().filter(|c| c.conflict.is_some()).map(|c| c.path.clone()).collect();
    let restored = EventKind::CheckpointRestored { checkpoint_id: p.checkpoint_id, files: files.clone(), conflicts, undo: undo.clone() };
    s.emit(restored.clone(), EventMeta::default());
    let mut parent = rt.meta(&owner).ok_or_else(|| RpcError::not_found("the session the checkpoint belongs to"))?;
    // That can be one this was forked from, which has shared scratchpads that this has not.
    parent.params.shared_scratch = lock(&s.meta).params.shared_scratch.clone();
    // Nor a looser mode than this one has now.
    let now = lock(&s.meta).mode;
    if parent.mode.strictness() < now.strictness() {
        parent.mode = now;
    }
    if crate::external_agents::name_in(&parent.model).is_some() {
        // Its memory of what it did cannot be taken back, so only the files are.
        return Ok(SessionRewindResult { files, session: s.info(), changes, left_out, undo });
    }
    let events = rt.events(&owner).map_err(|e| RpcError::internal(e.to_string()))?;
    let info = fork_from(rt, client, &parent, &events, seq, false).await?;
    if let Some(fork) = rt.live(&info.session_id) {
        fork.emit(restored, EventMeta::default());
    }
    Ok(SessionRewindResult { files, session: info, changes, left_out, undo })
}

fn session_list(rt: &Arc<Runtime>, client: &ClientCtx, p: SessionListParams) -> SessionListResult {
    let sessions = rt
        .all_meta()
        .into_iter()
        .filter(|m| client.may_see(&m.owner, &m.session_id))
        .filter(|m| p.workspace.as_ref().is_none_or(|w| {
            let want = crate::paths::normalize(std::path::Path::new(w)).display().to_string();
            m.workspace == want || m.workspace == *w
        }))
        .filter(|m| p.agent.as_ref().is_none_or(|a| m.agent.as_deref() == Some(a.as_str())))
        .filter(|m| p.since.as_ref().is_none_or(|t| m.created_at >= *t))
        .filter(|m| p.until.as_ref().is_none_or(|t| m.created_at < *t))
        .map(|m| match rt.live(&m.session_id) {
            Some(s) => s.info(),
            None => m.info(if m.closed { SessionState::Closed } else { SessionState::Idle }, m.last_seq),
        })
        .collect();
    SessionListResult { sessions }
}

pub(crate) async fn session_close(rt: &Arc<Runtime>, client: &ClientCtx, id: &SessionId) -> Result<(), RpcError> {
    check_visible(rt, client, id)?;
    let by_lead = crate::subagent::is_lead(client);
    // Nobody opens it, or charges it to one that opens, while its description is changed.
    let held = if rt.live(id).is_none() { Some(rt.open_lock.lock().await) } else { None };
    let Some(s) = rt.live(id) else {
        if let Some(mut m) = rt.meta(id) {
            crate::subagent::write_down(rt, &mut m);
            m.closed = true;
            m.kept_closed |= !by_lead;
            let _ = m.save(&*rt.store);
            crate::subagent::closed(rt, &m);
        }
        return Ok(());
    };
    drop(held);
    // Before anything is waited for: its lead may be closing it at the same time.
    lock(&s.meta).kept_closed |= !by_lead;
    if let Some(t) = lock(&s.turn).as_ref() {
        t.cancel.cancel();
    }
    if let Some(c) = lock(&s.aside).as_ref() {
        c.cancel();
    }
    crate::mcp_pages::stop(rt, &s);
    let moment = crate::hooks::Moment {
        own: Some(OwnHookEvent::SessionEnd {}),
        shared: (!crate::hooks::is_subagent(&s)).then(|| HookEvent::SessionEnd { reason: "other".into() }),
        subject: vec!["other".into()],
        ..Default::default()
    };
    // Before its first turn since it was opened or forked, a session has not started for hooks, so it does not end for them either.
    let copied = lock(&s.meta).copied.unwrap_or(0);
    let new = s.log.read_from(copied + 1).unwrap_or_default();
    if new.iter().rev().take_while(|e| !matches!(e.kind, EventKind::SessionClosed {})).any(|e| matches!(e.kind, EventKind::TurnStarted { .. })) {
        crate::hooks::fire(rt, &s, &EventMeta::default(), &Default::default(), moment).await;
    }
    s.emit(EventKind::SessionClosed {}, EventMeta::default().with_client(Some(client.client_id.clone())));
    lock(&s.meta).closed = true;
    lock(&s.live).state = SessionState::Closed;
    // Once more, for a call that began while the hooks ran. From here on none begins.
    crate::mcp_pages::stop(rt, &s);
    s.save_meta();
    let _ = s.log.sync();
    if let Some(mcp) = &rt.cfg.mcp {
        crate::tasks::stop_at_servers(rt, &s).await;
        mcp.detach(id).await;
    }
    crate::external_agents::close(&s).await;
    crate::external_agents::shut(rt, &s);
    crate::lsp::close(&s).await;
    crate::extras::on_close(rt, id);
    lock(&rt.sessions).remove(id);
    let meta = lock(&s.meta).clone();
    crate::subagent::closed(rt, &meta);
    lock(&s.copy).take();
    Ok(())
}

/// Delete a session and the subagent sessions below it, with their scratchpads. Refused while any of
/// them works, here or in another process, and for the session an agent lives in.
pub(crate) async fn session_delete(rt: &Arc<Runtime>, client: &ClientCtx, id: &SessionId) -> Result<(), RpcError> {
    check_visible(rt, client, id)?;
    if let Some(agent) = crate::agents::name_of_session(rt, id) {
        return Err(RpcError::conflict(format!("this session belongs to the agent {agent}; delete the agent first")));
    }
    let found = with_subagents(&rt.all_meta(), id);
    for s in found.iter().filter_map(|i| rt.live(i)) {
        if s.at_work().await {
            return Err(RpcError::conflict("the session is working; stop it first"));
        }
    }
    // Another process may have one of them open. Asked before anything goes, and not only when its turn comes.
    {
        let _g = rt.open_lock.lock().await;
        for i in found.iter().filter(|i| rt.live(i).is_none() && rt.meta(i).is_some()) {
            if matches!(rt.store.open_log(i), Ok(None)) {
                return Err(RpcError::conflict("the session, or a subagent of it, is in use, perhaps by another Stewpot process; try again when it is not"));
            }
        }
    }
    // Subagents first, so that an interrupted delete can be asked for again.
    for i in found.iter().rev() {
        let Some(meta) = rt.meta(i) else { continue };
        if rt.live(i).is_some() {
            session_close(rt, client, i).await?;
        }
        // Nobody opens it again meanwhile.
        let _g = rt.open_lock.lock().await;
        let gone = !rt.live(i).is_some_and(|s| lock(&s.turn).is_some())
            && rt.store.delete_session(i).map_err(|e| RpcError::internal(format!("could not delete the session: {e}")))?;
        if !gone {
            return Err(RpcError::conflict("the session is in use, perhaps by another Stewpot process; try again when it is not"));
        }
        drop(_g);
        clear_after(rt, meta).await;
    }
    tracing::info!(session = %id, client = %client.client_id, "deleted a session");
    Ok(())
}

/// A session and all subagents below it, each after the one that started it.
pub(crate) fn with_subagents(all: &[SessionMeta], id: &SessionId) -> Vec<SessionId> {
    let mut found = vec![id.clone()];
    let mut at = 0;
    while let Some(parent) = found.get(at).cloned() {
        let below = |m: &&SessionMeta| m.parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent && p.session_id == parent);
        found.extend(all.iter().filter(below).map(|m| m.session_id.clone()).filter(|c| !found.contains(c)).collect::<Vec<_>>());
        at += 1;
    }
    found
}

/// Remove the folders of a session that is deleted.
pub(crate) async fn clear_after(rt: &Arc<Runtime>, meta: SessionMeta) {
    // Only a folder made for this session: older records may name any path.
    let scratch = rt.scratch_of(&meta);
    if scratch == rt.cfg.scratch_dir.join(&meta.session_id.0) {
        let _ = std::fs::remove_dir_all(scratch);
    }
    // The last one that had a shared one takes it along. What is only in memory cannot know of others.
    {
        // Nobody opens one with it meanwhile.
        let _g = rt.open_lock.lock().await;
        for (_, at) in rt.shared_of(&meta) {
            if meta.replay.is_some() || rt.store.name() != "memory" && rt.shared_by_none(&at) {
                let _ = std::fs::remove_dir_all(at);
            }
        }
    }
    if let Some(place) = meta.copy {
        crate::copies::left(rt, place).await;
    }
}

fn remembered(e: crate::interfaces::MemoryEntry) -> MemoryItem {
    MemoryItem { id: e.id, scope: e.scope, text: e.text, origin: e.origin, created_at: e.created_at, expires_at: e.expires_at }
}

pub(crate) async fn memory_list(rt: &Arc<Runtime>, owner: &str, r: MemoryListParams) -> Result<MemoryListResult, RpcError> {
    let store = crate::plugins::store_for(rt, owner, std::path::Path::new(&r.workspace), r.agent.as_deref()).map_err(RpcError::internal)?;
    let failed = |e: anyhow::Error| RpcError::internal(e.to_string());
    let mut found = vec![];
    match &r.query {
        Some(q) => found = store.search(q, 200).await.map_err(failed)?,
        None => {
            for scope in ["user", "project"].into_iter().chain(r.agent.as_ref().map(|_| "agent")) {
                found.extend(store.list(scope).await.map_err(failed)?);
            }
        }
    }
    Ok(MemoryListResult { entries: found.into_iter().map(remembered).collect(), plugin: store.kept_by().map(|k| k.0), note: r.query.and_then(|_| store.note()) })
}

/// `origin`: who says it.
pub(crate) async fn memory_add(rt: &Arc<Runtime>, owner: &str, r: MemoryAddParams, origin: &str) -> Result<MemoryItem, RpcError> {
    let store = crate::plugins::store_for(rt, owner, std::path::Path::new(&r.workspace), r.agent.as_deref()).map_err(RpcError::internal)?;
    let scope = r.scope.unwrap_or_else(|| "project".into());
    if scope == "session" {
        return Err(RpcError::invalid_params("only an agent saves what belongs to its session"));
    }
    let text = crate::memory::scrub_secrets(&r.text, &rt.cfg.secrets.known_values()).0;
    let expires_at = crate::memory::lasts(r.days).map_err(RpcError::invalid_params)?;
    let e = crate::interfaces::MemoryEntry { id: new_id("mem"), scope, text, origin: origin.into(), created_at: now(), expires_at };
    crate::memory::add(store.as_ref(), e).await.map(|e| remembered(e.0)).map_err(|e| RpcError::invalid_params(e.to_string()))
}

async fn turn_send(rt: &Arc<Runtime>, client: &ClientCtx, p: TurnSendParams) -> Result<TurnSendResult, RpcError> {
    start_turn(rt, client, p, None).await
}

async fn command_list(rt: &Arc<Runtime>, client: &ClientCtx, p: CommandListParams) -> Result<CommandListResult, RpcError> {
    check_visible(rt, client, &p.session_id)?;
    let s = live_session(rt, client, &p.session_id).await?;
    Ok(CommandListResult { commands: s.cfg.commands.iter().map(|c| c.info.clone()).collect() })
}

/// Start a turn. An `event` is put before it, so that this turn and no other reads it.
pub(crate) async fn start_turn(rt: &Arc<Runtime>, client: &ClientCtx, mut p: TurnSendParams, event: Option<crate::extras::Event>) -> Result<TurnSendResult, RpcError> {
    if rt.stopping.is_cancelled() {
        return Err(RpcError::new(ErrorCode::Unavailable, "the server is stopping; try again when it is back"));
    }
    let meta = check_visible(rt, client, &p.session_id)?;
    if crate::agents::held(rt, &meta) {
        return Err(RpcError::conflict("this agent is paused; resume it first"));
    }
    let s = live_session(rt, client, &p.session_id).await?;
    crate::subagent::may_start(rt, &s).map_err(RpcError::conflict)?;
    let command = match &p.command {
        Some(name) => Some(s.cfg.commands.iter().find(|c| c.info.name == *name).cloned().ok_or_else(|| RpcError::not_found("this session has no such command"))?),
        None => None,
    };
    let mut written = None;
    if let Some((c, key, plugin)) = command.as_ref().and_then(|c| Some((c, c.served.as_ref()?, c.info.plugin.as_ref()?))) {
        // Nobody is asked for a turn that is not going to start. Both are looked at again below.
        if let Some(turn) = p.idempotency_key.as_ref().and_then(|k| lock(&s.idempotency).get(k).cloned()) {
            return Ok(TurnSendResult { turn_id: turn });
        }
        if s.at_work().await {
            return Err(RpcError::conflict("a turn is already running; use turn/steer or turn/interrupt"));
        }
        let input = serde_json::json!({"text": p.text.trim()});
        let got = crate::programs::ask(rt, &s, plugin, stewpot_protocol::ProgramPart::Command, key, input, crate::commands::WAIT).await;
        let text = got.and_then(|v| crate::commands::written(&v)).map_err(|e| RpcError::new(ErrorCode::Unavailable, format!("/{}: {e}", c.info.name)))?;
        written = Some(s.mask.at(stewpot_protocol::MaskPlace::Stored).text(&text).into_owned());
    }
    let said = command.as_ref().map(|c| c.text(p.text.trim(), written));
    if let Some(c) = &command {
        p.text = c.message(p.text.trim());
    }
    if p.idempotency_key.as_ref().is_some_and(|k| k.len() > crate::repeat::MAX_KEY) {
        return Err(RpcError::invalid_params("the idempotency key is too long"));
    }
    taken(&s, &p.text)?;
    if !p.attachments.is_empty() {
        // Nothing is kept of what is not going to run. Both are looked at again below.
        if let Some(turn) = p.idempotency_key.as_ref().and_then(|k| lock(&s.idempotency).get(k).cloned()) {
            return Ok(TurnSendResult { turn_id: turn });
        }
        if s.at_work().await {
            return Err(RpcError::conflict("a turn is already running; use turn/steer or turn/interrupt"));
        }
    }
    let files = crate::attachments::admit(rt, &s, p.attachments).await?;
    let turn_id = new_id("turn");
    let cancel = tokio_util::sync::CancellationToken::new();
    // Whether one still runs is looked at again below.
    s.at_work().await;
    {
        let mut t = lock(&s.turn);
        // Looked up and stored under the turn lock, so of two equal requests only one starts a turn.
        if let Some(turn) = p.idempotency_key.as_ref().and_then(|k| lock(&s.idempotency).get(k).cloned()) {
            return Ok(TurnSendResult { turn_id: turn });
        }
        if t.is_some() {
            return Err(RpcError::conflict("a turn is already running; use turn/steer or turn/interrupt"));
        }
        if lock(&s.meta).closed {
            return Err(RpcError::conflict("the session is closed; resume it first"));
        }
        *t = Some(TurnHandle::new(turn_id.clone(), cancel.clone()));
        if let Some(key) = &p.idempotency_key {
            lock(&s.idempotency).insert(key.clone(), turn_id.clone());
        }
        if let Some(e) = &event {
            crate::extras::deliver_event(rt, &s, e);
        }
        if let (Some(c), Some((text, whose))) = (&command, said) {
            c.mark(&s);
            s.queue_event(text, whose);
        }
    }
    tokio::spawn(run_turn(rt.clone(), s, turn_id.clone(), p.text, p.output_schema, TurnOrigin::client(client, p.idempotency_key, files), cancel));
    Ok(TurnSendResult { turn_id })
}

/// Each copies every event of its session.
const MAX_SUBSCRIPTIONS: usize = 1000;

async fn events_subscribe(rt: &Arc<Runtime>, client: &ClientCtx, p: EventsSubscribeParams) -> Result<EventsSubscribeResult, RpcError> {
    check_visible(rt, client, &p.session_id)?;
    if rt.subs_of(&client.client_id) >= MAX_SUBSCRIPTIONS {
        return Err(RpcError::new(ErrorCode::RateLimited, format!("this connection has {MAX_SUBSCRIPTIONS} subscriptions; end some first")));
    }
    let s = live_session(rt, client, &p.session_id).await?;
    let sub = new_id("sub");
    // Subscribe first, then replay, so nothing falls in the gap (PROTO-7).
    let mut rx = s.log.subscribe();
    let history = s.log.read_from(p.from_seq).map_err(|e| RpcError::internal(e.to_string()))?;
    let tx = client.outbound.clone();
    let sub2 = sub.clone();
    let places = crate::places::Places::of(rt, client, Some(&s.id), None);
    let shown = move |e: &stewpot_protocol::Event| match &places {
        Some(p) => Notification::event(&sub2, &p.event(e)),
        None => Notification::event(&sub2, e),
    };
    // Hold only the receiver and the store, never the session: a subscription must not keep a
    // closed session (and its writer lock) alive. The receiver ends when the session drops.
    let (store, id) = (rt.store.clone(), s.id.clone());
    drop(s);
    let task = tokio::spawn(async move {
        let mut last = p.from_seq.saturating_sub(1);
        for e in history {
            last = e.seq;
            if !Runtime::notify(&tx, shown(&e)) {
                return;
            }
        }
        loop {
            match rx.recv().await {
                Ok(e) => {
                    if !e.ephemeral && e.seq <= last {
                        continue;
                    }
                    if !e.ephemeral {
                        last = e.seq;
                    }
                    if !Runtime::notify(&tx, shown(&e)) {
                        return;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    // Fell behind: replay durable events from the log to stay ordered and complete.
                    if let Ok(missed) = crate::eventlog::read_events(&*store, &id) {
                        let from = last;
                        for e in missed.into_iter().filter(|e| e.seq > from) {
                            last = e.seq;
                            if !Runtime::notify(&tx, shown(&e)) {
                                return;
                            }
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    });
    rt.add_sub(&client.client_id, sub.clone(), task);
    Ok(EventsSubscribeResult { subscription: sub })
}

async fn policy_explain(rt: &Arc<Runtime>, client: &ClientCtx, p: PolicyExplainParams) -> Result<PolicyExplainResult, RpcError> {
    let s = live_session(rt, client, &p.session_id).await?;
    let tool = crate::agent::resolve_tool(&s, &p.tool).ok_or_else(|| RpcError::not_found(format!("no tool {}", p.tool)))?;
    let spec = tool.spec();
    validate_input(&spec.input_schema, &p.input).map_err(|e| RpcError::invalid_params(e.to_string()))?;
    let plan = tool.plan(&p.input, &s.env).map_err(|e| RpcError::invalid_params(e.to_string()))?;
    let action = to_action("explain", &spec.name, &plan, &spec.capabilities);
    let caps = s.capabilities(&spec);
    let effect = plan.effect.unwrap_or(spec.capabilities.effect);
    let risk = crate::untrusted::risk(rt, &s, &spec, &action, effect);
    let taken = risk.as_ref().and_then(|_| crate::untrusted::taken(&s, &spec, &action, &p.input));
    let care = crate::untrusted::care(&s, risk.as_deref(), taken.as_ref());
    let pol = lock(&s.live).policy.clone().with_care(care);
    // Not locked while it is asked, as it looks there itself.
    let mut asks: Vec<_> = crate::schedule::verdict(&s, pol.mode(), &spec, &p.input).into_iter().collect();
    if let Some(why) = plan.person.filter(|_| pol.mode() != stewpot_policy::Mode::Dangerous) {
        asks.push(stewpot_policy::HookVerdict { name: spec.name.clone(), outcome: stewpot_policy::HookOutcome::Ask(why) });
    }
    let d = stewpot_policy::decide(&pol, &caps, &action, &asks);
    let (decision, source, rule, reason) = describe(&d, pol.mode().into_protocol());
    Ok(PolicyExplainResult { decision, source, rule, reason, effect })
}

async fn message_send(rt: &Arc<Runtime>, client: &ClientCtx, p: MessageSendParams) -> Result<MessageSendResult, RpcError> {
    let to = check_visible(rt, client, &p.to)?;
    let from = match &p.from {
        Some(f) => {
            check_visible(rt, client, f)?;
            f.0.clone()
        }
        None => format!("client:{}", client.client_id),
    };
    let message_id = p.message_id.unwrap_or_else(|| new_id("msg"));
    // A session's words count as what it has read. Who wrote any other message is not known.
    let untrusted = p.from.as_ref().is_none_or(|f| rt.meta(f).is_none_or(|m| crate::untrusted::was_marked(rt, &m)));
    crate::messaging::post(rt, &to.owner, &to, &message_id, &from, &p.text, 0, untrusted).await.map_err(RpcError::conflict)?;
    Ok(MessageSendResult { message_id })
}
