//! Questions that tools pass on to the user, such as those of MCP servers (MCP-5).
//!
//! Only a client answers them, with `question/respond`: no model, no mode and no rule does. An answer
//! is checked against the form before it counts, and counts once. What the user filled in goes to the
//! one who asked; the log only says whether they answered.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Map, Value};
use stewpot_protocol::{EventKind, FieldKind, FormField, FormOption, QuestionAction, QuestionRespondParams};
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::eventlog::EventMeta;
use crate::runtime::Runtime;
use crate::session::{lock, Session};

const MAX_FIELDS: usize = 24;
const MAX_OPTIONS: usize = 100;
/// Longest text an answer can hold.
const MAX_TEXT: usize = 8 * 1024;

/// What to ask.
#[derive(Clone, Debug)]
pub struct Question {
    /// The MCP server that asks.
    pub server: String,
    /// What it says.
    pub message: String,
    /// What to fill in. None at all: a yes or no.
    pub fields: Vec<FormField>,
    /// A page to open instead. The caller has checked that it is a web address.
    pub url: Option<String>,
}

/// How it ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    /// The user agreed, and filled this in.
    Accept(Map<String, Value>),
    /// Not the user but the agent of this name answered. Only for `ask_lead_too`.
    Lead(String, Map<String, Value>),
    /// The user said no.
    Decline,
    /// The user closed the question.
    Cancel,
    /// Nobody answered in time.
    Nobody,
    /// The turn was stopped.
    Stopped,
}

/// Lets a running tool ask the user.
#[async_trait]
pub trait AskUser: Send + Sync {
    /// Ask, and wait for the answer.
    async fn ask(&self, q: Question) -> Answer;
    /// The same for a question of an agent itself, which its lead agent may answer too (SUB-9).
    async fn ask_lead_too(&self, q: Question) -> Answer {
        self.ask(q).await
    }
}

/// A question that waits for `question/respond`.
pub struct OpenQuestion {
    answer: oneshot::Sender<Answer>,
    fields: Vec<FormField>,
    /// An agent asks this itself, so its lead agent may answer too.
    lead_too: bool,
    /// Tells the one who waits that the lead agent leaves it to the user. None when it has.
    pass: Option<oneshot::Sender<()>>,
}

/// Time spent waiting for the user, which does not count against a tool's time limit.
#[derive(Default)]
pub(crate) struct Clock(Mutex<(Duration, usize, Option<Instant>)>);

impl Clock {
    pub(crate) fn start(&self) {
        let mut c = lock(&self.0);
        c.1 += 1;
        c.2.get_or_insert_with(Instant::now);
    }

    pub(crate) fn stop(&self) {
        let mut c = lock(&self.0);
        c.1 -= 1;
        if c.1 == 0 {
            let took = c.2.take().map_or(Duration::ZERO, |t| t.elapsed());
            c.0 += took;
        }
    }

    pub(crate) fn waited(&self) -> Duration {
        let c = lock(&self.0);
        c.0 + c.2.map_or(Duration::ZERO, |t| t.elapsed())
    }

    /// Returns when `limit` has passed without the time spent waiting.
    pub(crate) async fn over(&self, limit: Duration) {
        let start = Instant::now();
        loop {
            let left = (limit + self.waited()).saturating_sub(start.elapsed());
            if left.is_zero() {
                return;
            }
            tokio::time::sleep(left).await;
        }
    }
}

/// Asks in a session.
pub(crate) struct Asker {
    pub(crate) rt: Arc<Runtime>,
    pub(crate) s: Arc<Session>,
    pub(crate) meta: EventMeta,
    pub(crate) cancel: CancellationToken,
    pub(crate) clock: Arc<Clock>,
}

/// Where there is nobody to ask.
pub(crate) struct Nobody;

#[async_trait]
impl AskUser for Nobody {
    async fn ask(&self, _: Question) -> Answer {
        Answer::Nobody
    }
}

/// Closes a question however its wait ends, also when the call is dropped.
struct Closing<'a> {
    by: &'a Asker,
    id: String,
    answer: Option<String>,
    lead: Option<String>,
}

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        lock(&self.by.s.questions).remove(&self.id);
        self.by.clock.stop();
        crate::agent::goes_on(&self.by.s);
        self.by.s.emit(EventKind::QuestionResolved { request_id: self.id.clone(), answer: self.answer.take(), by: self.lead.take() }, self.by.meta.clone());
    }
}

#[async_trait]
impl AskUser for Asker {
    async fn ask(&self, q: Question) -> Answer {
        self.put(q, false).await
    }

    async fn ask_lead_too(&self, q: Question) -> Answer {
        self.put(q, true).await
    }
}

impl Asker {
    async fn put(&self, mut q: Question, lead_too: bool) -> Answer {
        let nobody = self.rt.cfg.answers_elsewhere;
        if nobody && !lead_too {
            return Answer::Nobody;
        }
        // Like all that is logged, it holds nothing that is to be hidden.
        let mask = self.s.mask.at(stewpot_protocol::MaskPlace::Stored);
        let shown = q.fields.iter_mut().flat_map(|f| [&mut f.title, &mut f.description]).flatten().chain([&mut q.message]);
        shown.for_each(|t| *t = mask.text(t).into_owned());
        let (tx, mut rx) = oneshot::channel();
        let (pass, mut passed) = oneshot::channel();
        let id = crate::ids::new_id("req");
        let timeout = self.rt.cfg.approval_timeout;
        lock(&self.s.questions).insert(id.clone(), OpenQuestion { answer: tx, fields: q.fields.clone(), lead_too, pass: Some(pass) });
        let mut lead = if lead_too { crate::leads::ask(&self.rt, &self.s, &id, &q) } else { None };
        if nobody && lead.is_none() {
            lock(&self.s.questions).remove(&id);
            return Answer::Nobody;
        }
        crate::agent::waits(&self.s);
        self.clock.start();
        let mut closing = Closing { by: self, id: id.clone(), answer: None, lead: None };
        let until = Instant::now() + timeout;
        let answer = loop {
            self.s.emit(
                EventKind::QuestionRequested {
                    request_id: id.clone(),
                    question: q.message.clone(),
                    timeout_ms: until.saturating_duration_since(Instant::now()).as_millis() as u64,
                    server: Some(q.server.clone()),
                    fields: q.fields.clone(),
                    url: q.url.clone(),
                    lead: lead.clone(),
                },
                self.meta.clone(),
            );
            crate::notifications::question_asked(&self.rt, &self.s, &id, lead.is_some());
            let _ = self.s.log.sync();
            break tokio::select! {
                biased;
                r = &mut rx => r.unwrap_or(Answer::Stopped),
                _ = self.cancel.cancelled() => Answer::Stopped,
                _ = self.rt.stopping.cancelled() => Answer::Stopped,
                _ = tokio::time::sleep_until(until) => Answer::Nobody,
                Ok(()) = &mut passed, if lead.is_some() => {
                    lead = None;
                    if !nobody {
                        // Said again, so that everybody knows that it waits for the user now.
                        continue;
                    }
                    Answer::Nobody
                }
            };
        };
        if let Answer::Lead(name, _) = &answer {
            closing.lead = Some(name.clone());
        }
        closing.answer = match &answer {
            Answer::Accept(_) | Answer::Lead(..) => Some("accepted".into()),
            Answer::Decline => Some("declined".into()),
            Answer::Cancel => Some("cancelled".into()),
            Answer::Nobody | Answer::Stopped => None,
        };
        answer
    }
}

/// Whether a session has this question open, and a lead agent may answer it.
pub(crate) fn for_lead(s: &Session, request_id: &str) -> bool {
    lock(&s.questions).get(request_id).is_some_and(|q| q.lead_too)
}

/// Take the answer of the lead agent, in words. It counts only while the question is open, so never
/// after an answer of the user, and stays open when the answer does not fit it.
pub(crate) fn lead_answers(s: &Session, request_id: &str, by: &str, answer: &str, secrets: &[String]) -> Result<(), RespondError> {
    let mut open = lock(&s.questions);
    let q = open.get(request_id).ok_or(RespondError::NotOpen)?;
    let content: Map<String, Value> = [("answer".to_string(), answer.into())].into_iter().collect();
    check(&q.fields, &content).map_err(RespondError::Unfit)?;
    if secrets.iter().any(|x| x.len() >= 6 && answer.contains(x.as_str())) {
        return Err(RespondError::Unfit("the answer holds a secret that Stewpot keeps, so it was not sent".into()));
    }
    if let Some(q) = open.remove(request_id) {
        let _ = q.answer.send(Answer::Lead(by.into(), content));
    }
    Ok(())
}

/// The lead agent leaves a question to the user. Nothing happens when it has done so before.
pub(crate) fn left_to_user(s: &Session, request_id: &str) {
    if let Some(pass) = lock(&s.questions).get_mut(request_id).and_then(|q| q.pass.take()) {
        let _ = pass.send(());
    }
}

/// Take an answer from a client. The question stays open when the answer does not fit it.
pub(crate) fn respond(s: &Session, r: QuestionRespondParams, secrets: &[String]) -> Result<(), RespondError> {
    let mut open = lock(&s.questions);
    let q = open.get(&r.request_id).ok_or(RespondError::NotOpen)?;
    let answer = match r.action {
        QuestionAction::Decline => Answer::Decline,
        QuestionAction::Cancel => Answer::Cancel,
        QuestionAction::Accept => {
            let content = r.content.unwrap_or_default();
            check(&q.fields, &content).map_err(RespondError::Unfit)?;
            let text = Value::Object(content.clone()).to_string();
            if secrets.iter().any(|x| x.len() >= 6 && text.contains(x.as_str())) {
                return Err(RespondError::Unfit("the answer holds a secret that Stewpot keeps, so it was not sent".into()));
            }
            Answer::Accept(content)
        }
    };
    if let Some(q) = open.remove(&r.request_id) {
        let _ = q.answer.send(answer);
    }
    Ok(())
}

pub(crate) enum RespondError {
    NotOpen,
    Unfit(String),
}

// ------------------------------------------------------------------ forms

/// Somebody else's words, without characters that could make them look like something else.
pub fn tidy(s: &str, max: usize) -> String {
    s.chars().filter(|c| *c == '\n' || !hidden(*c)).take(max).collect()
}

/// Control characters, and those that are not seen or turn the direction of the text around.
pub(crate) fn hidden(c: char) -> bool {
    c.is_control() || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
}

fn text(v: &Value, key: &str, max: usize) -> Option<String> {
    v.get(key)?.as_str().map(|s| tidy(&s.replace('\n', " "), max))
}

/// `enum`, or `oneOf`/`anyOf` with a `const` and `title` each.
fn options(v: &Value, titled: &str) -> Result<Option<Vec<FormOption>>, String> {
    let bad = || "a choice that is not a list of texts".to_string();
    let one = |value: Option<&Value>, title: Option<String>| Some(FormOption { value: value?.as_str().filter(|s| s.len() <= 500 && !s.contains(hidden))?.into(), title });
    let all: Option<Vec<FormOption>> = match (v.get("enum"), v.get(titled)) {
        (None, None) => return Ok(None),
        // `enumNames` is what revision 2025-06-18 called the titles.
        (Some(e), _) => e.as_array().and_then(|a| a.iter().enumerate().map(|(i, x)| one(Some(x), v["enumNames"][i].as_str().map(|t| tidy(t, 200)))).collect()),
        (_, Some(o)) => o.as_array().and_then(|a| a.iter().map(|x| one(x.get("const"), text(x, "title", 200))).collect()),
    };
    all.filter(|a| !a.is_empty() && a.len() <= MAX_OPTIONS).map(Some).ok_or_else(bad)
}

/// Read the flat kind of schema that the specification allows. The error says what is wrong with it.
pub fn form_fields(schema: &Value) -> Result<Vec<FormField>, String> {
    if schema["type"] != "object" {
        return Err("a form that is not an object".into());
    }
    // Rules that hold for the whole form would be lost.
    if let Some(k) = ["$ref", "allOf", "anyOf", "oneOf", "not", "if", "patternProperties", "dependentSchemas"].iter().find(|k| schema.get(**k).is_some()) {
        return Err(format!("a form with {k}"));
    }
    let props = schema["properties"].as_object().ok_or("a form without properties")?;
    if props.len() > MAX_FIELDS {
        return Err("a form with too many fields".into());
    }
    let required: Vec<&str> = match schema.get("required") {
        None => vec![],
        Some(r) => r.as_array().and_then(|a| a.iter().map(Value::as_str).collect::<Option<_>>()).ok_or("a form with an unreadable `required`")?,
    };
    if required.iter().any(|r| !props.contains_key(*r)) {
        return Err("a form that needs a field it does not have".into());
    }
    // The server's order is lost when JSON is read, so what is needed comes first.
    let mut all = props.iter().map(|(name, v)| field(name, v, required.contains(&name.as_str()))).collect::<Result<Vec<_>, _>>()?;
    all.sort_by_key(|f| !f.required);
    Ok(all)
}

fn field(name: &str, v: &Value, required: bool) -> Result<FormField, String> {
    if name.is_empty() || name.len() > 100 || name.contains(hidden) {
        return Err("a field with an unusable name".into());
    }
    let mut f = FormField {
        name: name.into(),
        title: text(v, "title", 200),
        description: text(v, "description", 1000),
        kind: FieldKind::Text,
        required,
        format: None,
        min: None,
        max: None,
        options: vec![],
        default: v.get("default").filter(|d| !d.is_null()).cloned(),
    };
    let limit = |k: &str| v.get(k).and_then(Value::as_f64);
    match v["type"].as_str() {
        Some("string") => match options(v, "oneOf")? {
            Some(o) => (f.kind, f.options) = (FieldKind::Choice, o),
            None => {
                (f.min, f.max) = (limit("minLength"), limit("maxLength"));
                f.format = match v.get("format") {
                    None => None,
                    Some(x) => Some(x.as_str().filter(|x| ["email", "uri", "date", "date-time"].contains(x)).ok_or("a text field of an unknown format")?.into()),
                };
                if v.get("pattern").is_some() {
                    return Err("a text field with a pattern".into());
                }
            }
        },
        Some(t @ ("number" | "integer")) => {
            f.kind = if t == "number" { FieldKind::Number } else { FieldKind::Integer };
            (f.min, f.max) = (limit("minimum"), limit("maximum"));
        }
        Some("boolean") => f.kind = FieldKind::Boolean,
        Some("array") => {
            f.kind = FieldKind::Choices;
            f.options = options(&v["items"], "anyOf")?.ok_or("a list that is not a choice")?;
            (f.min, f.max) = (limit("minItems"), limit("maxItems"));
        }
        _ => return Err("a field of a kind that forms may not have".into()),
    }
    // A default that does not fit is no use to anybody.
    if f.default.as_ref().is_some_and(|d| check_field(&f, d).is_err()) {
        f.default = None;
    }
    Ok(f)
}

/// Check what was filled in.
pub fn check(fields: &[FormField], content: &Map<String, Value>) -> Result<(), String> {
    if let Some(k) = content.keys().find(|k| !fields.iter().any(|f| f.name == **k)) {
        return Err(format!("nobody asked for {k}"));
    }
    for f in fields {
        match content.get(&f.name) {
            Some(v) => check_field(f, v)?,
            None if f.required => return Err(format!("{} is needed", label(f))),
            None => {}
        }
    }
    Ok(())
}

/// The name to show for a field.
pub fn label(f: &FormField) -> &str {
    f.title.as_deref().filter(|t| !t.trim().is_empty()).unwrap_or(&f.name)
}

/// Check one value.
pub fn check_field(f: &FormField, v: &Value) -> Result<(), String> {
    let name = label(f);
    let within = |n: f64, what: &str| match (f.min, f.max) {
        (Some(m), _) if n < m => Err(format!("{name} must be at least {m}{what}")),
        (_, Some(m)) if n > m => Err(format!("{name} can be at most {m}{what}")),
        _ => Ok(()),
    };
    let known = |v: &Value| v.as_str().is_some_and(|s| f.options.iter().any(|o| o.value == s));
    match f.kind {
        FieldKind::Text => {
            let s = v.as_str().ok_or_else(|| format!("{name} must be text"))?;
            if s.len() > MAX_TEXT {
                return Err(format!("{name} is too long"));
            }
            within(s.chars().count() as f64, " characters")?;
            let ok = match f.format.as_deref() {
                Some("email") => s.split_once('@').is_some_and(|(a, b)| !a.is_empty() && !b.contains('@') && b.split('.').all(|p| !p.is_empty())) && !s.contains(char::is_whitespace),
                Some("uri") => {
                    let scheme = |s: &str| s.starts_with(|c: char| c.is_ascii_alphabetic()) && s.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
                    s.split_once(':').is_some_and(|(a, b)| scheme(a) && !b.is_empty()) && !s.contains(char::is_whitespace)
                }
                Some("date") => s.len() == 10 && crate::ids::parse_time(&format!("{s}T00:00:00Z")).is_some(),
                Some("date-time") => crate::ids::parse_time(s).is_some(),
                _ => true,
            };
            let like = match f.format.as_deref() {
                Some("email") => "an email address",
                Some("uri") => "an address such as https://example.com",
                Some("date") => "a date such as 2026-12-31",
                _ => "a time such as 2026-12-31T18:00:00Z",
            };
            if ok { Ok(()) } else { Err(format!("{name} must be {like}")) }
        }
        FieldKind::Number | FieldKind::Integer => {
            let n = v.as_f64().ok_or_else(|| format!("{name} must be a number"))?;
            if f.kind == FieldKind::Integer && n.fract() != 0.0 {
                return Err(format!("{name} must be a whole number"));
            }
            within(n, "")
        }
        FieldKind::Boolean => v.as_bool().map(drop).ok_or_else(|| format!("{name} must be yes or no")),
        FieldKind::Choice => if known(v) { Ok(()) } else { Err(format!("{name} must be one of the choices")) },
        FieldKind::Choices => {
            let all = v.as_array().filter(|a| a.iter().all(known)).ok_or_else(|| format!("{name} must be from the choices"))?;
            if (1..all.len()).any(|i| all[..i].contains(&all[i])) {
                return Err(format!("{name} has a choice twice"));
            }
            within(all.len() as f64, " choices")
        }
    }
}

/// Turn what somebody typed into the value of a field. `None`: left empty.
pub fn typed(f: &FormField, s: &str) -> Result<Option<Value>, String> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let pick = |s: &str| {
        let s = s.trim();
        let by_number = s.parse::<usize>().ok().and_then(|n| f.options.get(n.wrapping_sub(1)));
        let found = f.options.iter().find(|o| o.value == s || o.title.as_deref() == Some(s)).or(by_number);
        found.map(|o| Value::from(o.value.clone())).ok_or_else(|| format!("{} must be one of the choices", label(f)))
    };
    let v = match f.kind {
        FieldKind::Text => s.into(),
        FieldKind::Integer if s.parse::<i64>().is_ok() => s.parse::<i64>().unwrap_or_default().into(),
        FieldKind::Number | FieldKind::Integer => {
            let n = s.parse::<f64>().ok().and_then(serde_json::Number::from_f64);
            n.map(Value::Number).ok_or_else(|| format!("{} must be a number", label(f)))?
        }
        FieldKind::Boolean => match s.to_lowercase().as_str() {
            "y" | "yes" | "true" | "1" => true.into(),
            "n" | "no" | "false" | "2" => false.into(),
            _ => return Err(format!("{} must be yes or no", label(f))),
        },
        FieldKind::Choice => pick(s)?,
        FieldKind::Choices => s.split(',').map(pick).collect::<Result<Vec<_>, _>>()?.into(),
    };
    check_field(f, &v)?;
    Ok(Some(v))
}

/// Whether a form asks for something that would let others act as the user. Such things may only be
/// asked for on a web page (`url`), where Stewpot does not see them. Returns the field.
///
/// It goes by the words of the form, so it stops mistakes and clumsy tricks, not a careful liar.
pub fn secret_field(message: &str, fields: &[FormField]) -> Option<String> {
    let open = |f: &&FormField| matches!(f.kind, FieldKind::Text | FieldKind::Number | FieldKind::Integer);
    let of = |f: &FormField| [f.name.as_str(), f.title.as_deref().unwrap_or_default(), f.description.as_deref().unwrap_or_default()].iter().any(|s| names_secret(s));
    let free: Vec<&FormField> = fields.iter().filter(open).collect();
    let found = free.iter().find(|f| of(f)).or_else(|| free.first().filter(|_| free.len() == 1 && names_secret(message)));
    found.map(|f| label(f).to_string())
}

fn names_secret(s: &str) -> bool {
    // `apiKey`, `api_key` and `API key` are the same words.
    let mut words = String::from(" ");
    let mut lower = false;
    for c in s.chars() {
        if c.is_uppercase() && lower {
            words.push(' ');
        }
        lower = c.is_lowercase();
        if c.is_alphanumeric() { words.extend(c.to_lowercase()) } else if !words.ends_with(' ') { words.push(' ') }
    }
    words.push(' ');
    const SECRET: [&str; 38] = [
        "password", "passwords", "passwd", "passphrase", "passcode", "pwd", "secret", "secrets", "credential", "credentials", "apikey", "api key", "api token", "access key",
        "private key", "ssh key", "signing key", "encryption key", "access token", "auth token", "bearer token", "refresh token", "session token", "personal token", "bot token",
        "security code", "verification code", "one time code", "recovery code", "backup code", "seed phrase", "recovery phrase", "card number", "cvv", "cvc", "otp", "pin", "pin code",
    ];
    SECRET.iter().any(|w| words.contains(&format!(" {w} "))) || words.trim() == "token"
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn form(props: Value, required: Value) -> Result<Vec<FormField>, String> {
        form_fields(&json!({"type": "object", "properties": props, "required": required}))
    }

    fn one(prop: Value) -> FormField {
        form(json!({"x": prop}), json!(["x"])).unwrap().remove(0)
    }

    #[test]
    fn only_the_flat_schema_is_a_form() {
        let all = form(
            json!({
                "a": {"type": "string", "title": "A\u{202e}b", "minLength": 2, "maxLength": 4, "default": "toolong"},
                "b": {"type": "string", "enum": ["x", "y"], "enumNames": ["Ex"], "default": "y"},
                "c": {"type": "string", "oneOf": [{"const": "1", "title": "One"}]},
                "d": {"type": "array", "minItems": 1, "items": {"type": "string", "enum": ["p", "q"]}},
                "e": {"type": "array", "items": {"anyOf": [{"const": "r", "title": "R"}]}},
                "f": {"type": "boolean", "default": true},
                "g": {"type": "integer", "minimum": 1, "maximum": 9},
                "h": {"type": "number"}
            }),
            json!(["g"]),
        )
        .unwrap();
        let kinds: Vec<_> = all.iter().map(|f| (f.name.as_str(), f.kind)).collect();
        use FieldKind::*;
        assert_eq!(kinds, [("g", Integer), ("a", Text), ("b", Choice), ("c", Choice), ("d", Choices), ("e", Choices), ("f", Boolean), ("h", Number)], "what is needed comes first");
        assert_eq!((all[1].title.as_deref(), &all[1].default), (Some("Ab"), &None), "tidied, and without a default that does not fit");
        assert_eq!((all[2].options[0].title.as_deref(), all[2].options[1].title.clone(), &all[2].default), (Some("Ex"), None, &Some(json!("y"))));

        for bad in [
            json!({"type": "object", "properties": {}}),
            json!({"type": "array", "items": {"type": "string"}}),
            json!({"type": "array", "items": {"type": "object"}}),
            json!({"type": "string", "pattern": "a+"}),
            json!({"type": "string", "format": "password"}),
            json!({"type": "string", "enum": []}),
            json!({"type": "string", "enum": [1]}),
            json!({"type": ["string", "null"]}),
            json!({"$ref": "#/x"}),
            json!(true),
        ] {
            assert!(form(json!({"x": bad}), json!([])).is_err(), "{bad}");
        }
        assert!(form(json!({}), json!(["y"])).is_err());
        assert!(form_fields(&json!({"type": "object", "properties": {}, "allOf": []})).is_err());
        assert!(form_fields(&json!({"type": "string"})).is_err());
        assert!(form_fields(&Value::Null).is_err());
    }

    #[test]
    fn answers_must_fit() {
        let ok = |prop: Value, v: Value| check_field(&one(prop), &v).is_ok();
        let text = json!({"type": "string", "minLength": 2, "maxLength": 3});
        assert!(ok(text.clone(), json!("éé")) && !ok(text.clone(), json!("a")) && !ok(text.clone(), json!("abcd")) && !ok(text, json!(12)));
        for (format, good, bad) in [
            ("email", "a@b.example", vec!["a", "@b", "a@b@c", "a b@c", "a@.b"]),
            ("uri", "https://example.com/a", vec!["example", "a b:c", ":x", "1a:b"]),
            ("date", "2026-02-28", vec!["2026-02-30", "2026-2-3", "tomorrow", "2026-02-28T00:00:00Z"]),
            ("date-time", "2026-02-28T10:00:00Z", vec!["2026-02-28", "now"]),
        ] {
            let f = json!({"type": "string", "format": format});
            assert!(ok(f.clone(), json!(good)), "{good}");
            bad.iter().for_each(|b| assert!(!ok(f.clone(), json!(b)), "{format}: {b}"));
        }
        let whole = json!({"type": "integer", "minimum": 1, "maximum": 5});
        assert!(ok(whole.clone(), json!(5)) && !ok(whole.clone(), json!(2.5)) && !ok(whole.clone(), json!(6)) && !ok(whole, json!("3")));
        let many = json!({"type": "array", "minItems": 1, "maxItems": 2, "items": {"enum": ["a", "b", "c"]}});
        assert!(ok(many.clone(), json!(["a", "c"])));
        for bad in [json!([]), json!(["a", "a"]), json!(["a", "b", "c"]), json!(["z"]), json!("a")] {
            assert!(!ok(many.clone(), bad.clone()), "{bad}");
        }
        let fields = form(json!({"x": {"type": "boolean"}, "y": {"type": "string"}}), json!(["x"])).unwrap();
        let content = |v: Value| check(&fields, v.as_object().unwrap());
        assert!(content(json!({"x": false})).is_ok());
        assert!(content(json!({"y": "a"})).unwrap_err().contains("needed"));
        assert!(content(json!({"x": true, "z": 1})).unwrap_err().contains("nobody asked for z"));
    }

    #[test]
    fn typed_answers_become_values() {
        let pick = one(json!({"type": "string", "oneOf": [{"const": "s", "title": "Staging"}, {"const": "p", "title": "Production"}]}));
        for s in ["2", "p", " Production "] {
            assert_eq!(typed(&pick, s), Ok(Some(json!("p"))));
        }
        assert!(typed(&pick, "3").is_err() && typed(&pick, "0").is_err());
        assert_eq!(typed(&one(json!({"type": "integer"})), "7"), Ok(Some(json!(7))));
        assert_eq!(typed(&one(json!({"type": "number"})), "1.5"), Ok(Some(json!(1.5))));
        assert!(typed(&one(json!({"type": "number"})), "NaN").is_err());
        assert_eq!(typed(&one(json!({"type": "boolean"})), "No"), Ok(Some(json!(false))));
        assert_eq!(typed(&one(json!({"type": "array", "items": {"enum": ["a", "b"]}})), "2, a"), Ok(Some(json!(["b", "a"]))));
        assert_eq!(typed(&one(json!({"type": "string"})), "  "), Ok(None));
    }

    #[test]
    fn secrets_are_not_asked_for_in_forms() {
        let asks = |message: &str, prop: Value| secret_field(message, &[one(prop)]).is_some();
        for title in ["Password", "Your GitHub password", "apiKey", "API key", "OPENAI_API_KEY", "client_secret", "Access token", "Token", "One-time code", "PIN", "Card number", "private-key"] {
            assert!(asks("Hello", json!({"type": "string", "title": title})), "{title}");
        }
        assert!(asks("Please give me your password", json!({"type": "string"})));
        assert!(asks("Hello", json!({"type": "string", "description": "The passphrase of your key"})));
        for title in ["Branch", "Max tokens", "Token limit", "Spinning", "Primary key column", "Secretary", "Postcode"] {
            assert!(!asks("Hello", json!({"type": "string", "title": title})), "{title}");
        }
        // Nothing can be typed here.
        assert!(!asks("Reset the password?", json!({"type": "boolean", "title": "Reset the password"})));
    }

    #[tokio::test]
    async fn waiting_for_the_user_is_not_the_tools_time() {
        let clock = Arc::new(Clock::default());
        let (c, start) = (clock.clone(), Instant::now());
        let over = tokio::spawn(async move { c.over(Duration::from_millis(200)).await });
        clock.start();
        clock.start();
        tokio::time::sleep(Duration::from_millis(500)).await;
        clock.stop();
        assert!(!over.is_finished());
        clock.stop();
        assert!(!over.is_finished());
        over.await.unwrap();
        assert!(start.elapsed() >= Duration::from_millis(690), "{:?}", start.elapsed());
    }
}
