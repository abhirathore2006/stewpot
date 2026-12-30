//! The terminal interface: connects the terminal, the engine and the [`view`].

mod commands;
pub mod form;
mod input;
mod limits;
mod screen;
mod speak;
pub mod text;
mod view;

use std::io::Write;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use crossterm::event::{Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use serde_json::{json, Value};
use stewpot_protocol::{CommandListResult, ConfigGetResult, ErrorCode, Event, EventKind, EventNotification, Notification, ParentKind, SessionInfo, SessionListResult, SessionState};
use tokio::sync::mpsc;

use crate::attach::{self, Message, Reader};
use crate::remote::LINK;
use crate::run::{open_turn, Follow};
use crate::sessions::{self, Followed};
use crate::setup::Backend;
use screen::Screen;
pub use text::{clean, fit, reveal};
use form::Reply;
use view::{Action, App, Info, Key};
pub use view::count;

/// What to show.
pub struct Start {
    pub backend: Backend,
    pub rx: mpsc::UnboundedReceiver<Notification>,
    pub session: SessionInfo,
    pub prompt: Option<String>,
    /// Files for the prompt, or for the first message.
    pub files: Vec<stewpot_protocol::AttachmentInput>,
    pub reader: Reader,
    /// Leave after the first turn.
    pub once: bool,
    pub approve_all: bool,
    pub output_schema: Option<Value>,
    /// The command that the prompt is for.
    pub command: Option<String>,
    pub resumed: bool,
    /// Where the look of the terminal is kept.
    pub data_dir: std::path::PathBuf,
}

/// Puts the terminal back as it was, whatever happens.
struct Raw;

impl Raw {
    fn on() -> Result<Raw> {
        crossterm::terminal::enable_raw_mode()?;
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |p| {
            Raw::off();
            before(p);
        }));
        print!("\x1b[?2004h");
        Ok(Raw)
    }
    fn off() {
        print!("\x1b[?2004l\x1b[?2026l\x1b[?25h");
        let _ = std::io::stdout().flush();
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        Raw::off();
    }
}

/// Ask the terminal for its background colour, to choose readable ones. Needs raw mode.
#[cfg(unix)]
fn light_background() -> bool {
    print!("\x1b]11;?\x1b\\\x1b[c");
    let _ = std::io::stdout().flush();
    let until = Instant::now() + Duration::from_millis(300);
    let mut got: Vec<u8> = vec![];
    // Every terminal answers the second question, so its answer means nothing more will come.
    while !(got.ends_with(b"c") && got.windows(3).any(|w| w == b"\x1b[?")) {
        let left = until.saturating_duration_since(Instant::now()).as_millis() as i32;
        let mut p = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd, and a buffer of the length given.
        let n = unsafe {
            if left == 0 || libc::poll(&mut p, 1, left) <= 0 {
                break;
            }
            let mut b = [0u8; 1];
            let n = libc::read(0, b.as_mut_ptr().cast(), 1);
            got.push(b[0]);
            n
        };
        if n <= 0 {
            break;
        }
    }
    is_light(&String::from_utf8_lossy(&got))
}

#[cfg(not(unix))]
fn light_background() -> bool {
    false
}

/// Read an answer like `]11;rgb:ffff/ffff/ffff`.
fn is_light(answer: &str) -> bool {
    let Some((_, rgb)) = answer.split_once("rgb:") else { return false };
    let part = |s: &str| {
        let hex: String = s.chars().take_while(char::is_ascii_hexdigit).collect();
        let max = 16f64.powi(hex.len() as i32) - 1.0;
        u32::from_str_radix(&hex, 16).map_or(0.0, |n| f64::from(n) / max.max(1.0))
    };
    let c: Vec<f64> = rgb.splitn(3, '/').map(part).collect();
    c.len() == 3 && 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2] > 0.5
}

/// Whether the terminal has a light background. Asks it, so only for a command that runs in one.
pub fn is_light_terminal() -> bool {
    use std::io::IsTerminal;
    let here = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    here && Raw::on().is_ok_and(|_raw| light_background())
}

fn key(k: KeyEvent) -> Option<Key> {
    let has = |m| k.modifiers.contains(m);
    let (ctrl, alt) = (has(KeyModifiers::CONTROL), has(KeyModifiers::ALT));
    Some(match k.code {
        KeyCode::Enter if alt || has(KeyModifiers::SHIFT) => Key::Newline,
        KeyCode::Enter => Key::Enter,
        KeyCode::Char(c) if ctrl && !alt => Key::Ctrl(c.to_ascii_lowercase()),
        KeyCode::Char('b') if alt => Key::WordLeft,
        KeyCode::Char('f') if alt => Key::WordRight,
        KeyCode::Char(c) => Key::Char(c),
        KeyCode::Backspace if alt || ctrl => Key::DeleteWord,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Delete => Key::Delete,
        KeyCode::Left if alt || ctrl => Key::WordLeft,
        KeyCode::Right if alt || ctrl => Key::WordRight,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::BackTab => Key::BackTab,
        KeyCode::Tab => Key::Tab,
        KeyCode::Esc => Key::Esc,
        _ => return None,
    })
}

fn info(s: &SessionInfo, backend: &Backend) -> Info {
    let remote = backend.remote().map(|r| r.name().to_string());
    Info {
        session: s.session_id.0.clone(),
        name: s.name.clone(),
        model: s.model.clone(),
        workspace: s.copy.as_ref().map_or(&s.workspace, |c| &c.path).clone(),
        copy_of: s.copy.as_ref().map(|_| s.workspace.clone()),
        sandbox: String::new(),
        // Paths there have nothing to do with the home folder here.
        home: if remote.is_some() { None } else { dirs::home_dir() }.map(|h| h.display().to_string()).unwrap_or_default(),
        remote,
    }
}

struct Ui {
    backend: Backend,
    app: App,
    /// The turn to leave after, when running one prompt.
    turn: Option<Follow>,
    /// A message that may or may not have arrived, with its key: sent again, it does not run twice.
    unsure: Option<(Message, String)>,
    reader: Reader,
    output_schema: Option<Value>,
    command: Option<String>,
    data_dir: std::path::PathBuf,
    followed: Followed,
    /// The changes that were shown, by path, with the state they were in: comments are about these.
    reviewed: std::collections::HashMap<String, String>,
    /// Where a side question says why it has no answer. It is asked while everything else goes on.
    aside: mpsc::UnboundedSender<String>,
    speech: speak::Shared,
    exit: Option<ExitCode>,
}

impl Ui {
    async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.backend.call(method, params).await.map_err(|e| anyhow!("{}", e.message))
    }

    fn session(&self) -> &str {
        &self.app.info.session
    }

    /// Hear what happens in a session from here on.
    async fn follow(&mut self, id: &str) -> Result<()> {
        let r = self.call("events/subscribe", json!({"session_id": id, "from_seq": self.followed.from(id)})).await?;
        self.followed.begun(id, &r);
        if self.app.info.session == id && self.app.chat {
            // An older Stewpot on another computer has none.
            let l = self.call("command/list", json!({"session_id": id})).await.ok();
            self.app.prompts = l.and_then(|l| serde_json::from_value::<CommandListResult>(l).ok()).unwrap_or_default().commands;
        }
        Ok(())
    }

    /// Open a closed session again.
    async fn open(&mut self) -> Result<()> {
        let id = self.session().to_string();
        let s: SessionInfo = serde_json::from_value(self.call("session/resume", json!({"session_id": id})).await?)?;
        (self.app.mode, self.app.ended) = (s.mode, false);
        self.follow(&id).await
    }

    async fn send(&mut self, m: Message) {
        if self.app.ended {
            if let Err(e) = self.open().await {
                self.app.error(&e.to_string());
                self.app.input.restore(&m);
                return;
            }
        }
        let mut p = json!({"session_id": self.session()});
        m.clone().into_params(&mut p);
        if let Some(name) = &self.command {
            p["command"] = json!(name);
        } else if let Some((name, rest)) = self.app.prompt_of(&m.text) {
            (p["command"], p["text"]) = (json!(name), json!(rest));
        }
        if let Some(s) = &self.output_schema {
            p["output_schema"] = s.clone();
        }
        if self.backend.remote().is_some() {
            let again = self.unsure.take().filter(|(t, _)| *t == m);
            let key = again.map_or_else(|| uuid::Uuid::now_v7().to_string(), |(_, k)| k);
            p["idempotency_key"] = json!(key);
            self.unsure = Some((m.clone(), key));
        }
        match self.call("turn/send", p).await {
            Ok(t) => {
                self.unsure = None;
                self.app.running = true;
                self.turn = t["turn_id"].as_str().map(|t| Follow::new(t, self.backend.remote().is_some()));
            }
            Err(e) => {
                self.app.error(&e.to_string());
                if !self.app.chat {
                    self.exit = Some(ExitCode::from(1));
                } else {
                    // Nothing typed is lost.
                    self.app.input.restore(&m);
                }
            }
        }
    }

    /// Add files to the box, or say why not. Returns whether all were added.
    fn attach(&mut self, paths: &[std::path::PathBuf]) -> bool {
        match self.reader.read_all(paths) {
            Ok(all) => all.into_iter().for_each(|f| self.app.input.attach(f)),
            Err(e) => {
                self.app.error(&e.to_string());
                return false;
            }
        }
        true
    }

    fn paste(&mut self, s: &str) -> Option<Action> {
        if self.app.takes_files() {
            // Some terminals send this for a picture, which they cannot paste themselves.
            if s.is_empty() {
                return Some(Action::AttachClipboard);
            }
            if attach::dropped(s, dirs::home_dir().as_deref()).is_some_and(|paths| self.attach(&paths)) {
                return None;
            }
        }
        self.app.paste(s);
        None
    }

    async fn answer(&mut self, method: &str, params: Value) -> Result<()> {
        let r = self.backend.call(method, params).await;
        // Not found: it was answered elsewhere, or is out of time.
        self.app.delivered(r.as_ref().map_or_else(|e| e.kind() == ErrorCode::NotFound, |_| true));
        r.map(drop).map_err(|e| anyhow::anyhow!("{}", e.message))
    }

    async fn act(&mut self, a: Action) {
        let id = self.session().to_string();
        let done = match a {
            Action::Send(t) => {
                self.send(t).await;
                Ok(())
            }
            Action::Attach(path) => {
                let there = attach::dropped(&path, dirs::home_dir().as_deref());
                self.attach(&there.unwrap_or_else(|| vec![path.into()]));
                Ok(())
            }
            Action::AttachClipboard => self.reader.clipboard().await.map(|f| match f {
                Some(f) => self.app.input.attach(f),
                None => self.app.note("There is no picture in the clipboard."),
            }),
            Action::Dictate => self.dictate().await,
            Action::HeardOut => {
                speak::lock(&self.speech).heard_out();
                Ok(())
            }
            Action::Hush => {
                speak::lock(&self.speech).stop();
                Ok(())
            }
            Action::Steer(t) => {
                let mut p = json!({"session_id": id});
                t.clone().into_params(&mut p);
                let r = self.call("turn/steer", p).await;
                if r.is_err() {
                    self.app.unqueue(&t);
                }
                r.map(drop)
            }
            Action::Interrupt => self.call("turn/interrupt", json!({"session_id": id})).await.map(drop),
            Action::Quit => {
                self.exit = Some(if self.app.chat { ExitCode::SUCCESS } else { ExitCode::from(2) });
                Ok(())
            }
            Action::SetMode(m) => self.call("mode/set", json!({"session_id": id, "mode": m})).await.map(drop),
            Action::SetModel(m) => {
                // The engine answers with the session, and refuses a model it does not know or the administrator did not approve.
                let s = self.call("session/set_model", json!({"session_id": id, "model": &m})).await;
                s.map(|s| self.app.set_model(s["model"].as_str().unwrap_or(&m)))
            }
            Action::Approve { session, request, decision, reason } => {
                self.answer("approval/respond", json!({"session_id": session, "request_id": request, "decision": decision, "reason": reason})).await
            }
            Action::Answer { session, request, reply } => {
                let mut p = json!({"session_id": session, "request_id": request, "action": "accept"});
                let mut page = None;
                match reply {
                    Reply::Send(content) => p["content"] = content,
                    Reply::Open(url) => page = Some(url),
                    Reply::Decline => p["action"] = json!("decline"),
                    Reply::Cancel => p["action"] = json!("cancel"),
                }
                let sent = self.answer("question/respond", p).await;
                if let Some(url) = page.filter(|_| sent.is_ok()) {
                    // Over SSH there may be no browser here.
                    self.app.note(&if crate::open_browser(&url) { format!("Opened {url}") } else { format!("Open this page in your browser: {url}") });
                }
                sent
            }
            Action::Themes(typed) => {
                let (own, refused) = crate::look::own(&self.data_dir);
                if typed.is_empty() {
                    refused.iter().for_each(|r| self.app.note(&format!("Not used: {r}")));
                    self.app.choose_theme(&own);
                    return;
                }
                match crate::look::find(&typed, &self.data_dir) {
                    Ok(theme) => return Box::pin(self.act(Action::SetLook(crate::look::Look { theme, ..self.app.look.clone() }))).await,
                    Err(e) => Err(e),
                }
            }
            Action::SetLook(l) => {
                self.app.look = l.clone();
                self.app.repaint = true;
                crate::look::sample().into_iter().for_each(|s| self.app.say(s));
                l.save(&self.data_dir).map(drop)
            }
            Action::Resume(other) => self.switch(&other).await,
            Action::Command(c, arg) => self.command(c, &arg).await,
            Action::Then(t) => self.then(t).await,
        };
        if let Err(e) = done {
            self.app.error(&e.to_string());
        }
    }

    /// `/panel`, `/panel PLUGIN.NAME`, and `/panel PLUGIN.NAME BUTTON [yes | NAME=VALUE…]`.
    async fn panel(&mut self, arg: &str, id: &str) -> Result<()> {
        let all: Vec<stewpot_protocol::PanelInfo> = serde_json::from_value(self.call("panel/list", json!({"session_id": id})).await?["panels"].clone())?;
        let word = |s: &str| s.split_once(char::is_whitespace).map_or((s.to_string(), String::new()), |(a, b)| (a.into(), b.trim().into()));
        let (name, rest) = word(arg);
        if all.is_empty() {
            self.app.note("No plugin of this session has a panel.");
            return Ok(());
        }
        if name.is_empty() && all.len() > 1 {
            let rows: Vec<_> = all.iter().map(|i| (format!("/panel {}.{}", i.plugin, i.name), i.title.clone())).collect();
            self.app.table(&rows);
            return Ok(());
        }
        let i = if name.is_empty() { &all[0] } else { crate::panels::named(&all, &name).map_err(anyhow::Error::msg)? };
        let (at, typed) = (json!({"plugin": i.plugin, "name": i.name, "session_id": id}), format!("/panel {}.{}", i.plugin, i.name));
        let mut said = self.call("panel/show", at.clone()).await?;
        let (act, more) = word(&rest);
        if !act.is_empty() {
            let view = serde_json::from_value(said)?;
            let sure = more == "yes";
            let values = match crate::panels::press(&view, &act, crate::panels::Typed::Line(if sure { "" } else { &more }), sure).map_err(anyhow::Error::msg)? {
                crate::panels::Press::Do(v) => v,
                crate::panels::Press::Ask(q) => {
                    self.app.note(&format!("The plugin {} asks: {q} If you want it: {typed} {act} yes", i.plugin));
                    return Ok(());
                }
            };
            let mut p = at;
            p["act"] = json!(act);
            p["values"] = json!(values);
            said = self.call("panel/act", p).await?;
        }
        for l in crate::panels::lines(i, &serde_json::from_value(said)?, &typed) {
            self.app.say(vec![text::plain(l)]);
        }
        Ok(())
    }

    async fn command(&mut self, name: &str, arg: &str) -> Result<()> {
        let id = self.session().to_string();
        match name {
            "status" => {
                let rows = self.app.status_rows();
                self.app.table(&rows);
            }
            "limits" | "rules" => {
                let mut now: ConfigGetResult = serde_json::from_value(self.call("config/get", json!({"session_id": id})).await?)?;
                if !arg.trim().is_empty() {
                    let (key, value) = match name {
                        "limits" => ("budgets", limits::new_limits(&now, arg.trim())?),
                        _ => limits::new_rules(&now, arg.trim()).and_then(|(list, rules)| Ok((list, serde_json::to_value(rules)?)))?,
                    };
                    self.call("session/set_limits", json!({"session_id": id, key: value})).await?;
                    now = serde_json::from_value(self.call("config/get", json!({"session_id": id})).await?)?;
                }
                match (name, limits::rule_rows(&now)) {
                    ("limits", _) => self.app.table(&limits::limit_rows(&now)?),
                    (_, rows) if rows.is_empty() => self.app.note("This session has no rules of its own. Those of your settings count."),
                    (_, rows) => self.app.table(&rows),
                }
            }
            "team" => {
                let rows = crate::team::rows(&serde_json::from_value(self.call("agent/team", json!({})).await?)?);
                if rows.is_empty() {
                    self.app.note("There are no named agents. Create one with `stewpot agents create`.");
                } else {
                    self.app.table(&rows);
                }
            }
            "context" => {
                let c = serde_json::from_value(self.call("context/get", json!({"session_id": id})).await?)?;
                self.app.table(&crate::usage::context_rows(&c));
                crate::usage::context_sums(&c).iter().for_each(|l| self.app.note(l));
            }
            "inbox" => {
                let rows = crate::usage::inbox_rows(&serde_json::from_value(self.call("inbox/list", json!({})).await?)?);
                if rows.is_empty() {
                    self.app.note("Nothing waits for you.");
                } else {
                    self.app.table(&rows);
                    self.app.note("Open one with /sessions, or with `stewpot resume ID` in its folder.");
                }
            }
            "board" => {
                let b = serde_json::from_value(self.call("board/get", json!({"workspace": self.app.info.project()})).await?)?;
                self.app.table(&crate::board::rows(&b));
            }
            "tasks" => {
                let r = self.call("task/list", json!({"session_id": id})).await?;
                let rows: Vec<(String, String)> = r["tasks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|t| {
                        let far = t["progress"].as_f64().map(|p| format!(" {:.0}%", p * 100.0)).unwrap_or_default();
                        let doing = t["doing"].as_str().map(|d| format!(": {d}")).unwrap_or_default();
                        (t["state"].as_str().unwrap_or_default().replace('_', " ") + &far, format!("{}{doing}", t["title"].as_str().unwrap_or_default()))
                    })
                    .collect();
                if rows.is_empty() {
                    self.app.note("Nothing is running in the background.");
                } else {
                    self.app.table(&rows);
                }
            }
            "panel" => self.panel(arg.trim(), &id).await?,
            "sessions" => {
                let r = self.call("session/list", json!({"workspace": self.app.info.project()})).await?;
                let all = r["sessions"].as_array().cloned().unwrap_or_default();
                // Its own subagents and its lead first: those are near.
                let mut rows = sessions::tree(&all, &id);
                if !self.app.running {
                    let near: Vec<_> = rows.iter().map(|r| r.1["session_id"].clone()).collect();
                    rows.extend(sessions::nested(&all).into_iter().filter(|(_, s)| !near.contains(&s["session_id"])));
                }
                let row = |(deep, s): (usize, &Value)| {
                    let when = s["created_at"].as_str().unwrap_or_default().replace('T', " ").chars().take(16).collect::<String>();
                    let state = match s["state"].as_str() {
                        Some("closed") if deep > 0 => "ended",
                        Some("running") => "working",
                        Some("waiting") => "waits for an answer",
                        _ => "",
                    };
                    let state = if state.is_empty() { String::new() } else { format!(", {state}") };
                    (s["session_id"].as_str().unwrap_or_default().to_string(), sessions::label(deep, s), format!("started {when} UTC{state}"))
                };
                let items: Vec<_> = rows.into_iter().filter(|(_, s)| s["session_id"] != id.as_str()).map(row).collect();
                if items.is_empty() && self.app.running {
                    self.app.note("It has no subagents to look at. Stop this turn first (esc) to go to another session.");
                } else if items.is_empty() {
                    self.app.note("This is the only session in this folder.");
                } else {
                    self.app.sessions(items);
                }
            }
            _ => return self.more(name, arg).await,
        }
        Ok(())
    }

    async fn switch(&mut self, id: &str) -> Result<()> {
        let s: SessionInfo = serde_json::from_value(self.call("session/get", json!({"session_id": id})).await?)?;
        let subagent = s.parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent);
        // One that has ended is only read, until the user writes to it.
        let ended = subagent && s.state == SessionState::Closed;
        let s = if ended { s } else { serde_json::from_value(self.call("session/resume", json!({"session_id": id})).await?)? };
        let mut to = info(&s, &self.backend);
        if subagent {
            to.name = to.name.or_else(|| Some(format!("subagent {}", s.agent.as_deref().filter(|a| *a != "subagent").unwrap_or_default()).trim().into()));
        }
        self.app.leave(to, s.mode);
        self.app.ended = ended;
        self.turn = None;
        self.reviewed.clear();
        self.history(&s).await?;
        if subagent {
            let what = if ended { "It has ended. If you write to it, it goes on with all it knows, and the answer is for you alone" } else { "What you write goes to it, and not to the agent that started it" };
            self.app.note(&format!("{what}. /sessions takes you back."));
        }
        Ok(())
    }

    /// Show the end of a session's history and follow what comes next.
    async fn history(&mut self, s: &SessionInfo) -> Result<()> {
        let id = &s.session_id.0;
        let events = self.log(id).await?;
        let turns: Vec<usize> = events.iter().enumerate().filter(|(_, e)| matches!(e.kind, EventKind::TurnStarted { .. })).map(|(i, _)| i).collect();
        let from = turns.iter().rev().nth(2).copied().unwrap_or(0);
        if let Some(e) = events.iter().rev().find(|e| matches!(e.kind, EventKind::SessionStarted { .. })) {
            self.app.event(e, false);
        }
        self.app.mode = s.mode;
        self.app.header();
        if from > 0 && turns.len() > 3 {
            self.app.note(&format!("{} earlier turns are not shown.", turns.len() - 3));
        }
        let mode = s.mode;
        for e in &events[from..] {
            self.app.event(e, false);
        }
        self.app.mode = mode;
        // Elsewhere, or under a service, a turn can be running already.
        let running = open_turn(&events);
        self.app.running = running.is_some();
        if running.is_some() {
            self.reopen(id, &events).await?;
        }
        self.followed.read(id, events.last().map_or(0, |e| e.seq));
        // Its subagents can work while it does not, also those that the user goes on with.
        let all: SessionListResult = serde_json::from_value(self.call("session/list", json!({})).await?)?;
        let open = all.sessions.into_iter().filter(|c| c.state != SessionState::Closed && c.parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent && p.session_id == s.session_id));
        for c in open {
            let (sub, name) = (c.session_id.0, c.agent.unwrap_or_else(|| "subagent".into()));
            self.app.knows(&sub, &name);
            let events = self.log(&sub).await?;
            self.reopen(&sub, &events).await?;
            self.followed.read(&sub, events.last().map_or(0, |e| e.seq));
            self.follow(&sub).await?;
        }
        if self.app.ended {
            return Ok(());
        }
        self.follow(id).await
    }

    async fn log(&self, id: &str) -> Result<Vec<Event>> {
        let log = self.call("events/read", json!({"session_id": id})).await?;
        Ok(log["events"].as_array().into_iter().flatten().filter_map(|e| serde_json::from_value(e.clone()).ok()).collect())
    }

    /// Show the requests again that are open in a session.
    async fn reopen(&mut self, id: &str, events: &[Event]) -> Result<()> {
        let open = self.call("approval/list", json!({})).await?;
        for a in open["approvals"].as_array().into_iter().flatten().filter(|a| a["session_id"] == id) {
            let same = |e: &&Event| matches!(&e.kind, EventKind::ApprovalRequested { request_id, .. } if a["request_id"] == request_id.as_str());
            if let Some(e) = events.iter().rev().find(same) {
                self.app.reopen(e);
            }
        }
        // A question is closed in the log however it ends, so one without an end is open.
        let closed = |id: &str| events.iter().any(|e| matches!(&e.kind, EventKind::QuestionResolved { request_id, .. } if request_id == id));
        for e in events {
            if matches!(&e.kind, EventKind::QuestionRequested { request_id, .. } if !closed(request_id)) {
                self.app.reopen(e);
            }
        }
        Ok(())
    }

    /// What the link to another computer says about itself.
    fn link(&mut self, n: &Notification) {
        let text = n.params["text"].as_str().unwrap_or_default();
        match n.params["state"].as_str() {
            Some("lost") => self.app.offline = Some(clean(text)),
            Some("back") => {
                self.app.offline = None;
                if let Some(f) = &mut self.turn {
                    f.back();
                }
            }
            Some("closed") => {
                self.app.offline = None;
                self.app.error(text);
                self.exit = Some(ExitCode::from(1));
            }
            _ => self.app.error(text),
        }
    }

    async fn notification(&mut self, n: Notification) {
        if n.method == LINK {
            return self.link(&n);
        }
        let Ok(ev) = serde_json::from_value::<EventNotification>(n.params) else { return };
        if !self.followed.new_one(&ev) {
            return;
        }
        let e = ev.event;
        if let Some(subagent) = self.app.event(&e, true) {
            let _ = self.follow(&subagent).await;
        }
        for a in self.app.automatic() {
            self.act(a).await;
        }
        if let EventKind::TurnStarted { idempotency_key: Some(k), .. } = &e.kind {
            // It did arrive.
            if let Some((text, _)) = self.unsure.take_if(|(_, key)| key == k) {
                if self.app.input.text().trim_end() == text.text {
                    self.app.input.take();
                }
            }
        }
        if e.session_id.0 == self.app.info.session {
            if let Some(reason) = self.turn.as_mut().and_then(|t| t.event(&e)) {
                self.ended(&reason);
                // Whoever reads this has seen it. An older service has no such list.
                let _ = self.call("inbox/seen", json!({"sessions": [e.session_id]})).await;
            }
        }
    }

    fn ended(&mut self, reason: &str) {
        self.turn = None;
        if !self.app.chat {
            self.exit = Some(if reason == "end_turn" { ExitCode::SUCCESS } else { ExitCode::from(2) });
        }
    }
}

#[derive(PartialEq)]
enum Waited {
    Done,
    /// The user does not want to wait any more.
    Stopped,
    /// The system ends this program.
    Leave,
}

/// Work that can wait long for another computer. Meanwhile a recording can be ended, and ends when it is too long.
/// Other keys are for later, except that ctrl+c ends the waiting where it `may_stop`.
#[allow(clippy::too_many_arguments)]
async fn meanwhile(
    work: impl std::future::Future<Output = ()>,
    may_stop: bool,
    speech: &speak::Shared,
    keys: &mut mpsc::UnboundedReceiver<TermEvent>,
    early: &mut std::collections::VecDeque<TermEvent>,
    stop: &mut (impl std::future::Future<Output = ()> + Unpin),
    tick: &mut tokio::time::Interval,
    mut show: impl FnMut(Option<&view::Speaking>) -> std::io::Result<()>,
) -> Waited {
    tokio::pin!(work);
    loop {
        // Only what was seen is kept up to date: most work is over before anybody looks.
        let was = speak::lock(speech).now.is_some();
        tokio::select! {
            biased;
            _ = &mut work => return Waited::Done,
            _ = &mut *stop => {
                speak::lock(speech).stop();
                return Waited::Leave;
            }
            Some(e) = keys.recv() => {
                let k = match &e {
                    TermEvent::Key(k) if k.kind != KeyEventKind::Release => key(*k),
                    _ => None,
                };
                let meant = k.as_ref().is_some_and(|k| speak::lock(speech).key(k));
                if may_stop && k == Some(Key::Ctrl('c')) {
                    return Waited::Stopped;
                }
                if !meant {
                    early.push_back(e);
                }
            }
            _ = tick.tick() => speak::lock(speech).look(),
        }
        if was {
            let _ = show(speak::lock(speech).now.as_ref());
        }
    }
}

/// The screen as it was, with what dictation does now.
fn still(shown: &[text::Line], now: Option<&view::Speaking>, w: usize) -> Vec<text::Line> {
    let line = |l: &text::Line| if view::Speaking::is_line(l) { now.map_or_else(|| vec![text::dim("  Waiting for an answer")], |s| s.line(w)) } else { l.clone() };
    shown.iter().map(line).collect()
}

/// Run the interface until the user leaves, or the single turn is over.
pub async fn run(start: Start) -> Result<ExitCode> {
    let Start { backend, mut rx, session, prompt, files, reader, once, approve_all, output_schema, command, resumed, data_dir } = start;
    let raw = Raw::on()?;
    let light = light_background();
    let look = crate::look::Look::load(&data_dir);
    let (theme, notice) = look.theme(&data_dir, light);
    let mut screen = Screen::new(std::io::stdout(), theme);
    let mut app = App::new(info(&session, &backend), session.mode);
    app.chat = !once;
    app.look = look;
    app.approve_all = approve_all;
    let folder = text::clean(session.workspace.rsplit('/').next().unwrap_or_default());
    screen.send(&format!("\x1b]0;stewpot: {folder}\x07\r\n"))?;

    let mut wait = backend.first_events();
    let (aside, mut unanswered) = mpsc::unbounded_channel();
    let (said, mut words) = mpsc::unbounded_channel();
    let speech = speak::Speech::new(Box::new(reader.microphone()), backend.clone(), said);
    let mut ui = Ui { backend, app, turn: None, unsure: None, reader, output_schema, command, data_dir, followed: Followed::default(), reviewed: Default::default(), aside, speech, exit: None };
    if resumed {
        ui.history(&session).await?;
        notice.iter().for_each(|n| ui.app.error(n));
    } else {
        // The first event says which sandbox is in use.
        ui.follow(&session.session_id.0).await?;
        let mut first = vec![];
        while let Ok(Some(n)) = tokio::time::timeout(wait, rx.recv()).await {
            first.push(n);
            wait = Duration::from_millis(50);
        }
        if let Some(e) = first.first().and_then(|n| serde_json::from_value::<EventNotification>(n.params.clone()).ok()) {
            ui.app.event(&e.event, true);
        }
        ui.app.header();
        notice.iter().for_each(|n| ui.app.error(n));
        for n in first.into_iter().skip(1) {
            ui.notification(n).await;
        }
    }
    match prompt {
        Some(text) => ui.send(Message { text, files }).await,
        None => files.into_iter().for_each(|f| ui.app.input.attach(f)),
    }

    let (tx, mut keys) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        while let Ok(e) = crossterm::event::read() {
            if tx.send(e).is_err() {
                break;
            }
        }
    });
    let mut tick = tokio::time::interval(Duration::from_millis(160));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Keys pressed while an action waited for its answer.
    let mut early: std::collections::VecDeque<TermEvent> = Default::default();
    let stop = crate::stop_signal();
    let mut stop = Box::pin(stop);
    let code = loop {
        let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
        // One column stays free, so no line wraps by itself.
        let (w, h) = ((cols as usize).saturating_sub(1).clamp(20, 160), (rows as usize).saturating_sub(1).max(6));
        if std::mem::take(&mut ui.app.repaint) {
            let (theme, notice) = ui.app.look.theme(&ui.data_dir, light);
            screen.set_theme(theme);
            notice.iter().for_each(|n| ui.app.error(n));
        }
        let done = ui.app.done(w, h);
        if let Some(code) = ui.exit {
            screen.draw(&done, vec![vec![]], (0, 0), true, cols as usize)?;
            break code;
        }
        ui.app.speaking.clone_from(&speak::lock(&ui.speech).now);
        let (live, cursor) = ui.app.live(w, h, Instant::now());
        let (shown, choosing) = (live.clone(), ui.app.choosing());
        screen.draw(&done, live, cursor, !choosing, cols as usize)?;
        if std::mem::take(&mut ui.app.bell) {
            screen.send("\x07")?;
        }
        let ready = early.pop_front();
        tokio::select! {
            biased;
            _ = &mut stop => ui.exit = Some(ExitCode::from(2)),
            k = async { match ready { Some(k) => Some(k), None => keys.recv().await } } => {
                let Some(k) = k else { break ExitCode::from(1) };
                let action = match k {
                    TermEvent::Key(k) if k.kind != KeyEventKind::Release => key(k).and_then(|k| {
                        if ui.app.speaking.as_ref().is_some_and(|s| s.key(&k).is_none()) {
                            speak::lock(&ui.speech).seen();
                        }
                        ui.app.key(k, Instant::now())
                    }),
                    TermEvent::Paste(s) => {
                        speak::lock(&ui.speech).seen();
                        ui.paste(&s)
                    }
                    _ => None,
                };
                if let Some(a) = action {
                    let speech = ui.speech.clone();
                    let act = ui.act(a);
                    let ended = meanwhile(act, true, &speech, &mut keys, &mut early, &mut stop, &mut tick, |s| screen.draw(&[], still(&shown, s, w), cursor, !choosing, cols as usize)).await;
                    if ended == Waited::Leave {
                        ui.exit = Some(ExitCode::from(2));
                    }
                    let stopped = ended == Waited::Stopped;
                    if stopped {
                        ui.app.delivered(false);
                        if let Some((text, _)) = ui.unsure.as_ref().filter(|_| ui.app.input.is_empty()) {
                            ui.app.input.restore(text);
                        }
                        ui.app.error("Stopped waiting for an answer. What you asked for may still have arrived.");
                    }
                }
            }
            n = rx.recv() => {
                let Some(n) = n else { break ExitCode::from(1) };
                let speech = ui.speech.clone();
                let news = async {
                    ui.notification(n).await;
                    // Take what else is there before drawing again.
                    while let Ok(n) = rx.try_recv() {
                        ui.notification(n).await;
                    }
                };
                if meanwhile(news, false, &speech, &mut keys, &mut early, &mut stop, &mut tick, |s| screen.draw(&[], still(&shown, s, w), cursor, !choosing, cols as usize)).await == Waited::Leave {
                    ui.exit = Some(ExitCode::from(2));
                }
            }
            Some(why) = unanswered.recv() => ui.app.no_answer(&why),
            Some((n, w)) = words.recv() => ui.words(n, w),
            _ = tick.tick() => {
                speak::lock(&ui.speech).look();
                let connected = ui.backend.remote().is_some_and(|r| r.connected());
                if let Some(reason) = ui.turn.as_ref().and_then(Follow::overdue).filter(|_| connected) {
                    ui.ended(&reason);
                }
            }
        }
    };
    speak::lock(&ui.speech).stop();
    drop(raw);
    if ui.app.chat {
        let at = ui.backend.remote().map(|r| format!("--remote={} ", r.name())).unwrap_or_default();
        println!("To go on later: stewpot {at}resume {}", ui.app.info.name.as_deref().map_or_else(|| ui.session().to_string(), text::clean));
    }
    ui.backend.shutdown().await;
    Ok(code)
}

#[cfg(test)]
mod tests;
