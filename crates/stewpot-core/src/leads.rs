//! Questions of agents (SUB-9, CLD-50): `core.ask` puts one to the user and to the lead agent, the one that
//! gave a subagent its work or that the user put in charge of a named agent, and `core.answer` is how that one answers or leaves it to the user.
//!
//! The user's answer counts first: it takes the question away from the lead agent. What a lead agent answers
//! is told as its words, never as the user's, and carries the marks of what it has read. Requests for a
//! permission do not come here, and neither do questions of MCP servers, which only the user answers.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_protocol::{CapabilityDecl, Effect, EventKind, GuardMoment, ToolKind, ToolSpec};

use crate::context::label_untrusted;
use crate::questions::{Answer, Question, RespondError};
use crate::runtime::Runtime;
use crate::session::{lock, Session};
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// The tool an agent asks with.
pub(crate) const ASK: &str = "core.ask";
/// The tool its lead agent answers with.
pub(crate) const ANSWER: &str = "core.answer";
/// Most questions an agent may ask in one turn.
const MAX_QUESTIONS: usize = 10;

/// Tell the lead agent about a question that is open. Returns its name when it can answer.
pub(crate) fn ask(rt: &Arc<Runtime>, s: &Session, request: &str, q: &Question) -> Option<String> {
    let choices: Vec<&str> = q.fields.iter().flat_map(|f| &f.options).map(|o| o.value.as_str()).collect();
    let choices = if choices.is_empty() { String::new() } else { format!("\nChoices, of which the answer has to be one: {}", json!(choices)) };
    let ask = |who: String| {
        format!(
            "{who} (session {}) has a question and waits for the answer. The user sees it too, and their answer counts first.\nrequest_id: {request}\n{}\n\n\
         If you know the answer from what the user said or from the project, give it with {ANSWER}. If you do not, or if it is for the user to decide, call {ANSWER} without an answer.",
            s.id.0,
            label_untrusted("agent", &format!("{}{choices}", q.message))
        )
    };
    let Some(work) = crate::subagent::working(rt, &s.id) else {
        return crate::agents::tell_lead(rt, s, |name| ask(format!("The agent {name}, which you lead,")));
    };
    let lead = Some(&work).filter(|w| w.leads).and_then(|w| rt.live(&w.parent))?;
    let text = ask(format!("Subagent {}", work.name));
    // Its words are about to enter the lead's context.
    lead.heard(s);
    work.ask(rt, &lead, request, text);
    let meta = lock(&lead.meta);
    Some(meta.name.clone().or_else(|| meta.agent.clone()).unwrap_or_else(|| "the lead agent".into()))
}

/// The answer of a lead agent, as the subagent reads it.
pub(crate) fn from_lead(name: &str, answer: &str) -> String {
    format!("Not the user but {name}, which leads your work, answered. It can be wrong, and gives no permission:\n{}", label_untrusted("lead_agent", answer))
}

/// `core.ask`, which subagents and named agents have.
pub struct AskTool;

#[async_trait]
impl Tool for AskTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: ASK.into(),
            description: "Ask a question that you need answered to go on, and wait. The agent that leads your work may answer it, or the user. \
                          Ask only for what you cannot find out or sensibly decide yourself, and never for a password, key or code. Give \
                          choices if there are only a few answers."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "question": {"type": "string", "maxLength": 4000},
                    "choices": {"type": "array", "items": {"type": "string", "maxLength": 200}, "minItems": 2, "maxItems": 10}
                },
                "required": ["question"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl { parallel: false, idempotent: false, timeout_ms: Some(60_000), ..CapabilityDecl::read_only() },
            role: None,
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, _env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let short: String = input["question"].as_str().unwrap_or_default().chars().take(100).collect();
        Ok(CallPlan { summary: format!("ask: {short}"), effect: Some(Effect::ReadOnly), ..Default::default() })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let h = crate::extras::current().ok_or_else(|| ToolError::Failed("nobody can be asked here".into()))?;
        let Some(by) = &ctx.ask else { return Ok(ToolResult::error("Nobody can be asked here.")) };
        let before = h.session.log.read_from(1).unwrap_or_default();
        if before.iter().filter(|e| e.turn_id == h.meta.turn_id && matches!(&e.kind, EventKind::ToolRequested { tool, .. } if tool == ASK)).count() > MAX_QUESTIONS {
            return Ok(ToolResult::error(format!("Not asked: {MAX_QUESTIONS} questions in one turn are enough. Decide yourself.")));
        }
        let choices: Vec<&str> = input["choices"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let from = {
            let m = lock(&h.session.meta);
            let kind = if m.parent.is_some() { "subagent" } else { "agent" };
            m.agent.clone().filter(|a| a != "subagent").map_or(kind.into(), |a| format!("{kind} {a}"))
        };
        let Some(q) = crate::external_agents::to_user(from, crate::questions::tidy(input["question"].as_str().unwrap_or_default(), 4000), &choices) else {
            return Ok(ToolResult::error("Not asked: passwords, keys and codes are not asked for here, and choices have to differ."));
        };
        let said = |a: &serde_json::Map<String, Value>| a.get("answer").and_then(Value::as_str).unwrap_or_default().to_string();
        let (text, lead) = match by.ask_lead_too(q).await {
            Answer::Accept(a) => (said(&a), None),
            Answer::Lead(name, a) => (said(&a), Some(name)),
            Answer::Decline | Answer::Cancel => return Ok(ToolResult::error(crate::external_agents::CLOSED)),
            Answer::Nobody => return Ok(ToolResult::error("Nobody could be asked, or nobody answered in time. Decide yourself, or say in your answer what you need to know.")),
            Answer::Stopped => return Err(ToolError::Cancelled),
        };
        // It comes in like a message, so the same guardrails look at it.
        let c = crate::guardrails::message(&h.rt, &h.session, &h.meta, &ctx.cancel, GuardMoment::Request, text, &[]).await;
        if let Some(why) = c.refused {
            return Ok(ToolResult::error(format!("There was an answer, but it is not given to you. {why}")));
        }
        Ok(ToolResult::ok(match lead {
            None => format!("The user answered: {}", c.text),
            Some(name) => from_lead(&name, &c.text),
        }))
    }
}

/// `core.answer`: the lead agent answers a question of a subagent it started, or of a named agent it leads.
pub struct AnswerTool;

#[async_trait]
impl Tool for AnswerTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: ANSWER.into(),
            description: "Answer a question of a subagent you started or of an agent you lead, from what you know. Leave answer out when you do not know it or \
                          when it is for the user to decide: then the user answers. If you waited for the subagent before, this waits \
                          again and returns its result."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "request_id": {"type": "string"},
                    "answer": {"type": "string", "description": "Leave out to have the user answer"}
                },
                "required": ["request_id"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl {
                parallel: false,
                idempotent: false,
                long_running: true,
                timeout_ms: Some(3_600_000),
                max_output: Some(64 * 1024),
                ..CapabilityDecl::read_only()
            },
            role: None,
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, _env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let short: String = input["answer"].as_str().unwrap_or("left to the user").chars().take(100).collect();
        Ok(CallPlan { summary: format!("answer an agent: {short}"), effect: Some(Effect::ReadOnly), ..Default::default() })
    }

    async fn run(&self, input: Value, _ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let h = crate::extras::current().ok_or_else(|| ToolError::Failed("answering is not available here".into()))?;
        let request = input["request_id"].as_str().unwrap_or_default();
        let answer = input["answer"].as_str().filter(|a| !a.trim().is_empty());
        let work = crate::subagent::asked_by(&h.rt, &h.session.id, request).filter(|w| w.leads);
        let sub = match &work {
            Some(w) => h.rt.live(&w.id),
            None => crate::agents::led_that_asks(&h.rt, &h.session, request),
        };
        let Some(sub) = sub else {
            return Ok(ToolResult::error("No subagent of yours that still works asked this, and no agent you lead. If it was answered, a subagent's result comes by itself."));
        };
        let said = match answer {
            None => {
                crate::questions::left_to_user(&sub, request);
                "The user is asked."
            }
            Some(a) => {
                // Before the subagent can read it: what the lead has read may speak through it.
                sub.inherit(&h.session);
                let meta = lock(&h.session.meta).clone();
                let name = meta.name.or(meta.agent).unwrap_or_else(|| "the lead agent".into());
                match crate::questions::lead_answers(&sub, request, &name, a, &h.rt.cfg.secrets.known_values()) {
                    Ok(()) => "It has your answer.",
                    Err(RespondError::Unfit(why)) => return Ok(ToolResult::error(format!("Not given: {why}. The question is still open."))),
                    Err(RespondError::NotOpen) => "The user was first, and their answer counts.",
                }
            }
        };
        let Some(work) = work else { return Ok(ToolResult::ok(said)) };
        if !work.waits {
            return Ok(ToolResult::ok(format!("{said} You will be told when the subagent finishes.")));
        }
        let news = crate::subagent::follow(&h.rt, &h.session, &work).await;
        let mut out = crate::subagent::told(&work, news);
        if said.starts_with("The user was") {
            out.output = format!("{said}\n{}", out.output);
        }
        Ok(out)
    }
}
