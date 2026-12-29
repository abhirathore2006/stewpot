//! Code mode (TOOL-13): the model writes a short JavaScript program that calls tools.
//!
//! The script runs in an embedded QuickJS engine with no file, network, process or module
//! access: the language itself and the session's tools are all it has. Every tool call it makes
//! goes through the same path as a direct one (policy, hooks, approvals, checkpoints, events),
//! under the call ID `<script call>.<n>`, so a script can do nothing the model could not do one
//! call at a time.
//!
//! Limits: computing time (waiting for tools does not count), memory, stack, output and the
//! number of tool calls.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rquickjs::{CatchResultExt, Context, Ctx, Function, Object, Promise, Value as JsValue};
use serde_json::{json, Value};
use stewpot_protocol::{CapabilityDecl, Effect, Provenance, ToolKind, ToolSpec};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::provider::wire_name;
use crate::session::lock;
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// The tool's name.
pub(crate) const NAME: &str = "core.code";

const MEMORY: usize = 64 * 1024 * 1024;
const STACK: usize = 512 * 1024;
const COMPUTE: Duration = Duration::from_secs(10);
const MAX_CALLS: u32 = 200;
const MAX_OUTPUT: usize = 256 * 1024;
const NO_OUTPUT: &str = "(The script finished without output. Return or print what you need; a function you define must also be called.)";

/// One tool call from the script, and where to send its result.
struct Request {
    tool: String,
    input: String,
    reply: oneshot::Sender<Result<String, String>>,
}

/// Runs scripts.
pub(crate) struct CodeTool;

#[async_trait]
impl Tool for CodeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: "Run a JavaScript program that calls your other tools. Use it to chain, loop over or filter many \
                          tool calls without reading every result yourself. Call a tool as tools.<name>(input), with the \
                          same name and input as a direct call, for example tools.core__read({path: \"a.txt\"}). It \
                          returns the tool's output as a string, and throws an Error if the call fails or is rejected. \
                          print(...) adds to the output, and so does the value you return. There is no file, network, \
                          module or timer access except through tools; keep files of your own at scratch: paths, for \
                          example tools.core__edit({path: \"scratch:found.json\", new_string: text}). Every call is checked and logged like a direct one."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {"script": {"type": "string", "description": "The body of an async function: use return and await at the top level, with no main() wrapper"}},
                "required": ["script"],
                "additionalProperties": false
            }),
            output_schema: None,
            // The script itself touches nothing. Each call it makes is judged on its own.
            capabilities: CapabilityDecl {
                timeout_ms: Some(30 * 60 * 1000),
                max_output: Some(MAX_OUTPUT as u64),
                ..CapabilityDecl::read_only()
            },
            role: None,
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, _env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let lines = input["script"].as_str().unwrap_or_default().lines().count();
        Ok(CallPlan { summary: format!("run a {lines}-line script"), effect: Some(Effect::ReadOnly), ..Default::default() })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let h = crate::extras::current().ok_or_else(|| ToolError::Failed("code mode is not available here".into()))?;
        let script = input["script"].as_str().unwrap_or_default().to_string();
        let names: Vec<String> = lock(&h.session.live).tools.keys().filter(|n| *n != NAME).map(|n| wire_name(n)).collect();

        // Dropping this future (a timeout) must stop the script as well.
        let cancel = ctx.cancel.child_token();
        let _stop = cancel.clone().drop_guard();
        let (tx, mut rx) = mpsc::unbounded_channel::<Request>();
        let js_cancel = cancel.clone();
        let mut js = tokio::task::spawn_blocking(move || run_script(&script, &names, tx, js_cancel));

        let mut calls = 0;
        let mut provenance = None;
        let (stopped, waiting) = loop {
            let req = tokio::select! {
                Some(r) = rx.recv() => r,
                r = &mut js => {
                    if ctx.cancel.is_cancelled() {
                        return Err(ToolError::Cancelled);
                    }
                    let r = r.map_err(|e| ToolError::Failed(format!("the script engine failed: {e}")))?;
                    return Ok(labelled(r, provenance));
                }
            };
            calls += 1;
            if calls > MAX_CALLS {
                break (format!("Stopped: the script made more than {MAX_CALLS} tool calls."), req.reply);
            }
            let input = serde_json::from_str(&req.input).unwrap_or(Value::Null);
            let id = format!("{}.{calls}", ctx.call_id);
            // A task of its own, so an interrupted call still records how it ended.
            let done = tokio::spawn(crate::agent::inner_call(
                h.rt.clone(),
                h.session.clone(),
                h.meta.clone(),
                id,
                req.tool,
                input,
                cancel.clone(),
            ))
            .await
            .map_err(|e| ToolError::Failed(e.to_string()))?;
            // Whatever the script returns may now carry this output, so it keeps the label (P-8).
            provenance = match done.kind {
                Some(ToolKind::Mcp) => Some(Provenance::McpServer),
                Some(ToolKind::Client) => provenance.or(Some(Provenance::ClientTool)),
                _ => provenance,
            };
            if lock(&h.session.live).rejections_paused() {
                break ("Stopped: three calls in a row were rejected.".to_string(), req.reply);
            }
            let _ = req.reply.send(if done.ok { Ok(done.output) } else { Err(done.output) });
        };
        // The script is blocked on its last call and may try more. Closing both channels fails
        // those calls at once; waiting for the script without that would never end.
        cancel.cancel();
        drop((waiting, rx));
        let _ = js.await;
        Ok(labelled(ToolResult::error(stopped), provenance))
    }
}

fn labelled(mut r: ToolResult, provenance: Option<Provenance>) -> ToolResult {
    r.provenance = provenance;
    r
}

/// Collects output up to the cap.
#[derive(Default)]
struct Output {
    text: String,
    full: bool,
}

impl Output {
    fn line(&mut self, s: &str) {
        if self.full {
            return;
        }
        if self.text.len() + s.len() > MAX_OUTPUT {
            self.full = true;
            self.text.push_str("… further output was dropped\n");
            return;
        }
        self.text.push_str(s);
        self.text.push('\n');
    }
}

/// Run a script to its end on the current thread.
fn run_script(script: &str, tools: &[String], calls: mpsc::UnboundedSender<Request>, cancel: CancellationToken) -> ToolResult {
    let out = Arc::new(Mutex::new(Output::default()));
    let timed_out = Arc::new(AtomicBool::new(false));
    let error = eval(script, tools, calls, cancel, &out, &timed_out).err();
    let mut text = std::mem::take(&mut lock(&out).text);
    match error {
        None if text.is_empty() => ToolResult::ok(NO_OUTPUT),
        None => ToolResult::ok(text),
        Some(e) => {
            let e = if timed_out.load(SeqCst) { format!("Stopped: more than {} s of computing.", COMPUTE.as_secs()) } else { e };
            text.push_str(&e);
            ToolResult::error(text)
        }
    }
}

fn eval(
    script: &str,
    tools: &[String],
    calls: mpsc::UnboundedSender<Request>,
    cancel: CancellationToken,
    out: &Arc<Mutex<Output>>,
    timed_out: &Arc<AtomicBool>,
) -> Result<(), String> {
    let rt = rquickjs::Runtime::new().map_err(|e| e.to_string())?;
    rt.set_memory_limit(MEMORY);
    rt.set_max_stack_size(STACK);
    let start = Instant::now();
    // Milliseconds spent waiting for tools, which do not count as computing.
    let waited = Arc::new(AtomicU64::new(0));
    let (w, t) = (waited.clone(), timed_out.clone());
    rt.set_interrupt_handler(Some(Box::new(move || {
        let busy = start.elapsed().saturating_sub(Duration::from_millis(w.load(SeqCst)));
        if busy > COMPUTE {
            t.store(true, SeqCst);
        }
        busy > COMPUTE || cancel.is_cancelled()
    })));

    let context = Context::full(&rt).map_err(|e| e.to_string())?;
    context.with(|ctx| {
        let run = || -> rquickjs::Result<()> {
            let globals = ctx.globals();
            let o = out.clone();
            globals.set("__print", Function::new(ctx.clone(), move |s: String| lock(&o).line(&s))?)?;
            // Returns [ok, text]; the prelude turns a failure into an Error.
            let call = move |tool: String, input: String| -> (bool, String) {
                let (reply, answer) = oneshot::channel();
                let asked = Instant::now();
                let r = match calls.send(Request { tool, input, reply }) {
                    Ok(()) => answer.blocking_recv().unwrap_or_else(|_| Err("The script was stopped.".into())),
                    Err(_) => Err("The script was stopped.".into()),
                };
                waited.fetch_add(asked.elapsed().as_millis() as u64, SeqCst);
                match r {
                    Ok(s) => (true, s),
                    Err(s) => (false, s),
                }
            };
            let call = Function::new(ctx.clone(), move |tool: String, input: String| {
                let (ok, text) = call(tool, input);
                rquickjs::convert::List((ok, text))
            })?;
            globals.set("__call", call)?;
            let names: Vec<&str> = tools.iter().map(String::as_str).collect();
            globals.set("__names", names)?;
            ctx.eval::<(), _>(PRELUDE)?;

            let tools_object: Object = globals.get("tools")?;
            debug_assert!(tools_object.is_object());
            let promise: Promise = ctx.eval(format!("(async function () {{\"use strict\";\n{script}\n}})()"))?;
            let value: JsValue = promise.finish()?;
            if !value.is_undefined() {
                let show: Function = globals.get("print")?;
                show.call::<_, ()>((value,))?;
            }
            Ok(())
        };
        run().catch(&ctx).map_err(|e| describe(&ctx, e))
    })
}

fn describe(_ctx: &Ctx<'_>, e: rquickjs::CaughtError<'_>) -> String {
    match e {
        rquickjs::CaughtError::Exception(x) => {
            format!("Error: {}\n{}", x.message().unwrap_or_default(), x.stack().unwrap_or_default().trim_end())
        }
        rquickjs::CaughtError::Error(rquickjs::Error::WouldBlock) => "Error: the script waits for something that never happens.".into(),
        other => format!("Error: {other}"),
    }
}

/// Builds `print`, `console` and `tools` from the host functions, then hides those.
const PRELUDE: &str = r#"
(() => {
  const host = globalThis.__print, call = globalThis.__call, names = globalThis.__names;
  delete globalThis.__print; delete globalThis.__call; delete globalThis.__names;
  const show = (v) => {
    if (typeof v === "string") return v;
    if (v instanceof Error) return String(v);
    const s = JSON.stringify(v, null, 2);
    return s === undefined ? String(v) : s;
  };
  const print = (...a) => host(a.map(show).join(" "));
  const tools = Object.create(null);
  for (const n of names) {
    tools[n] = (input = {}) => {
      const [ok, text] = call(n, JSON.stringify(input) ?? "null");
      if (!ok) throw new Error(text);
      return text;
    };
  }
  const fixed = (value) => ({ value, enumerable: true });
  Object.defineProperties(globalThis, {
    print: fixed(print),
    console: fixed(Object.freeze({ log: print, info: print, warn: print, error: print })),
    tools: fixed(new Proxy(Object.freeze(tools), {
      get(t, k) {
        if (typeof k === "string" && !(k in t)) throw new Error(`No tool named ${k}. Available: ${names.join(", ")}`);
        return t[k];
      },
    })),
  });
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// Run a script whose tool calls echo their input; `fail` always fails.
    fn run(script: &str) -> ToolResult {
        let (tx, mut rx) = mpsc::unbounded_channel::<Request>();
        let echo = std::thread::spawn(move || {
            while let Some(r) = rx.blocking_recv() {
                let _ = r.reply.send(if r.tool == "fail" { Err("it failed".into()) } else { Ok(r.input) });
            }
        });
        let r = run_script(script, &["echo".into(), "fail".into()], tx, CancellationToken::new());
        echo.join().unwrap();
        r
    }

    #[test]
    fn scripts_call_tools_and_return_values() {
        let r = run("const xs = [1, 2, 3].map((n) => JSON.parse(tools.echo({n})).n * 2);\nprint('sum', xs.length);\nreturn {xs};");
        assert!(!r.is_error, "{}", r.output);
        assert_eq!(r.output, "sum 3\n{\n  \"xs\": [\n    2,\n    4,\n    6\n  ]\n}\n");
        assert_eq!(run("return await tools.echo({a: 'é'})").output, "{\"a\":\"é\"}\n");
        assert_eq!(run("").output, NO_OUTPUT);
    }

    #[test]
    fn failures_are_errors_the_script_can_catch() {
        assert_eq!(run("try { tools.fail() } catch (e) { return e.message }").output, "it failed\n");
        let r = run("print('before'); tools.fail()");
        assert!(r.is_error && r.output.starts_with("before\n") && r.output.contains("it failed"), "{}", r.output);
        for (script, want) in [
            ("tools.nope()", "No tool named nope"),
            ("let = 3 +", "Error"),
            ("throw new TypeError('bad')", "bad"),
            ("await new Promise(() => {})", "never happens"),
        ] {
            let r = run(script);
            assert!(r.is_error && r.output.contains(want), "{script}: {}", r.output);
        }
    }

    #[test]
    fn nothing_outside_the_language_is_reachable() {
        let r = run(
            "const g = ['require', 'process', 'fetch', 'std', 'os', 'Deno', 'XMLHttpRequest', 'setTimeout', '__call', '__print', '__names'];\n\
             return g.filter((n) => typeof globalThis[n] !== 'undefined').join()",
        );
        assert_eq!(r.output, "\n");
        for m in ["std", "os", "fs", "/etc/passwd", "file:///etc/passwd"] {
            let r = run(&format!("return Object.keys(await import('{m}'))"));
            assert!(r.is_error, "{m}: {}", r.output);
        }
        let r = run("tools.echo = () => 'x'");
        assert!(r.is_error, "{}", r.output);
    }

    #[test]
    fn memory_and_stack_are_limited() {
        for script in [
            "const a = []; for (;;) a.push(new Array(100000).fill(1))",
            "let s = 'x'; for (;;) s += s",
            "return new ArrayBuffer(1e9).byteLength",
            "const f = () => f() + 1; f()",
        ] {
            let r = run(script);
            assert!(r.is_error, "{script}: {}", &r.output[..r.output.len().min(200)]);
        }
        let r = run("for (let i = 0; i < 100000; i++) print('0123456789')");
        assert!(r.output.len() < MAX_OUTPUT + 100 && r.output.contains("dropped"));
    }

    #[test]
    fn endless_scripts_stop() {
        // In parallel, since each uses up the whole allowance.
        let scripts = ["for (;;) {}", "for (;;) { try { for (;;) {} } catch (e) {} }", "return /(a+)+$/.test('a'.repeat(60) + 'b')", "const f = async () => { for (;;) await 0 }; await f()"];
        let runs = scripts.map(|s| std::thread::spawn(move || (s, run(s))));
        let start = Instant::now();
        for r in runs {
            let (s, r) = r.join().unwrap();
            assert!(r.is_error && r.output.contains("computing"), "{s}: {}", r.output);
        }
        assert!(start.elapsed() < COMPUTE * 3);
    }

    #[test]
    fn cancelling_stops_a_script() {
        let cancel = CancellationToken::new();
        let c = cancel.clone();
        let (tx, _rx) = mpsc::unbounded_channel();
        let t = std::thread::spawn(move || run_script("for (;;) {}", &[], tx, c));
        std::thread::sleep(Duration::from_millis(100));
        let start = Instant::now();
        cancel.cancel();
        assert!(t.join().unwrap().is_error);
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
