//! `stewpot run` and `stewpot resume`: a terminal client over the in-process engine.

use std::collections::{HashMap, VecDeque};
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use clap::Args;
use serde_json::{json, Value};
use stewpot_core::questions::{label, typed};
use stewpot_protocol::{AfterUntrusted, AttachmentInput, AttemptsInfo, ContentBlock, ErrorCode, Event, EventKind, EventNotification, FieldKind, FormField, Mode, Notification, RpcError, ToolOutcome};
use tokio::sync::mpsc;

use crate::attach::{Message, Reader};
use crate::remote::LINK;
use crate::setup::{Backend, Patience};
use crate::tui::form::{host_of, in_words, option_name, Reply, NO_SECRETS};
use crate::look::{self, Look};
use crate::tui::{self, clean, fit, reveal, text::Theme};
use crate::Common;

/// The last lines of what a command printed.
pub fn ending(output: &str) -> Vec<String> {
    let lines: Vec<&str> = output.lines().collect();
    lines[lines.len().saturating_sub(10)..].iter().map(|l| fit(&clean(l), 200)).collect()
}

/// Parse a mode name.
pub fn parse_mode(s: &str) -> Result<Mode, String> {
    serde_json::from_value(json!(s)).map_err(|_| format!("unknown mode {s}: use plan, manual, auto or dangerous"))
}

/// Options for sending turns.
#[derive(Args, Clone, Debug, Default)]
pub struct TurnOpts {
    /// Print every event as NDJSON on stdout instead of text.
    #[arg(long)]
    pub json: bool,
    /// Answer every approval request with "allow once". The deny list still applies.
    #[arg(long)]
    pub approve_all: bool,
    /// JSON Schema file the final answer must match; the result is printed as JSON.
    #[arg(long, value_name = "SCHEMA.json")]
    pub output_schema: Option<PathBuf>,
    /// Print plain lines instead of the full interface, for screen readers and simple terminals.
    #[arg(long)]
    pub plain: bool,
    /// Send a picture or a PDF along: PNG, JPEG, GIF, WebP or PDF. May be repeated.
    #[arg(long = "file", short = 'f', visible_alias = "image", visible_short_alias = 'i', value_name = "PATH")]
    pub files: Vec<PathBuf>,
    /// Start this command, a prompt kept in a file, with the text after it: --command release "1.4".
    #[arg(long, value_name = "NAME")]
    pub command: Option<String>,
}

impl TurnOpts {
    /// Whether to use the full interface.
    pub fn full(&self) -> bool {
        let term = std::env::var("TERM").unwrap_or_default();
        !self.json && !self.plain && term != "dumb" && (cfg!(windows) || !term.is_empty()) && std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
    }

    fn patience(&self) -> Patience {
        if self.full() { Patience::Watching } else { Patience::Waiting }
    }

    /// Read the files, before anything is started. `folder`: the project, if it is on this computer.
    fn read_files(&self, common: &Common, folder: Option<&str>) -> Result<(Reader, Vec<AttachmentInput>)> {
        let reader = Reader::new(common, folder)?;
        let files = reader.read_all(&self.files)?;
        Ok((reader, files))
    }

    fn schema(&self) -> Result<Option<Value>> {
        self.output_schema.as_ref().map(|f| serde_json::from_str(&std::fs::read_to_string(f)?).context("output schema is not JSON")).transpose()
    }
}

/// `stewpot run`.
#[derive(Args, Debug, Default)]
pub struct RunArgs {
    /// The prompt. Without one, an interactive session starts.
    pub prompt: Vec<String>,
    /// Permission mode: plan, manual, auto or dangerous (default: from config, or manual).
    #[arg(long, short, value_parser = parse_mode)]
    pub mode: Option<Mode>,
    /// Model, as provider/model or a bare model name.
    #[arg(long)]
    pub model: Option<String>,
    /// Have an external agent do the work instead of a model, such as `claude-acp`. See `stewpot external-agents`
    #[arg(long, value_name = "NAME", conflicts_with = "model")]
    pub agent: Option<String>,
    /// Turn a feature flag on, such as `tools.code_mode`. May be repeated
    #[arg(long, value_name = "FLAG")]
    pub enable: Vec<String>,
    /// Turn a feature flag off. May be repeated
    #[arg(long, value_name = "FLAG")]
    pub disable: Vec<String>,
    /// Model for the auto-mode reviewer (default: the session model).
    #[arg(long)]
    pub reviewer_model: Option<String>,
    /// In auto mode, send every call to the reviewer, read-only and pre-allowed ones included.
    #[arg(long)]
    pub review_all: bool,
    /// Your own guidance for the auto-mode reviewer, e.g. "never touch the infra folder".
    #[arg(long, value_name = "TEXT")]
    pub reviewer_guidance: Option<String>,
    /// What happens to risky calls after untrusted content was read: off, review or ask
    /// (default: from config, or review).
    #[arg(long, value_name = "HOW", value_parser = ["off", "review", "ask"])]
    pub after_untrusted: Option<String>,
    /// Use a ready-made set of guardrails in this session (see `stewpot guardrails sets`). May be repeated.
    #[arg(long = "guardrail", value_name = "SET")]
    pub guardrail: Vec<String>,
    /// Hide something in this session, such as `email=hide` (see `stewpot masking`). May be repeated.
    #[arg(long = "mask", value_name = "KIND=ACTION")]
    pub mask: Vec<String>,
    /// Do without one of the project's checks in this session, or without any with `*` (see
    /// `stewpot checks`). May be repeated.
    #[arg(long = "skip-check", value_name = "NAME")]
    pub skip_checks: Vec<String>,
    /// Workspace folder (default: the current directory).
    #[arg(long, short = 'C')]
    pub workspace: Option<PathBuf>,
    /// Work in an own copy of the workspace, which stays as it is until you bring the changes back
    /// with `stewpot copies apply` (default: from config, or no).
    #[arg(long)]
    pub own_copy: bool,
    /// Let it use a scratchpad that sessions share, by name. A new one is made. May be repeated.
    #[arg(long = "shared-scratch", value_name = "NAME")]
    pub shared_scratch: Vec<String>,
    /// A name to resume the session by later.
    #[arg(long)]
    pub name: Option<String>,
    /// Stop after this many tokens.
    #[arg(long)]
    pub max_tokens: Option<u64>,
    /// Let calls run without asking, such as `command:cargo test`, `path:workspace/docs/*` or `host:example.com` (repeatable).
    /// What is denied stays denied, and risky calls after untrusted content was read are asked about all the same.
    #[arg(long, value_name = "RULE")]
    pub allow: Vec<String>,
    /// Never let calls run, written like --allow (repeatable).
    #[arg(long, value_name = "RULE")]
    pub deny: Vec<String>,
    /// Stop after this much spend, in USD.
    #[arg(long)]
    pub max_cost: Option<f64>,
    /// Let its shell commands use this stored credential, without seeing it. May be repeated.
    #[arg(long = "credential", value_name = "NAME")]
    pub credentials: Vec<String>,
    /// Accept running auto or dangerous mode without a sandbox.
    #[arg(long)]
    pub acknowledge_no_sandbox: bool,
    /// Do not load user or project config.
    #[arg(long)]
    pub no_config: bool,
    /// Use this installed plugin, also with --no-config. Repeat for more.
    #[arg(long = "plugin", value_name = "NAME")]
    pub plugins: Vec<String>,
    /// Leave this plugin out. Repeat for more.
    #[arg(long, value_name = "NAME")]
    pub without_plugin: Vec<String>,
    /// Also import instructions and deny rules from another harness (claude, codex, cursor, agents).
    #[arg(long = "import")]
    pub imports: Vec<String>,
    #[command(flatten)]
    pub opts: TurnOpts,
}

struct Term {
    color: bool,
    /// The colours that were chosen. Without a choice, those that do on a light and a dark background.
    theme: Option<Theme>,
}

impl Term {
    fn new(common: &Common) -> Self {
        let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        let dir = look::folder(common);
        let chosen = Some(Look::load(&dir)).filter(|l| color && *l != Look::default());
        let theme = chosen.map(|l| l.theme(&dir, !matches!(l.theme, look::Chosen::Named(n) if n != look::ThemeName::Auto) && tui::is_light_terminal()));
        if let Some(n) = theme.as_ref().and_then(|t| t.1.as_ref()) {
            eprintln!("{}", clean(n));
        }
        Term { color, theme: theme.map(|t| t.0) }
    }
    fn shade(&self, c: tui::text::Color, usual: &str, s: &str) -> String {
        match self.theme {
            Some(t) => t.paint(&[tui::text::colored(s, c)]),
            None => self.paint(usual, s),
        }
    }
    fn paint(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
    fn dim(&self, s: &str) -> String {
        self.paint("2", s)
    }
    fn ember(&self, s: &str) -> String {
        self.shade(tui::text::Color::Ember, "38;5;208", s)
    }
    fn brand(&self, s: &str) -> String {
        self.shade(tui::text::Color::Brand, "38;5;221", s)
    }
    fn herb(&self, s: &str) -> String {
        self.shade(tui::text::Color::Herb, "38;5;72", s)
    }
    fn red(&self, s: &str) -> String {
        self.shade(tui::text::Color::Red, "31", s)
    }
}

/// Lines from stdin, read on a blocking thread so approvals and prompts share it.
fn stdin_lines() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut line = String::new();
        loop {
            line.clear();
            match stdin.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx.send(line.trim_end_matches(['\n', '\r']).to_string()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    rx
}

/// How long a restarted service has to go on with a turn.
const GOES_ON: Duration = Duration::from_secs(30);

/// Follows a turn to its end. A service that restarts ends the turn and goes on with it in a new one.
pub struct Follow {
    turn: String,
    remote: bool,
    /// When the turn was cut short, and how it ended.
    cut: Option<(Instant, String)>,
}

impl Follow {
    pub fn new(turn: &str, remote: bool) -> Follow {
        Follow { turn: turn.into(), remote, cut: None }
    }

    /// Take in an event of the session. Returns how the turn ended, once it has.
    pub fn event(&mut self, e: &Event) -> Option<String> {
        match &e.kind {
            EventKind::TurnStarted { .. } if self.cut.is_some() && e.cause.as_deref().is_some_and(|c| c.starts_with("restart")) => {
                self.cut = None;
                self.turn = e.turn_id.clone().unwrap_or_default();
            }
            // The service gave the turn up.
            EventKind::Error { .. } if e.turn_id.is_none() => return self.cut.take().map(|(_, r)| r),
            EventKind::TurnFinished { reason, result, .. } if e.turn_id.as_deref() == Some(self.turn.as_str()) => {
                let restart = reason == "shutdown" || reason == "error" && result.as_deref() == Some("The turn was interrupted by a restart.");
                if !(self.remote && restart) {
                    return Some(reason.clone());
                }
                self.cut = Some((Instant::now(), reason.clone()));
            }
            _ => {}
        }
        None
    }

    /// The service is back: it has its time from now on.
    pub fn back(&mut self) {
        if let Some(c) = &mut self.cut {
            c.0 = Instant::now();
        }
    }

    /// How the turn ended, if nothing went on with it. Only right while connected.
    pub fn overdue(&self) -> Option<String> {
        self.cut.as_ref().filter(|c| c.0.elapsed() > GOES_ON).map(|c| c.1.clone())
    }
}

/// The turn that has not ended in a log, and the position it began at.
pub fn open_turn(events: &[Event]) -> Option<(String, u64)> {
    let e = events.iter().rev().find(|e| matches!(e.kind, EventKind::TurnStarted { .. } | EventKind::TurnFinished { .. }))?;
    matches!(e.kind, EventKind::TurnStarted { .. }).then(|| (e.turn_id.clone().unwrap_or_default(), e.seq))
}

struct Client {
    backend: Backend,
    rx: mpsc::UnboundedReceiver<Notification>,
    term: Term,
    input: Option<mpsc::UnboundedReceiver<String>>,
    /// Events that arrived while a question was open.
    held: VecDeque<Notification>,
    /// Tools of the calls that nobody was there to allow.
    nobody: Vec<String>,
    /// What the next message starts.
    command: Option<String>,
    session: String,
}

impl Client {
    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.try_call(method, params).await?.map_err(|e| anyhow!("{}", e.message))
    }

    /// Call a method. The outer error means that the user wants to leave.
    async fn try_call(&mut self, method: &str, params: Value) -> Result<Result<Value, RpcError>> {
        if self.backend.remote().is_none() {
            return Ok(self.backend.call(method, params).await);
        }
        // It may wait for a lost link. Listening for Ctrl-C once turns off its usual effect.
        let backend = self.backend.clone();
        let mut call = std::pin::pin!(backend.call(method, params));
        loop {
            tokio::select! {
                r = &mut call => return Ok(r),
                _ = tokio::signal::ctrl_c() => bail!(self.left()),
                Some(n) = self.rx.recv() => {
                    // Say why it takes long. The call itself says when the link is gone for good.
                    if n.method == LINK && (n.params["state"] == "lost" || n.params["state"] == "back") {
                        self.link(&n, None, &mut true)?;
                    } else {
                        self.held.push_back(n);
                    }
                }
            }
        }
    }

    /// Whether an approval request still needs an answer. Replayed ones may have had theirs.
    async fn still_open(&mut self, request: &str) -> Result<bool> {
        if self.backend.remote().is_none() {
            return Ok(true);
        }
        let r = self.call("approval/list", json!({})).await?;
        Ok(r["approvals"].as_array().into_iter().flatten().any(|a| a["request_id"] == request))
    }

    /// Take in what the link says about itself. Fails when it is gone for good.
    fn link(&self, n: &Notification, follow: Option<&mut Follow>, at_line_start: &mut bool) -> Result<()> {
        let text = clean(n.params["text"].as_str().unwrap_or_default());
        match n.params["state"].as_str() {
            Some("lost" | "back") => {
                if !*at_line_start {
                    eprintln!();
                    *at_line_start = true;
                }
                eprintln!("{}", self.term.dim(&text));
                if let Some(f) = follow {
                    f.back();
                }
                Ok(())
            }
            _ => bail!("{text}"),
        }
    }

    /// What to say on leaving in the middle of something.
    fn left(&self) -> String {
        match self.backend.remote() {
            Some(r) => format!("left. If the turn is still running, it goes on at {0}: stewpot --remote={0} resume {1}", r.name(), self.session),
            None => "interrupted".into(),
        }
    }

    fn input(&mut self) -> &mut mpsc::UnboundedReceiver<String> {
        self.input.get_or_insert_with(stdin_lines)
    }

    /// Send one turn and render it. Returns how it ended.
    async fn turn(&mut self, m: Message, opts: &TurnOpts) -> Result<String> {
        let mut p = json!({"session_id": self.session});
        m.into_params(&mut p);
        if let Some(name) = self.command.take().or_else(|| opts.command.clone()) {
            p["command"] = json!(name);
        }
        if let Some(schema) = opts.schema()? {
            p["output_schema"] = schema;
        }
        let turn = self.call("turn/send", p).await?;
        self.follow(turn["turn_id"].as_str().unwrap_or_default(), opts).await
    }

    /// Render a turn until it ends.
    async fn follow(&mut self, turn: &str, opts: &TurnOpts) -> Result<String> {
        let mut follow = Follow::new(turn, self.backend.remote().is_some());
        let mut at_line_start = true;
        // Answer text printed since the last whole message.
        let mut streamed = String::new();
        let mut followed = crate::sessions::Followed::default();
        let mut interrupted = false;
        loop {
            let held = self.held.pop_front();
            let n = tokio::select! {
                // In this order, or a held event could be dropped for a new one.
                biased;
                n = async { held.unwrap() }, if held.is_some() => n,
                _ = tokio::signal::ctrl_c() => {
                    if interrupted || self.backend.remote().is_some_and(|r| !r.connected()) {
                        bail!(self.left());
                    }
                    interrupted = true;
                    eprintln!("\n{}", self.term.dim("interrupting… (Ctrl-C again to quit)"));
                    let _ = self.call("turn/interrupt", json!({"session_id": self.session})).await;
                    continue;
                }
                n = self.rx.recv() => n.ok_or_else(|| anyhow!("engine stopped"))?,
                _ = tokio::time::sleep(Duration::from_secs(1)), if follow.cut.is_some() => {
                    match follow.overdue().filter(|_| self.backend.remote().is_some_and(|r| r.connected())) {
                        Some(reason) => return Ok(reason),
                        None => continue,
                    }
                }
            };
            if n.method == LINK {
                self.link(&n, Some(&mut follow), &mut at_line_start)?;
                continue;
            }
            let ev: EventNotification = serde_json::from_value(n.params)?;
            if !followed.new_one(&ev) {
                continue;
            }
            let e = ev.event;
            let ours = e.session_id.0 == self.session;
            if opts.json {
                println!("{}", serde_json::to_string(&e)?);
            }
            self.answer(&e, opts.approve_all, &mut followed, &mut at_line_start).await?;
            if !opts.json && ours {
                self.render(&e, &mut at_line_start, &mut streamed);
            }
            if let Some(reason) = if ours { follow.event(&e) } else { None } {
                if let EventKind::TurnFinished { reason, result, structured } = &e.kind {
                    if !opts.json {
                        if !at_line_start {
                            println!();
                        }
                        if let Some(s) = structured {
                            println!("{}", serde_json::to_string_pretty(s)?);
                        } else if reason != "end_turn" {
                            if let Some(r) = result {
                                eprintln!("{}", self.term.ember(&clean(r)));
                            }
                        }
                    }
                }
                // Whoever reads this has seen it. An older service has no such list.
                let _ = self.try_call("inbox/seen", json!({"sessions": [e.session_id]})).await;
                return Ok(reason);
            }
        }
    }

    /// Follow what an event begins, and put to the user what it asks.
    async fn answer(&mut self, e: &Event, approve_all: bool, followed: &mut crate::sessions::Followed, at_line_start: &mut bool) -> Result<()> {
        if let EventKind::SubagentStarted { subagent, .. } = &e.kind {
            // Its approval requests arrive on its own session.
            let r = self.call("events/subscribe", json!({"session_id": subagent, "from_seq": followed.from(&subagent.0)})).await?;
            followed.begun(&subagent.0, &r);
        }
        if let EventKind::ApprovalRequested { request_id, tool, input, reason, lead, .. } = &e.kind {
            let decision = if !self.still_open(request_id).await? {
                None
            } else if approve_all {
                Some(json!({"decision": "allow_once"}))
            } else {
                self.ask(request_id, tool, input, reason, lead.as_deref(), at_line_start).await?
            };
            if let Some(decision) = decision {
                let mut answer = json!({"session_id": e.session_id, "request_id": request_id});
                answer.as_object_mut().zip(decision.as_object()).into_iter().for_each(|(a, d)| a.extend(d.clone()));
                match self.try_call("approval/respond", answer).await? {
                    // Its lead agent, or the owner on another device, answered a moment earlier.
                    Err(e) if e.kind() == ErrorCode::NotFound => {}
                    r => _ = r.map_err(|e| anyhow!("{}", e.message))?,
                }
            }
        }
        if let EventKind::QuestionRequested { .. } = &e.kind {
            self.question(e, at_line_start).await?;
        }
        Ok(())
    }

    /// Follow attempts to their ends, and answer what they ask. Says in a line what each does.
    async fn follow_all(&mut self, all: &AttemptsInfo, approve_all: bool, quiet: bool) -> Result<()> {
        let mut followed = crate::sessions::Followed::default();
        let (mut open, mut names) = (HashMap::new(), HashMap::new());
        for a in all.attempts.iter().filter(|a| a.problem.is_none()) {
            let id = a.session.session_id.0.clone();
            self.call("events/subscribe", json!({"session_id": id, "from_seq": 1})).await?;
            names.insert(id.clone(), format!("[{} {}]", a.nth, fit(&clean(&a.model), 60)));
            open.insert(id, None::<Follow>);
        }
        let remote = self.backend.remote().is_some();
        let mut interrupted = false;
        let mut at_line_start = true;
        while !open.is_empty() {
            let held = self.held.pop_front();
            let n = tokio::select! {
                biased;
                n = async { held.unwrap() }, if held.is_some() => n,
                _ = tokio::signal::ctrl_c() => {
                    if interrupted || self.backend.remote().is_some_and(|r| !r.connected()) {
                        bail!(if remote { format!("left. What still runs goes on there: stewpot attempts show {}", all.attempts_id) } else { "interrupted".into() });
                    }
                    interrupted = true;
                    eprintln!("\n{}", self.term.dim("stopping all of them… (Ctrl-C again to quit)"));
                    for id in open.keys().cloned().collect::<Vec<_>>() {
                        let _ = self.try_call("turn/interrupt", json!({"session_id": id})).await?;
                    }
                    continue;
                }
                n = self.rx.recv() => n.ok_or_else(|| anyhow!("engine stopped"))?,
                _ = tokio::time::sleep(Duration::from_secs(1)), if remote => {
                    if self.backend.remote().is_some_and(|r| r.connected()) {
                        open.retain(|_, f| f.as_ref().is_none_or(|f| f.overdue().is_none()));
                    }
                    continue;
                }
            };
            if n.method == LINK {
                self.link(&n, None, &mut at_line_start)?;
                open.values_mut().flatten().for_each(Follow::back);
                continue;
            }
            let ev: EventNotification = serde_json::from_value(n.params)?;
            if !followed.new_one(&ev) {
                continue;
            }
            let e = ev.event;
            let who = names.get(&e.session_id.0).cloned();
            if matches!(e.kind, EventKind::ApprovalRequested { .. } | EventKind::QuestionRequested { .. }) {
                eprintln!("{}", self.term.ember(&who.clone().unwrap_or_else(|| "[a subagent]".into())));
            }
            self.answer(&e, approve_all, &mut followed, &mut at_line_start).await?;
            let Some(who) = who else { continue };
            let told = match &e.kind {
                k @ EventKind::ChecksFinished { .. } => stewpot_protocol::checks_shown(k).is_some(),
                k @ EventKind::SetupFinished { .. } => stewpot_protocol::setup_shown(k).is_some(),
                k => matches!(k, EventKind::ToolRequested { .. } | EventKind::SetupStarted { .. } | EventKind::BudgetExceeded { .. } | EventKind::Error { .. }),
            };
            if told && !quiet {
                eprint!("{} ", self.term.dim(&who));
                self.render(&e, &mut at_line_start, &mut String::new());
            }
            let Some(f) = open.get_mut(&e.session_id.0) else { continue };
            if let (None, EventKind::TurnStarted { .. }) = (&f, &e.kind) {
                *f = Some(Follow::new(e.turn_id.as_deref().unwrap_or_default(), remote));
            }
            if let Some(reason) = f.as_mut().and_then(|f| f.event(&e)) {
                open.remove(&e.session_id.0);
                eprintln!("{} {}", self.term.dim(&who), crate::attempts::ended(&reason));
                let _ = self.try_call("inbox/seen", json!({"sessions": [e.session_id]})).await;
            }
        }
        Ok(())
    }

    /// Say at the end which calls nobody was there to allow. In a script this is easily missed: the agent went on
    /// without them, and the turn ended well.
    fn unanswered(&mut self) {
        let n = self.nobody.len();
        let tools: std::collections::BTreeSet<_> = std::mem::take(&mut self.nobody).into_iter().collect();
        let tools = clean(&tools.into_iter().collect::<Vec<_>>().join(", "));
        let calls = match n {
            0 => return,
            1 => "1 call was".to_string(),
            n => format!("{n} calls were"),
        };
        eprintln!("\n{}", self.term.ember(&format!("{calls} not allowed, because nobody was here to answer: {tools}.")));
        eprintln!("{}", self.term.dim("Allow beforehand what the work needs, such as --allow 'command:cargo test' or --allow 'path:workspace/docs/*'.\nThat does not cover risky calls after untrusted content was read, nor calls that a hook wants to ask about."));
    }

    /// Ask the user about a call. `None` means its lead agent, or the time limit, settled it first.
    async fn ask(&mut self, request: &str, tool: &str, input: &Value, reason: &str, lead: Option<&str>, at_line_start: &mut bool) -> Result<Option<Value>> {
        if !*at_line_start {
            eprintln!();
            *at_line_start = true;
        }
        // The whole call, with hidden characters shown: nobody can approve what they cannot see.
        eprintln!("{} {}", self.term.ember("?"), self.term.ember(&reveal(tool)));
        for (k, v) in input.as_object().into_iter().flatten() {
            let v = reveal(&v.as_str().map_or_else(|| v.to_string(), str::to_string));
            eprintln!("  {}: {}", reveal(k).replace('\n', "<a>"), v.replace('\n', "\n    "));
        }
        eprintln!("  {}", self.term.dim(&clean(reason)));
        if let Some(l) = lead {
            eprintln!("  {}", self.term.dim(&format!("{} was asked too", clean(l))));
        }
        let mut typing = true;
        let mut prompt = true;
        loop {
            if prompt {
                eprint!("  allow? [y] once  [s] for this session  [n] no, and why if you like › ");
                let _ = std::io::stderr().flush();
            }
            prompt = true;
            let line = tokio::select! {
                line = self.input.get_or_insert_with(stdin_lines).recv(), if typing => line,
                _ = tokio::signal::ctrl_c() => bail!(self.left()),
                n = self.rx.recv(), if lead.is_some() || self.backend.remote().is_some() => {
                    let n = n.ok_or_else(|| anyhow!("engine stopped"))?;
                    if n.method == LINK {
                        // The question stays open there, and an answer waits for the link.
                        eprintln!();
                        self.link(&n, None, at_line_start)?;
                        continue;
                    }
                    let settled = n.params["event"]["type"] == "approval.resolved" && n.params["event"]["request_id"] == request;
                    self.held.push_back(n);
                    if settled {
                        eprintln!();
                        return Ok(None);
                    }
                    prompt = false;
                    continue;
                }
            };
            let Some(line) = line else {
                if let Some(l) = lead {
                    eprintln!("\n  {}", self.term.dim(&format!("no input: waiting for {}", clean(l))));
                    (typing, prompt) = (false, false);
                    continue;
                }
                eprintln!("\n  {}", self.term.dim("nobody is here to answer: not allowed"));
                self.nobody.push(tool.to_string());
                return Ok(Some(json!({"decision": "reject", "unanswered": true})));
            };
            if let Some(a) = crate::approvals::answer(&line) {
                return Ok(Some(a));
            }
            if line.trim().is_empty() {
                return Ok(Some(json!({"decision": "reject"})));
            }
        }
    }

    /// Put a question of an MCP server to the user (MCP-5). Only a person at a terminal answers it:
    /// not `--approve-all`, and not a script on standard input.
    async fn question(&mut self, e: &Event, at_line_start: &mut bool) -> Result<()> {
        let EventKind::QuestionRequested { request_id, question, server, fields, url, lead, .. } = &e.kind else { return Ok(()) };
        // It may be an old one, seen again, or was asked again while it was being answered.
        let later = self.call("events/read", json!({"session_id": e.session_id, "from_seq": e.seq})).await?;
        if later["events"].as_array().into_iter().flatten().any(|x| x["type"] == "question.resolved" && x["request_id"] == request_id.as_str()) {
            return Ok(());
        }
        // It comes again when the lead agent does not answer.
        if lead.is_some() && !std::io::stdin().is_terminal() {
            return Ok(());
        }
        if !*at_line_start {
            eprintln!();
            *at_line_start = true;
        }
        let from = clean(server.as_deref().unwrap_or("A tool"));
        eprintln!("{} {}", self.term.ember("?"), self.term.ember(&asks(&from)));
        eprintln!("  {}", reveal(question).replace('\n', "\n  "));
        if let Some(l) = lead {
            eprintln!("  {}", self.term.dim(&format!("{} was asked too", clean(l))));
        }
        let mut answer = json!({"session_id": e.session_id, "request_id": request_id, "action": "cancel"});
        if !std::io::stdin().is_terminal() {
            eprintln!("  {}", self.term.dim("nobody is here to answer: closing the question"));
        } else {
            let got = match url {
                Some(u) => self.page(request_id, u, at_line_start).await?,
                None => self.fill_in(request_id, &from, fields, at_line_start).await?,
            };
            match got {
                None => {
                    eprintln!("  {}", self.term.dim("the question was closed"));
                    return Ok(());
                }
                Some(Reply::Send(content)) => (answer["action"], answer["content"]) = (json!("accept"), content),
                Some(Reply::Open(_)) => answer["action"] = json!("accept"),
                Some(Reply::Decline) => answer["action"] = json!("decline"),
                Some(Reply::Cancel) => {}
            }
        }
        let open = url.as_ref().filter(|_| answer["action"] == "accept");
        match self.try_call("question/respond", answer).await? {
            Ok(_) => {
                if let Some(u) = open {
                    if !crate::open_browser(u) {
                        eprintln!("  Open this page in your browser: {u}");
                    }
                }
            }
            // It was answered on another device, or is out of time.
            Err(why) if why.kind() == ErrorCode::NotFound => {}
            Err(why) => {
                eprintln!("  {}", self.term.red(&clean(&why.message)));
                let close = json!({"session_id": e.session_id, "request_id": request_id, "action": "cancel"});
                let _ = self.try_call("question/respond", close).await?;
            }
        }
        Ok(())
    }

    /// Show an address, and ask whether to open it.
    async fn page(&mut self, request: &str, url: &str, at_line_start: &mut bool) -> Result<Option<Reply>> {
        let (host, odd) = host_of(url);
        eprintln!("  It wants you to open a page at {}:\n  {}", self.term.ember(&host), reveal(url));
        if odd {
            eprintln!("  {}", self.term.red("This name is written with unusual letters. It can look like another one."));
        }
        loop {
            match self.typed(request, "  open it? [o] open in the browser  [n] no  [x] close › ", at_line_start).await? {
                None => return Ok(None),
                Some(None) => return Ok(Some(Reply::Cancel)),
                Some(Some(l)) => match l.trim().to_lowercase().as_str() {
                    "o" | "open" => return Ok(Some(Reply::Open(url.into()))),
                    "n" | "no" => return Ok(Some(Reply::Decline)),
                    "x" => return Ok(Some(Reply::Cancel)),
                    _ => {}
                },
            }
        }
    }

    /// Ask for each field, then show what will be sent.
    async fn fill_in(&mut self, request: &str, from: &str, fields: &[FormField], at_line_start: &mut bool) -> Result<Option<Reply>> {
        let mut values: Vec<Option<Value>> = fields.iter().map(|f| f.default.clone()).collect();
        if !fields.is_empty() {
            let names: Vec<_> = fields.iter().map(|f| clean(label(f))).collect();
            eprintln!("  It asks for: {}\n  {}", names.join(", "), self.term.dim(NO_SECRETS));
        }
        let mut filled = false;
        loop {
            let last = filled || fields.is_empty();
            if filled {
                eprintln!("  {}", self.term.dim(&format!("This will be sent to {from}:")));
                for (f, v) in fields.iter().zip(&values) {
                    eprintln!("  {}: {}", clean(label(f)), reveal(&in_words(f, v.as_ref())));
                }
            }
            let prompt = match (last, filled) {
                (true, true) => "  send it? [y] yes  [c] change  [n] no, decline  [x] close › ",
                (true, false) => "  [y] yes  [n] no  [x] close › ",
                _ => "  answer? [y] yes  [n] no, decline  [x] close › ",
            };
            let Some(line) = self.typed(request, prompt, at_line_start).await? else { return Ok(None) };
            match line.as_deref().map_or("x".into(), |l| l.trim().to_lowercase()).as_str() {
                "y" | "yes" if last => {
                    let content: serde_json::Map<String, Value> = fields.iter().zip(&values).filter_map(|(f, v)| Some((f.name.clone(), v.clone()?))).collect();
                    return Ok(Some(Reply::Send(content.into())));
                }
                "y" | "yes" => {}
                "c" | "change" if filled => {}
                "n" | "no" => return Ok(Some(Reply::Decline)),
                "x" => return Ok(Some(Reply::Cancel)),
                _ => continue,
            }
            for (f, v) in fields.iter().zip(&mut values) {
                eprintln!("  {}{}", self.term.ember(&clean(label(f))), if f.required { "" } else { " (may be left empty)" });
                if let Some(d) = &f.description {
                    eprintln!("  {}", self.term.dim(&clean(d)));
                }
                for (i, o) in f.options.iter().enumerate() {
                    eprintln!("    {} {}", i + 1, clean(&option_name(o)));
                }
                let how = match (f.kind, v.as_ref()) {
                    (_, Some(v)) => format!("  enter for \"{}\", - for nothing › ", fit(&reveal(&in_words(f, Some(v))), 60)),
                    (FieldKind::Boolean, _) => "  yes or no › ".into(),
                    (FieldKind::Choice, _) => "  number › ".into(),
                    (FieldKind::Choices, _) => "  numbers, with commas between › ".into(),
                    _ => "  › ".into(),
                };
                loop {
                    let line = match self.typed(request, &how, at_line_start).await? {
                        None => return Ok(None),
                        Some(None) => return Ok(Some(Reply::Cancel)),
                        Some(Some(l)) => l,
                    };
                    let got = match line.trim() {
                        "" => Ok(v.clone()),
                        "-" => Ok(None),
                        l => typed(f, l),
                    };
                    match got {
                        Ok(None) if f.required => eprintln!("  {}", self.term.red(&format!("{} is needed", clean(label(f))))),
                        Ok(got) => {
                            *v = got;
                            break;
                        }
                        Err(why) => eprintln!("  {}", self.term.red(&clean(&why))),
                    }
                }
            }
            filled = true;
        }
    }

    /// Read a line for a question. The outer `None` means that it was settled elsewhere or is out
    /// of time, the inner one that there is no more input.
    async fn typed(&mut self, request: &str, prompt: &str, at_line_start: &mut bool) -> Result<Option<Option<String>>> {
        eprint!("{prompt}");
        let _ = std::io::stderr().flush();
        loop {
            tokio::select! {
                line = self.input.get_or_insert_with(stdin_lines).recv() => return Ok(Some(line)),
                _ = tokio::signal::ctrl_c() => bail!(self.left()),
                n = self.rx.recv() => {
                    let n = n.ok_or_else(|| anyhow!("engine stopped"))?;
                    if n.method == LINK {
                        eprintln!();
                        self.link(&n, None, at_line_start)?;
                        continue;
                    }
                    let settled = n.params["event"]["type"] == "question.resolved" && n.params["event"]["request_id"] == request;
                    self.held.push_back(n);
                    if settled {
                        eprintln!();
                        return Ok(None);
                    }
                }
            }
        }
    }

    fn render(&self, e: &Event, at_line_start: &mut bool, streamed: &mut String) {
        let t = &self.term;
        let mut line = |s: String| {
            if !*at_line_start {
                eprintln!();
                *at_line_start = true;
            }
            eprintln!("{s}");
        };
        match &e.kind {
            EventKind::ModelDelta { text, thinking: false } => {
                print!("{}", clean(text));
                let _ = std::io::stdout().flush();
                *at_line_start = text.ends_with('\n');
                streamed.push_str(text);
            }
            EventKind::TurnStarted { attachments, .. } => {
                // A restart cut an answer short, and it is written anew.
                if !std::mem::take(streamed).is_empty() {
                    println!();
                    *at_line_start = true;
                }
                for a in attachments {
                    a.notes.iter().for_each(|n| eprintln!("{}", t.dim(&clean(&format!("{}: {n}", a.name)))));
                }
            }
            EventKind::ModelMessage { message, .. } => {
                // The stream only showed the message early. What a lost link swallowed is added.
                let text = |b: &ContentBlock| if let ContentBlock::Text { text } = b { Some(text.clone()) } else { None };
                let full: String = message.content.iter().filter_map(text).collect();
                let seen = std::mem::take(streamed);
                let rest = full.strip_prefix(seen.as_str());
                if rest.is_none() && !*at_line_start {
                    println!();
                }
                let rest = clean(rest.unwrap_or(&full));
                if !rest.is_empty() {
                    print!("{rest}");
                    let _ = std::io::stdout().flush();
                    *at_line_start = rest.ends_with('\n');
                }
            }
            EventKind::ToolRequested { tool, input, .. } => {
                let tool = clean(tool);
                let what = match tool.as_str() {
                    "external.reported" | "external.permission" => external_call(input),
                    _ => clean(["command", "path", "pattern", "task"].iter().find_map(|k| input[*k].as_str()).unwrap_or_default()),
                };
                line(t.dim(&format!("→ {tool} {}", fit(&what, 160))));
            }
            EventKind::ToolFinished { tool, outcome, output, .. } => {
                let tool = clean(tool);
                let first = fit(clean(output).lines().next().unwrap_or(""), 160);
                match outcome {
                    ToolOutcome::Ok => line(format!("{} {}", t.herb("✓"), t.dim(&format!("{tool} ({})", stewpot_core::plural(output.lines().count(), "line"))))),
                    ToolOutcome::Rejected => line(format!("{} {tool}: {}", t.red("✗"), t.dim(&first))),
                    other => line(format!("{} {tool} {other:?}: {}", t.red("!"), t.dim(&first))),
                }
            }
            EventKind::UiBlock { tool, fallback_text, .. } => line(format!("{}\n{}", t.dim(&format!("  From {}:", clean(tool))), clean(fallback_text))),
            EventKind::ApprovalResolved { by: Some(by), reason, .. } => {
                line(t.dim(&format!("  {} decided: {}", clean(by), fit(&clean(reason.as_deref().unwrap_or_default()), 200))));
            }
            EventKind::FileChanged { change } => line(t.dim(&format!("  edited {}", clean(&change.path)))),
            EventKind::CheckpointCreated { not_kept, .. } if !not_kept.is_empty() => line(t.dim(&format!("  {}", clean(&crate::rewind::not_kept(not_kept))))),
            EventKind::WorkspaceConflict { detail, .. } => line(t.ember(&format!("  {}", fit(&clean(detail), 400)))),
            EventKind::ContextUntrusted { source, after_untrusted } => line(t.dim(&format!("  {}", read_untrusted(source, *after_untrusted)))),
            EventKind::NetworkRefused { host, rule } => line(t.dim(&format!("  {}", not_reached(host, rule)))),
            EventKind::GuardrailChecked { at, tool, results, .. } => {
                if let Some(told) = crate::guardrails::told(*at, tool.as_deref(), results) {
                    line(t.dim(&format!("  Guardrail, {told}")));
                }
            }
            EventKind::InstructionsLoaded { path, again, .. } => line(t.dim(&format!("  Follows {}{}", clean(path), if *again { ", which changed" } else { "" }))),
            EventKind::ChecksStarted { names, .. } => line(t.dim(&format!("  Checking: {}", clean(&names.join(", "))))),
            k @ (EventKind::ChecksFinished { .. } | EventKind::LspDiagnostics { .. }) => {
                if let Some((told, bad)) = stewpot_protocol::checks_shown(k).or_else(|| stewpot_protocol::lsp_shown(k)) {
                    let told = format!("  {}", clean(&told));
                    line(if bad { t.ember(&told) } else { t.dim(&told) });
                }
            }
            k @ EventKind::ConfigLoaded { server: Some(_), .. } => {
                if let Some((told, bad)) = stewpot_protocol::server_shown(k) {
                    let told = format!("  {}", clean(&told));
                    line(if bad { t.ember(&told) } else { t.dim(&told) });
                }
            }
            EventKind::SetupStarted { names } => line(t.dim(&format!("  Setup of the copy: {}", clean(&names.join(", "))))),
            k @ EventKind::SetupFinished { results, .. } => {
                if let Some((told, bad)) = stewpot_protocol::setup_shown(k) {
                    let told = format!("  {}", clean(&told));
                    line(if bad { t.ember(&told) } else { t.dim(&told) });
                }
                for l in results.iter().flat_map(|r| ending(&r.output)) {
                    line(t.dim(&format!("    {l}")));
                }
            }
            EventKind::SensitiveFound { found } => line(t.dim(&format!("  Sensitive: {}", crate::masking::told(found)))),
            EventKind::PolicyDecided { decision: stewpot_protocol::DecisionKind::Rejected, .. } => {}
            EventKind::ModeChanged { from, to, .. } => line(t.ember(&format!("mode {from:?} → {to:?}"))),
            EventKind::BudgetExceeded { budget, limit, value } => line(t.ember(&format!("budget {budget}: {value} of {limit}"))),
            EventKind::ContextCompacted { before_tokens, after_tokens, problem, .. } => {
                if let Some(why) = problem {
                    line(t.ember(&format!("the model wrote the summary: {}", clean(why))));
                }
                line(t.dim(&format!("compacted context {before_tokens} → {after_tokens} tokens")))
            }
            EventKind::ContextChanged { seqs, state } => line(t.dim(&format!("  {}", crate::usage::changed(seqs, *state)))),
            EventKind::Error { message, .. } => line(t.red(&format!("error: {}", clean(message)))),
            EventKind::HookRan { hook, outcome, message, .. } if outcome != "continue" || message.is_some() => {
                let why = message.as_deref().map(|m| format!(" ({})", clean(m))).unwrap_or_default();
                line(t.dim(&format!("hook {}: {outcome}{why}", clean(hook))))
            }
            _ => {}
        }
    }

    /// The interactive loop. `files` go with the first message.
    async fn repl(&mut self, opts: &TurnOpts, reader: &Reader, mut files: Vec<AttachmentInput>) -> Result<ExitCode> {
        eprintln!(
            "{} {}",
            self.term.brand("stewpot"),
            self.term.dim(&format!("session {} · /mode <m> · /attach <file> · /exit", self.session))
        );
        loop {
            if !files.is_empty() {
                let names: Vec<String> = files.iter().map(|f| clean(f.name.as_deref().unwrap_or("a file"))).collect();
                eprintln!("{}", self.term.dim(&format!("goes with your next message: {} (/attach none takes them out)", names.join(", "))));
            }
            eprint!("{} ", self.term.brand("›"));
            let _ = std::io::stderr().flush();
            let Some(line) = self.input().recv().await else { return Ok(ExitCode::SUCCESS) };
            let line = line.trim().to_string();
            if line.is_empty() {
                continue;
            }
            if line == "/exit" || line == "/quit" {
                return Ok(ExitCode::SUCCESS);
            }
            if let Some(m) = line.strip_prefix("/mode ") {
                match parse_mode(m.trim()) {
                    Ok(mode) => match self.call("mode/set", json!({"session_id": self.session, "mode": mode})).await {
                        Ok(_) => eprintln!("{}", self.term.dim(&format!("mode is now {}", m.trim()))),
                        Err(e) => eprintln!("{}", self.term.red(&e.to_string())),
                    },
                    Err(e) => eprintln!("{e}"),
                }
                continue;
            }
            if let Some(path) = line.strip_prefix("/attach ").map(str::trim) {
                let there = crate::attach::dropped(path, dirs::home_dir().as_deref()).unwrap_or_else(|| vec![path.into()]);
                match reader.read_all(&there) {
                    _ if path == "none" => files.clear(),
                    Ok(f) => files.extend(f),
                    Err(e) => eprintln!("{}", self.term.red(&e.to_string())),
                }
                continue;
            }
            let mut m = Message { text: line, files: std::mem::take(&mut files) };
            if let Some((name, rest)) = m.text.strip_prefix('/').map(|c| c.split_once(char::is_whitespace).unwrap_or((c, ""))) {
                let l = self.call("command/list", json!({"session_id": self.session})).await.unwrap_or_default();
                if l["commands"].as_array().into_iter().flatten().any(|c| c["name"] == name) {
                    self.command = Some(name.into());
                    m.text = rest.trim().into();
                }
            }
            if let Err(e) = self.turn(m, opts).await {
                eprintln!("{}", self.term.red(&e.to_string()));
            }
        }
    }
}

fn exit_for(reason: &str) -> ExitCode {
    if reason == "end_turn" {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    }
}

async fn drive(mut c: Client, prompt: Option<String>, running: Option<String>, opts: TurnOpts, (reader, files): (Reader, Vec<AttachmentInput>)) -> Result<ExitCode> {
    if let Some(turn) = running {
        let reason = c.follow(&turn, &opts).await?;
        if !std::io::stdin().is_terminal() {
            c.unanswered();
            return Ok(exit_for(&reason));
        }
    }
    let code = match prompt {
        Some(text) => {
            let reason = c.turn(Message { text, files }, &opts).await?;
            exit_for(&reason)
        }
        None => {
            if !std::io::stdin().is_terminal() {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)?;
                if text.trim().is_empty() && files.is_empty() {
                    bail!("no prompt given");
                }
                let reason = c.turn(Message { text: text.trim().into(), files }, &opts).await?;
                exit_for(&reason)
            } else {
                c.repl(&opts, &reader, files).await?
            }
        }
    };
    c.unanswered();
    c.backend.shutdown().await;
    Ok(code)
}

/// The copy a session works in, to be named when it ends.
struct Told(Option<String>);

impl Told {
    fn new(info: &Value) -> Self {
        Told(info["copy"]["copy_id"].as_str().map(crate::copies::hint))
    }

    fn after(self, done: Result<ExitCode>) -> Result<ExitCode> {
        if let Some(t) = self.0 {
            eprintln!("{t}");
        }
        done
    }
}

/// What people are told about telemetry they did not set themselves.
pub fn managed(t: &stewpot_protocol::ManagedTelemetry) -> String {
    let what = if t.content { "telemetry with prompts, answers and what tools read and write" } else { "telemetry, without prompts or answers," };
    format!("The administrator of this computer has {what} sent to {}. See: stewpot telemetry show", crate::tui::clean(&t.host))
}

/// A host that a command asked for and did not get.
pub fn not_reached(host: &str, rule: &str) -> String {
    format!("A command could not reach {}: closed by {}.", crate::tui::clean(host), crate::tui::clean(rule))
}

/// What an external agent says that it did or wants to do: the command, or its own words and the files
/// that are not in them.
pub fn external_call(input: &Value) -> String {
    if let Some(c) = [&input["command"], &input["input"]["command"]].iter().find_map(|c| c.as_str()) {
        return clean(c);
    }
    let title = input["title"].as_str().unwrap_or_default();
    let name = |p: &str| p.rsplit(['/', '\\']).next().unwrap_or_default().to_string();
    let files = input["paths"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|p| !title.contains(&name(p)));
    clean(&std::iter::once(title).chain(files).collect::<Vec<_>>().join(" "))
}

/// That untrusted content came into the context, and what it changes.
pub fn read_untrusted(source: &stewpot_protocol::UntrustedSource, then: AfterUntrusted) -> String {
    let then = match then {
        AfterUntrusted::Off => "",
        AfterUntrusted::Review => ". Risky calls are checked more strictly now",
        AfterUntrusted::Ask => ". A person is asked about every risky call now",
    };
    format!("Read untrusted content: {}{then}.", fit(&clean(&source.to_string()), 200))
}

/// `stewpot run`.
pub async fn run(common: &Common, mut a: RunArgs) -> Result<ExitCode> {
    if let Some(name) = a.agent.take() {
        a.model = Some(format!("{}{name}", stewpot_core::external_agents::PREFIX));
    }
    let (backend, rx) = Backend::open(common, a.opts.patience()).await?;
    let workspace = backend.folder(a.workspace.as_deref())?;
    let files = a.opts.read_files(common, backend.remote().is_none().then_some(workspace.as_str()))?;
    let mut sources: Vec<Value> = if a.no_config { vec![] } else { vec![json!({"kind": "user"}), json!({"kind": "project"})] };
    sources.extend(a.plugins.iter().map(|n| json!({"kind": "plugin", "name": n})));
    sources.extend(a.without_plugin.iter().map(|n| json!({"kind": "without_plugin", "name": n})));
    for eco in &a.imports {
        sources.push(json!({"kind": "import", "ecosystem": eco}));
    }
    let known = stewpot_protocol::flags::registry();
    if let Some(f) = a.enable.iter().chain(&a.disable).find(|f| !known.iter().any(|d| d.name == **f) && !f.starts_with(stewpot_protocol::flags::PLUGIN)) {
        let names: Vec<_> = known.iter().map(|d| d.name.as_str()).collect();
        return Err(anyhow!("unknown flag {f}; known flags: {}", names.join(", ")));
    }
    let set = |names: &[String], on: bool| names.iter().map(|n| json!({"name": n, "enabled": on, "source": "cli"})).collect::<Vec<_>>();
    let flags = [set(&a.enable, true), set(&a.disable, false)].concat();
    let mut p = json!({
        "flags": flags,
        "workspace": workspace,
        "review_all": a.review_all,
        "config_sources": sources,
        "acknowledge_no_sandbox": a.acknowledge_no_sandbox,
        "credentials": a.credentials,
        "budgets": {"max_tokens": a.max_tokens, "max_cost_usd": a.max_cost},
    });
    if let Some(m) = a.mode {
        p["mode"] = json!(m);
    }
    for (key, value) in [("model", &a.model), ("reviewer_model", &a.reviewer_model), ("reviewer_guidance", &a.reviewer_guidance), ("after_untrusted", &a.after_untrusted)] {
        if let Some(v) = value {
            p[key] = json!(v);
        }
    }
    for (key, given) in [("allow", &a.allow), ("deny", &a.deny)] {
        if !given.is_empty() {
            p[key] = json!(rules(given, key)?);
        }
    }
    if !a.skip_checks.is_empty() {
        p["skip_checks"] = json!(a.skip_checks);
    }
    if let Some(g) = crate::guardrails::sets(&a.guardrail) {
        p["guardrails"] = g;
    }
    if let Some(m) = crate::masking::rules(&a.mask)? {
        p["masking"] = m;
    }
    if let Some(n) = &a.name {
        p["name"] = json!(n);
    }
    if a.own_copy {
        p["own_copy"] = json!(true);
    }
    if !a.shared_scratch.is_empty() {
        p["shared_scratch"] = json!(a.shared_scratch);
    }
    let info = backend.call("session/create", p).await.map_err(|e| {
        if let Some(r) = backend.remote() {
            anyhow!("{}: {}", r.name(), e.message)
        } else if e.message.contains("acknowledge_no_sandbox") {
            anyhow!("{}\nNo sandbox backend is available here. Pass --acknowledge-no-sandbox to run without one.", e.message)
        } else if e.message.contains("no default model") {
            anyhow!("no model configured: set ANTHROPIC_API_KEY (or OPENAI_API_KEY), or pass --model")
        } else {
            anyhow!("{}", e.message)
        }
    })?;
    let prompt = (!a.prompt.is_empty() || a.opts.command.is_some()).then(|| a.prompt.join(" "));
    let copy = Told::new(&info);
    if a.opts.full() {
        return copy.after(full(common, (backend, rx), info, prompt, a.opts, false, files).await);
    }
    let session = info["session_id"].as_str().unwrap_or_default().to_string();
    // The full interface says by itself when a theme is gone.
    let mut c = Client { backend, rx, term: Term::new(common), input: None, held: VecDeque::new(), nobody: vec![], command: None, session: session.clone() };
    c.call("events/subscribe", json!({"session_id": session, "from_seq": 1})).await?;
    // Show what config loaded, and what was skipped and why (CTX-8).
    if !a.opts.json {
        drain_startup(&mut c).await;
    }
    copy.after(drive(c, prompt, None, a.opts, files).await)
}

/// The full interface: for one turn when there is a prompt, else until the user leaves.
async fn full(common: &Common, (backend, rx): (Backend, mpsc::UnboundedReceiver<Notification>), info: Value, prompt: Option<String>, opts: TurnOpts, resumed: bool, (reader, files): (Reader, Vec<AttachmentInput>)) -> Result<ExitCode> {
    let session = serde_json::from_value(info)?;
    let output_schema = opts.schema()?;
    tui::run(tui::Start { backend, rx, session, once: prompt.is_some(), prompt, files, reader, approve_all: opts.approve_all, output_schema, command: opts.command, resumed, data_dir: look::folder(common) }).await
}

async fn drain_startup(c: &mut Client) {
    let mut wait = c.backend.first_events();
    loop {
        let n = match c.held.pop_front() {
            Some(n) => n,
            None => match tokio::time::timeout(wait, c.rx.recv()).await {
                Ok(Some(n)) => n,
                _ => return,
            },
        };
        wait = Duration::from_millis(50);
        let Ok(ev) = serde_json::from_value::<EventNotification>(n.params) else { continue };
        match ev.event.kind {
            EventKind::SessionStarted { sandbox, telemetry, .. } => {
                if sandbox == "none" {
                    eprintln!("{}", c.term.ember("warning: no sandbox; commands run with your full user permissions"));
                }
                if let Some(t) = telemetry {
                    eprintln!("{}", c.term.dim(&managed(&t)));
                }
            }
            EventKind::ConfigLoaded { skipped, server: None, .. } => {
                for s in skipped {
                    let line = format!("skipped: {s}");
                    // Something that protected the user does not any more.
                    eprintln!("{}", if s.contains(stewpot_core::import::CHANGED) { c.term.ember(&line) } else { c.term.dim(&line) });
                }
            }
            _ => {}
        }
    }
}

/// The ID of a session given by ID or name, or as `last`.
pub async fn find(backend: &Backend, session: String) -> Result<String> {
    if stewpot_protocol::SessionId(session.clone()).is_well_formed() && session.contains('-') {
        return Ok(session);
    }
    // There, `last` is the latest one in its usual folder, or of all.
    let here = match backend.remote() {
        _ if session != "last" => None,
        Some(r) => r.folder().map(str::to_string),
        None => Some(backend.folder(None)?),
    };
    let list = backend.call("session/list", json!({"workspace": here})).await.map_err(|e| anyhow!("{}", e.message))?;
    // Newest first. Subagents' sessions and replays are not work a person would go on with.
    let found = list["sessions"].as_array().into_iter().flatten().find(|s| {
        if session == "last" { s["parent"]["kind"] != "subagent" && s["parent"]["kind"] != "replay" } else { s["name"] == session.as_str() }
    });
    match found {
        Some(s) => Ok(s["session_id"].as_str().unwrap_or_default().to_string()),
        None if session == "last" => bail!("no session in this folder yet; `stewpot sessions` lists the others"),
        None => bail!("no session named {session}; `stewpot sessions` lists them"),
    }
}

/// `stewpot resume`.
pub async fn resume(common: &Common, session: String, prompt: Option<String>, salvage: bool, opts: TurnOpts) -> Result<ExitCode> {
    let prompt = prompt.or_else(|| opts.command.as_ref().map(|_| String::new()));
    let (backend, rx) = Backend::open(common, opts.patience()).await?;
    let call = |method: &'static str, p: Value| {
        let backend = &backend;
        async move { backend.call(method, p).await.map_err(|e| anyhow!("{}", e.message)) }
    };
    let id = find(&backend, session).await?;
    let info = if salvage {
        call("session/fork", json!({"session_id": id, "salvage": true})).await?
    } else {
        call("session/resume", json!({"session_id": id})).await.map_err(|e| {
            if e.to_string().contains("event log corrupt") { anyhow!("{e}\nContinue from the part before the damage with: stewpot resume {id} --salvage") } else { e }
        })?
    };
    let files = opts.read_files(common, backend.remote().is_none().then(|| info["workspace"].as_str()).flatten())?;
    let copy = Told::new(&info);
    if opts.full() {
        return copy.after(full(common, (backend, rx), info, prompt, opts, true, files).await);
    }
    let id = info["session_id"].as_str().unwrap_or_default().to_string();
    let log = call("events/read", json!({"session_id": id})).await?;
    if !opts.json {
        let name = info["name"].as_str().map(|n| format!(" ({n})")).unwrap_or_default();
        eprintln!("resumed {id}{name} in {}", info["workspace"].as_str().unwrap_or_default());
        let last_end = log["events"].as_array().into_iter().flatten().rfind(|e| e["type"] == "turn.finished");
        if last_end.is_some_and(|e| matches!(e["reason"].as_str(), Some("error" | "shutdown" | "interrupted"))) {
            eprintln!("The last turn did not finish. Say \"continue\" to go on from there.");
        }
    }
    let events: Vec<Event> = log["events"].as_array().into_iter().flatten().filter_map(|e| serde_json::from_value(e.clone()).ok()).collect();
    // A turn that is still running there is shown from its beginning.
    let running = backend.remote().and_then(|_| open_turn(&events)).filter(|_| prompt.is_none());
    let last = running.as_ref().map_or(events.last().map_or(0, |e| e.seq), |(_, seq)| seq - 1);
    let mut c = Client { backend, rx, term: Term::new(common), input: None, held: VecDeque::new(), nobody: vec![], command: None, session: id.clone() };
    c.call("events/subscribe", json!({"session_id": id, "from_seq": last + 1})).await?;
    copy.after(drive(c, prompt, running.map(|r| r.0), opts, files).await)
}

/// What a review gives the agent.
pub enum Give {
    /// The comments that wait, and something before them.
    Comments(Option<String>),
    /// The checks that failed, and what to do about them.
    Checks(String),
}

/// `stewpot review send` and `checks --send`: give a session this, and show the turn that reads it.
pub async fn send_review(common: &Common, session: String, give: Give, opts: TurnOpts) -> Result<ExitCode> {
    if !opts.files.is_empty() {
        bail!("files cannot go with a review; send them with a message, such as: stewpot resume {session} --file shot.png \"...\"");
    }
    if opts.command.is_some() {
        bail!("a command cannot go with a review: it starts a turn of its own");
    }
    let files = opts.read_files(common, None)?;
    let (backend, rx) = Backend::open(common, opts.patience()).await?;
    let id = find(&backend, session).await?;
    let mut c = Client { backend, rx, term: Term::new(common), input: None, held: VecDeque::new(), nobody: vec![], command: None, session: id.clone() };
    let info = c.call("session/resume", json!({"session_id": id})).await?;
    let log = c.call("events/read", json!({"session_id": id})).await?;
    let events: Vec<Event> = log["events"].as_array().into_iter().flatten().filter_map(|e| serde_json::from_value(e.clone()).ok()).collect();
    let running = c.backend.remote().and_then(|_| open_turn(&events));
    let said = match give {
        Give::Comments(text) => {
            let sent = c.call("review/send", json!({"session_id": id, "text": text})).await?;
            match sent["sent"].as_array().map_or(0, Vec::len) { 1 => "sent 1 comment".into(), n => format!("sent {n} comments") }
        }
        Give::Checks(text) => {
            let Backend::Local(engine, client) = &c.backend else { bail!("{}", crate::review::NOT_HERE) };
            let p = stewpot_core::ChecksSendParams { session_id: stewpot_protocol::SessionId(id.clone()), text };
            let sent = engine.send_checks(client, p).await.map_err(|e| anyhow!("{}", e.message))?;
            let more = if sent.more > 0 { format!(", and not {} more", sent.more) } else { String::new() };
            format!("sent what these checks wrote: {}{more}", crate::tui::reveal(&sent.sent.join(", ")))
        }
    };
    if !opts.json {
        eprintln!("{said}");
    }
    if opts.full() {
        return Told::new(&info).after(full(common, (c.backend, c.rx), info, None, opts, true, files).await);
    }
    c.call("events/subscribe", json!({"session_id": id, "from_seq": events.last().map_or(0, |e| e.seq) + 1})).await?;
    let turn = match running {
        // It reads them at its next step.
        Some((turn, _)) => turn,
        None => loop {
            let n = tokio::time::timeout(Duration::from_secs(60), c.rx.recv()).await.context("the agent did not begin; `stewpot resume` shows the session")?.context("the connection ended")?;
            let begun = serde_json::from_value::<EventNotification>(n.params.clone()).ok().filter(|e| matches!(e.event.kind, EventKind::TurnStarted { .. }));
            c.held.push_back(n);
            if let Some(e) = begun {
                break e.event.turn_id.unwrap_or_default();
            }
        },
    };
    let reason = c.follow(&turn, &opts).await?;
    c.unanswered();
    c.backend.shutdown().await;
    Told::new(&info).after(Ok(exit_for(&reason)))
}

/// `stewpot attempts`: show what attempts do until all of them ended.
pub async fn follow_attempts(common: &Common, backend: Backend, rx: mpsc::UnboundedReceiver<Notification>, all: &AttemptsInfo, approve_all: bool, quiet: bool) -> Result<()> {
    let session = all.attempts.first().map(|a| a.session.session_id.0.clone()).unwrap_or_default();
    let mut c = Client { backend, rx, term: Term::new(common), input: None, held: VecDeque::new(), nobody: vec![], command: None, session };
    c.follow_all(all, approve_all, quiet).await
}

/// `stewpot btw`.
pub async fn btw(common: &Common, session: String, question: String) -> Result<ExitCode> {
    let backend = Backend::open(common, Patience::Waiting).await?.0;
    let id = find(&backend, session).await?;
    let call = |method: &'static str, p: Value| {
        let backend = &backend;
        async move { backend.call(method, p).await.map_err(|e| anyhow!("{}", e.message)) }
    };
    call("session/resume", json!({"session_id": id})).await?;
    let r = call("session/ask", json!({"session_id": id, "question": question})).await?;
    println!("{}", clean(r["answer"].as_str().unwrap_or_default()));
    backend.shutdown().await;
    Ok(ExitCode::SUCCESS)
}

#[derive(clap::Args)]
pub struct SimulateArgs {
    /// Add an allow rule, such as `command:cargo test`, `path:workspace/docs/*` or `host:example.com` (repeatable).
    #[arg(long, value_name = "RULE")]
    allow: Vec<String>,
    /// Add a deny rule, written the same way (repeatable).
    #[arg(long, value_name = "RULE")]
    deny: Vec<String>,
    /// Leave out the rule with this ID (repeatable).
    #[arg(long, value_name = "ID")]
    without: Vec<String>,
    /// The mode it is about.
    #[arg(long, value_parser = parse_mode, default_value = "manual")]
    mode: Mode,
    /// How many of the newest sessions of the folder to look at.
    #[arg(long, default_value_t = 20)]
    sessions: u32,
    /// Workspace (default: the current directory).
    #[arg(long)]
    workspace: Option<PathBuf>,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

/// How a decision is called for a person.
fn ends(d: stewpot_protocol::DecisionKind) -> &'static str {
    use stewpot_protocol::DecisionKind::*;
    match d {
        Approved => "runs",
        Rejected => "is refused",
        NeedsUser => "asks you",
        NeedsReview => "asks the reviewer",
    }
}

/// Rules of --allow and --deny.
fn rules(given: &[String], what: &str) -> Result<Vec<stewpot_protocol::RuleSpec>> {
    given.iter().enumerate().map(|(i, r)| crate::schedules::parse_rule(format!("new.{what}{}", i + 1), r)).collect()
}

/// `stewpot simulate`.
pub async fn simulate(common: &Common, a: SimulateArgs) -> Result<ExitCode> {
    let (allow, deny) = (rules(&a.allow, "allow")?, rules(&a.deny, "deny")?);
    if allow.is_empty() && deny.is_empty() && a.without.is_empty() {
        bail!("name a rule to try with --allow, --deny or --without");
    }
    let backend = Backend::open(common, Patience::Waiting).await?.0;
    let workspace = backend.folder(a.workspace.as_deref())?;
    let info = backend
        .call("session/create", json!({"workspace": workspace, "mode": a.mode, "model": "explain", "config_sources": [{"kind": "user"}, {"kind": "project"}], "acknowledge_no_sandbox": true, "name": format!("simulate-{}", std::process::id())}))
        .await
        .map_err(|e| anyhow!("{}", e.message))?;
    let id = info["session_id"].as_str().unwrap_or_default().to_string();
    let r = backend.call("policy/simulate", json!({"session_id": id, "allow": allow, "deny": deny, "without": a.without, "sessions": a.sessions})).await;
    // It is of no use to anybody later.
    let _ = backend.call("session/delete", json!({"session_id": id})).await;
    let r = r.map_err(|e| anyhow!("{}", e.message));
    backend.shutdown().await;
    let r: stewpot_protocol::PolicySimulateResult = serde_json::from_value(r?)?;
    if a.json {
        println!("{}", serde_json::to_string_pretty(&r)?);
        return Ok(ExitCode::SUCCESS);
    }
    let calls = |n: u64| if n == 1 { "1 call".to_string() } else { format!("{n} calls") };
    let row = |what: &str, c: &stewpot_protocol::DecisionCounts| println!("{what:<10} {:>6} run  {:>6} ask you  {:>6} ask the reviewer  {:>6} refused", c.approved, c.needs_user, c.needs_review, c.rejected);
    println!("{} from {} of this folder", calls(r.calls), if r.sessions == 1 { "1 session".into() } else { format!("{} sessions", r.sessions) });
    row("now", &r.before);
    row("changed", &r.after);
    if r.changed > 0 {
        println!("\n{} would end differently:", calls(r.changed));
    }
    for c in &r.items {
        println!("  {} -> {}  {}  {}", ends(c.was), ends(c.now), clean(&c.tool), clean(&c.call.replace('\n', " ")));
    }
    if r.changed > r.items.len() as u64 {
        println!("  and {} more", r.changed - r.items.len() as u64);
    }
    if r.skipped > 0 {
        println!("\n{} left out: the tool is not there any more, or does not take them", calls(r.skipped));
    }
    println!("\nHooks, guardrails, answers of the reviewer and the care after untrusted content are not part of this.");
    Ok(ExitCode::SUCCESS)
}

/// `stewpot explain`.
pub async fn explain(common: &Common, tool: String, input: String, mode: Mode, workspace: Option<PathBuf>) -> Result<ExitCode> {
    let backend = Backend::open(common, Patience::Waiting).await?.0;
    let input: Value = serde_json::from_str(&input).context("input must be JSON")?;
    let workspace = backend.folder(workspace.as_deref())?;
    let info = backend
        .call(
            "session/create",
            json!({
                "workspace": workspace,
                "mode": mode,
                "model": "explain",
                "config_sources": [{"kind": "user"}, {"kind": "project"}],
                "acknowledge_no_sandbox": true,
                "name": format!("explain-{}", std::process::id()),
            }),
        )
        .await
        .map_err(|e| anyhow!("{}", e.message))?;
    let id = info["session_id"].as_str().unwrap_or_default().to_string();
    let r = backend.call("policy/explain", json!({"session_id": id, "tool": tool, "input": input})).await;
    let _ = backend.call("session/close", json!({"session_id": id})).await;
    let r = r.map_err(|e| anyhow!("{}", e.message))?;
    println!("decision  {}", r["decision"].as_str().unwrap_or(""));
    println!("source    {}", r["source"].as_str().unwrap_or(""));
    if let Some(rule) = r["rule"].as_str() {
        println!("rule      {rule}");
    }
    println!("effect    {}", r["effect"].as_str().unwrap_or(""));
    println!("reason    {}", r["reason"].as_str().unwrap_or(""));
    Ok(ExitCode::SUCCESS)
}

/// Says who asks a question.
pub(crate) fn asks(from: &str) -> String {
    match from.strip_prefix("external/") {
        Some(agent) => format!("The external agent {agent} asks you"),
        None if from == "subagent" => "A subagent asks you".into(),
        None if from.starts_with("subagent ") => format!("The {from} asks you"),
        None => format!("The MCP server {from} asks you"),
    }
}
