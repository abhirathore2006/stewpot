//! The commands that show a list first, and what follows on a choice: models, checkpoints, copies and the
//! changes to review. Nothing is changed before it was shown and the user said yes.

use anyhow::{anyhow, Result};
use serde_json::json;
use stewpot_protocol::{
    CopyApplyResult, CopyDiffResult, CopyInfo, CopyListResult, Event, EventKind, ModelCallPurpose, ModelListResult, ReviewComment, ReviewFile, ReviewResult, ReviewSide, RewindAction, SessionRewindResult,
    Usage,
};

use super::text::{clean, fit, reveal};
use super::view::{count, diff_stat, tokens_in, Action, Choice, Then};
use super::Ui;
use crate::copies::{happens, holds};

/// Lines of a list that says what is going to happen.
const TOLD: usize = 40;
/// Characters of a comment or a request in one line.
const SHORT: usize = 60;

fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// The models to choose from, with the one in use, and which of them that is.
pub(super) fn models(r: &ModelListResult, now: &str) -> (Vec<Choice>, usize) {
    let mut out: Vec<Choice> = r
        .models
        .iter()
        .map(|m| {
            let size = m.context.map(|c| format!("{} tokens of context", count(c)));
            let about: Vec<String> = m.name.iter().filter(|n| !m.model.ends_with(n.as_str())).cloned().chain(size).chain((m.model == now).then(|| "in use".into())).collect();
            (m.model.clone(), about.join(", "), Action::SetModel(m.model.clone()))
        })
        .collect();
    if !out.iter().any(|m| m.0 == now) {
        out.insert(0, (now.into(), "in use".into(), Action::SetModel(now.into())));
    }
    let at = out.iter().position(|m| m.0 == now).unwrap_or(0);
    (out, at)
}

/// The points to go back to, the latest first: the files that a call changed, and what was asked for.
pub(super) fn checkpoints(events: &[Event]) -> Vec<Choice> {
    let (mut out, mut asked) = (vec![], String::new());
    for e in events {
        match &e.kind {
            EventKind::TurnStarted { text, .. } => asked = fit(&clean(text), SHORT),
            EventKind::CheckpointCreated { checkpoint_id, files, more, .. } if !checkpoint_id.is_empty() => {
                let names: Vec<&str> = files.iter().take(2).map(|f| f.rsplit('/').next().unwrap_or(f)).collect();
                let rest = files.len() as u64 + more - names.len() as u64;
                let rest = if rest > 0 { format!(" and {rest} more") } else { String::new() };
                let when: String = e.ts.replace('T', " ").chars().take(16).collect();
                out.push((format!("Before {}{rest}", names.join(", ")), format!("{when} UTC  {asked}"), Action::Then(Then::Rewind(checkpoint_id.clone()))));
            }
            _ => {}
        }
    }
    out.reverse();
    out
}

/// What the session used, from its log.
pub(super) fn usage(events: &[Event], models: Option<&ModelListResult>) -> Vec<(String, String)> {
    let told = |u: &Usage, sure: bool| {
        let cost = u.cost_usd.map_or(", cost not known".into(), |c| format!(", {}${c:.4}", if sure { "" } else { "at least " }));
        format!("{} tokens in, {} of them from cache, {} out{cost}", count(tokens_in(u)), count(u.cache_read_tokens), count(u.output_tokens))
    };
    let mut parts: Vec<(String, Usage, u64, bool)> = vec![];
    let (mut total, mut context, mut known, mut own) = (Usage::default(), None, true, Usage::default());
    for e in events {
        match &e.kind {
            EventKind::UsageUpdated { call, total: t, model_call, .. } => {
                total = *t;
                let priced = call.cost_usd.is_some() || call.total_tokens() == 0;
                known &= priced;
                let Some(i) = model_call else { continue };
                own.add(call);
                let what = match i.purpose {
                    ModelCallPurpose::Turn => "",
                    ModelCallPurpose::Compaction => ", summaries",
                    ModelCallPurpose::Review => ", reviewing calls",
                    ModelCallPurpose::Guardrail => ", guardrails",
                    ModelCallPurpose::SideQuestion => ", side questions",
                };
                let name = format!("{}/{}{what}", i.provider, i.model);
                match parts.iter_mut().find(|p| p.0 == name) {
                    Some(p) => {
                        p.1.add(call);
                        p.2 += 1;
                        p.3 &= priced;
                    }
                    None => parts.push((name, *call, 1, priced)),
                }
                if i.purpose == ModelCallPurpose::Turn {
                    context = Some((tokens_in(call) + call.output_tokens, format!("{}/{}", i.provider, i.model)));
                }
            }
            EventKind::ContextCompacted { after_tokens, .. } => context = context.map(|(_, m)| (*after_tokens, m)),
            _ => {}
        }
    }
    let mut out = vec![("Session".to_string(), told(&total, known))];
    out.extend(parts.into_iter().map(|(name, u, n, sure)| (clean(&name), format!("{}: {}", plural(n as usize, "request"), told(&u, sure)))));
    let others = total.total_tokens().saturating_sub(own.total_tokens());
    if others > 0 {
        out.push(("Others".into(), format!("{} tokens of subagents and other agents that worked for it", count(others))));
    }
    out.push((
        "Context".into(),
        match context {
            None => "nothing was sent yet".into(),
            Some((used, model)) => {
                let size = models.and_then(|l| l.models.iter().find(|m| m.model == model)).and_then(|m| m.context).filter(|c| *c > 0);
                let of = size.map(|c| format!(" of {} ({}%)", count(c), used * 100 / c)).unwrap_or_default();
                format!("{} tokens{of}. Long conversations are summed up by themselves", count(used))
            }
        },
    ));
    out
}

/// What there is to review: the comments first, as they wait to be sent, then the files.
pub(super) fn review(r: &ReviewResult) -> Vec<Choice> {
    let mut out: Vec<Choice> = vec![];
    if !r.comments.is_empty() {
        out.push((format!("Send {}", plural(r.comments.len(), "comment")), "The agent gets them as one message".into(), Action::Then(Then::ReviewSend)));
    }
    out.extend(r.files.iter().map(|f| {
        let what = match f.action {
            RewindAction::Create => "new",
            RewindAction::Replace => "changed",
            RewindAction::Remove => "removed",
        };
        let (more, less) = diff_stat(&f.diff);
        let n = r.comments.iter().filter(|c| c.path == f.path).count();
        let said = if n > 0 { format!(", {}", plural(n, "comment")) } else { String::new() };
        (f.path.clone(), format!("{what}, +{more} -{less}{said}"), Action::Then(Then::ReviewFile(f.path.clone())))
    }));
    out.extend(r.comments.iter().map(|c| (format!("Remove the comment on {}", at(c)), fit(&clean(&c.text), SHORT), Action::Then(Then::Uncomment(c.comment_id.clone())))));
    out
}

fn at(c: &ReviewComment) -> String {
    let line = c.line.map(|l| format!(":{}{l}", if c.side == ReviewSide::Old { "-" } else { "" })).unwrap_or_default();
    format!("{}{line}", c.path)
}

/// A comment as it is typed: `a.rs:12 text`, `a.rs:-12 text` for a line that was removed, or `a.rs text`
/// for the whole file. Names with spaces are found among the files that were shown.
pub(super) fn comment<'a>(typed: &'a str, shown: &[&'a str]) -> Option<(&'a str, ReviewSide, Option<u32>, &'a str)> {
    let path = shown.iter().copied().filter(|p| typed.strip_prefix(*p).is_some_and(|r| r.starts_with([':', ' ']))).max_by_key(|p| p.len())?;
    let (place, text) = typed[path.len()..].split_once(' ')?;
    let (side, line) = match place.strip_prefix(':') {
        None if place.is_empty() => (ReviewSide::New, None),
        None => return None,
        Some("") => (ReviewSide::New, None),
        Some(l) => match l.strip_prefix('-') {
            Some(l) => (ReviewSide::Old, Some(l.parse().ok()?)),
            None => (ReviewSide::New, Some(l.parse().ok()?)),
        },
    };
    Some((path, side, line, text.trim())).filter(|c| !c.3.is_empty())
}

impl Ui {
    async fn log(&self) -> Result<Vec<Event>> {
        let log = self.call("events/read", json!({"session_id": self.session()})).await?;
        Ok(log["events"].as_array().into_iter().flatten().filter_map(|e| serde_json::from_value(e.clone()).ok()).collect())
    }

    pub(super) async fn more(&mut self, name: &str, arg: &str) -> Result<()> {
        let id = self.session().to_string();
        match name {
            "model" => {
                let r: ModelListResult = serde_json::from_value(self.call("model/list", json!({})).await?)?;
                for u in &r.unlisted {
                    self.app.note(&format!("No models of {}: {}", u.provider, u.why));
                }
                let (items, at) = models(&r, &self.app.info.model);
                self.app.pick("Which model?", items, at);
            }
            "btw" => {
                self.app.note("Asked on the side. What is going on goes on.");
                let (backend, out, p) = (self.backend.clone(), self.aside.clone(), json!({"session_id": id, "question": arg}));
                // The answer comes with the events of the session.
                tokio::spawn(async move {
                    if let Err(e) = backend.call("session/ask", p).await {
                        let _ = out.send(e.message);
                    }
                });
            }
            "usage" => {
                let (events, models) = (self.log().await?, self.call("model/list", json!({})).await);
                let rows = usage(&events, models.ok().and_then(|m| serde_json::from_value(m).ok()).as_ref());
                self.app.table(&rows);
            }
            "fork" => {
                let own_copy = match arg {
                    "" => false,
                    "copy" => true,
                    _ => return Err(anyhow!("There is /fork, and /fork copy for a session in an own copy of the project.")),
                };
                let s = self.call("session/fork", json!({"session_id": id, "own_copy": own_copy})).await?;
                self.switch(s["session_id"].as_str().unwrap_or_default()).await?;
                self.app.note(&format!("This is a new session that knows all until here. The other one is {id}."));
            }
            "rewind" => match checkpoints(&self.log().await?) {
                items if items.is_empty() => self.app.note("This session changed no files, so there is no point to go back to."),
                items => self.app.pick("Go back to", items, 0),
            },
            "copies" => {
                let r: CopyListResult = serde_json::from_value(self.call("copy/list", json!({"workspace": self.app.info.project()})).await?)?;
                if r.copies.is_empty() {
                    self.app.note("There are no copies of this project.");
                    return Ok(());
                }
                let when = |c: &CopyInfo| c.created_at.replace('T', " ").chars().take(16).collect::<String>();
                let here = |c: &CopyInfo| if c.session_id.0 == id { ", of this session" } else { "" };
                let items = r.copies.into_iter().rev().map(|c| (format!("{} UTC{}", when(&c), here(&c)), holds(&c), Action::Then(Then::Copy(Box::new(c))))).collect();
                self.app.pick("Copies of this project", items, 0);
            }
            "review" => {
                let r: ReviewResult = serde_json::from_value(self.call("review/get", json!({"session_id": id})).await?)?;
                for l in r.left_out.iter().take(5) {
                    self.app.note(&format!("Not shown: {} ({})", l.path, l.why));
                }
                if r.left_out.len() > 5 {
                    self.app.note(&format!("and {} more", r.left_out.len() - 5));
                }
                match review(&r) {
                    items if items.is_empty() => self.app.note("This session changed nothing that can be shown."),
                    items => self.app.pick("What the session changed", items, 0),
                }
            }
            "comment" => {
                let shown: Vec<&str> = self.reviewed.keys().map(String::as_str).collect();
                let Some((path, side, line, text)) = comment(arg, &shown) else {
                    return Err(anyhow!("Look at a file in /review first, then: /comment a.rs:12 text, a.rs:-12 for a line that was removed, or only a.rs for the whole file."));
                };
                let c = self.call("review/comment", json!({"session_id": id, "path": path, "side": side, "line": line, "state": self.reviewed[path], "text": text})).await?;
                let c: ReviewComment = serde_json::from_value(c)?;
                let quote = c.quote.as_ref().map(|q| format!(": {}", fit(&reveal(q), SHORT))).unwrap_or_default();
                self.app.note(&format!("Noted for {}{quote}. The agent gets it when you send your comments in /review.", reveal(&at(&c))));
            }
            _ => {}
        }
        Ok(())
    }

    /// What follows on a choice.
    pub(super) async fn then(&mut self, t: Then) -> Result<()> {
        let id = self.session().to_string();
        match t {
            Then::Leave => self.app.note("Nothing was changed."),
            Then::Rewind(c) => {
                let r = self.call("session/rewind", json!({"session_id": id, "checkpoint_id": c, "preview": true})).await?;
                self.rewound(&serde_json::from_value(r)?, "would be ");
                self.app.confirm("Go back to there?", "Files as above, and a new session with the conversation until then", Then::RewindNow(c));
            }
            Then::RewindNow(c) => {
                let r: SessionRewindResult = serde_json::from_value(self.call("session/rewind", json!({"session_id": id, "checkpoint_id": c})).await?)?;
                self.switch(&r.session.session_id.0).await?;
                self.rewound(&r, "");
                self.app.note(&format!("The conversation goes on here. The one before is the session {id}."));
                if let Some(u) = &r.undo {
                    self.app.note(&format!("Undo this with: stewpot rewind {id} {u}"));
                }
            }
            Then::Copy(c) => {
                let mut items: Vec<Choice> = vec![
                    ("Look".into(), "What differs from the project as it is now".into(), Action::Then(Then::CopyDiff(c.copy_id.clone()))),
                    ("Bring back".into(), "Put its changes into the project; shows them first".into(), Action::Then(Then::CopyApply(c.copy_id.clone()))),
                ];
                items.push(("Delete".into(), format!("{}; asks first", holds(&c)), Action::Then(Then::CopyDiscard(c))));
                self.app.pick("With this copy", items, 0);
            }
            Then::CopyDiff(c) => {
                let r: CopyDiffResult = serde_json::from_value(self.call("copy/diff", json!({"copy_id": c})).await?)?;
                if r.changes.is_empty() {
                    self.app.note("Nothing differs.");
                }
                for c in &r.changes {
                    let why = c.conflict.as_ref().map(|w| format!(" (conflict: {w})")).unwrap_or_default();
                    self.app.diff(&reveal(&format!("{}{why}", c.path)), c.diff.as_deref().unwrap_or_default());
                }
                self.left_out(&r.left_out);
            }
            Then::CopyApply(c) => {
                let r: CopyApplyResult = serde_json::from_value(self.call("copy/apply", json!({"copy_id": c, "preview": true})).await?)?;
                r.changes.iter().for_each(|c| self.app.diff(&happens(c, true), c.diff.as_deref().filter(|_| c.conflict.is_none()).unwrap_or_default()));
                self.left_out(&r.left_out);
                if r.changes.iter().any(|c| c.conflict.is_some()) {
                    self.app.note(&format!("To replace a file that was changed in both: stewpot copies apply {c} --overwrite <file>"));
                }
                match r.changes.iter().filter(|c| c.conflict.is_none()).count() {
                    0 => self.app.note("There is nothing to bring back."),
                    n => self.app.confirm("Bring this back into the project?", &format!("Changes {} there", plural(n, "file")), Then::CopyApplyNow(c)),
                }
            }
            Then::CopyApplyNow(c) => {
                let r: CopyApplyResult = serde_json::from_value(self.call("copy/apply", json!({"copy_id": c})).await?)?;
                self.lines(r.changes.iter().map(|c| happens(c, false)).collect());
                if let Some(p) = &r.replaced {
                    self.app.note(&format!("What was in the project before is kept in {p}, as long as the copy is there."));
                }
                self.app.note("The copy is still there. Delete it in /copies.");
            }
            Then::CopyDiscard(c) => {
                let gone = if c.unmerged { format!("This is lost: {}", holds(&c)) } else { "All of it is in the project already".into() };
                self.app.confirm("Delete this copy?", &gone, Then::CopyDiscardNow(c.copy_id.clone(), c.unmerged));
            }
            Then::CopyDiscardNow(c, unmerged) => {
                self.call("copy/discard", json!({"copy_id": c, "unmerged": unmerged})).await?;
                self.app.note("The copy is deleted.");
            }
            Then::ReviewFile(path) => {
                let r: ReviewResult = serde_json::from_value(self.call("review/get", json!({"session_id": id, "files": [path]})).await?)?;
                let Some(ReviewFile { path, note, diff, state, .. }) = r.files.into_iter().next() else { return Err(anyhow!("There is no change in this file any more.")) };
                self.app.diff(&reveal(&path), &diff);
                if let Some(n) = note {
                    self.app.note(&format!("Not only this session: {n}"));
                }
                for c in r.comments.iter().filter(|c| c.path == path) {
                    self.app.note(&format!("Your comment on {}: {}", at(c), c.text));
                }
                self.app.note("Say something about a line with /comment, and send it in /review.");
                // A name that cannot be typed as it is would not be found again.
                if self.app.input.is_empty() && reveal(&path) == path {
                    self.app.input.set(&format!("/comment {path}:"));
                }
                self.reviewed.insert(path, state);
            }
            Then::ReviewSend => {
                self.call("review/send", json!({"session_id": id})).await?;
            }
            Then::Uncomment(c) => {
                self.call("review/uncomment", json!({"session_id": id, "comment_id": c})).await?;
                self.app.note("The comment is removed.");
            }
        }
        Ok(())
    }

    fn rewound(&mut self, r: &SessionRewindResult, would: &str) {
        let folder = self.app.info.workspace.clone();
        let mut lines = crate::rewind::told(r, &folder, would);
        lines.retain(|l| !l.contains("--overwrite"));
        if r.changes.iter().any(|c| c.conflict.is_some()) {
            lines.push("Those that others changed since are only replaced by `stewpot rewind` with --overwrite.".into());
        }
        self.lines(lines);
    }

    fn left_out(&mut self, l: &[stewpot_protocol::LeftOut]) {
        self.lines(l.iter().map(|l| format!("Not covered: {} ({})", l.path, l.why)).collect());
    }

    fn lines(&mut self, mut lines: Vec<String>) {
        let more = lines.len().saturating_sub(TOLD);
        lines.truncate(TOLD);
        lines.iter().for_each(|l| self.app.note(l));
        if more > 0 {
            self.app.note(&format!("and {more} more"));
        }
    }
}
