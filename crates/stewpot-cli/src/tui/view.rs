//! What is on the screen: session events go in, lines come out. No terminal or engine here, so
//! all of it can be tested.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use clap::ValueEnum;
use serde_json::Value;
use stewpot_protocol::{Attachment, CommandFrom, CommandInfo, ContentBlock, CopyInfo, DecisionKind, DecisionSource, Event, EventKind, Mode, Provenance, ToolOutcome, Usage};

use super::form::{Form, Reply};
use super::input::Input;
use super::text::*;
use crate::attach::Message;
use crate::look::{self, Look};
use crate::run::external_call;

/// Keys that decide something are ignored for this long after a question appears or a key is
/// pressed, so typing that was meant for the message box cannot approve anything.
pub(super) const GUARD: Duration = Duration::from_millis(600);
/// Output lines shown per step; ctrl+o prints the rest.
const OUTPUT_LINES: usize = 5;
const DIFF_LINES: usize = 24;

/// Commands typed as `/name`.
pub const COMMANDS: &[(&str, &str)] = &[
    ("help", "Keys and commands"),
    ("attach", "Add a picture or a PDF: /attach shot.png"),
    ("dictate", "Speak instead of typing; the words go into the box (ctrl+t)"),
    ("mode", "Choose how much Stewpot may do without asking"),
    ("model", "Choose the model, or name it: /model provider/name"),
    ("limits", "What this session may use: /limits cost=5 tokens=200000"),
    ("rules", "Rules of this session: /rules deny read:workspace/*.env"),
    ("btw", "Ask something on the side; the agent does not see it"),
    ("review", "What the session changed, file by file, with your comments"),
    ("comment", "Comment on a line of a change: /comment a.rs:12 text"),
    ("rewind", "Go back to before a change, with files and conversation"),
    ("copies", "Own copies of this project: look, bring back, delete"),
    ("fork", "Go on in a new session from here; /fork copy: in an own copy"),
    ("usage", "Tokens, cost, and how full the context is"),
    ("context", "What fills the context: instructions, tools, messages, results"),
    ("inbox", "Sessions of all projects that wait for you or have ended"),
    ("theme", "Choose light, dark, high contrast or a theme of your own"),
    ("vision", "Choose colors for color blindness"),
    ("sessions", "Switch to another session in this folder, or to a subagent"),
    ("status", "Session, model, sandbox and spending"),
    ("tasks", "Work running in the background"),
    ("board", "This project's tasks: what works, waits, needs you or is to review"),
    ("panel", "What plugins show beside this session: /panel acme.status"),
    ("team", "What your named agents are doing, and what they cost"),
    ("output", "Show the last step's output in full (ctrl+o)"),
    ("quit", "Leave; you can resume the session later"),
];

/// A command made of a prompt, in one line that says who wrote it.
fn about(c: &CommandInfo) -> String {
    let whose = match (c.from, &c.plugin) {
        (CommandFrom::Plugin, Some(p)) => format!(" (plugin {p})"),
        (CommandFrom::Project, _) => " (project)".into(),
        _ => String::new(),
    };
    let hint = if c.hint.is_empty() { String::new() } else { format!("{}: ", c.hint) };
    clean(&format!("{hint}{}{whose}", c.description))
}

/// What the program must do after a key.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Send(Message),
    Steer(Message),
    /// Add a file to the message in the box.
    Attach(String),
    /// The same for the picture in the clipboard.
    AttachClipboard,
    /// Listen to the user, stop listening and write down the words, or throw them away.
    Dictate,
    HeardOut,
    Hush,
    Interrupt,
    Quit,
    SetMode(Mode),
    /// `provider/name`, as typed; the engine checks it.
    SetModel(String),
    /// How the terminal looks from now on.
    SetLook(Look),
    /// Choose among the themes with the user's own, whose files have to be read. With what was typed.
    Themes(String),
    Resume(String),
    Approve { session: String, request: String, decision: &'static str, reason: Option<String> },
    Answer { session: String, request: String, reply: Reply },
    /// A command that needs the engine, and what was typed after it.
    Command(&'static str, String),
    /// What follows on a choice in one of the lists.
    Then(Then),
}

/// The steps after the first of the commands that take several.
#[derive(Clone, Debug, PartialEq)]
pub enum Then {
    /// Nothing: the answer was no.
    Leave,
    /// Show what going back to a checkpoint would do.
    Rewind(String),
    RewindNow(String),
    /// What to do with a copy.
    Copy(Box<CopyInfo>),
    CopyDiff(String),
    CopyApply(String),
    CopyApplyNow(String),
    CopyDiscard(Box<CopyInfo>),
    /// `true`: also with work in it that was not brought back.
    CopyDiscardNow(String, bool),
    ReviewFile(String),
    ReviewSend,
    /// Take a comment out again.
    Uncomment(String),
    /// Listen: the user agreed that what they say goes to `place`.
    Dictate { to: String, place: String },
}

/// What dictation does now.
#[derive(Clone, Debug, PartialEq)]
pub enum Speaking {
    /// The microphone is on.
    Listening { since: Instant, to: String },
    /// What was said becomes text.
    /// `alone`: the recording ended by itself, and the user did not touch a key since.
    Writing { since: Instant, alone: bool },
    /// It ended by itself, and who still speaks may be about to press the key for "done".
    Ended,
}

impl Speaking {
    /// What a key means now: nothing special, or this, which can be nothing at all.
    pub fn key(&self, k: &Key) -> Option<Option<Action>> {
        match (k, self) {
            (Key::Esc | Key::Ctrl('c'), Speaking::Listening { .. } | Speaking::Writing { .. }) => Some(Some(Action::Hush)),
            // It means "done" also a moment after the end that nobody saw: it approves and sends nothing.
            (Key::Enter | Key::Ctrl('t'), Speaking::Listening { .. } | Speaking::Writing { alone: true, .. } | Speaking::Ended) => Some(Some(Action::HeardOut)),
            // The message would leave without the words that are on their way.
            (Key::Enter | Key::Ctrl('t'), _) => Some(None),
            _ => None,
        }
    }

    pub fn line(&self, w: usize) -> Line {
        let clock = |t: &Instant| format!("{}:{:02}", t.elapsed().as_secs() / 60, t.elapsed().as_secs() % 60);
        let (what, more) = match self {
            Speaking::Listening { since, to } => (format!("{LISTENING} {}", clock(since)), format!("  to {}  ctrl+t: done  esc: throw away", fit(to, 30))),
            Speaking::Ended => (ENDED.into(), "  enter: go on".into()),
            Speaking::Writing { since, .. } => (format!("{WRITING} {}", clock(since)), "  esc: throw away".into()),
        };
        vec![colored(what.clone(), Color::Ember), dim(fit(&more, w.saturating_sub(what.chars().count())))]
    }

    /// Whether a line on the screen is one of these.
    pub fn is_line(l: &Line) -> bool {
        l.first().is_some_and(|s| [LISTENING, WRITING, ENDED].iter().any(|t| s.text.starts_with(t)))
    }
}

const LISTENING: &str = "  ● Listening";
const WRITING: &str = "  ○ Writing it down";
const ENDED: &str = "  ○ The recording ended by itself";

/// A message with its files. Those that its text does not name are named after it.
fn with_files(text: &str, files: &[Attachment]) -> String {
    let mut out = text.to_string();
    for (a, n) in files.iter().zip(1..) {
        let place = format!("[{} #{n}]", if a.is_picture() { "Image" } else { "PDF" });
        if !text.contains(&place) {
            out.push_str(&format!("\n{} {}", place, a.describe()));
        }
    }
    out.trim_start().to_string()
}

/// A key press, without the terminal library's types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Ctrl(char),
    Enter,
    Newline,
    Esc,
    Tab,
    BackTab,
    Backspace,
    Delete,
    DeleteWord,
    Up,
    Down,
    Left,
    Right,
    WordLeft,
    WordRight,
    Home,
    End,
}

struct Step {
    call: String,
    tool: String,
    input: Value,
    started: Instant,
    /// The lead agent that answered for the user.
    decided_by: Option<String>,
    /// It is running, not waiting for a decision.
    began: bool,
    /// Who allowed it.
    by: Option<Span>,
    /// Live output, then the final output.
    output: String,
    outcome: Option<ToolOutcome>,
    ms: u64,
    diffs: Vec<(String, String)>,
    subagent: Option<Subagent>,
}

struct Subagent {
    steps: usize,
    doing: String,
}

enum Block {
    User(String),
    Text(String),
    Step(Box<Step>),
    Lines(Vec<Line>),
    /// A change that somebody wants to read: all of it, with what is hidden in it.
    Diff(String),
}

/// A choice in a list: its name, what it is, and what follows.
pub type Choice = (String, String, Action);

/// Lists longer than this can be narrowed by typing.
const LONG: usize = 8;

#[derive(Clone)]
struct Ask {
    session: String,
    call: String,
    request: String,
    tool: String,
    input: Value,
    reason: String,
    /// The subagent asking.
    who: Option<String>,
    /// The whole call was too tall for the panel and was printed above it.
    printed: bool,
    since: Instant,
    sel: usize,
    /// Why not, while it is written.
    why: Option<Input>,
}

enum Answered {
    Ask(Box<Ask>),
    Form(Box<Form>),
}

impl Answered {
    fn request(&self) -> &str {
        match self {
            Answered::Ask(a) => &a.request,
            Answered::Form(f) => &f.request,
        }
    }
}

struct Pick {
    title: String,
    items: Vec<Choice>,
    /// Place in the items that are shown.
    sel: usize,
    /// What the items are narrowed to.
    typed: String,
}

impl Pick {
    fn shown(&self) -> Vec<&Choice> {
        let typed = self.typed.to_lowercase();
        self.items.iter().filter(|(n, d, _)| typed.split_whitespace().all(|t| n.to_lowercase().contains(t) || d.to_lowercase().contains(t))).collect()
    }
}

/// Facts shown in the header and status line.
#[derive(Clone, Debug, Default)]
pub struct Info {
    pub session: String,
    pub name: Option<String>,
    pub model: String,
    /// Where it works.
    pub workspace: String,
    /// The project, when it works in a copy of that.
    pub copy_of: Option<String>,
    pub sandbox: String,
    pub home: String,
    /// The Stewpot on another computer this is.
    pub remote: Option<String>,
}

impl Info {
    /// The folder the user named.
    pub fn project(&self) -> &str {
        self.copy_of.as_deref().unwrap_or(&self.workspace)
    }
}

pub struct App {
    pub info: Info,
    /// The session's commands that are made of a prompt.
    pub prompts: Vec<CommandInfo>,
    pub mode: Mode,
    pub input: Input,
    pub running: bool,
    /// Shown instead of the status while the link to another computer is down.
    pub offline: Option<String>,
    /// Whether the user is being listened to.
    pub speaking: Option<Speaking>,
    /// Show the message box. Off when running a single prompt.
    pub chat: bool,
    /// Answer approval requests with yes.
    pub approve_all: bool,
    blocks: VecDeque<Block>,
    /// Answer text that is still arriving, and how much of the message was already printed.
    stream: String,
    streamed: String,
    thinking: bool,
    /// The project's checks run.
    checking: bool,
    /// The commands that prepare its copy run.
    setting_up: bool,
    asks: VecDeque<Ask>,
    questions: VecDeque<Form>,
    /// The request answered last, until the answer has arrived.
    answered: Option<Answered>,
    /// The user writes why not: `true` once the request has ended meanwhile, and they were told.
    writing: Option<bool>,
    pick: Option<Pick>,
    /// Why the last side question has no answer. It is said by the log and by the call.
    unanswered: Option<String>,
    pub look: Look,
    /// The colours have to be read again. Also when the same theme is chosen: its file may have changed.
    pub repaint: bool,
    palette: usize,
    /// The other sessions whose requests are shown here, with the call that shows what each does, if there
    /// is one, and its name.
    subagents: HashMap<String, (String, String)>,
    /// This session is closed: it is read, and opened again when something is written.
    pub ended: bool,
    queued: Vec<Message>,
    turn_started: Instant,
    turn_usage: Usage,
    total: Usage,
    last_output: Option<(String, String)>,
    quit_asked: Option<Instant>,
    /// Whether the last block printed was a one-line step, which stay together.
    tight: bool,
    printed_any: bool,
    /// Ring the bell on the next draw.
    pub bell: bool,
}

pub fn mode_name(m: Mode) -> &'static str {
    match m {
        Mode::Plan => "plan",
        Mode::Manual => "manual",
        Mode::Auto => "auto",
        Mode::Dangerous => "dangerous",
    }
}

fn mode_help(m: Mode) -> &'static str {
    match m {
        Mode::Plan => "Look but do not change anything",
        Mode::Manual => "Ask you before anything that is not already allowed",
        Mode::Auto => "Let a reviewer model check what is not already allowed",
        Mode::Dangerous => "Run everything the deny rules do not forbid",
    }
}

fn mode_color(m: Mode) -> Color {
    match m {
        Mode::Plan => Color::Blue,
        Mode::Manual => Color::Herb,
        Mode::Auto => Color::Brand,
        Mode::Dangerous => Color::Red,
    }
}

pub fn count(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1000..=999_999 => format!("{:.1}k", n as f64 / 1000.0),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

fn duration(ms: u64) -> String {
    match ms {
        0..=99 => String::new(),
        100..=9_999 => format!("{:.1}s", ms as f64 / 1000.0),
        10_000..=59_999 => format!("{}s", ms / 1000),
        _ => format!("{}m {:02}s", ms / 60_000, ms / 1000 % 60),
    }
}

pub fn tokens_in(u: &Usage) -> u64 {
    u.input_tokens + u.cache_read_tokens + u.cache_write_tokens
}

fn text_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Line numbers and changes of a unified diff. `whole`: long lines go on below, and are not cut.
fn diff_lines(diff: &str, width: usize, max: usize, whole: bool) -> Vec<Line> {
    let mut out = vec![];
    let (mut old, mut new) = (0usize, 0usize);
    let digits = diff.lines().count().max(100).to_string().len().max(4);
    for l in diff.lines() {
        if l.starts_with("---") && old == 0 || l.starts_with("+++") && old == 0 && new == 0 {
            continue;
        }
        if let Some(h) = l.strip_prefix("@@ -") {
            let start = |s: &str| s.split([',', ' ']).next().and_then(|n| n.parse().ok()).unwrap_or(1);
            old = start(h);
            new = h.split_once('+').map_or(1, |(_, s)| start(s));
            if !out.is_empty() {
                out.push(vec![dim(format!("{:>digits$}", "⋮"))]);
            }
            continue;
        }
        let (n, sign, bg, body) = match l.chars().next() {
            Some('+') => (new, '+', Some(Color::AddBg), &l[1..]),
            Some('-') => (old, '-', Some(Color::DelBg), &l[1..]),
            Some(' ') => (new, ' ', None, &l[1..]),
            _ => continue,
        };
        if sign != '+' {
            old += 1;
        }
        if sign != '-' {
            new += 1;
        }
        let room = width.saturating_sub(digits + 3);
        let parts = if whole { chop(&[plain(clean(body))], room.max(1)).iter().map(|l| flatten(l)).collect() } else { vec![fit(&clean(body), room)] };
        for (i, body) in parts.into_iter().enumerate() {
            let pad = " ".repeat(room.saturating_sub(unicode_width::UnicodeWidthStr::width(body.as_str())));
            let st = Style { bg, ..Style::default() };
            let num = Style { bg, dim: bg.is_none(), ..Style::default() };
            let n = if i == 0 { n.to_string() } else { String::new() };
            out.push(vec![span(format!("{n:>digits$} {sign} "), num), span(if bg.is_some() { body + &pad } else { body }, st)]);
        }
    }
    if out.len() > max {
        let more = out.len() - max;
        out.truncate(max);
        out.push(vec![dim(format!("{:>digits$} {more} more lines", "…"))]);
    }
    out
}

pub fn diff_stat(diff: &str) -> (usize, usize) {
    let body = || diff.lines().skip_while(|l| !l.starts_with("@@"));
    (body().filter(|l| l.starts_with('+')).count(), body().filter(|l| l.starts_with('-')).count())
}

impl App {
    pub fn new(info: Info, mode: Mode) -> Self {
        App {
            info,
            prompts: vec![],
            mode,
            input: Input::default(),
            running: false,
            offline: None,
            speaking: None,
            chat: true,
            approve_all: false,
            blocks: VecDeque::new(),
            stream: String::new(),
            streamed: String::new(),
            thinking: false,
            checking: false,
            setting_up: false,
            asks: VecDeque::new(),
            questions: VecDeque::new(),
            answered: None,
            writing: None,
            pick: None,
            unanswered: None,
            look: Look::default(),
            repaint: false,
            palette: 0,
            subagents: HashMap::new(),
            ended: false,
            queued: vec![],
            turn_started: Instant::now(),
            turn_usage: Usage::default(),
            total: Usage::default(),
            last_output: None,
            quit_asked: None,
            tight: false,
            printed_any: false,
            bell: false,
        }
    }

    fn short_path(&self, p: &str) -> String {
        let p = clean(p);
        if let Some(r) = p.strip_prefix(&self.info.workspace) {
            if let Some(r) = r.strip_prefix('/') {
                return r.into();
            }
            if r.is_empty() {
                return ".".into();
            }
        }
        self.home_path(&p)
    }

    fn home_path(&self, p: &str) -> String {
        match p.strip_prefix(&self.info.home) {
            Some(r) if !self.info.home.is_empty() && r.starts_with('/') => format!("~{r}"),
            _ => p.into(),
        }
    }

    fn model_name(&self) -> &str {
        self.info.model.rsplit('/').next().unwrap_or_default()
    }

    /// The pot, and what this session is.
    pub fn header(&mut self) {
        // Drawn with backgrounds where it can be: many terminals leave gaps between block characters.
        let e = |s: &str| colored(s, Color::Brand);
        let body = |s: &str| span(s, Style { fg: Some(Color::Ink), bg: Some(Color::Brand), bold: true, ..Style::default() });
        let mut title = vec![bold("stewpot"), dim(concat!(" ", env!("CARGO_PKG_VERSION")))];
        if let Some(r) = &self.info.remote {
            title.push(dim(format!("  on {}", clean(r))));
        }
        if let Some(n) = &self.info.name {
            title.push(dim(format!("  {}", clean(n))));
        }
        let mut lines = vec![
            vec![e("     ▄▄       ")],
            vec![e(" ▄▄▄▄▄▄▄▄▄▄   ")],
            vec![e("▄"), body("   ❯_     "), e("▄  ")],
            vec![plain(" "), body("          "), plain("   ")],
        ];
        lines[0].extend(title);
        lines[1].push(plain(self.model_name().to_string()));
        lines[2].push(plain(self.home_path(&clean(self.info.project()))));
        if self.info.copy_of.is_some() {
            lines[2].push(dim(", in an own copy"));
        }
        lines[3].push(if self.info.sandbox == "none" {
            colored("No sandbox: commands run with all your permissions", Color::Red)
        } else {
            dim(format!("{} mode, commands sandboxed by {}", mode_name(self.mode), self.info.sandbox))
        });
        self.blocks.push_back(Block::Lines(lines));
    }

    /// Whether a list of choices is open, which needs no cursor.
    pub fn choosing(&self) -> bool {
        !self.asks.is_empty() || self.questions.front().map_or(self.pick.is_some() || !self.chat, |q| !q.typing())
    }

    pub fn note(&mut self, text: &str) {
        self.say(vec![dim(clean(text))]);
    }
    pub fn error(&mut self, text: &str) {
        self.say(vec![colored(clean(text), Color::Red)]);
    }
    pub fn say(&mut self, line: Line) {
        self.finish_stream();
        self.blocks.push_back(Block::Lines(vec![line]));
    }
    pub fn table(&mut self, rows: &[(String, String)]) {
        let w = rows.iter().map(|(a, _)| a.chars().count()).max().unwrap_or(0) + 2;
        let lines = rows.iter().map(|(a, b)| vec![bold(format!("{a:w$}")), plain(clean(b))]).collect();
        self.blocks.push_back(Block::Lines(lines));
    }
    pub fn sessions(&mut self, items: Vec<(String, String, String)>) {
        self.pick("Switch to a session", items.into_iter().map(|(id, name, when)| (name, when, Action::Resume(id))).collect(), 0);
    }

    /// Let the user choose one of these. The texts may be of anyone.
    pub fn pick(&mut self, title: &str, items: Vec<Choice>, sel: usize) {
        let items = items.into_iter().map(|(n, d, a)| (reveal(&n), reveal(&d), a)).collect();
        self.pick = Some(Pick { title: clean(title), items, sel, typed: String::new() });
    }

    /// Ask for a yes. The no comes first, so a key that was meant for something else does no harm.
    pub fn confirm(&mut self, title: &str, yes: &str, then: Then) {
        self.pick(title, vec![("No".into(), "Leave everything as it is".into(), Action::Then(Then::Leave)), ("Yes".into(), yes.into(), Action::Then(then))], 0);
    }

    /// A change to read, under a line that says of what.
    pub fn diff(&mut self, of: &str, diff: &str) {
        self.say(vec![bold(clean(of))]);
        if !diff.trim().is_empty() {
            self.blocks.push_back(Block::Diff(crate::review::lines(diff)));
        }
    }

    /// There is no answer to a side question. Said once, although it comes twice.
    pub fn no_answer(&mut self, why: &str) {
        if self.unanswered.take_if(|w| w == why).is_none() {
            self.error(&format!("No answer on the side: {why}"));
            self.unanswered = Some(why.into());
        }
    }

    fn step(&mut self, call: Option<&str>) -> Option<&mut Step> {
        let call = call?;
        self.blocks.iter_mut().rev().find_map(|b| match b {
            Block::Step(s) if s.call == call => Some(&mut **s),
            _ => None,
        })
    }

    /// Everything streamed so far is a finished piece of text.
    fn finish_stream(&mut self) {
        let t = std::mem::take(&mut self.stream);
        self.streamed.push_str(&t);
        if !t.trim().is_empty() {
            self.blocks.push_back(Block::Text(t));
        }
        self.thinking = false;
    }

    /// Take in an event. `live` is false for the history of a resumed session. Returns a subagent
    /// session to subscribe to.
    pub fn event(&mut self, e: &Event, live: bool) -> Option<String> {
        if let EventKind::ApprovalResolved { request_id, .. } | EventKind::QuestionResolved { request_id, .. } = &e.kind {
            self.answered.take_if(|a| a.request() == request_id);
        }
        if e.session_id.0 != self.info.session {
            return self.subagent_event(e, live);
        }
        let call = e.call_id.as_deref();
        match &e.kind {
            EventKind::SessionStarted { sandbox, model, mode, telemetry, .. } => {
                if let Some(t) = telemetry.as_ref().filter(|_| live) {
                    self.note(&crate::run::managed(t));
                }
                self.info.sandbox = sandbox.clone();
                self.info.model = model.clone();
                self.mode = *mode;
            }
            k @ EventKind::ConfigLoaded { server: Some(_), .. } => {
                if let Some((told, bad)) = stewpot_protocol::server_shown(k) {
                    let told = clean(&told);
                    if bad { self.say(vec![colored(told, Color::Ember)]) } else { self.note(&told) }
                }
            }
            EventKind::ConfigLoaded { skipped, .. } if live => {
                for s in skipped {
                    let line = format!("Skipped {s}");
                    // Something that protected the user does not any more.
                    if s.contains(stewpot_core::import::CHANGED) { self.say(vec![colored(clean(&line), Color::Ember)]) } else { self.note(&line) }
                }
            }
            EventKind::TurnStarted { text, attachments, .. } => {
                self.running = true;
                self.turn_started = Instant::now();
                self.turn_usage = Usage::default();
                self.streamed.clear();
                // Typed in the last instant of a turn, it starts this one.
                if let Some(i) = self.queued.iter().position(|q| q.text == *text) {
                    self.queued.remove(i);
                }
                self.user(&with_files(text, attachments), e.provenance);
                attachments.iter().flat_map(|a| a.notes.iter().map(|n| format!("{}: {n}", a.name))).for_each(|n| self.note(&n));
            }
            EventKind::InputAdded { text, attachments } => {
                if let Some(i) = self.queued.iter().position(|q| q.text == *text) {
                    self.queued.remove(i);
                }
                self.user(&with_files(text, attachments), e.provenance);
                attachments.iter().flat_map(|a| a.notes.iter().map(|n| format!("{}: {n}", a.name))).for_each(|n| self.note(&n));
            }
            EventKind::ModelDelta { thinking: true, .. } => self.thinking = true,
            EventKind::ModelDelta { text, .. } => {
                self.thinking = false;
                self.stream.push_str(text);
            }
            EventKind::ModelMessage { message, .. } => {
                let full: String = message
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                // The stored message is what counts; the stream only showed it early.
                self.stream = full.strip_prefix(self.streamed.as_str()).unwrap_or(if self.streamed.is_empty() { &full } else { &self.stream }).to_string();
                self.finish_stream();
                self.streamed.clear();
            }
            EventKind::UsageUpdated { call, total, .. } => {
                self.turn_usage.add(call);
                self.total = *total;
            }
            EventKind::ToolRequested { tool, input, .. } => {
                self.finish_stream();
                self.blocks.push_back(Block::Step(Box::new(Step {
                    call: call.unwrap_or_default().into(),
                    tool: tool.clone(),
                    input: input.clone(),
                    started: Instant::now(),
                    began: false,
                    decided_by: None,
                    by: None,
                    output: String::new(),
                    outcome: None,
                    ms: 0,
                    diffs: vec![],
                    subagent: None,
                })));
            }
            EventKind::PolicyDecided { decision: DecisionKind::Approved, source, rule, .. } => {
                let by = match source {
                    DecisionSource::ReadOnlyAuto => dim("read-only"),
                    DecisionSource::AllowRule => dim(format!("rule {}", clean(rule.as_deref().unwrap_or("")))),
                    DecisionSource::Reviewer => dim("reviewer said yes"),
                    DecisionSource::User => dim("you said yes"),
                    DecisionSource::Hook => dim(format!("hook {}", clean(rule.as_deref().unwrap_or("")))),
                    DecisionSource::DangerousMode => colored("not checked", Color::Red),
                    _ => dim(""),
                };
                if let Some(s) = self.step(call) {
                    s.by = Some(match (&s.decided_by, source) {
                        (Some(who), DecisionSource::User) => dim(format!("{who} said yes")),
                        _ => by,
                    });
                }
            }
            EventKind::ToolStarted { .. } => {
                if let Some(s) = self.step(call) {
                    s.started = Instant::now();
                    s.began = true;
                }
            }
            EventKind::ToolOutputChunk { chunk } => {
                if let Some(s) = self.step(call) {
                    s.output.push_str(chunk);
                }
            }
            EventKind::FileChanged { change } => {
                let path = self.short_path(&change.path);
                match self.step(call) {
                    Some(s) => s.diffs.push((path, change.diff.clone())),
                    None => self.note(&format!("{path} changed")),
                }
            }
            EventKind::ToolFinished { tool, outcome, output, duration_ms, page, .. } => {
                if *page {
                    self.note("This result comes with a page, which the web and desktop apps show.");
                }
                if let Some(s) = self.step(call) {
                    s.outcome = Some(*outcome);
                    s.output = output.clone();
                    // The engine's figure includes the time spent waiting for a decision.
                    s.ms = if live && s.began { s.started.elapsed().as_millis() as u64 } else { *duration_ms };
                    let title = flatten(&step_title(self, call.unwrap_or_default()));
                    self.last_output = Some((title, output.clone()));
                } else {
                    self.last_output = Some((tool.clone(), output.clone()));
                }
            }
            EventKind::ApprovalRequested { .. } | EventKind::QuestionRequested { .. } if live => self.ask(e, None),
            EventKind::ApprovalResolved { request_id, timed_out, by, reason, .. } => {
                if let Some(by) = by {
                    let why = fit(&clean(reason.as_deref().unwrap_or_default()), 200);
                    self.note(&format!("{} decided: {why}", clean(by)));
                    if let Some(s) = self.step(call) {
                        s.decided_by = Some(clean(by));
                    }
                }
                self.asks.retain(|a| a.request != *request_id);
                if *timed_out && live {
                    self.note("Nobody answered in time, so the call was refused.");
                }
            }
            EventKind::QuestionResolved { request_id, by, .. } => self.answered(request_id, by.as_deref()),
            EventKind::SubagentStarted { subagent, name, .. } => {
                if let Some(s) = self.step(call) {
                    s.subagent = Some(Subagent { steps: 0, doing: "starting".into() });
                }
                self.subagents.insert(subagent.0.clone(), (call.unwrap_or_default().into(), clean(name)));
                return live.then(|| subagent.0.clone());
            }
            EventKind::SessionClosed {} if live => {
                self.ended = true;
                if self.chat {
                    self.note("This session was closed. Write to it to go on.");
                }
            }
            EventKind::ModeChanged { to, .. } => self.mode = *to,
            EventKind::CheckpointCreated { not_kept, .. } if !not_kept.is_empty() => self.note(&clean(&crate::rewind::not_kept(not_kept))),
            EventKind::CheckpointRestored { files, conflicts, .. } => {
                let left = if conflicts.is_empty() { String::new() } else { format!("; {} left as they are, because someone else changed them", conflicts.len()) };
                self.note(&format!("Rewound: {} restored{left}.", stewpot_core::plural(files.len(), "file")));
            }
            EventKind::WorkspaceConflict { detail, .. } => self.note(&fit(&clean(detail), 400)),
            EventKind::ContextUntrusted { source, after_untrusted } => self.note(&crate::run::read_untrusted(source, *after_untrusted)),
            EventKind::NetworkRefused { host, rule } => self.note(&crate::run::not_reached(host, rule)),
            EventKind::GuardrailChecked { at, tool, results, .. } => {
                if let Some(told) = crate::guardrails::told(*at, tool.as_deref(), results) {
                    self.note(&format!("Guardrail, {told}."));
                }
            }
            k @ EventKind::LspDiagnostics { .. } => {
                if let Some((told, bad)) = stewpot_protocol::lsp_shown(k) {
                    let told = clean(&told);
                    if bad { self.say(vec![colored(told, Color::Ember)]) } else { self.note(&told) }
                }
            }
            k @ EventKind::ChecksFinished { .. } => {
                self.checking = false;
                if let Some((told, bad)) = stewpot_protocol::checks_shown(k) {
                    let told = clean(&told);
                    if bad { self.say(vec![colored(told, Color::Ember)]) } else { self.note(&told) }
                }
            }
            EventKind::ChecksStarted { .. } => self.checking = true,
            EventKind::InstructionsLoaded { path, again, .. } => self.note(&format!("Follows {path}{}", if *again { ", which changed" } else { "" })),
            EventKind::SideQuestionAnswered { question, answer, problem } => {
                match (answer, problem) {
                    (Some(a), _) => {
                        self.say(vec![bold("Asked on the side: "), plain(fit(&clean(question), 200))]);
                        self.blocks.push_back(Block::Text(a.clone()));
                        self.note("The agent sees neither the question nor the answer.");
                    }
                    (None, Some(why)) if live => self.no_answer(why),
                    _ => {}
                }
            }
            EventKind::SetupStarted { .. } => self.setting_up = true,
            k @ EventKind::SetupFinished { results, .. } => {
                self.setting_up = false;
                if let Some((told, bad)) = stewpot_protocol::setup_shown(k) {
                    let told = clean(&told);
                    if bad { self.say(vec![colored(told, Color::Ember)]) } else { self.note(&told) }
                }
                for l in results.iter().flat_map(|r| crate::run::ending(&r.output)) {
                    self.note(&l);
                }
            }
            EventKind::SensitiveFound { found } => self.note(&format!("Sensitive: {}.", crate::masking::told(found))),
            EventKind::BudgetExceeded { budget, limit, .. } => self.error(&format!("Reached the {budget} budget of {limit}.")),
            EventKind::ContextCompacted { before_tokens, after_tokens, problem, .. } => {
                if let Some(why) = problem {
                    self.note(&format!("The model wrote the summary: {}.", fit(&clean(why), 200)));
                }
                self.note(&format!("Summarised earlier messages to make room: {} to {} tokens.", count(*before_tokens), count(*after_tokens)));
            }
            EventKind::ContextChanged { seqs, state } => self.note(&crate::usage::changed(seqs, *state)),
            EventKind::Error { message, .. } => self.error(message),
            EventKind::HookRan { hook, outcome, message, .. } if message.is_some() || matches!(outcome.as_str(), "reject" | "failed" | "narrow") => {
                let why = message.as_deref().map(|m| format!(". {}", fit(&clean(m), 200))).unwrap_or_default();
                self.note(&format!("Hook {}: {outcome}{why}", fit(&clean(hook), 80)));
            }
            EventKind::SkillLoaded { name, .. } => self.note(&format!("Using the {name} skill.")),
            EventKind::MessageReceived { from, text, .. } => self.note(&format!("Message from {from}: {}", fit(&clean(text), 200))),
            EventKind::TimerFired { note, .. } => self.note(&format!("Timer: {note}")),
            EventKind::TimerSet { fires_at, note, .. } => self.note(&format!("Timer set for {fires_at}: {note}")),
            EventKind::TaskUpdated { task } if task.state.is_terminal() => {
                self.note(&format!("Background task {}: {}", format!("{:?}", task.state).to_lowercase(), task.title));
            }
            // Named, or it would look like words of Stewpot.
            EventKind::UiBlock { tool, fallback_text, .. } => self.note(&format!("From {}:\n{fallback_text}", fit(&clean(tool), 80))),
            EventKind::TurnFinished { reason, result, structured } => self.turn_finished(reason, result.as_deref(), structured.as_ref(), live),
            _ => {}
        }
        None
    }

    fn user(&mut self, text: &str, from: Provenance) {
        self.finish_stream();
        if from == Provenance::User {
            self.blocks.push_back(Block::User(clean(text)));
        } else if from == Provenance::Command {
            self.note(&format!("The text of the command goes with it, {}.", stewpot_core::plural(text.lines().count().saturating_sub(1), "line")));
        } else {
            self.note(text);
        }
    }

    fn turn_finished(&mut self, reason: &str, result: Option<&str>, structured: Option<&Value>, live: bool) {
        self.finish_stream();
        // A step without a result will not get one any more.
        for b in &mut self.blocks {
            if let Block::Step(s) = b {
                s.outcome.get_or_insert(ToolOutcome::Cancelled);
            }
        }
        self.asks.retain(|a| a.who.is_some());
        self.running = false;
        self.checking = false;
        self.setting_up = false;
        if let Some(s) = structured {
            self.blocks.push_back(Block::Text(format!("```\n{}\n```", serde_json::to_string_pretty(s).unwrap_or_default())));
        }
        if reason != "end_turn" {
            let text = match (reason, result) {
                (_, Some(r)) => r.to_string(),
                ("interrupted", _) => "Stopped. Tell Stewpot what to do instead.".into(),
                ("shutdown" | "error", _) => "This turn did not finish. Say \"continue\" to go on from here.".into(),
                (r, _) => format!("The turn ended early: {r}."),
            };
            self.say(vec![colored(clean(&text), Color::Ember)]);
        } else if live {
            let u = &self.turn_usage;
            let took = duration(self.turn_started.elapsed().as_millis() as u64);
            let took = if took.is_empty() { "Done".into() } else { format!("Done in {took}") };
            self.note(&format!("{took}, {} tokens in and {} out", count(tokens_in(u)), count(u.output_tokens)));
        }
    }

    /// Go to another session. Requests of this one stay, as those of its subagents do.
    pub fn leave(&mut self, to: Info, mode: Mode) {
        self.finish_stream();
        // What still runs is shown again on coming back.
        self.blocks.retain(|b| !matches!(b, Block::Step(s) if s.outcome.is_none()));
        let (from, name) = (self.info.session.clone(), clean(self.info.name.as_deref().unwrap_or("the other session")));
        self.asks.iter_mut().filter(|a| a.session == from).for_each(|a| a.who = Some(name.clone()));
        self.questions.iter_mut().filter(|q| q.session == from).for_each(|q| q.who = Some(name.clone()));
        self.subagents.insert(from, (String::new(), name));
        self.subagents.remove(&to.session);
        // Its history brings its own back.
        self.asks.retain(|a| a.session != to.session);
        self.questions.retain(|q| q.session != to.session);
        (self.info, self.mode) = (to, mode);
        (self.running, self.ended, self.thinking, self.checking, self.setting_up) = (false, false, false, false, false);
        (self.total, self.turn_usage) = (Usage::default(), Usage::default());
        self.queued.clear();
        self.streamed.clear();
    }

    /// A subagent that works, from before this session was shown here.
    pub fn knows(&mut self, session: &str, name: &str) {
        self.subagents.entry(session.into()).or_insert_with(|| (String::new(), clean(name)));
    }

    fn subagent_event(&mut self, e: &Event, live: bool) -> Option<String> {
        let (call, name) = self.subagents.get(&e.session_id.0).cloned()?;
        match &e.kind {
            EventKind::SubagentStarted { subagent, name, .. } if live => {
                if subagent.0 == self.info.session {
                    self.ended = false;
                } else {
                    self.knows(&subagent.0, name);
                }
                return Some(subagent.0.clone());
            }
            EventKind::ToolRequested { tool, input, .. } => {
                let (verb, what) = self.describe(tool, input);
                let doing = format!("{verb} {}", fit(&what, 200));
                if let Some(c) = self.step(Some(&call)).and_then(|s| s.subagent.as_mut()) {
                    c.steps += 1;
                    c.doing = doing;
                }
            }
            EventKind::ModelDelta { thinking: false, .. } => {
                if let Some(c) = self.step(Some(&call)).and_then(|s| s.subagent.as_mut()) {
                    c.doing = "writing its answer".into();
                }
            }
            EventKind::ApprovalRequested { .. } | EventKind::QuestionRequested { .. } => {
                self.ask(e, Some(name));
            }
            EventKind::ApprovalResolved { request_id, .. } => self.asks.retain(|a| a.request != *request_id),
            EventKind::QuestionResolved { request_id, by, .. } => self.answered(request_id, by.as_deref()),
            // Not when its work for its lead ends: the user may have it do more.
            EventKind::SessionClosed {} => {
                self.asks.retain(|a| a.session != e.session_id.0);
                self.questions.retain(|q| q.session != e.session_id.0);
            }
            _ => {}
        }
        None
    }

    fn answered(&mut self, request: &str, by: Option<&str>) {
        self.questions.retain(|a| a.request != *request);
        if let Some(by) = by {
            self.note(&format!("{} answered the question.", clean(by)));
        }
    }

    /// A request that was open before this session was shown here.
    pub fn reopen(&mut self, e: &Event) {
        let who = self.subagents.get(&e.session_id.0).map(|s| s.1.clone());
        self.ask(e, who);
    }

    /// The last answer arrived, or (`false`) it may not have: then the request is shown again.
    pub fn delivered(&mut self, yes: bool) {
        match self.answered.take().filter(|_| !yes) {
            Some(Answered::Ask(mut a)) if self.asks.iter().all(|b| b.request != a.request) => {
                a.since = Instant::now();
                self.asks.push_front(*a);
            }
            Some(Answered::Form(mut f)) if self.questions.iter().all(|b| b.request != f.request) => {
                f.since = Instant::now();
                self.questions.push_front(*f);
            }
            _ => {}
        }
    }

    /// A message for the running turn did not get through: put it back in the box.
    pub fn unqueue(&mut self, m: &Message) {
        self.queued.retain(|q| q != m);
        if self.input.is_empty() {
            self.input.restore(m);
        }
    }

    fn ask(&mut self, e: &Event, who: Option<String>) {
        // Asked again after a restart.
        if let EventKind::ApprovalRequested { request_id, .. } = &e.kind {
            self.asks.retain(|a| a.request != *request_id);
        }
        let session = e.session_id.0.clone();
        match &e.kind {
            EventKind::ApprovalRequested { request_id, tool, input, reason, lead, .. } => {
                let reason = match lead {
                    Some(l) => format!("{reason}; {} was asked too", clean(l)),
                    None => reason.clone(),
                };
                self.asks.push_back(Ask {
                    session,
                    call: e.call_id.clone().unwrap_or_default(),
                    request: request_id.clone(),
                    tool: tool.clone(),
                    input: input.clone(),
                    reason,
                    who,
                    printed: false,
                    since: Instant::now(),
                    sel: 0,
                    why: None,
                });
            }
            EventKind::QuestionRequested { request_id, question, server, fields, url, lead, .. } => {
                // Its lead agent left it to the user. What they have filled in stays.
                if let Some(q) = self.questions.iter_mut().find(|q| q.request == *request_id) {
                    q.lead = lead.clone();
                    return;
                }
                let mut q = Form::new(&session, request_id, who, server.as_deref(), question, fields, url.as_deref());
                q.lead = lead.clone();
                self.questions.push_back(q);
            }
            _ => return,
        }
        self.bell = true;
    }

    /// Approvals to give without asking (`--approve-all`). Never answers to questions.
    pub fn automatic(&mut self) -> Vec<Action> {
        if !self.approve_all {
            return vec![];
        }
        self.bell = !self.questions.is_empty();
        self.asks.drain(..).map(|a| Action::Approve { session: a.session, request: a.request, decision: "allow_once", reason: None }).collect()
    }

    /// A step in words: what it does, and to what.
    fn describe(&self, tool: &str, input: &Value) -> (&'static str, String) {
        let path = || self.short_path(text_of(input, "path"));
        match tool {
            "core.shell" => {
                // Models like to go where they already are.
                let command = clean(text_of(input, "command"));
                let here = format!("cd {} && ", self.info.workspace);
                ("Run", command.strip_prefix(&here).unwrap_or(&command).to_string())
            }
            "core.read" => ("Read", path()),
            "core.edit" if text_of(input, "old_string").is_empty() => ("Write", path()),
            "core.edit" => ("Edit", path()),
            "core.search" => {
                let at = if text_of(input, "path").is_empty() { String::new() } else { format!(" in {}", path()) };
                ("Search", format!("/{}/{at}", clean(text_of(input, "pattern"))))
            }
            "core.lsp" => {
                let about = [text_of(input, "query"), text_of(input, "symbol")].iter().filter(|t| !t.is_empty()).map(|t| clean(t)).collect::<String>();
                let at = if text_of(input, "path").is_empty() { String::new() } else { path() };
                ("Look up", [clean(&text_of(input, "operation").replace('_', " ")), about, at].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" "))
            }
            "core.agent" => ("Agent", format!("{} {}", clean(text_of(input, "agent")), clean(text_of(input, "task"))).trim().to_string()),
            "core.skill" => ("Skill", clean(text_of(input, "name"))),
            "core.message" => ("Message", format!("{}: {}", clean(text_of(input, "to")), clean(text_of(input, "text")))),
            "core.memory_read" => ("Recall", compact(input)),
            "core.memory_write" => ("Remember", compact(input)),
            "core.timer" => ("Timer", compact(input)),
            "core.schedule" => ("Schedule", format!("{}, {}", clean(text_of(input, "name")), clean(text_of(input, "when")))),
            // What another agent says about its own tool.
            "external.reported" => ("Did", external_call(input)),
            "external.permission" => ("Asks", external_call(input)),
            _ => ("Use", format!("{} {}", clean(tool), compact(input))),
        }
    }

    fn render_step(&self, s: &Step, w: usize, live: bool) -> Vec<Line> {
        let (glyph, color) = match s.outcome {
            None => ("◌", Color::Blue),
            Some(ToolOutcome::Ok) => ("●", Color::Herb),
            Some(ToolOutcome::Rejected) => ("✗", Color::Red),
            Some(_) => ("!", Color::Red),
        };
        let title = step_title_of(self, s);
        // On the right: who allowed it, and how long it took.
        let mut tag: Line = vec![];
        if let Some(by) = &s.by {
            tag.push(by.clone());
        }
        let ms = if s.outcome.is_some() { s.ms } else if !s.began { 0 } else { s.started.elapsed().as_millis() as u64 };
        let took = duration(ms);
        if !took.is_empty() {
            tag.push(dim(format!("  {took}")));
        }
        let tag_w = width(&tag);
        let room = w.saturating_sub(tag_w + 4).max(20);
        let mut head = wrap(&title, room);
        // What a subagent was told is long, and its answer matters more.
        let most = if s.tool == "core.agent" { 1 } else { 3 };
        if head.len() > most {
            head.truncate(most);
            if let Some(l) = head.last_mut() {
                l.push(dim("…"));
            }
        }
        if let Some(first) = head.first_mut() {
            let pad = (w.saturating_sub(2)).saturating_sub(width(first) + tag_w);
            if pad > 0 && tag_w > 0 {
                first.push(plain(" ".repeat(pad)));
                first.extend(tag);
            }
        }
        let mut out = prefix(head, vec![colored(glyph, color), plain(" ")], vec![plain("  ")]);
        let body = self.step_body(s, w.saturating_sub(4), live);
        out.extend(prefix(body, vec![dim("  │ ")], vec![dim("  │ ")]));
        out
    }

    fn step_body(&self, s: &Step, w: usize, live: bool) -> Vec<Line> {
        let text = clean(&s.output).replace(&format!("{}/", self.info.workspace), "");
        let one = |t: String, c: Color| wrap(&[colored(t, c)], w);
        match s.outcome {
            Some(ToolOutcome::Rejected) => {
                let why = text.split_once("): ").map_or(text.as_str(), |(_, r)| r).trim();
                let who = if text.contains("(User)") { "You said no" } else if text.contains("(Reviewer)") { "The reviewer said no" } else { "Blocked" };
                return one(if why.is_empty() || who == "You said no" { s.decided_by.as_ref().map_or(who.into(), |b| format!("{b} said no")) } else { format!("{who}: {why}") }, Color::Red);
            }
            Some(ToolOutcome::Cancelled) => return vec![vec![dim("Stopped")]],
            _ => {}
        }
        let mut out = vec![];
        for (_, d) in &s.diffs {
            out.extend(diff_lines(d, w, DIFF_LINES, false));
        }
        if let Some(c) = &s.subagent {
            if s.outcome.is_none() {
                let steps = if c.steps == 1 { "1 step".into() } else { format!("{} steps", c.steps) };
                return vec![vec![dim(fit(&format!("{steps}, now: {}", c.doing), w))]];
            }
        }
        if !s.diffs.is_empty() && s.outcome != Some(ToolOutcome::Error) {
            return out;
        }
        let quiet = matches!(s.tool.as_str(), "core.read" | "core.search" | "core.lsp" | "core.skill" | "core.memory_read");
        if quiet && s.outcome == Some(ToolOutcome::Ok) {
            return out;
        }
        if s.tool == "core.agent" && s.outcome == Some(ToolOutcome::Ok) {
            // After "Subagent x (session …) finished:". The start of an answer says the most.
            let answer = text.split_once('\n').map_or("", |(_, a)| a);
            let mut rows: Vec<Line> = markdown(answer, w).into_iter().filter(|l| width(l) > 0).collect();
            if rows.len() > OUTPUT_LINES + 1 {
                let more = rows.len() - OUTPUT_LINES;
                rows.truncate(OUTPUT_LINES);
                rows.push(vec![dim(format!("… {more} more lines"))]);
            }
            return rows;
        }
        let mut lines: Vec<&str> = text.lines().collect();
        // The exit code matters only when it is not zero.
        lines.retain(|l| !l.trim().is_empty() && *l != "[exit 0]" && *l != "(no output)");
        let failed = s.outcome.is_some_and(|o| o != ToolOutcome::Ok);
        let max = if live && s.outcome.is_none() { 3 } else { OUTPUT_LINES };
        // The end of a command's output says how it went.
        let hidden = if lines.len() > max + 1 { lines.len() - max } else { 0 };
        let rows: Vec<Line> = lines[hidden..]
            .iter()
            .map(|l| {
                let exit = failed && l.starts_with("[exit ");
                let l = fit(l.trim_end(), w);
                vec![if exit { colored(l, Color::Red) } else { dim(l) }]
            })
            .collect();
        if hidden > 0 {
            out.push(vec![dim(format!("… {hidden} more lines (ctrl+o)"))]);
        }
        out.extend(rows);
        if s.outcome == Some(ToolOutcome::Timeout) {
            out.extend(one("Took too long and was stopped".into(), Color::Red));
        }
        out
    }

    fn render(&self, b: &Block, w: usize, live: bool) -> Vec<Line> {
        let gutter = || vec![plain("  ")];
        match b {
            Block::User(t) => {
                let st = Style { bg: Some(Color::UserBg), ..Style::default() };
                let mark = Style { fg: Some(Color::Brand), bold: true, ..st };
                let lines = prefix(wrap(&[span(t.clone(), st)], w.saturating_sub(3)), vec![span("❯ ", mark)], vec![span("  ", st)]);
                lines
                    .into_iter()
                    .map(|mut l| {
                        let pad = w.saturating_sub(width(&l));
                        l.push(span(" ".repeat(pad), st));
                        l
                    })
                    .collect()
            }
            Block::Text(t) => prefix(markdown(t, w.saturating_sub(2)), gutter(), gutter()),
            Block::Step(s) => self.render_step(s, w, live),
            Block::Diff(d) => diff_lines(d, w, usize::MAX, true),
            Block::Lines(l) => l.iter().flat_map(|l| prefix(wrap(l, w.saturating_sub(2)), gutter(), gutter())).collect(),
        }
    }

    /// Lines that will not change any more, to be printed for good.
    pub fn done(&mut self, w: usize, height: usize) -> Vec<Line> {
        let mut out = vec![];
        while let Some(b) = self.blocks.front() {
            if matches!(b, Block::Step(s) if s.outcome.is_none()) {
                break;
            }
            let lines = self.render(b, w, false);
            let tight = matches!(b, Block::Step(_)) && lines.len() == 1;
            if self.printed_any && !(tight && self.tight) {
                out.push(vec![]);
            }
            self.tight = tight;
            self.printed_any = true;
            out.extend(lines);
            self.blocks.pop_front();
        }
        // Finished paragraphs of an answer that is still arriving.
        if self.blocks.is_empty() {
            if let Some(i) = paragraph_end(&self.stream) {
                let rest = self.stream.split_off(i);
                let t = std::mem::replace(&mut self.stream, rest);
                self.streamed.push_str(&t);
                self.blocks.push_back(Block::Text(t));
                out.extend(self.done(w, height));
            }
        }
        // A call too long for the panel is printed whole, so nothing is approved unseen. Its own step is open, and that of
        // the lead whose subagent asks, so this waits for neither.
        if self.asks.front().is_some_and(|a| !a.printed) {
            let body = self.ask_body(&self.asks[0], w.saturating_sub(4));
            if body.len() > ask_room(height) {
                self.asks[0].printed = true;
                out.push(vec![]);
                out.push(vec![colored("  This is the whole call you are asked about:", Color::Ember)]);
                out.extend(prefix(body, vec![dim("  │ ")], vec![dim("  │ ")]));
            }
        }
        // The same for a question.
        if let Some(q) = self.questions.front_mut().filter(|q| !q.printed) {
            let body = q.body(w.saturating_sub(4));
            if body.len() > ask_room(height) {
                q.printed = true;
                out.push(vec![]);
                out.push(vec![colored("  This is the whole question:", Color::Ember)]);
                out.extend(prefix(body, vec![dim("  │ ")], vec![dim("  │ ")]));
            }
        }
        out
    }

    /// Everything a call would do, with nothing cut or hidden.
    fn ask_body(&self, a: &Ask, w: usize) -> Vec<Line> {
        let show = |t: &str, c: Option<Color>| chop(&[span(reveal(t), Style { fg: c, ..Style::default() })], w);
        let mut out = vec![];
        let mut rest = a.input.clone();
        let mut skip = |keys: &[&str]| {
            if let Some(o) = rest.as_object_mut() {
                keys.iter().for_each(|k| {
                    o.remove(*k);
                });
            }
        };
        match a.tool.as_str() {
            "core.shell" => {
                out.extend(show(text_of(&a.input, "command"), Some(Color::Code)));
                skip(&["command"]);
            }
            "core.edit" => {
                out.extend(show(text_of(&a.input, "path"), None));
                for (key, sign, bg) in [("old_string", "- ", Color::DelBg), ("new_string", "+ ", Color::AddBg)] {
                    let t = reveal(text_of(&a.input, key));
                    if !t.is_empty() {
                        let st = Style { bg: Some(bg), ..Style::default() };
                        out.extend(t.lines().flat_map(|l| prefix(chop(&[span(l, st)], w.saturating_sub(2)), vec![span(sign, st)], vec![span("  ", st)])));
                    }
                }
                skip(&["path", "old_string", "new_string"]);
            }
            _ => {}
        }
        if let Some(o) = rest.as_object() {
            for (k, v) in o {
                let v = v.as_str().map_or_else(|| v.to_string(), str::to_string);
                out.extend(show(&format!("{k}: {v}"), None));
            }
        }
        out
    }

    fn ask_panel(&self, a: &Ask, w: usize, height: usize) -> (Vec<Line>, (usize, usize)) {
        let what = match a.tool.as_str() {
            "core.shell" => "Run this command?".to_string(),
            "core.edit" => "Change this file?".to_string(),
            "credential" => "Let the command use this credential?".to_string(),
            t => format!("Allow {}?", clean(t)),
        };
        let mut head = vec![bold(what)];
        if let Some(who) = &a.who {
            head.push(dim(format!("  asked by {who}")));
        }
        if self.asks.len() > 1 {
            head.push(dim(format!("  {} more waiting", self.asks.len() - 1)));
        }
        let mut lines = vec![head];
        if a.printed {
            lines.push(vec![dim("It is shown in full above.")]);
        } else {
            // Normally printed above by now when it is this long. The beginning stays, and what is missing is said.
            let mut body = self.ask_body(a, w.saturating_sub(4));
            let more = body.len().saturating_sub(ask_room(height));
            if more > 0 {
                body.truncate(ask_room(height));
                body.push(vec![colored(format!("… {more} more lines, not shown yet"), Color::Ember)]);
            }
            lines.extend(prefix(body, vec![plain("  ")], vec![plain("  ")]));
        }
        lines.extend(wrap(&[dim(format!("Why you are asked: {}", clean(&a.reason)))], w).into_iter().take(3));
        lines.push(vec![]);
        if let Some(why) = &a.why {
            lines.push(vec![dim("Why not, or what to do instead? Enter sends it, esc goes back.")]);
            let (rows, (row, col)) = why.rows(w.saturating_sub(2));
            let first = lines.len();
            lines.extend(rows.into_iter().enumerate().map(|(i, r)| vec![if i == 0 { colored("❯ ", Color::Brand) } else { plain("  ") }, plain(r)]));
            let cut = lines.len().saturating_sub(height);
            lines.drain(..cut);
            return (lines, ((first + row).saturating_sub(cut), col + 2));
        }
        let options = [("y", "Yes, this once"), ("s", "Yes, and calls like it for the rest of this session"), ("n", "No (esc)"), ("w", "No, and say why")];
        let first = lines.len();
        for (i, (k, t)) in options.iter().enumerate() {
            lines.push(choice(i == a.sel, vec![plain(*t)], Some(k)));
        }
        // Never taller than the screen; the choices matter most.
        let cut = lines.len().saturating_sub(height);
        lines.drain(..cut);
        (lines, (first + a.sel - cut.min(first), 0))
    }

    /// The part of the screen that changes: work in progress, then the message box.
    pub fn live(&self, w: usize, height: usize, now: Instant) -> (Vec<Line>, (usize, usize)) {
        let (mut lines, cursor) = self.live_parts(w, height, now);
        // A line that wrapped by itself would put the next drawing in the wrong place.
        for l in lines.iter_mut().filter(|l| width(l) > w) {
            *l = chop(l, w).swap_remove(0);
        }
        (lines, cursor)
    }

    fn live_parts(&self, w: usize, height: usize, now: Instant) -> (Vec<Line>, (usize, usize)) {
        let (mut bottom, mut cursor) = if let Some(a) = self.asks.front() {
            let below = (self.offline.is_some() || self.speaking.is_some()) as usize;
            let (l, c) = self.ask_panel(a, w.saturating_sub(4), height.saturating_sub(3 + below));
            let (mut out, c) = framed(l, c, w, Color::Ember, "needs your answer");
            if below > 0 {
                out.push(self.status(w));
            }
            (out, c)
        } else if let Some(q) = self.questions.front() {
            let below = (self.offline.is_some() || self.speaking.is_some()) as usize;
            let (l, c) = q.panel(w.saturating_sub(4), height.saturating_sub(3 + below));
            let (mut out, c) = framed(l, c, w, Color::Ember, "a question for you");
            if below > 0 {
                out.push(self.status(w));
            }
            (out, c)
        } else if let Some(p) = &self.pick {
            let from = p.sel.saturating_sub(7);
            let shown = p.shown();
            let mut l = vec![vec![bold(fit(&p.title, w.saturating_sub(38))), dim("  enter to choose, esc to go back")]];
            if p.items.len() > LONG {
                let more = shown.len().saturating_sub(from + LONG);
                let more = if more > 0 { format!("  {more} more below") } else { String::new() };
                l.push(match p.typed.as_str() {
                    "" => vec![dim(format!("Type to narrow it down{more}"))],
                    t => vec![dim("Only: "), plain(fit(t, w / 2)), dim(if shown.is_empty() { "  nothing fits".into() } else { more })],
                });
            }
            let above = l.len();
            let name_w = p.items.iter().map(|i| i.0.chars().count()).max().unwrap_or(0).min(w / 2);
            for (i, (name, desc, _)) in shown.into_iter().enumerate().skip(from).take(LONG) {
                let name = fit(name, name_w);
                l.push(choice(i == p.sel, vec![plain(format!("{name:name_w$}  ")), dim(fit(desc, w.saturating_sub(name_w + 10)))], None));
            }
            let (mut out, c) = framed(l, (above + p.sel - from, 0), w, Color::Ember, "");
            if self.speaking.is_some() {
                out.push(self.status(w));
            }
            (out, c)
        } else if self.chat {
            self.message_box(w, height)
        } else {
            (vec![], (0, 0))
        };

        let mut top: Vec<Line> = vec![];
        let asked = self.asks.front().map(|a| a.call.as_str());
        for b in &self.blocks {
            if matches!(b, Block::Step(s) if Some(s.call.as_str()) == asked) {
                continue;
            }
            top.push(vec![]);
            top.extend(self.render(b, w, true));
        }
        if !self.stream.trim().is_empty() {
            top.push(vec![]);
            top.extend(self.render(&Block::Text(self.stream.clone()), w, true));
        }
        if self.running && self.asks.is_empty() && self.questions.is_empty() {
            top.push(vec![]);
            top.push(self.working(now));
        }
        for q in &self.queued {
            top.push(vec![dim(fit(&format!("  Next: {}", clean(&q.text)), w.saturating_sub(2)))]);
        }
        if !bottom.is_empty() {
            top.push(vec![]);
        }
        let room = height.saturating_sub(bottom.len());
        let cut = top.len().saturating_sub(room);
        top.drain(..cut);
        if bottom.is_empty() {
            let row = top.len();
            bottom.push(vec![]);
            cursor = (0, 0);
            top.extend(bottom);
            return (top, (row + cursor.0, cursor.1));
        }
        cursor.0 += top.len();
        top.extend(bottom);
        (top, cursor)
    }

    /// The simmering line.
    fn working(&self, now: Instant) -> Line {
        const BUBBLES: [&str; 8] = ["∘   ", "°∘  ", "·°∘ ", " ·°∘", "  ·°", "∘  ·", "°∘  ", " °∘ "];
        let t = now.saturating_duration_since(self.turn_started);
        let busy = self.blocks.iter().filter(|b| matches!(b, Block::Step(s) if s.outcome.is_none())).count();
        let what = match busy {
            0 if !self.stream.is_empty() => "Writing",
            0 if self.setting_up => "Setting up the copy",
            0 if self.checking => "Checking",
            0 if self.thinking => "Thinking",
            0 => "Simmering",
            1 => "Working",
            _ => "Working on several things",
        };
        vec![
            colored(format!("  {}", BUBBLES[(t.as_millis() / 160) as usize % BUBBLES.len()]), Color::Brand),
            colored(format!(" {what}"), Color::Brand),
            dim(format!("  {}s  esc to stop", t.as_secs())),
        ]
    }

    /// The commands that fit what is typed: Stewpot's, then those made of a prompt.
    fn matches(&self) -> Vec<(String, String)> {
        match self.input.text().strip_prefix('/') {
            Some(t) if !t.contains(char::is_whitespace) => {
                let own = COMMANDS.iter().map(|(n, d)| (n.to_string(), d.to_string()));
                own.chain(self.prompts.iter().map(|c| (c.name.clone(), about(c)))).filter(|(n, _)| n.starts_with(t)).collect()
            }
            _ => vec![],
        }
    }

    /// The command of a prompt that a message starts, and what comes after its name. Stewpot's own names come first.
    pub fn prompt_of<'a>(&self, text: &'a str) -> Option<(&str, &'a str)> {
        let c = text.strip_prefix('/')?;
        let (name, rest) = c.split_once(char::is_whitespace).unwrap_or((c, ""));
        let own = COMMANDS.iter().any(|(n, _)| *n == name) || name == "exit";
        self.prompts.iter().find(|p| p.name == name && !own).map(|p| (p.name.as_str(), rest.trim()))
    }

    fn message_box(&self, w: usize, height: usize) -> (Vec<Line>, (usize, usize)) {
        let inner = w.saturating_sub(6).max(4);
        let (rows, (row, col)) = self.input.rows(inner);
        let max = (height / 3).clamp(1, 12);
        let from = (row + 1).saturating_sub(max);
        let mut lines: Vec<Line> = vec![];
        for (i, r) in rows.iter().enumerate().skip(from).take(max) {
            lines.push(vec![if i == 0 { span("❯ ", Style { fg: Some(Color::Brand), bold: true, ..Style::default() }) } else { plain("  ") }, plain(r.clone())]);
        }
        if self.input.is_empty() {
            let hint = if self.running {
                "Add something while Stewpot works"
            } else {
                "What should Stewpot do?"
            };
            lines[0].push(dim(hint));
        }
        let (mut out, cursor) = framed(lines, (row - from, 2 + col), w, mode_color(self.mode), mode_name(self.mode));

        let found = self.matches();
        // As many as fit, with the chosen one among them.
        let room = height.saturating_sub(out.len() + self.speaking.is_some() as usize).max(1);
        let chosen = self.palette.min(found.len().saturating_sub(1));
        for (i, (n, d)) in found.iter().enumerate().skip((chosen + 1).saturating_sub(room)).take(room) {
            let mut l = vec![plain("  ")];
            l.extend(choice(i == chosen, vec![plain(format!("/{n:<10}")), dim(d.clone())], None));
            out.push(l);
        }
        if found.is_empty() || self.speaking.is_some() {
            out.push(self.status(w));
        }
        (out, cursor)
    }

    fn status(&self, w: usize) -> Line {
        // Before everything else: nobody may be listened to without seeing it.
        if let Some(s) = &self.speaking {
            return s.line(w);
        }
        if self.quit_asked.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return vec![colored("  Press ctrl+c again to leave", Color::Ember)];
        }
        if let Some(o) = &self.offline {
            return vec![colored(fit(&format!("  {o}"), w), Color::Ember)];
        }
        let mut folder = clean(self.info.workspace.rsplit('/').next().unwrap_or_default());
        if let Some(r) = &self.info.remote {
            folder = format!("{}:{folder}", clean(r));
        }
        let mut left = vec![plain(format!("  {folder}")), dim(format!("  {}", self.model_name()))];
        let used = tokens_in(&self.total) + self.total.output_tokens;
        if used > 0 {
            left.push(dim(format!("  {} tokens", count(used))));
        }
        if let Some(c) = self.total.cost_usd.filter(|c| *c > 0.0) {
            left.push(dim(format!("  {}", crate::usage::dollars(c))));
        }
        let right = "shift+tab changes mode   / for commands  ";
        let pad = w.saturating_sub(width(&left) + right.len());
        if pad >= 2 {
            left.push(dim(format!("{}{right}", " ".repeat(pad))));
        }
        let text = flatten(&left);
        if width(&left) > w { vec![dim(fit(&text, w))] } else { left }
    }

    /// Handle a paste.
    pub fn paste(&mut self, s: &str) {
        if let Some(q) = self.questions.front_mut().filter(|_| self.asks.is_empty()) {
            q.paste(s);
        } else if let Some(why) = self.asks.front_mut().and_then(|a| a.why.as_mut()) {
            why.insert(s);
        } else if self.asks.is_empty() && self.pick.is_none() && self.chat {
            self.input.insert(s);
        }
        self.typed();
    }

    /// Words that were dictated go where the cursor is.
    pub fn said(&mut self, words: &str) {
        self.input.say(&clean(words));
        self.typed();
    }

    /// Whether a paste goes into the message box now.
    pub fn takes_files(&self) -> bool {
        self.asks.is_empty() && self.questions.is_empty() && self.pick.is_none() && self.chat
    }

    /// A key arrived: hold off anything it was not meant for.
    fn typed(&mut self) {
        if let Some(a) = self.asks.front_mut() {
            a.since = Instant::now();
        }
    }

    /// Handle a key.
    pub fn key(&mut self, k: Key, now: Instant) -> Option<Action> {
        if let Some(does) = self.speaking.as_ref().and_then(|s| s.key(&k)) {
            // A second press right after is not for a request either.
            self.typed();
            return does;
        }
        if k == Key::Ctrl('c') {
            if self.running {
                // A second one leaves even when the turn does not stop.
                if self.quit_asked.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(2)) {
                    return Some(Action::Quit);
                }
                self.quit_asked = Some(now);
                return Some(Action::Interrupt);
            }
            if !self.input.is_empty() {
                self.input.take();
                return None;
            }
            if !self.chat || self.quit_asked.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(2)) {
                return Some(Action::Quit);
            }
            self.quit_asked = Some(now);
            return None;
        }
        if k == Key::Ctrl('o') {
            self.full_output();
            return None;
        }
        if self.writing.is_some() && self.asks.front().is_none_or(|a| a.why.is_none()) {
            // The request ended while the user wrote why not. Those words answer no other one, also none that comes later.
            if self.writing == Some(false) {
                self.note("The request ended while you wrote, so your words were not sent. Press enter to go on.");
            }
            self.writing = (!matches!(k, Key::Enter | Key::Esc)).then_some(true);
            self.next(now);
            return None;
        }
        if let Some(a) = self.asks.front_mut() {
            if let Some(why) = &mut a.why {
                self.writing = (!matches!(k, Key::Enter | Key::Esc)).then_some(false);
                match k {
                    Key::Esc => {
                        a.why = None;
                        a.since = now;
                    }
                    Key::Enter => {
                        let a = self.asks.pop_front()?;
                        let reason = a.why.as_ref().map(|w| w.text().trim().to_string()).filter(|w| !w.is_empty());
                        self.answered = Some(Answered::Ask(Box::new(a.clone())));
                        self.next(now);
                        return Some(Action::Approve { session: a.session, request: a.request, decision: "reject", reason });
                    }
                    k => why.edit(k),
                }
                return None;
            }
            match k {
                Key::Up => a.sel = a.sel.saturating_sub(1),
                Key::Down => a.sel = (a.sel + 1).min(3),
                _ => {
                    let pick = match k {
                        Key::Char('y' | 'Y') => 0,
                        Key::Char('s' | 'S') => 1,
                        Key::Char('n' | 'N') | Key::Esc => 2,
                        Key::Char('w' | 'W') => 3,
                        Key::Enter => a.sel,
                        _ => {
                            a.since = now;
                            return None;
                        }
                    };
                    // Saying no is always safe.
                    if pick != 2 && now.saturating_duration_since(a.since) < GUARD {
                        a.since = now;
                        return None;
                    }
                    if pick == 3 {
                        a.why = Some(Input::default());
                        self.writing = Some(false);
                        return None;
                    }
                    let a = self.asks.pop_front()?;
                    self.answered = Some(Answered::Ask(Box::new(a.clone())));
                    self.next(now);
                    return Some(Action::Approve { session: a.session, request: a.request, decision: ["allow_once", "allow_session", "reject"][pick], reason: None });
                }
            }
            return None;
        }
        if let Some(q) = self.questions.front_mut() {
            let reply = q.key(k, now)?;
            let q = self.questions.pop_front()?;
            let done = Action::Answer { session: q.session.clone(), request: q.request.clone(), reply };
            self.answered = Some(Answered::Form(Box::new(q)));
            self.next(now);
            return Some(done);
        }
        if let Some(p) = &mut self.pick {
            let long = p.items.len() > LONG;
            match k {
                Key::Up => p.sel = p.sel.saturating_sub(1),
                Key::Down => p.sel = (p.sel + 1).min(p.shown().len().saturating_sub(1)),
                Key::Esc => self.pick = None,
                Key::Enter => {
                    let chosen = p.shown().get(p.sel).map(|i| i.2.clone())?;
                    self.pick = None;
                    return Some(chosen);
                }
                Key::Char(c) if long => {
                    p.typed.push(c);
                    p.sel = 0;
                }
                Key::Backspace if long => {
                    p.typed.pop();
                    p.sel = 0;
                }
                _ => {}
            }
            return None;
        }
        if !self.chat {
            return (k == Key::Esc && self.running).then_some(Action::Interrupt);
        }
        let found = self.matches();
        self.palette = self.palette.min(found.len().saturating_sub(1));
        match k {
            Key::Up if !found.is_empty() => self.palette = self.palette.saturating_sub(1),
            Key::Down if !found.is_empty() => self.palette = (self.palette + 1).min(found.len() - 1),
            Key::Tab if !found.is_empty() => self.input.set(&format!("/{}", found[self.palette].0)),
            Key::Enter if !found.is_empty() => {
                let name = &found[self.palette].0;
                let own = COMMANDS.iter().find(|(n, _)| n == name).map(|c| c.0);
                self.palette = 0;
                match own {
                    Some(n) => {
                        self.input.take();
                        return self.command(n, "");
                    }
                    // Typed in full, it goes. Else there is room for what comes after it.
                    None if self.input.text() == format!("/{name}") => return self.submit(),
                    None => self.input.set(&format!("/{name} ")),
                }
            }
            Key::Enter => return self.submit(),
            Key::Esc if self.running => return Some(Action::Interrupt),
            Key::Esc => {
                self.input.take();
            }
            Key::BackTab => {
                // Dangerous mode takes a deliberate choice in /mode.
                return Some(Action::SetMode(match self.mode {
                    Mode::Plan => Mode::Manual,
                    Mode::Manual => Mode::Auto,
                    Mode::Auto | Mode::Dangerous => Mode::Plan,
                }));
            }
            Key::Ctrl('d') if self.input.is_empty() => return Some(Action::Quit),
            Key::Ctrl('v') => return Some(Action::AttachClipboard),
            Key::Ctrl('t') => return Some(Action::Dictate),
            Key::Newline | Key::Ctrl('j') => self.input.insert("\n"),
            Key::Up | Key::Ctrl('p') => self.input.up(),
            Key::Down | Key::Ctrl('n') => self.input.down(),
            k => self.input.edit(k),
        }
        None
    }

    /// Another request takes the place of the one just answered.
    fn next(&mut self, now: Instant) {
        if let Some(a) = self.asks.front_mut() {
            a.since = now;
        }
        if let Some(q) = self.questions.front_mut() {
            q.since = now;
        }
    }

    fn submit(&mut self) -> Option<Action> {
        // A backslash at the end asks for another line.
        if self.input.text().ends_with('\\') {
            self.input.end();
            self.input.backspace();
            self.input.insert("\n");
            return None;
        }
        let mut m = self.input.take();
        m.text = m.text.trim().to_string();
        if m.text.is_empty() && m.files.is_empty() {
            return None;
        }
        if self.prompt_of(&m.text).is_some() {
            if self.running {
                self.error("A command starts when Stewpot is done with what it does now. esc stops that.");
                self.input.restore(&m);
                return None;
            }
            return Some(Action::Send(m));
        }
        if let Some(c) = m.text.strip_prefix('/').filter(|_| m.files.is_empty()) {
            let (name, arg) = c.split_once(char::is_whitespace).unwrap_or((c, ""));
            if name == "exit" {
                return Some(Action::Quit);
            }
            // Something like /usr/bin is a message, not a command.
            if name.chars().all(|c| c.is_ascii_lowercase()) {
                return match COMMANDS.iter().find(|(n, _)| *n == name) {
                    Some((n, _)) => self.command(n, arg.trim()),
                    None => {
                        self.error(&format!("There is no /{name} command. Type / to see them."));
                        None
                    }
                };
            }
        }
        if self.running {
            self.queued.push(m.clone());
            return Some(Action::Steer(m));
        }
        Some(Action::Send(m))
    }

    /// Choose one of a few looks: the one that was typed, or from a list.
    fn choose<T: clap::ValueEnum + Copy + PartialEq>(&mut self, title: &'static str, typed: &str, now: T, with: impl Fn(T, Look) -> Look) -> Option<Action> {
        let all = T::value_variants();
        if typed.is_empty() {
            let items = all.iter().map(|v| (look::name(*v), look::help(*v), Action::SetLook(with(*v, self.look.clone())))).collect();
            self.pick(title, items, all.iter().position(|v| *v == now).unwrap_or(0));
            return None;
        }
        let found = T::from_str(typed, true).ok();
        if found.is_none() {
            self.error(&format!("There are {}.", all.iter().map(|v| look::name(*v)).collect::<Vec<_>>().join(", ")));
        }
        found.map(|v| Action::SetLook(with(v, self.look.clone())))
    }

    /// A list of themes, with those of the user below the others.
    pub fn choose_theme(&mut self, own: &[stewpot_protocol::ThemeInfo]) {
        let named = look::ThemeName::value_variants().iter().map(|v| (look::Chosen::Named(*v), look::help(*v)));
        let all: Vec<_> = named.chain(own.iter().map(|t| (look::Chosen::Own(t.id.clone()), look::about(t)))).collect();
        let now = all.iter().position(|(c, _)| *c == self.look.theme).unwrap_or(0);
        let items = all.into_iter().map(|(theme, about)| (String::from(theme.clone()), about, Action::SetLook(Look { theme, ..self.look.clone() }))).collect();
        self.pick("Theme", items, now);
    }

    fn command(&mut self, name: &'static str, arg: &str) -> Option<Action> {
        let modes = [Mode::Plan, Mode::Manual, Mode::Auto, Mode::Dangerous];
        match name {
            "quit" => return Some(Action::Quit),
            "output" => self.full_output(),
            "dictate" => return Some(Action::Dictate),
            "attach" if arg.is_empty() => self.error("Which file? /attach and its path, or ctrl+v for a picture in the clipboard."),
            "attach" => return Some(Action::Attach(arg.into())),
            "help" => {
                let mut rows: Vec<(String, String)> = COMMANDS.iter().map(|(n, d)| (format!("/{n}"), d.to_string())).collect();
                rows.extend(self.prompts.iter().map(|c| (format!("/{}", c.name), about(c))));
                for (k, d) in [
                    ("enter", "Send. While Stewpot works, it is added to what it is doing"),
                    ("alt+enter", "New line (also ctrl+j, or \\ before enter)"),
                    ("shift+tab", "Change mode: plan, manual, auto"),
                    ("esc", "Stop the current turn"),
                    ("ctrl+v", "Add the picture in the clipboard. You can also drop files here"),
                    ("ctrl+t", "Speak instead of typing, and again when you are done. esc throws it away"),
                    ("up, down", "Earlier messages"),
                    ("ctrl+c", "Stop, clear the box, or leave when pressed twice"),
                ] {
                    rows.push((k.into(), d.into()));
                }
                self.table(&rows);
            }
            "mode" if !arg.is_empty() => match modes.iter().find(|m| mode_name(**m) == arg) {
                Some(m) => return Some(Action::SetMode(*m)),
                None => self.error("The modes are plan, manual, auto and dangerous."),
            },
            "mode" => {
                let items = modes.iter().map(|m| (mode_name(*m).to_string(), mode_help(*m).to_string(), Action::SetMode(*m))).collect();
                let sel = modes.iter().position(|m| *m == self.mode).unwrap_or(0);
                self.pick("How much may Stewpot do without asking?", items, sel);
            }
            "theme" => return Some(Action::Themes(arg.into())),
            "vision" => return self.choose("Colors for", arg, self.look.color_vision, |color_vision, l| Look { color_vision, ..l }),
            "model" if !arg.is_empty() => return Some(Action::SetModel(arg.to_string())),
            // The rest of the line is missing.
            "btw" | "comment" if arg.is_empty() => {
                self.note(if name == "btw" { "Write your question after /btw." } else { "Write the file, the line and what you want to say: /comment a.rs:12 text. /review shows the lines." });
                self.input.set(&format!("/{name} "));
            }
            "rewind" | "fork" if self.running => self.error("Stop this turn first (esc)."),
            n => return Some(Action::Command(n, arg.into())),
        }
        None
    }

    fn full_output(&mut self) {
        let Some((title, out)) = self.last_output.clone() else {
            self.note("No step has finished yet.");
            return;
        };
        let mut lines: Vec<Line> = vec![vec![bold(format!("All output of: {}", fit(&title, 200)))]];
        lines.extend(clean(&out).lines().map(|l| vec![plain(l.to_string())]));
        self.blocks.push_back(Block::Lines(lines));
    }

    /// The engine took a new model; the footer shows it from now on.
    pub fn set_model(&mut self, model: &str) {
        self.info.model = model.to_string();
        self.note(&format!("Model changed to {model}. It is used from the next turn."));
    }

    /// Rows for `/status`.
    pub fn status_rows(&self) -> Vec<(String, String)> {
        let u = &self.total;
        let cost = u.cost_usd.map_or(String::new(), |c| format!(", ${c:.4}"));
        [
            ("Session", format!("{}{}", self.info.session, self.info.name.as_ref().map_or(String::new(), |n| format!(" ({n})")))),
            ("Folder", self.info.copy_of.as_ref().map_or(self.info.workspace.clone(), |p| format!("{}, a copy of {p}", self.info.workspace))),
            ("Model", self.info.model.clone()),
            ("Mode", format!("{}: {}", mode_name(self.mode), mode_help(self.mode))),
            ("Sandbox", self.info.sandbox.clone()),
            ("Used", format!("{} tokens in, {} from cache, {} out{cost}", count(tokens_in(u)), count(u.cache_read_tokens), count(u.output_tokens))),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b))
        .collect()
    }
}

/// Rows of a call that fit in the panel with everything around them.
fn ask_room(height: usize) -> usize {
    height.saturating_sub(14).max(3)
}

fn compact(v: &Value) -> String {
    match v.as_object() {
        Some(o) => o.iter().map(|(k, v)| format!("{k}: {}", v.as_str().map_or_else(|| v.to_string(), str::to_string))).map(|s| clean(&s)).collect::<Vec<_>>().join(", "),
        None => String::new(),
    }
}

fn flatten(l: &[Span]) -> String {
    l.iter().map(|s| s.text.as_str()).collect()
}

fn step_title(app: &App, call: &str) -> Line {
    app.blocks
        .iter()
        .find_map(|b| match b {
            Block::Step(s) if s.call == call => Some(step_title_of(app, s)),
            _ => None,
        })
        .unwrap_or_default()
}

fn step_title_of(app: &App, s: &Step) -> Line {
    let (verb, what) = app.describe(&s.tool, &s.input);
    let mut l = vec![bold(format!("{verb} ")), plain(what)];
    let (add, del) = s.diffs.iter().map(|(_, d)| diff_stat(d)).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    if add > 0 {
        l.push(colored(format!("  +{add}"), Color::Herb));
    }
    if del > 0 {
        l.push(colored(format!("  -{del}"), Color::Red));
    }
    l
}

pub(super) fn choice(on: bool, text: Line, key: Option<&str>) -> Line {
    let mut l = vec![if on { colored("❯ ", Color::Brand) } else { plain("  ") }];
    if let Some(k) = key {
        l.push(colored(format!("{k}  "), Color::Brand));
    }
    l.extend(text.into_iter().map(|mut s| {
        s.style.bold = on && !s.style.dim;
        s
    }));
    l
}

/// Lines in a box with a label in the top edge. Returns the cursor moved into the box.
fn framed(lines: Vec<Line>, cursor: (usize, usize), w: usize, c: Color, label: &str) -> (Vec<Line>, (usize, usize)) {
    let inner = w.saturating_sub(4);
    let label = if label.is_empty() { String::new() } else { format!(" {label} ") };
    let bar = w.saturating_sub(3 + label.chars().count());
    let mut out = vec![vec![colored(format!("╭{}", "─".repeat(bar)), c), span(label, Style { fg: Some(c), bold: true, ..Style::default() }), colored("─╮", c)]];
    for l in lines {
        let l = if width(&l) > inner { chop(&l, inner).swap_remove(0) } else { l };
        let pad = inner.saturating_sub(width(&l));
        let mut row = vec![colored("│ ", c)];
        row.extend(l);
        row.push(plain(" ".repeat(pad)));
        row.push(colored(" │", c));
        out.push(row);
    }
    out.push(vec![colored(format!("╰{}╯", "─".repeat(w.saturating_sub(2))), c)]);
    (out, (cursor.0 + 1, cursor.1 + 2))
}

/// Where the finished paragraphs of streaming Markdown end.
fn paragraph_end(s: &str) -> Option<usize> {
    let (mut at, mut fence, mut blank, mut end) = (0, false, false, None);
    for l in s.split_inclusive('\n') {
        let t = l.trim();
        if blank && !t.is_empty() && !fence && !l.starts_with(' ') {
            end = Some(at);
        }
        if t.starts_with("```") {
            fence = !fence;
        }
        blank = t.is_empty() && l.ends_with('\n');
        at += l.len();
    }
    end.filter(|e| !s[..*e].trim().is_empty())
}
