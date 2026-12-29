//! Hooks of Cursor (XH-11). Their events have other names, their programs get other fields and print another answer, so
//! each is put on the event that Stewpot shares with Claude Code and Codex, and what goes in and out is translated.
//! The format is that of <https://cursor.com/docs/agent/hooks>, read on 29 December 2026.

use serde_json::{json, Map, Value};
use stewpot_policy::HookOutcome;
use stewpot_protocol::{HookEvent, HookInput};

use crate::config::HookDef;
use crate::hooks::{cut, ended, HookExtra, HookRun, Printed, MAX_TEXT};

/// Cursor's events that have a counterpart, and that one.
const EVENTS: [(&str, &str); 14] = [
    ("sessionStart", "SessionStart"),
    ("sessionEnd", "SessionEnd"),
    ("beforeSubmitPrompt", "UserPromptSubmit"),
    ("preToolUse", "PreToolUse"),
    ("beforeShellExecution", "PreToolUse"),
    ("beforeMCPExecution", "PreToolUse"),
    ("postToolUse", "PostToolUse"),
    ("postToolUseFailure", "PostToolUse"),
    ("afterShellExecution", "PostToolUse"),
    ("afterMCPExecution", "PostToolUse"),
    ("afterFileEdit", "PostToolUse"),
    ("subagentStart", "SubagentStart"),
    ("subagentStop", "SubagentStop"),
    ("stop", "Stop"),
];

/// What makes a hook one of Cursor's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CursorHook {
    /// Cursor's name of the event.
    pub event: String,
    /// How often in a turn it may have the agent go on. None: as often as other hooks.
    pub loop_limit: Option<u32>,
}

/// What a moment has for these hooks besides the shared event.
#[derive(Clone, Copy, Default)]
pub(crate) struct Around<'a> {
    /// What the tool gave, as text, and whether it worked.
    pub said: Option<(&'a str, bool)>,
    /// How often a hook had the agent go on in this turn.
    pub again: u32,
}

/// Read a `hooks.json`. What cannot be used goes to `not`, with the reason.
pub(crate) fn parse(file: &Value, not: &mut Vec<(String, String)>) -> Vec<HookDef> {
    let mut out = vec![];
    if file.get("version").is_some_and(|v| v != &json!(1)) {
        not.push(("hooks".into(), "it has a version that Stewpot does not know".into()));
        return out;
    }
    let Some(events) = file.get("hooks").and_then(Value::as_object) else {
        not.push(("hooks".into(), "is not an object".into()));
        return out;
    };
    for (event, hooks) in events {
        let Some(hooks) = hooks.as_array() else {
            not.push((event.clone(), "is not a list of hooks".into()));
            continue;
        };
        for h in hooks {
            let command = h.get("command").and_then(Value::as_str).unwrap_or_default();
            match one(event, command, h) {
                Ok(def) => out.push(def),
                Err(why) => not.push((format!("{event} {}", command.chars().take(80).collect::<String>()), why)),
            }
        }
    }
    out
}

fn one(event: &str, command: &str, h: &Value) -> Result<HookDef, String> {
    let shared = EVENTS.iter().find(|(theirs, _)| *theirs == event).map(|(_, ours)| *ours).ok_or(match event {
        // It would find nothing in a content that is not there, and let everything pass.
        "beforeReadFile" => "it judges the content of a file before it is read, which Stewpot does not give. A preToolUse hook with the matcher Read can judge the path",
        "preCompact" => "Stewpot does not know the numbers it is given",
        _ => "Stewpot has no such event",
    })?;
    match h.get("type").map(Value::as_str) {
        None | Some(Some("command")) if !command.trim().is_empty() => {}
        None | Some(Some("command")) => return Err("it has no command".into()),
        Some(other) => return Err(format!("hooks of type {} are not supported", other.unwrap_or("?"))),
    }
    let matcher = match h.get("matcher") {
        None | Some(Value::Null) => None,
        Some(Value::String(m)) => Some(m.clone()),
        Some(_) => return Err("its matcher is not text".into()),
    };
    let timeout_ms = match h.get("timeout") {
        None | Some(Value::Null) => None,
        Some(t) => Some(t.as_f64().filter(|t| *t > 0.0 && *t < 1e7).map(|t| (t * 1000.0) as u64).ok_or("its timeout is not a number of seconds")?),
    };
    let loop_limit = match h.get("loop_limit") {
        None => Some(5),
        Some(Value::Null) => None,
        Some(n) => Some(n.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or("its loop_limit is not a number")?),
    };
    let extra = HookExtra {
        block_on_failure: h.get("failClosed") == Some(&json!(true)),
        cursor: Some(CursorHook { event: event.into(), loop_limit }),
        ..Default::default()
    };
    Ok(HookDef { name: command.chars().take(80).collect(), event: shared.into(), command: command.into(), matcher, timeout_ms, extra, ..Default::default() })
}

/// A matcher is a regular expression that may match anywhere. One that cannot be read matches everything, so that a
/// mistake does not switch a safety hook off.
fn fits(matcher: Option<&str>, names: &[&str]) -> bool {
    let m = matcher.unwrap_or_default();
    m.is_empty() || m == "*" || regex::Regex::new(m).map_or(true, |r| names.iter().any(|n| r.is_match(n)))
}

/// Server and tool of an MCP call, from its shared name.
fn mcp(tool: &str) -> Option<(&str, &str)> {
    tool.strip_prefix("mcp__")?.split_once("__")
}

/// What the program gets, or nothing when the hook is not for this. `names`: all names of the tool. One that takes the place
/// of the shell has its own first, and hooks for the shell see it.
pub(crate) fn input(hook: &CursorHook, matcher: Option<&str>, given: &HookInput, names: &[String], around: Around) -> Option<Value> {
    let ev = hook.event.as_str();
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let named = |tool: &str| match (tool, mcp(tool)) {
        (_, Some((_, t))) => format!("MCP:{t}"),
        ("Bash", _) => "Shell".into(),
        ("Edit" | "Write", _) => "Write".into(),
        ("Agent", _) => "Task".into(),
        (other, _) => other.to_string(),
    };
    let is = |tool: &str, n: &str| tool == n || names.iter().any(|x| x == n);
    let of_tool = |tool: &str| { let all: Vec<String> = names.iter().map(String::as_str).chain([tool]).map(named).collect(); fits(matcher, &all.iter().map(String::as_str).collect::<Vec<_>>()) };
    // Such a tool may name its input as it likes.
    let command = |v: &Value| v.get("command").and_then(Value::as_str).map_or_else(|| v.to_string(), String::from);
    let mut more = match &given.event {
        HookEvent::PreToolUse { tool_name, tool_input, tool_use_id } => match (ev, mcp(tool_name)) {
            ("preToolUse", _) if of_tool(tool_name) => json!({"tool_name": named(tool_name), "tool_input": tool_input, "tool_use_id": tool_use_id, "cwd": given.cwd}),
            ("beforeShellExecution", _) if is(tool_name, "Bash") && fits(matcher, &[&command(tool_input)]) => json!({"command": command(tool_input), "cwd": given.cwd, "sandbox": true}),
            ("beforeMCPExecution", Some((server, tool))) if fits(matcher, &[tool, server, &named(tool_name)]) => json!({"tool_name": tool, "tool_input": tool_input.to_string(), "mcp_server_name": server}),
            _ => return None,
        },
        HookEvent::PostToolUse { tool_name, tool_input, tool_use_id, duration_ms, .. } => {
            let (said, ok) = around.said?;
            let call = json!({"tool_name": named(tool_name), "tool_input": tool_input, "tool_use_id": tool_use_id, "cwd": given.cwd, "duration": duration_ms});
            match (ev, mcp(tool_name)) {
                ("postToolUse", _) if ok && of_tool(tool_name) => with(call, json!({"tool_output": json!(said).to_string()})),
                ("postToolUseFailure", _) if !ok && of_tool(tool_name) => with(call, json!({"error_message": said, "failure_type": "error", "is_interrupt": false})),
                ("afterShellExecution", _) if is(tool_name, "Bash") && fits(matcher, &[&command(tool_input)]) => json!({"command": command(tool_input), "output": said, "duration": duration_ms, "sandbox": true}),
                ("afterMCPExecution", Some((server, tool))) if fits(matcher, &[tool, server, &named(tool_name)]) => {
                    json!({"tool_name": tool, "tool_input": tool_input.to_string(), "mcp_server_name": server, "result_json": json!({"content": [{"type": "text", "text": said}], "isError": !ok}).to_string(), "duration": duration_ms})
                }
                ("afterFileEdit", _) if ok && (is(tool_name, "Edit") || is(tool_name, "Write")) && fits(matcher, &["Write"]) => {
                    let new = if tool_name == "Write" { "content" } else { "new_string" };
                    json!({"file_path": text(tool_input, "file_path"), "edits": [{"old_string": text(tool_input, "old_string"), "new_string": text(tool_input, new)}]})
                }
                _ => return None,
            }
        }
        HookEvent::UserPromptSubmit { prompt, attachments } if fits(matcher, &["UserPromptSubmit"]) => {
            json!({"prompt": prompt, "attachments": attachments.iter().map(|a| json!({"type": "file", "file_path": a.name})).collect::<Vec<_>>()})
        }
        HookEvent::SessionStart { .. } => json!({"session_id": given.session_id, "is_background_agent": false}),
        HookEvent::SessionEnd { .. } => json!({"session_id": given.session_id, "reason": "user_close", "is_background_agent": false}),
        HookEvent::SubagentStart {} if fits(matcher, &[given.agent_type.as_deref().unwrap_or_default()]) => {
            json!({"subagent_id": given.agent_id, "subagent_type": given.agent_type, "parent_conversation_id": given.session_id, "subagent_model": given.model})
        }
        HookEvent::SubagentStop { last_assistant_message, .. } if go_on(hook, around) && fits(matcher, &[given.agent_type.as_deref().unwrap_or_default()]) => {
            json!({"subagent_type": given.agent_type, "status": "completed", "summary": last_assistant_message, "loop_count": around.again, "agent_transcript_path": null})
        }
        HookEvent::Stop { .. } if go_on(hook, around) && fits(matcher, &["Stop"]) => json!({"status": "completed", "loop_count": around.again}),
        _ => return None,
    };
    let common = json!({
        "conversation_id": given.agent_id.as_ref().unwrap_or(&given.session_id), "generation_id": given.turn_id, "model": given.model, "hook_event_name": ev,
        "workspace_roots": [given.cwd], "user_email": null, "transcript_path": null,
    });
    more = with(common, more);
    Some(more)
}

fn go_on(hook: &CursorHook, around: Around) -> bool {
    hook.loop_limit.is_none_or(|n| around.again < n)
}

fn with(mut base: Value, more: Value) -> Value {
    if let (Some(b), Value::Object(m)) = (base.as_object_mut(), more) {
        b.extend(m);
    }
    base
}

/// Read the answer.
pub(crate) fn result(hook: &CursorHook, p: &Printed) -> HookRun {
    let ev = hook.event.as_str();
    let decides = matches!(ev, "preToolUse" | "beforeShellExecution" | "beforeMCPExecution" | "subagentStart" | "beforeSubmitPrompt");
    let stdout = p.stdout.trim();
    let said = serde_json::from_str::<Map<String, Value>>(stdout);
    let text = |k: &str| said.as_ref().ok().and_then(|v| v.get(k)).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).map(|s| cut(s, MAX_TEXT));
    let user = text("user_message");
    let why = || text("agent_message").or_else(|| user.clone());
    // A subagent that may not start has no call left to refuse: its turn ends.
    let refuse = |why: String| match ev {
        "subagentStart" => HookRun { stop: Some(why), ..HookRun::new(HookOutcome::Continue) },
        _ => HookRun::new(HookOutcome::Reject(why)),
    };
    match p.status {
        Some(0) => {}
        Some(2) if decides => {
            let stderr = p.stderr.trim();
            return HookRun { message: user.clone(), ..refuse(why().or_else(|| (!stderr.is_empty()).then(|| cut(stderr, MAX_TEXT))).unwrap_or_else(|| "blocked by the hook".into())) };
        }
        s => return HookRun::failed(ended(s, &p.stderr)),
    }
    let run = HookRun::new(HookOutcome::Continue);
    if stdout.is_empty() || matches!(ev, "sessionEnd" | "afterShellExecution" | "afterMCPExecution" | "afterFileEdit") {
        return run;
    }
    let Ok(v) = &said else { return HookRun::failed("its output is not one JSON object") };
    let given = |k: &str| v.get(k).filter(|x| !x.is_null());
    let mut run = HookRun { message: user.clone(), ..run };
    match ev {
        "beforeSubmitPrompt" => match given("continue") {
            None | Some(Value::Bool(true)) => {}
            Some(Value::Bool(false)) => run.verdict = HookOutcome::Reject(why().unwrap_or_else(|| "blocked by the hook".into())),
            Some(_) => return HookRun::failed("continue is not true or false"),
        },
        "stop" | "subagentStop" => {
            if let Some(next) = text("followup_message") {
                run.verdict = HookOutcome::Reject(next);
            }
        }
        "sessionStart" | "postToolUse" | "postToolUseFailure" => {
            run.add_context = text("additional_context");
            if given("updated_mcp_tool_output").is_some() {
                return HookRun::failed("updated_mcp_tool_output is not supported: the agent got the tool's own output");
            }
            if given("env").and_then(Value::as_object).is_some_and(|e| !e.is_empty()) {
                run.message = Some("env is not supported: the hooks after it do not get these variables".into());
            }
        }
        _ => {
            match given("permission").map(Value::as_str) {
                None | Some(Some("allow")) => {}
                Some(Some("deny")) => run = HookRun { message: run.message, ..refuse(why().unwrap_or_else(|| "denied by the hook".into())) },
                Some(Some("ask")) if ev == "subagentStart" => run = refuse(why().unwrap_or_else(|| "denied by the hook".into())),
                Some(Some("ask")) => run.verdict = HookOutcome::Ask(why().unwrap_or_default()),
                Some(other) => return HookRun::failed(format!("unknown permission {:?}", other.unwrap_or("?"))),
            }
            match given("updated_input").filter(|_| ev == "preToolUse") {
                None => {}
                Some(i @ Value::Object(_)) => run.updated_input = Some(i.clone()),
                Some(_) => return HookRun::failed("updated_input is not an object"),
            }
        }
    }
    run
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printed(status: i32, stdout: &str, stderr: &str) -> Printed {
        Printed { status: Some(status), stdout: stdout.into(), stderr: stderr.into(), both: String::new() }
    }

    fn hook(event: &str) -> CursorHook {
        CursorHook { event: event.into(), loop_limit: Some(5) }
    }

    #[test]
    fn what_cannot_be_translated_is_reported() {
        let mut not = vec![];
        let v = json!({"version": 1, "hooks": {
            "beforeShellExecution": [{"command": "./a.sh", "matcher": "curl|wget", "timeout": 1.5, "failClosed": true}, {"type": "prompt", "prompt": "ok?"}, {"command": " "}],
            "stop": [{"command": "s", "loop_limit": null}, {"command": "t", "timeout": "soon"}],
            "beforeReadFile": [{"command": "r"}], "afterAgentThought": [{"command": "x"}], "sessionEnd": "broken",
        }});
        let defs = parse(&v, &mut not);
        assert_eq!(defs.iter().map(|d| (d.command.as_str(), d.event.as_str())).collect::<Vec<_>>(), [("./a.sh", "PreToolUse"), ("s", "Stop")]);
        assert!(defs[0].extra.block_on_failure && defs[0].timeout_ms == Some(1500) && defs[0].matcher.is_some());
        assert_eq!(defs[1].extra.cursor.as_ref().unwrap().loop_limit, None);
        assert_eq!(not.len(), 6, "{not:?}");
        assert!(not.iter().any(|(n, why)| n == "beforeReadFile r" && why.contains("content")) && not.iter().any(|(n, why)| n == "afterAgentThought x" && why.contains("no such event")));
        let mut not = vec![];
        assert!(parse(&json!({"version": 2, "hooks": {}}), &mut not).is_empty() && not.len() == 1);
    }

    /// Also when the tool has other names for itself and its input.
    #[test]
    fn a_tool_in_place_of_the_shell_does_not_pass_by() {
        let event = HookEvent::PreToolUse { tool_name: "fish.run".into(), tool_input: json!({"line": "curl a.test"}), tool_use_id: "t".into() };
        let given: HookInput = serde_json::from_value(with(json!({"session_id": "s", "scratchpad_dir": "/p", "cwd": "/w", "turn_id": null, "model": "m", "permission_mode": "default", "transcript_path": null}), json!(event))).unwrap();
        let names = ["fish.run".to_string(), "Bash".into()];
        for (event, matcher) in [("beforeShellExecution", "curl"), ("preToolUse", "^Shell$"), ("preToolUse", "fish")] {
            assert!(input(&hook(event), Some(matcher), &given, &names, Around::default()).is_some(), "{event} {matcher}");
        }
        assert!(input(&hook("beforeShellExecution"), Some("wget"), &given, &names, Around::default()).is_none());
        assert!(input(&hook("beforeShellExecution"), None, &given, &names[..1], Around::default()).is_none());
    }

    #[test]
    fn answers_are_read_as_cursor_means_them() {
        let run = |event: &str, status, out: &str, err: &str| result(&hook(event), &printed(status, out, err));
        let reject = |w: &str| HookOutcome::Reject(w.into());
        for (event, status, out, err, wanted) in [
            ("preToolUse", 0, "", "", HookOutcome::Continue),
            ("preToolUse", 0, r#"{"permission":"allow"}"#, "", HookOutcome::Continue),
            ("preToolUse", 0, r#"{"permission":"deny","user_message":"u","agent_message":"a"}"#, "", reject("a")),
            ("beforeShellExecution", 0, r#"{"permission":"ask","user_message":"u"}"#, "", HookOutcome::Ask("u".into())),
            ("beforeMCPExecution", 2, "", "no\n", reject("no")),
            ("beforeShellExecution", 2, r#"{"agent_message":"a"}"#, "no", reject("a")),
            ("beforeShellExecution", 1, "", "x", HookOutcome::Failed),
            ("beforeShellExecution", 0, "not json", "", HookOutcome::Failed),
            ("beforeShellExecution", 0, r#"{"permission":"maybe"}"#, "", HookOutcome::Failed),
            ("beforeSubmitPrompt", 0, r#"{"continue":false,"user_message":"u"}"#, "", reject("u")),
            ("beforeSubmitPrompt", 0, r#"{"continue":true}"#, "", HookOutcome::Continue),
            ("stop", 0, r#"{"followup_message":"go"}"#, "", reject("go")),
            ("stop", 2, "", "x", HookOutcome::Failed),
            ("afterFileEdit", 0, "formatted", "", HookOutcome::Continue),
            ("postToolUse", 0, r#"{"updated_mcp_tool_output":{}}"#, "", HookOutcome::Failed),
        ] {
            assert_eq!(run(event, status, out, err).verdict, wanted, "{event} {status} {out}");
        }
        assert_eq!(run("postToolUse", 0, r#"{"additional_context":"c"}"#, "").add_context.as_deref(), Some("c"));
        assert_eq!(run("preToolUse", 0, r#"{"updated_input":{"command":"ls"}}"#, "").updated_input, Some(json!({"command": "ls"})));
        assert_eq!(run("beforeShellExecution", 0, r#"{"updated_input":{"command":"ls"}}"#, "").updated_input, None);
        for denied in [run("subagentStart", 0, r#"{"permission":"deny","user_message":"u"}"#, ""), run("subagentStart", 0, r#"{"permission":"ask","user_message":"u"}"#, ""), run("subagentStart", 2, "", "u")] {
            assert_eq!((denied.stop.as_deref(), denied.verdict), (Some("u"), HookOutcome::Continue));
        }
        assert!(run("sessionStart", 0, r#"{"env":{"A":"b"}}"#, "").message.unwrap().contains("env"));
    }

    fn given(event: HookEvent) -> HookInput {
        HookInput {
            session_id: stewpot_protocol::SessionId("s".into()), transcript_path: None, cwd: "/w".into(), permission_mode: stewpot_protocol::HookPermissionMode::Default, model: "m".into(),
            scratchpad_dir: "/x".into(), turn_id: Some("t".into()), agent_id: None, agent_type: None, event,
        }
    }

    #[test]
    fn a_hook_gets_the_calls_it_is_for_in_cursors_words() {
        let pre = |tool: &str, input: Value| given(HookEvent::PreToolUse { tool_name: tool.into(), tool_input: input, tool_use_id: "u".into() });
        let shell = pre("Bash", json!({"command": "curl x"}));
        let server = pre("mcp__notes__add", json!({"a": 1}));
        let get = |event: &str, m: Option<&str>, g: &HookInput| input(&hook(event), m, g, &[], Around::default());
        let v = get("beforeShellExecution", Some("curl|wget"), &shell).unwrap();
        assert_eq!((&v["command"], &v["hook_event_name"], &v["conversation_id"], &v["workspace_roots"]), (&json!("curl x"), &json!("beforeShellExecution"), &json!("s"), &json!(["/w"])));
        assert!(get("beforeShellExecution", Some("^wget"), &shell).is_none() && get("beforeShellExecution", None, &server).is_none() && get("beforeMCPExecution", None, &shell).is_none());
        assert!(get("beforeShellExecution", Some("("), &shell).is_some(), "a broken matcher does not switch the hook off");
        assert_eq!(get("preToolUse", Some("Shell|Read"), &shell).unwrap()["tool_name"], "Shell");
        assert_eq!(get("preToolUse", Some("^MCP:"), &server).unwrap()["tool_name"], "MCP:add");
        assert!(get("preToolUse", Some("Bash"), &shell).is_none());
        let v = get("beforeMCPExecution", Some("^notes$"), &server).unwrap();
        assert_eq!((&v["mcp_server_name"], &v["tool_name"], &v["tool_input"]), (&json!("notes"), &json!("add"), &json!("{\"a\":1}")));

        let post = |tool: &str, input: Value| given(HookEvent::PostToolUse { tool_name: tool.into(), tool_input: input, tool_use_id: "u".into(), tool_response: Value::Null, duration_ms: 7 });
        let after = |event: &str, g: &HookInput, ok| input(&hook(event), None, g, &[], Around { said: Some(("out", ok)), again: 0 });
        let edit = post("Edit", json!({"file_path": "/w/a", "old_string": "o", "new_string": "n"}));
        assert_eq!(after("afterFileEdit", &edit, true).unwrap()["edits"], json!([{"old_string": "o", "new_string": "n"}]));
        assert_eq!(after("afterFileEdit", &post("Write", json!({"file_path": "/w/a", "content": "n"})), true).unwrap()["edits"], json!([{"old_string": "", "new_string": "n"}]));
        assert!(after("afterFileEdit", &edit, false).is_none() && after("postToolUse", &edit, false).is_none() && after("postToolUseFailure", &edit, true).is_none());
        assert_eq!(after("postToolUseFailure", &edit, false).unwrap()["error_message"], "out");
        assert_eq!(after("postToolUse", &edit, true).unwrap()["tool_output"], "\"out\"");
        assert_eq!(after("afterShellExecution", &post("Bash", json!({"command": "ls"})), false).unwrap()["output"], "out");

        let stop = given(HookEvent::Stop { stop_hook_active: true, last_assistant_message: "done".into() });
        let at = |again, limit| input(&CursorHook { event: "stop".into(), loop_limit: limit }, None, &stop, &[], Around { said: None, again });
        assert_eq!(at(4, Some(5)).unwrap()["loop_count"], 4);
        assert!(at(5, Some(5)).is_none() && at(5, None).is_some());
    }
}
