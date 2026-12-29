//! Masking of sensitive information (MSK-1 to MSK-6).
//!
//! [`crate::detect`] finds it, the rules here say what happens to it, and [`Masker`] does it in the
//! four places: what a model provider gets, what is stored and shown, telemetry, and what calls
//! give to the outside. Known secrets (SEC-2) are hidden in all four, whatever the rules say.
//!
//! **Stand-ins.** A stand-in is made from the value and a key that only this computer has, so the
//! same value gets the same one, and no list of values is kept. The value is put back in one case
//! only: `core.edit` writes a line back into the file the line is in ([`Masker::edited`]). Nothing
//! else can be told what a stand-in stands for, because where a command, a server or a tool would
//! take the value cannot be known.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use stewpot_protocol::{ContentBlock, EventKind, MaskAction, MaskCount, MaskEffective, MaskPattern, MaskPlace, MaskRule, MaskingSpec, Message};

use crate::detect::{Detector, Found, Pieces, CREDENTIALS, FORMS, KINDS};
use crate::secrets::{redact, Cleaner, SecretsBroker};

/// Every place.
pub const PLACES: [MaskPlace; 4] = [MaskPlace::Model, MaskPlace::Stored, MaskPlace::Telemetry, MaskPlace::Outside];

/// The action in each of [`PLACES`].
type Actions = [MaskAction; 4];

/// Actions in the given places, and nothing elsewhere.
fn placed(action: MaskAction, places: &[MaskPlace]) -> Actions {
    PLACES.map(|p| if places.contains(&p) { action } else { MaskAction::Off })
}

fn stricter(a: Actions, b: Actions) -> Actions {
    std::array::from_fn(|i| a[i].max(b[i]))
}

#[derive(Clone, Debug)]
struct Own {
    name: String,
    re: Regex,
    actions: Actions,
}

/// What happens to each form, and where.
#[derive(Clone, Debug)]
pub struct Rules {
    forms: Vec<Actions>,
    own: Vec<Own>,
}

impl Default for Rules {
    /// Credentials are hidden everywhere. Personal data is not looked for until somebody asks.
    fn default() -> Self {
        let of = |kind: &str| if kind == CREDENTIALS { [MaskAction::Hide; 4] } else { [MaskAction::Off; 4] };
        Rules { forms: FORMS.iter().map(|f| of(f.kind)).collect(), own: vec![] }
    }
}

/// Longest pattern of the user's own.
const MAX_PATTERN: usize = 4096;

/// Compile a pattern of the user's own, or say what is wrong with it.
pub fn own_pattern(pattern: Option<&str>, words: &[String]) -> Result<Regex, String> {
    let mut parts: Vec<String> = pattern.iter().map(|p| format!("(?:{p})")).collect();
    for w in words.iter().map(|w| w.trim()).filter(|w| !w.is_empty()) {
        let edge = |c: Option<char>| if c.is_some_and(|c| c.is_alphanumeric() || c == '_') { r"\b" } else { "" };
        let spaced = w.split_whitespace().map(regex::escape).collect::<Vec<_>>().join(r"\s+");
        parts.push(format!("(?i:{}{spaced}{})", edge(w.chars().next()), edge(w.chars().next_back())));
    }
    if parts.is_empty() {
        return Err("it has neither a pattern nor words".into());
    }
    if pattern.is_some_and(|p| p.len() > MAX_PATTERN) {
        return Err(format!("the pattern is longer than {MAX_PATTERN} characters"));
    }
    let re = regex::RegexBuilder::new(&parts.join("|")).size_limit(4 << 20).build().map_err(|e| e.to_string())?;
    if re.is_match("") {
        return Err("it fits an empty text, so it would be found everywhere".into());
    }
    Ok(re)
}

/// How a layer's rules count.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Layer<'a> {
    /// They are the least there is.
    Administrator,
    /// They replace the defaults, but nothing goes below the administrator's.
    User(&'a Rules),
    /// They can only make it stricter.
    Project,
}

impl PartialEq for Rules {
    fn eq(&self, other: &Self) -> bool {
        self.forms == other.forms && self.own.len() == other.own.len()
    }
}

impl Rules {
    /// No rule at all.
    pub fn none() -> Self {
        Rules { forms: vec![[MaskAction::Off; 4]; FORMS.len()], own: vec![] }
    }

    /// Add what a layer says. Returns what of it does not count, by name, and why.
    pub(crate) fn add(&mut self, spec: &MaskingSpec, layer: Layer) -> Result<Vec<(String, String)>, String> {
        let everywhere = spec.places.clone().unwrap_or(PLACES.to_vec());
        let actions = |r: &MaskRule| match r {
            MaskRule::Action(a) => placed(*a, &everywhere),
            MaskRule::In(i) => placed(i.action, &i.places),
        };
        for name in spec.kinds.keys() {
            if !KINDS.contains(&name.as_str()) && !FORMS.iter().any(|f| f.name == name) {
                let forms: Vec<&str> = KINDS.iter().copied().chain(FORMS.iter().map(|f| f.name)).collect();
                return Err(format!("masking knows no kind {name:?}; there are {}", forms.join(", ")));
            }
        }
        let mut skipped = vec![];
        for (i, f) in FORMS.iter().enumerate() {
            // Naming only the places moves the default there.
            let kind = spec.kinds.get(f.kind).map(actions).or_else(|| (spec.places.is_some() && f.kind == CREDENTIALS).then(|| placed(MaskAction::Hide, &everywhere)));
            let Some(want) = spec.kinds.get(f.name).map(actions).or(kind) else { continue };
            let (least, why) = match layer {
                Layer::Administrator => ([MaskAction::Off; 4], ""),
                Layer::User(floor) => (floor.forms[i], "the administrator set a stricter rule"),
                Layer::Project => (self.forms[i], "this layer can only make masking stricter"),
            };
            self.forms[i] = stricter(want, least);
            if self.forms[i] != want && layer != Layer::Project || layer == Layer::Project && want.iter().zip(&least).any(|(w, l)| *w != MaskAction::Off && w < l) {
                skipped.push((f.name.to_string(), why.to_string()));
            }
        }
        for p in &spec.patterns {
            let MaskPattern { name, pattern, words, action, places } = p;
            if name.is_empty() || name.len() > 40 || !name.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)) {
                return Err(format!("masking pattern {name:?}: a name has up to 40 letters, digits, - and _"));
            }
            let re = own_pattern(pattern.as_deref(), words).map_err(|e| format!("masking pattern {name}: {e}"))?;
            let actions = placed(action.unwrap_or(MaskAction::Hide), places.as_ref().unwrap_or(&everywhere));
            self.own.push(Own { name: name.clone(), re, actions });
        }
        Ok(skipped)
    }

    /// The stricter of both, for each form and place.
    pub(crate) fn join(&mut self, other: &Rules) {
        for (a, b) in self.forms.iter_mut().zip(&other.forms) {
            *a = stricter(*a, *b);
        }
        self.own.extend(other.own.iter().cloned());
    }

    /// Only what is stricter than the defaults.
    pub(crate) fn above_default(mut self) -> Rules {
        for (a, d) in self.forms.iter_mut().zip(&Rules::default().forms) {
            for i in 0..4 {
                if a[i] <= d[i] {
                    a[i] = MaskAction::Off;
                }
            }
        }
        self
    }

    fn actions(&self, form: usize) -> &Actions {
        self.forms.get(form).unwrap_or_else(|| &self.own[form - FORMS.len()].actions)
    }

    /// The action for a form in a place. What is hidden in the session is hidden from the model.
    fn action(&self, form: usize, place: MaskPlace) -> MaskAction {
        let a = self.actions(form);
        match place {
            MaskPlace::Model => a[0].max(a[1]),
            p => a[PLACES.iter().position(|x| *x == p).unwrap_or(0)],
        }
    }

    fn name(&self, form: usize) -> (&str, &str) {
        FORMS.get(form).map_or_else(|| (self.own[form - FORMS.len()].name.as_str(), "own"), |f| (f.name, f.kind))
    }

    fn all(&self) -> std::ops::Range<usize> {
        0..FORMS.len() + self.own.len()
    }

    /// What to look for: forms for which `which` holds. A pattern of the user's own that does not
    /// count here is given one that fits nothing, so that the numbers stay the same.
    fn detector(&self, which: impl Fn(usize) -> bool) -> Detector {
        let own = self.own.iter().enumerate();
        let any = own.clone().any(|(i, _)| which(FORMS.len() + i));
        let never = Regex::new(r"[^\s\S]").expect("a pattern that fits nothing");
        let own = own.filter(|_| any).map(|(i, o)| if which(FORMS.len() + i) { o.re.clone() } else { never.clone() });
        Detector::new((0..FORMS.len()).filter(|i| which(*i)), own.collect())
    }

    /// What holds, for people.
    pub fn effective(&self) -> Vec<MaskEffective> {
        let one = |i| {
            let (form, kind) = self.name(i);
            let at = |p| self.action(i, p);
            MaskEffective { form: form.into(), kind: kind.into(), model: at(MaskPlace::Model), stored: at(MaskPlace::Stored), telemetry: at(MaskPlace::Telemetry), outside: at(MaskPlace::Outside) }
        };
        self.all().map(one).collect()
    }
}

/// Whether a client's rules could hide less than the defaults.
pub(crate) fn may_loosen(spec: &MaskingSpec) -> bool {
    let less = |r: &MaskRule| !matches!(r, MaskRule::Action(MaskAction::Hide | MaskAction::Refuse));
    spec.places.is_some() || spec.kinds.values().any(less)
}

/// What a form is called for people.
pub fn says(form: &str) -> &str {
    FORMS.iter().find(|f| f.name == form).map_or(form, |f| f.says)
}

/// How often each form was found, by its index.
pub type Counts = BTreeMap<usize, u32>;

/// Hides sensitive information for one session.
pub struct Masker {
    secrets: Arc<dyn SecretsBroker>,
    rules: Rules,
    key: [u8; 32],
    /// One for each of [`PLACES`], and one for everything that is looked for anywhere.
    look: [Detector; 4],
    any: Detector,
}

/// A place, with the known secrets as they are now.
pub struct At<'a> {
    masker: &'a Masker,
    known: Vec<String>,
    place: MaskPlace,
}

/// The file with this computer's key, in the state folder. Tools cannot read there.
const KEY_FILE: &str = "masking.key";

/// This computer's key for stand-ins, made when it is first needed.
pub fn key(data_dir: &Path) -> io::Result<[u8; 32]> {
    let path = data_dir.join(KEY_FILE);
    let read = || -> io::Result<[u8; 32]> {
        let bytes = std::fs::read(&path)?;
        bytes.try_into().map_err(|_| io::Error::new(io::ErrorKind::InvalidData, format!("{} is damaged", path.display())))
    };
    match read() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        done => return done,
    }
    // Written elsewhere first, so that nobody reads half of it. Of two processes, the first one's counts.
    let part = data_dir.join(format!(".{KEY_FILE}-{}", uuid::Uuid::now_v7().simple()));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let new: [u8; 32] = rand::random();
    let made = o.open(&part).and_then(|mut f| io::Write::write_all(&mut f, &new).and_then(|_| f.sync_all())).and_then(|_| std::fs::hard_link(&part, &path));
    let _ = std::fs::remove_file(&part);
    match made {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
        _ => read(),
    }
}

/// How a mark for something hidden starts, and how one for a stand-in does.
const MARK: &str = "[REDACTED ";
const STAND_IN: &str = "[stand-in ";

/// Marks that only masking writes.
fn marks() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"\[(?:REDACTED [A-Za-z0-9_-]{1,40}|stand-in [A-Za-z0-9_-]{1,40} [0-9a-f]{10})\]").expect("a fixed pattern"))
}

/// Whether the text holds a mark or a stand-in.
pub fn has_mark(text: &str) -> bool {
    (text.contains(MARK) || text.contains(STAND_IN)) && marks().is_match(text)
}

/// The same for every text in a JSON value.
pub fn has_mark_in(v: &Value) -> bool {
    match v {
        Value::String(s) => has_mark(s),
        Value::Array(a) => a.iter().any(has_mark_in),
        Value::Object(m) => m.values().any(has_mark_in),
        _ => false,
    }
}

/// A piece of a text: from where to where, and what takes its place.
struct Swap {
    from: usize,
    to: usize,
    with: String,
}

impl Masker {
    /// For a session with these rules.
    pub fn new(secrets: Arc<dyn SecretsBroker>, rules: Rules, key: [u8; 32]) -> Self {
        let look = PLACES.map(|p| rules.detector(|i| rules.action(i, p) != MaskAction::Off));
        let any = rules.detector(|i| PLACES.iter().any(|p| rules.action(i, *p) != MaskAction::Off));
        Masker { secrets, rules, key, look, any }
    }

    /// The rules.
    pub fn rules(&self) -> &Rules {
        &self.rules
    }

    fn detector(&self, place: MaskPlace) -> &Detector {
        &self.look[PLACES.iter().position(|p| *p == place).unwrap_or(0)]
    }

    /// Hide things in a place.
    pub fn at(&self, place: MaskPlace) -> At<'_> {
        At { masker: self, known: self.secrets.known_values(), place }
    }

    fn mark(&self, form: usize, action: MaskAction, value: &str) -> String {
        let name = self.rules.name(form).0;
        if action != MaskAction::StandIn {
            return format!("{MARK}{name}]");
        }
        let mut h = Sha256::new();
        h.update(self.key);
        h.update(value.as_bytes());
        format!("{STAND_IN}{name} {}]", &hex::encode(h.finalize())[..10])
    }

    /// What takes the place of the things found.
    fn swaps(&self, text: &str, found: Vec<Found>, action: impl Fn(usize) -> MaskAction) -> Vec<Swap> {
        // A mark that is there already stays, but only one with a name that masking uses: a token can
        // be written so that it looks like the name of a mark.
        let ours = |m: &str| m.split([' ', ']']).nth(1).is_some_and(|n| self.rules.all().any(|i| self.rules.name(i).0 == n));
        let there: Vec<_> = if has_mark(text) { marks().find_iter(text).filter(|m| ours(m.as_str())).map(|m| m.range()).collect() } else { vec![] };
        found
            .into_iter()
            .filter(|f| !there.iter().any(|m| m.start <= f.at.start && f.at.end <= m.end))
            .filter_map(|f| {
                let a = action(f.form);
                // A value with a mark next to it goes together with the mark.
                let touched = there.iter().filter(|m| f.at.start < m.end && m.start < f.at.end);
                let (from, to) = touched.fold((f.at.start, f.at.end), |(a, b), m| (a.min(m.start), b.max(m.end)));
                (a >= MaskAction::StandIn).then(|| Swap { from, to, with: self.mark(f.form, a, &text[f.at]) })
            })
            .collect()
    }

    /// Count what is in a text, whatever happens to it.
    pub fn count(&self, text: &str, into: &mut Counts) {
        self.any.find(text).into_iter().for_each(|f| *into.entry(f.form).or_default() += 1);
    }

    /// Whether a text holds something that is known as a key, or that is hidden where it is stored.
    pub(crate) fn holds(&self, text: &str) -> bool {
        let mut counts = Counts::default();
        self.count(text, &mut counts);
        self.named(&counts).iter().any(|c| c.kind == "credentials") || self.at(MaskPlace::Stored).text(text) != text
    }

    /// Count what is in every text of a JSON value.
    pub fn count_in(&self, v: &Value, into: &mut Counts) {
        match v {
            Value::String(s) => self.count(s, into),
            Value::Array(a) => a.iter().for_each(|v| self.count_in(v, into)),
            Value::Object(m) => m.values().for_each(|v| self.count_in(v, into)),
            _ => {}
        }
    }

    /// Count what is in the texts of an event that brings something new. The others repeat them.
    pub fn count_event(&self, kind: &EventKind, into: &mut Counts) {
        match kind {
            EventKind::ModelMessage { message, .. } => {
                for b in &message.content {
                    match b {
                        ContentBlock::Text { text } => self.count(text, into),
                        ContentBlock::ToolUse { input, .. } => self.count_in(input, into),
                        _ => {}
                    }
                }
            }
            EventKind::SideQuestionAnswered { answer: Some(text), .. } | EventKind::TurnStarted { text, .. } | EventKind::InputAdded { text, .. } | EventKind::ToolFinished { output: text, .. } | EventKind::ContextCompacted { summary: text, .. } => self.count(text, into),
            _ => {}
        }
    }

    /// Counts by name, with the strictest action over all places.
    pub fn named(&self, counts: &Counts) -> Vec<MaskCount> {
        let one = |(form, count): (&usize, &u32)| {
            let (name, kind) = self.rules.name(*form);
            let action = PLACES.iter().map(|p| self.rules.action(*form, *p)).max().unwrap_or_default();
            MaskCount { form: name.into(), kind: kind.into(), action, count: *count }
        };
        counts.iter().map(one).collect()
    }

    /// Why a text is refused in a place, naming what it holds and never the value.
    pub fn refuses(&self, place: MaskPlace, text: &str) -> Option<String> {
        let mut names: Vec<&str> = vec![];
        for f in self.detector(place).find(text) {
            let name = says(self.rules.name(f.form).0);
            if self.rules.action(f.form, place) == MaskAction::Refuse && !names.contains(&name) {
                names.push(name);
            }
        }
        (!names.is_empty()).then(|| format!("it holds sensitive information ({})", names.join(", ")))
    }

    /// The same for every text in a JSON value.
    pub fn refuses_in(&self, place: MaskPlace, v: &Value) -> Option<String> {
        match v {
            Value::String(s) => self.refuses(place, s),
            Value::Array(a) => a.iter().find_map(|v| self.refuses_in(place, v)),
            Value::Object(m) => m.values().find_map(|v| self.refuses_in(place, v)),
            _ => None,
        }
    }

    /// Hide things in a request to a model.
    pub fn request(&self, req: &mut crate::provider::ModelRequest) {
        let at = self.at(MaskPlace::Model);
        at.text_in(&mut req.system);
        req.messages.iter_mut().for_each(|m| at.message(m));
    }

    /// For text that arrives in pieces and is shown at once.
    pub fn stream(self: &Arc<Self>) -> Stream {
        Stream { masker: self.clone(), known: Cleaner::new(&self.secrets.known_values()), pieces: Pieces::new(self.detector(MaskPlace::Stored)), shown: 0 }
    }

    /// Hide things in what an event tells, before it is stored and sent. The parts that are only
    /// names and numbers stay. Streamed pieces are not looked at here: a value may be spread over
    /// several, see [`Stream`].
    pub fn event(&self, kind: &mut EventKind, place: MaskPlace) {
        use EventKind::*;
        let mut texts: Vec<&mut String> = vec![];
        let mut values: Vec<&mut Value> = vec![];
        match kind {
            ModelMessage { message, .. } => return self.at(place).message(message),
            SessionStarted { system_prompt: text, .. } | TurnStarted { text, .. } | InputAdded { text, .. } => texts.push(text),
            ToolRequested { input, .. } => values.push(input),
            HookRequested { input, output, .. } => {
                values.push(input);
                texts.extend(output);
            }
            ApprovalRequested { summary, input, reason, .. } => {
                texts.extend([summary, reason]);
                values.push(input);
            }
            ApprovalResolved { reason: Some(text), .. }
            | PolicyDecided { reason: text, .. }
            | Error { message: text, .. }
            | ToolFinished { output: text, .. }
            | HookRan { message: Some(text), .. }
            | MessageReceived { text, .. }
            | SubagentStarted { task: text, .. }
            | SubagentFinished { summary: text, .. }
            | TimerFired { note: text, .. }
            | TimerSet { note: text, .. }
            | InstructionsLoaded { text, .. } => texts.push(text),
            ContextCompacted { summary, problem, .. } => texts.extend([summary].into_iter().chain(problem)),
            SideQuestionAnswered { question, answer, problem } => texts.extend([question].into_iter().chain(answer).chain(problem)),
            LspDiagnostics { errors, note, .. } => {
                texts.extend(errors.iter_mut().map(|e| &mut e.message));
                texts.extend(note);
            }
            ChecksFinished { results, .. } => results.iter_mut().for_each(|r| {
                texts.extend([&mut r.command, &mut r.output]);
                texts.extend(&mut r.note);
            }),
            SetupFinished { results, changed, .. } => {
                texts.extend(changed);
                results.iter_mut().for_each(|r| {
                    texts.extend([&mut r.command, &mut r.output]);
                    texts.extend(&mut r.note);
                });
            }
            ConfigLoaded { skipped, server, .. } => {
                texts.extend(skipped);
                texts.extend(server.iter_mut().filter_map(|c| c.reason.as_mut()));
            }
            FileChanged { change } => texts.push(&mut change.diff),
            TaskUpdated { task } => {
                texts.push(&mut task.title);
                texts.extend(&mut task.summary);
            }
            TurnFinished { result, structured, .. } => {
                texts.extend(result);
                values.extend(structured);
            }
            UiBlock { payload, fallback_text, .. } => {
                texts.push(fallback_text);
                values.push(payload);
            }
            _ => return,
        }
        if texts.is_empty() && values.is_empty() {
            return;
        }
        let at = self.at(place);
        texts.into_iter().for_each(|t| at.text_in(t));
        values.into_iter().for_each(|v| at.json(v));
    }

    /// The text as the model saw it, in pieces: each hidden value, and the mark in its place.
    fn seen(&self, text: &str) -> Vec<Swap> {
        let action = |f| match self.rules.action(f, MaskPlace::Stored) {
            a if a >= MaskAction::StandIn => a,
            _ => self.rules.action(f, MaskPlace::Model),
        };
        let mut all = self.swaps(text, self.detector(MaskPlace::Model).find(text), action);
        for (from, to) in crate::secrets::known_in(text, &self.secrets.known_values()) {
            all.push(Swap { from, to, with: crate::secrets::HIDDEN.into() });
        }
        all.sort_by_key(|s| (s.from, s.to));
        let mut out: Vec<Swap> = vec![];
        for s in all {
            match out.last_mut() {
                // Which of two marks the model saw does not matter: neither is taken back then.
                Some(l) if s.from < l.to => l.to = l.to.max(s.to),
                _ => out.push(s),
            }
        }
        out
    }

    /// The lines of a text without what is hidden, as many as the text has, each without its end. A
    /// value over several lines leaves its mark in each, so that no other line moves.
    pub(crate) fn seen_lines(&self, text: &str) -> Vec<String> {
        let hidden = self.seen(text);
        let (mut out, mut start, mut next) = (vec![], 0, 0);
        for l in crate::difference::lines(text) {
            let end = start + l.strip_suffix('\n').unwrap_or(l).len();
            let (mut line, mut at) = (String::new(), start);
            while let Some(s) = hidden.get(next).filter(|s| s.from <= end) {
                if s.to <= start {
                    // It ended with the line before.
                    next += 1;
                    continue;
                }
                line.push_str(&text[at..s.from.max(at)]);
                line.push_str(&s.with);
                at = s.to.min(end);
                if s.to > end {
                    break;
                }
                next += 1;
            }
            line.push_str(&text[at..end]);
            out.push(line);
            start += l.len();
        }
        out
    }

    /// Names a file, what is in it, or that there is none, and what a call would do to it. A call can
    /// be asked about again with another input, after a restart. Nobody without this computer's key can
    /// check a guess of the content with it.
    pub fn state(&self, path: &Path, content: Option<&[u8]>, input: &Value) -> String {
        let mut h = Sha256::new();
        h.update(self.key);
        h.update(b"state");
        h.update(path.as_os_str().as_encoded_bytes());
        h.update([0, content.is_some() as u8]);
        h.update(Sha256::digest(content.unwrap_or_default()));
        h.update(input.to_string());
        hex::encode(&h.finalize()[..16])
    }

    /// [`Masker::edited`], for one who was shown all of the file and gives all of it back.
    pub(crate) fn rewritten(&self, before: &str, new: &str) -> Result<Option<String>, String> {
        let view = put(before, 0, &self.seen(before));
        self.edited(before, Some(&view), new, false)
    }

    /// Replace `old` by `new` in a file that says `before`, when one of them holds a mark. `None`
    /// when neither does, and the text can be replaced as it is.
    ///
    /// The value goes back only into the file it is in, and only as part of the same line. So a
    /// stand-in cannot be used to move the value into another address or another file, and a mark
    /// is never written in place of a value.
    pub fn edited(&self, before: &str, old: Option<&str>, new: &str, all: bool) -> Result<Option<String>, String> {
        let any = |t: &str| t.contains(crate::secrets::HIDDEN) || has_mark(t);
        if !any(new) && !old.is_some_and(any) {
            return Ok(None);
        }
        let hidden = self.seen(before);
        if hidden.is_empty() {
            // The file may talk about marks itself.
            let known = |l: &str| before.lines().any(|b| b.trim() == l.trim());
            return match new.lines().find(|l| has_mark(l) && !known(l)) {
                Some(_) => Err("Not written: the new text holds a mark for a hidden value, which would take the place of the value. The value is not in this file, so it cannot be put back. Ask the user to do this step, or use a command that copies the file without showing it.".into()),
                None => Ok(None),
            };
        }
        // What the model saw, and for each place in it the place in the file.
        let (mut view, mut at, mut parts) = (String::new(), 0, vec![(0, 0)]);
        for s in &hidden {
            view.push_str(&before[at..s.from]);
            view.push_str(&s.with);
            at = s.to;
            parts.push((view.len(), at));
        }
        view.push_str(&before[at..]);
        let raw = |v: usize| {
            let (seen, file) = parts[parts.partition_point(|p| p.0 <= v) - 1];
            file + (v - seen)
        };
        let Some(old) = old.filter(|o| !o.is_empty()) else { return Ok(None) };
        let n = view.matches(old).count();
        if n == 0 {
            return Err("old_string was not found in the file".into());
        }
        if n > 1 {
            return Err(match all {
                true => "replace_all does not work on text with hidden values; edit one place at a time".into(),
                false => format!("old_string matches {n} times; add surrounding context"),
            });
        }
        let a = view.find(old).unwrap_or_default();
        let b = a + old.len();
        // Whole lines, so that a line with a value is compared as a whole.
        let from = view[..a].rfind('\n').map_or(0, |i| i + 1);
        let to = view[b..].find('\n').map_or(view.len(), |i| b + i);
        let text = [&view[from..a], new, &view[b..to]].concat();
        let mut lines: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut start = 0;
        for l in view.split_inclusive('\n') {
            if any(l) {
                let was = before[raw(start)..raw(start + l.trim_end_matches('\n').len())].trim();
                let all = lines.entry(l.trim()).or_default();
                if !all.contains(&was) {
                    all.push(was);
                }
            }
            start += l.len();
        }
        let mut out = before[..raw(from)].to_string();
        for (i, l) in text.split('\n').enumerate() {
            if i > 0 {
                out.push('\n');
            }
            if !any(l) {
                out.push_str(l);
                continue;
            }
            match lines.get(l.trim()).map(Vec::as_slice) {
                Some([was]) => {
                    out.push_str(&l[..l.len() - l.trim_start().len()]);
                    out.push_str(was);
                    out.push_str(&l[l.trim_end().len()..]);
                }
                Some(_) => return Err("Not written: several lines of the file look the same with their values hidden, so which value belongs here is not clear. Leave these lines out of the edit, or ask the user.".into()),
                None => return Err("Not written: a line with a hidden value can be kept, moved or removed, but not changed, because the value would go to another place than it is meant for. Leave the part with the mark out of old_string and new_string, or ask the user to change that line.".into()),
            }
        }
        out.push_str(&before[raw(to)..]);
        Ok(Some(out))
    }
}

impl At<'_> {
    /// The text without what is hidden here.
    pub fn text<'t>(&self, text: &'t str) -> Cow<'t, str> {
        let mut out = Cow::Borrowed(text);
        if crate::secrets::has_known(text, &self.known) {
            out = Cow::Owned(redact(text, &self.known));
        }
        let found = self.masker.detector(self.place).find(&out);
        if found.is_empty() {
            return out;
        }
        if let Some(why) = self.masker.refuses(self.place, &out) {
            return Cow::Owned(format!("[Withheld by Stewpot: {why}.]"));
        }
        let swaps = self.masker.swaps(&out, found, |f| self.masker.rules.action(f, self.place));
        if swaps.is_empty() {
            return out;
        }
        Cow::Owned(put(&out, 0, &swaps))
    }

    fn text_in(&self, s: &mut String) {
        if let Cow::Owned(new) = self.text(s) {
            *s = new;
        }
    }

    /// Every text in a JSON value. Names of fields stay.
    pub fn json(&self, v: &mut Value) {
        match v {
            Value::String(s) => self.text_in(s),
            Value::Array(a) => a.iter_mut().for_each(|v| self.json(v)),
            Value::Object(m) => {
                // `{"password": "…"}` says what it is in the name.
                for (k, v) in m.iter_mut() {
                    match v {
                        Value::String(s) if self.named(k, s) => *s = format!("{MARK}assigned]"),
                        v => self.json(v),
                    }
                }
            }
            _ => {}
        }
    }

    /// Whether the name of a field tells that its value is a credential.
    fn named(&self, name: &str, value: &str) -> bool {
        let form = FORMS.iter().position(|f| f.name == "assigned").unwrap_or_default();
        name.len() < 100
            && value.len() < 400
            && self.masker.rules.action(form, self.place) >= MaskAction::StandIn
            && !value.contains(['"', '\n'])
            && self.text(value) == value
            && self.masker.detector(self.place).find(&format!("\"{name}\": \"{value}\"")).iter().any(|f| f.form == form)
    }

    /// Everything a model message tells.
    pub fn message(&self, m: &mut Message) {
        for b in &mut m.content {
            match b {
                ContentBlock::Text { text } | ContentBlock::ToolResult { content: text, .. } => self.text_in(text),
                ContentBlock::ToolUse { input, .. } => self.json(input),
                ContentBlock::Thinking { thinking, signature } => {
                    if let Cow::Owned(clean) = self.text(thinking) {
                        *thinking = clean;
                        // It signed the text that is gone; providers leave out what has none.
                        *signature = None;
                    }
                }
                // Nothing can be found in these. What is known of them is looked at in `attachments`.
                ContentBlock::Image { .. } | ContentBlock::Document { .. } => {}
                ContentBlock::Attached { attachment, .. } => self.text_in(&mut attachment.name),
            }
        }
    }
}

/// The text from `at` on, with the swaps made.
fn put(text: &str, mut at: usize, swaps: &[Swap]) -> String {
    let mut out = String::new();
    for s in swaps {
        if s.to <= at {
            continue;
        }
        if s.from > at {
            out.push_str(&text[at..s.from]);
        }
        out.push_str(&s.with);
        at = s.to;
    }
    out.push_str(&text[at.min(text.len())..]);
    out
}

/// Hides things in text that arrives in pieces, as it is stored and shown. It keeps the end back as
/// long as that may belong to something. What a rule would refuse is hidden: what came before it is
/// out already.
pub struct Stream {
    masker: Arc<Masker>,
    known: Cleaner,
    pieces: Pieces,
    /// How much of what is kept back went out already, when the text paused.
    shown: usize,
}

impl Stream {
    /// Whether something is kept back that [`Stream::pause`] could give.
    pub fn waits(&self) -> bool {
        self.known.waits() || self.pieces.held().len() > self.shown
    }

    /// Add a piece, and get what is certain.
    pub fn push(&mut self, piece: &str) -> String {
        let piece = self.known.push(piece);
        self.next(&piece)
    }

    fn next(&mut self, piece: &str) -> String {
        let done = self.pieces.push(self.masker.detector(MaskPlace::Stored), piece);
        self.out(done)
    }

    fn out(&mut self, (text, found): (String, Vec<Found>)) -> String {
        let rules = &self.masker.rules;
        let swaps = self.masker.swaps(&text, found, |f| rules.action(f, MaskPlace::Stored).min(MaskAction::Hide));
        let skip = self.shown.min(text.len());
        self.shown -= skip;
        put(&text, skip, &swaps)
    }

    /// The text ended: get the rest.
    pub fn finish(&mut self) -> String {
        let last = self.known.finish();
        let mut out = self.next(&last);
        let rest = self.pieces.finish(self.masker.detector(MaskPlace::Stored));
        out.push_str(&self.out(rest));
        self.shown = 0;
        out
    }

    /// Nothing came for a while. Text that only might become something is shown when it gives
    /// nothing away, so that a question is not cut short. Should the rest of a value follow, that is
    /// still hidden.
    pub fn pause(&mut self) -> String {
        let few = self.known.pause();
        let mut out = self.next(&few);
        let held = self.pieces.held();
        let asks = held.trim_end().ends_with(['?', ':', '>', '$', '#', '%', ')', ']']);
        let low = held.to_ascii_lowercase();
        let names = ["pass", "pwd", "secret", "token", "key", "cred", "bearer", "basic", "begin"].iter().any(|w| low.contains(w));
        let plain = |w: &str| w.len() <= 4 || w.len() <= 16 && !w.chars().skip(1).any(char::is_uppercase);
        let harmless = held.len() <= 200
            && held.split(|c: char| !c.is_alphanumeric()).all(plain)
            && !held.bytes().any(|c| c.is_ascii_digit() || b"=@_".contains(&c))
            && (!names || asks && !held.trim_end().trim_end_matches(':').contains(':'))
            && (asks || self.masker.rules.own.is_empty());
        if harmless {
            out.push_str(&held[self.shown..]);
            self.shown = held.len();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::EnvSecrets;

    /// Known secrets and recognised ones go in every place, whatever the rules for the others are.
    #[test]
    fn what_was_shown_counts_for_that_input_only() {
        let m = Masker::new(Arc::new(crate::secrets::EnvSecrets::new()), Rules::default(), [7; 32]);
        let of = |bytes: Option<&[u8]>, input: &str| m.state(Path::new("/w/a"), bytes, &serde_json::json!({"new_string": input}));
        assert_eq!(of(Some(b"x"), "one"), of(Some(b"x"), "one"));
        for other in [of(Some(b"x"), "two"), of(Some(b"y"), "one"), of(Some(b""), "one"), of(None, "one")] {
            assert_ne!(of(Some(b"x"), "one"), other);
        }
    }

    #[test]
    fn events_are_cleaned_where_they_tell_something() {
        let secrets = EnvSecrets::new();
        secrets.set("made-up", "blue-heron-77");
        let block = |t: &str| ContentBlock::Thinking { thinking: t.into(), signature: Some("sig".into()) };
        let message = Message {
            role: stewpot_protocol::Role::Assistant,
            content: vec![
                block("is it blue-heron-77?"),
                block("no"),
                ContentBlock::text("password=hunter22tiger"),
                ContentBlock::ToolUse { id: "1".into(), name: "x".into(), input: serde_json::json!({"a": ["-blue-heron-77-"], "password": "hunter22tiger"}) },
            ],
        };
        let mask = Masker::new(Arc::new(secrets), Rules::default(), [0; 32]);
        for place in PLACES {
            let mut e = EventKind::ModelMessage { message: message.clone(), stop_reason: stewpot_protocol::StopReason::EndTurn, model: "m".into() };
            mask.event(&mut e, place);
            let v = serde_json::to_value(&e).unwrap();
            assert!(!v.to_string().contains("heron") && !v.to_string().contains("hunter"), "{v}");
            assert_eq!(v["message"]["content"][0].get("signature"), None);
            assert_eq!(v["message"]["content"][1]["signature"], "sig");
        }
        let mut e: EventKind = serde_json::from_value(serde_json::json!({"type": "setup.finished", "results": [
            {"name": "a", "command": "x blue-heron-77", "outcome": "failed", "duration_ms": 1, "output": "blue-heron-77", "note": "blue-heron-77"},
        ]})).unwrap();
        mask.event(&mut e, MaskPlace::Telemetry);
        assert!(!serde_json::to_string(&e).unwrap().contains("heron"), "{e:?}");
        let mut old = EventKind::TurnStarted { text: "use blue-heron-77".into(), output_schema: None, idempotency_key: None, attachments: vec![] };
        mask.event(&mut old, MaskPlace::Stored);
        assert!(matches!(old, EventKind::TurnStarted { text, .. } if text == "use [REDACTED]"));
    }

    /// Text that looks like a mark hides nothing by itself, or it would be a way around masking.
    #[test]
    fn what_looks_like_a_mark_is_no_way_out() {
        let mask = Masker::new(Arc::new(EnvSecrets::new()), Rules::default(), [0; 32]);
        let at = mask.at(MaskPlace::Stored);
        let token = format!("ghp_{}", "a1B2c3D4e5F6".repeat(3));
        let texts = [
            format!("[REDACTED {token}]"),
            format!("[stand-in {token} 0123456789]"),
            format!("[REDACTED jwt]{token}"),
            format!("{token}[REDACTED jwt]"),
            format!("password={token}[REDACTED jwt]"),
            format!("password=[REDACTED jwt]{token}"),
            format!("password=\"[REDACTED assigned] {token}\""),
            format!("https://app:{token}[REDACTED jwt]@db.internal/x"),
        ];
        for t in &texts {
            let clean = at.text(t).into_owned();
            assert!(!clean.contains(&token), "{t} became {clean}");
            assert_eq!(at.text(&clean), clean, "cleaning twice is like once");
        }
        for t in ["password=[REDACTED assigned]", "Authorization: Bearer [REDACTED jwt]", "https://app:[REDACTED url-password]@db.internal/x", "a [stand-in email 3f9a2c81d0] b"] {
            assert_eq!(at.text(t), t, "a mark stays");
        }
    }
}
