//! A question of an MCP server: what it says, a form to fill in or a page to open, and a last look
//! before anything is sent.

use std::time::Instant;

use serde_json::{Map, Value};
use stewpot_core::questions::{check_field, label, typed};
use stewpot_protocol::{FieldKind, FormField, FormOption};

use super::input::Input;
use super::text::*;
use super::view::{choice, Key, GUARD};

/// Said wherever something can be typed.
pub const NO_SECRETS: &str = "Do not type passwords, keys or codes here.";
/// Choices shown at once.
const SHOWN: usize = 8;

/// What the user decided.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    /// Send what was filled in.
    Send(Value),
    /// Open the page, and say so.
    Open(String),
    Decline,
    Cancel,
}

#[derive(Clone)]
pub struct Form {
    pub session: String,
    pub request: String,
    /// The subagent whose call it is.
    pub who: Option<String>,
    /// The lead agent that was asked too.
    pub lead: Option<String>,
    server: String,
    message: String,
    fields: Vec<FormField>,
    url: Option<String>,
    values: Vec<Option<Value>>,
    /// 0 is the question, then the fields, then the last look.
    at: usize,
    input: Input,
    sel: usize,
    marks: Vec<bool>,
    problem: Option<String>,
    /// It was too long for the panel and was printed above it.
    pub printed: bool,
    pub since: Instant,
}

/// The host of a web address, and whether it is written in a way that can hide another name.
pub fn host_of(url: &str) -> (String, bool) {
    // The core has parsed the address and written it out again, so its parts are where they belong.
    let rest = url.split_once("://").map_or(url, |r| r.1);
    let host = rest.split(['/', '?', '#', '\\']).next().and_then(|h| h.rsplit('@').next()).unwrap_or_default().to_string();
    let odd = host.split('.').any(|p| p.starts_with("xn--"));
    (host, odd)
}

/// A value in words.
pub fn in_words(f: &FormField, v: Option<&Value>) -> String {
    let name = |v: &Value| {
        let s = v.as_str().unwrap_or_default();
        f.options.iter().find(|o| o.value == s).map_or(s.to_string(), option_name)
    };
    match v {
        None => "(left empty)".into(),
        Some(Value::Bool(b)) => if *b { "Yes" } else { "No" }.into(),
        Some(Value::Array(a)) if a.is_empty() => "(none)".into(),
        Some(Value::Array(a)) => a.iter().map(name).collect::<Vec<_>>().join(", "),
        Some(v @ Value::String(_)) => name(v),
        Some(v) => v.to_string(),
    }
}

/// The title of a choice, with the value when they differ.
pub fn option_name(o: &FormOption) -> String {
    match &o.title {
        Some(t) if *t != o.value => format!("{t} ({})", o.value),
        _ => o.value.clone(),
    }
}

impl Form {
    #[allow(clippy::too_many_arguments)]
    pub fn new(session: &str, request: &str, who: Option<String>, server: Option<&str>, message: &str, fields: &[FormField], url: Option<&str>) -> Form {
        Form {
            session: session.into(),
            request: request.into(),
            who,
            lead: None,
            server: clean(server.unwrap_or("A tool")),
            message: message.into(),
            values: fields.iter().map(|f| f.default.clone()).collect(),
            fields: fields.to_vec(),
            url: url.map(String::from),
            at: 0,
            input: Input::default(),
            sel: 0,
            marks: vec![],
            problem: None,
            printed: false,
            since: Instant::now(),
        }
    }

    /// Everything the server says, with nothing cut.
    pub fn body(&self, w: usize) -> Vec<Line> {
        let mut out = wrap(&[plain(reveal(&self.message))], w);
        if let Some(u) = &self.url {
            let (host, odd) = host_of(u);
            out.push(vec![]);
            out.push(vec![dim("It wants you to open a page at "), bold(host)]);
            if odd {
                out.extend(wrap(&[colored("This name is written with unusual letters. It can look like another one.", Color::Red)], w));
            }
            out.extend(chop(&[colored(reveal(u), Color::Code)], w));
        }
        if !self.fields.is_empty() {
            out.push(vec![]);
            let names: Vec<_> = self.fields.iter().map(|f| clean(label(f))).collect();
            out.extend(wrap(&[dim(format!("It asks for: {}", names.join(", ")))], w));
        }
        out
    }

    /// Whether a text cursor is needed.
    pub fn typing(&self) -> bool {
        self.field().is_some_and(is_typed)
    }

    fn field(&self) -> Option<&FormField> {
        self.at.checked_sub(1).and_then(|i| self.fields.get(i))
    }

    fn answers(&self) -> Vec<(&'static str, String)> {
        let send = if self.at > 0 {
            ("s", format!("Send this to {}", self.server))
        } else if self.url.is_some() {
            ("o", "Open this page in the browser".into())
        } else if self.fields.is_empty() {
            ("y", "Yes".into())
        } else {
            ("a", "Answer".into())
        };
        vec![send, ("n", "No, decline".into())]
    }

    /// The choices of a field: options, or yes and no, and leaving it empty.
    fn items(f: &FormField) -> Vec<(Option<Value>, String)> {
        let mut out: Vec<_> = match f.kind {
            FieldKind::Boolean => vec![(Some(true.into()), "Yes".into()), (Some(false.into()), "No".into())],
            _ => f.options.iter().map(|o| (Some(o.value.clone().into()), clean(&option_name(o)))).collect(),
        };
        if !f.required && f.kind != FieldKind::Choices {
            out.push((None, "Leave it empty".into()));
        }
        out
    }

    fn go(&mut self, at: usize, now: Instant) {
        (self.at, self.sel, self.problem, self.since) = (at, 0, None, now);
        self.input = Input::default();
        let Some(f) = self.field().cloned() else { return };
        let value = self.values[at - 1].clone();
        if is_typed(&f) {
            if let Some(v) = &value {
                self.input.set(&v.as_str().map_or_else(|| v.to_string(), String::from));
            }
        } else if f.kind == FieldKind::Choices {
            let on = value.as_ref().and_then(Value::as_array).cloned().unwrap_or_default();
            self.marks = f.options.iter().map(|o| on.iter().any(|v| *v == o.value)).collect();
        } else {
            self.sel = Self::items(&f).iter().position(|i| i.0 == value).unwrap_or(0);
        }
    }

    fn take(&mut self, now: Instant) {
        let Some(f) = self.field().cloned() else { return };
        let got = match f.kind {
            _ if is_typed(&f) => typed(&f, self.input.text()),
            FieldKind::Choices => {
                let on: Vec<Value> = f.options.iter().zip(&self.marks).filter(|(_, m)| **m).map(|(o, _)| o.value.clone().into()).collect();
                Ok(if on.is_empty() && !f.required { None } else { Some(on.into()) })
            }
            _ => Ok(Self::items(&f).into_iter().nth(self.sel).and_then(|i| i.0)),
        };
        let got = got.and_then(|v| match &v {
            None if f.required => Err(format!("{} is needed", label(&f))),
            None => Ok(v),
            Some(x) => check_field(&f, x).map(|_| v),
        });
        match got {
            Ok(v) => {
                self.values[self.at - 1] = v;
                self.go(self.at + 1, now);
            }
            Err(e) => self.problem = Some(clean(&e)),
        }
    }

    /// Handle a key. The first and the last step decide something, so keys meant for the message
    /// box do nothing there.
    pub fn key(&mut self, k: Key, now: Instant) -> Option<Reply> {
        if let Some(f) = self.field().cloned() {
            if k == Key::Esc {
                self.go(self.at - 1, now);
            } else if k == Key::Enter {
                self.take(now);
            } else if is_typed(&f) {
                self.problem = None;
                self.input.edit(k);
            } else {
                let n = Self::items(&f).len();
                match k {
                    Key::Up => self.sel = self.sel.saturating_sub(1),
                    Key::Down => self.sel = (self.sel + 1).min(n.saturating_sub(1)),
                    Key::Char(' ') if f.kind == FieldKind::Choices => {
                        self.problem = None;
                        if let Some(m) = self.marks.get_mut(self.sel) {
                            *m = !*m;
                        }
                    }
                    _ => {}
                }
            }
            return None;
        }
        let first = self.answers()[0].0;
        let pick = match k {
            Key::Up => {
                self.sel = 0;
                return None;
            }
            Key::Down => {
                self.sel = 1;
                return None;
            }
            Key::Esc if self.at > 0 => {
                self.go(self.at - 1, now);
                return None;
            }
            Key::Esc => return Some(Reply::Cancel),
            Key::Char('n' | 'N') => 1,
            Key::Char(c) if c.to_ascii_lowercase().to_string() == first => 0,
            Key::Enter => self.sel,
            _ => {
                self.since = now;
                return None;
            }
        };
        if now.saturating_duration_since(self.since) < GUARD {
            self.since = now;
            return None;
        }
        if pick == 1 {
            return Some(Reply::Decline);
        }
        if let Some(u) = &self.url {
            return Some(Reply::Open(u.clone()));
        }
        if self.at == 0 && !self.fields.is_empty() {
            self.go(1, now);
            return None;
        }
        let content: Map<String, Value> = self.fields.iter().zip(&self.values).filter_map(|(f, v)| Some((f.name.clone(), v.clone()?))).collect();
        Some(Reply::Send(content.into()))
    }

    pub fn paste(&mut self, s: &str) {
        if self.typing() {
            self.input.insert(&s.replace(['\n', '\r'], " "));
        }
        self.since = Instant::now();
    }

    /// Lines of the panel, and where the cursor is.
    pub fn panel(&self, w: usize, height: usize) -> (Vec<Line>, (usize, usize)) {
        let mut lines: Vec<Line> = vec![vec![bold(crate::run::asks(&self.server))]];
        if let Some(who) = self.who.as_ref().filter(|_| !self.server.starts_with("subagent")) {
            lines[0].push(dim(format!("  in a call of {}", clean(who))));
        }
        if let Some(lead) = &self.lead {
            lines[0].push(dim(format!("  {} was asked too", clean(lead))));
        }
        let cursor;
        if let Some(f) = self.field() {
            lines.extend(wrap(&[bold(clean(label(f))), dim(format!("  {} of {}{}", self.at, self.fields.len(), if f.required { "" } else { ", may be left empty" }))], w));
            if let Some(d) = &f.description {
                lines.extend(wrap(&[dim(clean(d))], w));
            }
            let help = if is_typed(f) {
                let (rows, (row, col)) = self.input.rows(w.saturating_sub(4).max(4));
                let from = (row + 1).saturating_sub(6);
                cursor = (lines.len() + row - from, 2 + col);
                for (i, r) in rows.into_iter().enumerate().skip(from).take(6) {
                    lines.push(vec![if i == 0 { colored("❯ ", Color::Ember) } else { plain("  ") }, plain(r)]);
                }
                format!("enter to go on, esc to go back. {NO_SECRETS}")
            } else {
                let items = Self::items(f);
                let from = (self.sel + 1).saturating_sub(SHOWN);
                cursor = (lines.len() + self.sel - from, 0);
                for (i, (_, t)) in items.iter().enumerate().skip(from).take(SHOWN) {
                    let mark = if f.kind != FieldKind::Choices { "" } else if self.marks.get(i) == Some(&true) { "[x] " } else { "[ ] " };
                    lines.push(choice(i == self.sel, vec![plain(fit(&format!("{mark}{t}"), w.saturating_sub(2)))], None));
                }
                if items.len() > SHOWN {
                    lines.push(vec![dim(format!("  {} of {}", self.sel + 1, items.len()))]);
                }
                if f.kind == FieldKind::Choices { "space to mark, enter to go on, esc to go back".into() } else { "enter to choose, esc to go back".into() }
            };
            if let Some(p) = &self.problem {
                lines.extend(wrap(&[colored(p.clone(), Color::Red)], w));
            }
            lines.extend(wrap(&[dim(help)], w));
        } else {
            if self.at > 0 {
                lines.push(vec![dim("This will be sent:")]);
                for (f, v) in self.fields.iter().zip(&self.values) {
                    lines.extend(wrap(&[dim(format!("{}: ", clean(label(f)))), plain(reveal(&in_words(f, v.as_ref())))], w));
                }
            } else if self.printed {
                lines.push(vec![dim("It is shown in full above.")]);
            } else {
                lines.extend(self.body(w));
            }
            lines.push(vec![]);
            cursor = (lines.len() + self.sel, 0);
            for (i, (k, t)) in self.answers().into_iter().enumerate() {
                lines.push(choice(i == self.sel, vec![plain(t)], Some(k)));
            }
            lines.push(vec![dim(if self.at > 0 { "esc to change something" } else { "esc to close it without an answer" })]);
        }
        // The choices matter most.
        let cut = lines.len().saturating_sub(height);
        lines.drain(..cut);
        (lines, (cursor.0.saturating_sub(cut), cursor.1))
    }
}

fn is_typed(f: &FormField) -> bool {
    matches!(f.kind, FieldKind::Text | FieldKind::Number | FieldKind::Integer)
}
