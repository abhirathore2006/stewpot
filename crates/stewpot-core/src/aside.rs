//! Side questions (SID-13): answered by the session's model from what the session knows, without tools,
//! while the agent may be at work. The question and the answer are in the log and never in the context,
//! so the agent does not see them and nothing it does changes.

use std::sync::Arc;
use std::time::Instant;

use stewpot_protocol::{ContentBlock, ErrorCode, EventKind, GuardMoment, Message, ModelCallPurpose, Provenance, RpcError, SessionAskParams, SessionAskResult};
use tokio_util::sync::CancellationToken;

use crate::agent::{check_budgets, prompt_hooks, CallClock, DEFAULT_MAX_TOKENS};
use crate::context::{assemble, STOPPED};
use crate::engine::ClientCtx;
use crate::eventlog::EventMeta;
use crate::guardrails;
use crate::provider::ModelRequest;
use crate::runtime::Runtime;
use crate::session::{lock, Session};

/// Bytes of a question. It is a question, not a task.
const MAX_QUESTION: usize = 32 * 1024;
/// Cause of what the log has about it.
const CAUSE: &str = "side_question";
/// Said with the question.
const HOW: &str = "This is a side question from the user. Answer it from the conversation above, shortly and directly. You have no \
     tools now: do not call any, and do not say that you will do something. If the answer is not in what you know, say so. \
     The work itself goes on elsewhere, and neither this question nor your answer becomes part of it.";

/// Takes the place back when the question is over, however it ends.
struct Place(Arc<Session>);

impl Drop for Place {
    fn drop(&mut self) {
        lock(&self.0.aside).take();
    }
}

pub(crate) async fn ask(rt: &Arc<Runtime>, client: &ClientCtx, p: SessionAskParams) -> Result<SessionAskResult, RpcError> {
    let meta = crate::dispatch::check_visible(rt, client, &p.session_id)?;
    if p.question.trim().is_empty() {
        return Err(RpcError::invalid_params("there is no question"));
    }
    if p.question.len() > MAX_QUESTION {
        return Err(RpcError::invalid_params(format!("the question is longer than {MAX_QUESTION} bytes")));
    }
    if rt.stopping.is_cancelled() {
        return Err(RpcError::new(ErrorCode::Unavailable, "the server is stopping; try again when it is back"));
    }
    if crate::external_agents::name_in(&meta.model).is_some() {
        return Err(RpcError::conflict("another agent does the work of this session, and it cannot be asked on the side"));
    }
    if crate::agents::held(rt, &meta) {
        return Err(RpcError::conflict("this agent is paused; resume it first"));
    }
    let s = crate::dispatch::live_session(rt, client, &p.session_id).await?;
    crate::dispatch::taken(&s, &p.question)?;
    crate::subagent::may_start(rt, &s).map_err(|e| RpcError::new(ErrorCode::BudgetExceeded, e))?;
    let budgets = lock(&s.meta).params.budgets.clone();
    if let Some((name, ..)) = check_budgets(&s, &budgets, 0, 1, Instant::now()).or_else(|| crate::subagent::over_shared(rt, &s)).or_else(|| crate::agents::over_today(rt, &meta).map(|o| o.0)) {
        return Err(RpcError::new(ErrorCode::BudgetExceeded, format!("the {name} budget was reached")));
    }
    let cancel = rt.stopping.child_token();
    {
        let mut place = lock(&s.aside);
        if place.is_some() {
            return Err(RpcError::conflict("another side question is being answered"));
        }
        *place = Some(cancel.clone());
    }
    let place = Place(s);
    let (rt, meta) = (rt.clone(), EventMeta::default().with_client(Some(client.client_id.clone())).with_cause(Some(CAUSE.into())));
    // By itself, so that it is paid for and written down also when the client leaves.
    let run = tokio::spawn(async move {
        let s = &place.0;
        let question = s.clean(&p.question);
        let (question, said) = answer(&rt, s, &meta, question, &cancel).await;
        lock(&s.meta).asked_at = Some(crate::ids::now());
        s.save_meta();
        crate::subagent::charge(&rt, s);
        let (answer, problem) = match said {
            Ok(a) => (Some(a), None),
            Err(why) => (None, Some(why)),
        };
        s.emit(EventKind::SideQuestionAnswered { question, answer, problem }, meta.with_provenance(Provenance::User)).map(|e| e.kind)
    });
    match run.await {
        Ok(Some(EventKind::SideQuestionAnswered { answer: Some(answer), .. })) => Ok(SessionAskResult { answer }),
        Ok(Some(EventKind::SideQuestionAnswered { problem: Some(why), .. })) => Err(RpcError::new(ErrorCode::Unavailable, why)),
        _ => Err(RpcError::internal("the side question could not be written down")),
    }
}

/// The question as it was asked in the end, and the answer or why there is none.
async fn answer(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, question: String, cancel: &CancellationToken) -> (String, Result<String, String>) {
    let added = match prompt_hooks(rt, s, meta, cancel, (&question, &[]), Provenance::User).await {
        Ok(added) => added,
        Err(why) => return (question, Err(why)),
    };
    let asked = guardrails::message(rt, s, meta, cancel, GuardMoment::Request, question, &[]).await;
    if let Some(why) = asked.refused {
        return (asked.text, Err(why));
    }
    let said = tell(rt, s, meta, &asked.text, &added, cancel).await;
    (asked.text, said)
}

async fn tell(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, question: &str, added: &[String], cancel: &CancellationToken) -> Result<String, String> {
    let model = lock(&s.meta).model.clone();
    let events = s.log.read_from(1).map_err(|e| e.to_string())?;
    let mut ctx = assemble(&events);
    if lock(&s.turn).is_some() {
        // Calls without a result have not been cut off, they are at work.
        let open = ctx.messages.last_mut().into_iter().flat_map(|m| m.content.iter_mut());
        open.for_each(|b| match b {
            ContentBlock::ToolResult { content, is_error, .. } if content == STOPPED => (*content, *is_error) = ("This call has not finished yet.".into(), false),
            _ => {}
        });
    }
    let more: String = added.iter().map(|a| format!("\n\n{a}")).collect();
    ctx.messages.push(Message::user_text(format!("{HOW}{more}\n\n{question}")));
    let Some(chain) = rt.chain_for(&model, &s.cfg.fallback_models) else { return Err(format!("no model provider is configured for {model}")) };
    let chain = chain.with_files(crate::attachments::Files::of(s));
    let mut req = ModelRequest { model: String::new(), system: ctx.system, messages: ctx.messages, tools: vec![], max_tokens: DEFAULT_MAX_TOKENS, temperature: None, thinking_budget: None };
    s.mask.request(&mut req);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let clock = CallClock::start();
    let resp = crate::extras::scoped(rt, s, meta, chain.complete(&req, &tx, cancel)).await;
    let took = clock.at.elapsed();
    clock.report(s, meta, ModelCallPurpose::SideQuestion, chain.asked(), took, None, &resp, cancel.is_cancelled());
    let mut resp = resp.map_err(|e| if cancel.is_cancelled() { "interrupted".to_string() } else { format!("the model call failed: {}", e.message) })?;
    crate::agents::charge(rt, &lock(&s.meta).clone(), &resp.usage, crate::agents::unpriced(&resp.usage));
    let total = {
        let mut live = lock(&s.live);
        live.usage.add(&resp.usage);
        live.usage
    };
    s.emit(EventKind::UsageUpdated { call: resp.usage, total, cache_broken: false, model_call: Some(clock.info(ModelCallPurpose::SideQuestion, chain.asked(), took)), subagent: None }, meta.clone());
    // It was offered no tools, so a call means nothing.
    resp.message.content.retain(|b| matches!(b, ContentBlock::Text { .. }));
    if let Some(why) = guardrails::answer(rt, s, meta, cancel, &mut resp.message, false).await {
        return Err(why);
    }
    Some(resp.message.text()).filter(|t| !t.trim().is_empty()).ok_or_else(|| "the model gave no answer".into())
}
