//! Review: everything a session changed, and comments on it that go to the agent as one message
//! (REV-1 to REV-5), then a commit and a push of them. `docs/review.md` has the rules in words.
//!
//! - What a session changed comes from its own copy's difference, or from its checkpoints. What
//!   neither can tell is said, and nothing is guessed.
//! - A comment is the user's words. The line it is on is text of the project, and goes to the agent as
//!   data right after them. It is read here, from the file, and never taken from the client.
//! - A line number counts only for the file as it was shown. [`Masker::state`] names that.

mod commit;
mod share;
mod theirs;
pub(crate) use theirs::words as shell_words;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use stewpot_policy::Matcher;
use stewpot_protocol::{
    ErrorCode, LeftOut, MaskPlace, UntrustedKind, ParentKind, ReviewComment, ReviewCommentParams, ReviewFile, ReviewParams, ReviewResult, ReviewSendParams, ReviewSendResult, ReviewSide,
    ReviewUncommentParams, RewindAction, RpcError, SessionId,
};

use crate::copies::{kind_of, mode_line, short, MAX_ALL_TEXT, MAX_TEXT};
use crate::difference::{lines, unified_as};
use crate::engine::ClientCtx;
use crate::masking::Masker;
use crate::runtime::Runtime;
use crate::session::{lock, record_key, SessionMeta};
use crate::shared::{look, shown, State, MAX_NAMED};
use crate::store;
use crate::tree::Root;

/// Comments of one session that wait.
const MAX_COMMENTS: usize = 200;
/// Characters of one comment, and of the words before all of them.
const MAX_WORDS: usize = 10_000;
/// Characters of a line that is quoted.
const MAX_QUOTE: usize = 500;
/// After this, a comparison may be longer than needed.
const COMPARE: Duration = Duration::from_secs(1);
/// The record with the comments, and its lock.
const RECORD: &str = "review.json";
const LOCK: &str = "review";

pub(crate) use commit::{commit, preview};
pub use commit::{CommitDone, CommitParams, CommitPreview};
pub(crate) use share::fetched;
pub(crate) use share::{checks, preview as push_preview, push, send_checks, Pulls};
pub use share::{Check, CheckState, ChecksSendParams, ChecksSent, PullRequest, PullState, PushCommit, PushDone, PushParams, PushPreview};

/// A comment as it is kept.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Kept {
    #[serde(flatten)]
    comment: ReviewComment,
    /// The file as it was then.
    state: String,
}

/// One side of a change.
struct Side {
    state: State,
    text: Option<String>,
}

impl Side {
    fn new((state, content): (State, Option<Vec<u8>>)) -> Side {
        let text = match &state {
            State::Absent => Some(String::new()),
            State::File { size, .. } if *size <= MAX_TEXT => content.and_then(|c| String::from_utf8(c).ok()).filter(|t| !t.contains('\0')),
            _ => None,
        };
        Side { state, text }
    }
}

/// A file that differs.
struct Found {
    path: String,
    before: Side,
    after: Side,
    note: Option<String>,
}

impl Found {
    /// For an answer. Without `room`, the difference is left out.
    fn shown(&self, mask: &Masker, room: bool) -> ReviewFile {
        let (diff, hidden) = if room { self.diff(mask) } else { ("not shown: too much for one answer; ask for this file\n".into(), false) };
        ReviewFile { path: self.path.clone(), action: self.action(), note: self.note.clone(), diff, hidden, state: self.state(mask) }
    }

    fn state(&self, mask: &Masker) -> String {
        mask.state(Path::new(&self.path), None, &json!([self.before.state, self.after.state]))
    }

    fn action(&self) -> RewindAction {
        match (&self.before.state, &self.after.state) {
            (_, State::Absent) => RewindAction::Remove,
            (State::Absent, _) => RewindAction::Create,
            _ => RewindAction::Replace,
        }
    }

    /// The difference as it may be seen, and whether something in it is hidden.
    fn diff(&self, mask: &Masker) -> (String, bool) {
        let mode = mode_line(&self.before.state, &self.after.state);
        let at = mask.at(MaskPlace::Stored);
        let (Some(was), Some(is)) = (&self.before.text, &self.after.text) else {
            let kinds = format!("{mode}{} -> {}\n", kind_of(&self.before.state), kind_of(&self.after.state));
            return (at.text(&kinds).into_owned(), false);
        };
        let (a, b) = (lines(was), lines(is));
        let (seen_a, seen_b) = (mask.seen_lines(was), mask.seen_lines(is));
        let names = (&*at.text(&format!("a/{}", self.path)).into_owned(), &*at.text(&format!("b/{}", self.path)).into_owned());
        let written = |show: &dyn Fn(&str) -> String| unified_as(names, (&a, &b), Some(COMPARE), |i| show(&seen_a[i]), |i| show(&seen_b[i]));
        let mut diff = written(&str::to_string);
        // As with a change to approve: line by line, so that every line stays one.
        if at.text(&diff) != diff {
            diff = written(&|l| one_line(&at.text(l)));
            if at.text(&diff) != diff {
                return ("not shown: it holds a value that cannot be hidden line by line\n".into(), true);
            }
        }
        let hidden = crate::masking::has_mark(&diff) || diff.contains(crate::secrets::HIDDEN);
        (mode + &diff, hidden)
    }

    /// A line of it as it may be seen.
    fn quote(&self, mask: &Masker, side: ReviewSide, line: u32) -> Option<String> {
        let text = match side {
            ReviewSide::Old => &self.before.text,
            ReviewSide::New => &self.after.text,
        };
        let l = mask.seen_lines(text.as_ref()?).into_iter().nth((line as usize).checked_sub(1)?)?;
        let l = one_line(&mask.at(MaskPlace::Stored).text(l.trim_end_matches('\r')));
        Some(match l.char_indices().nth(MAX_QUOTE) {
            Some((i, _)) => format!("{}…", &l[..i]),
            None => l,
        })
    }
}

fn one_line(t: &str) -> String {
    t.replace('\n', " ")
}

/// The difference between two versions of a file as it may be seen, for a comparison of attempts.
pub(crate) fn difference(path: &str, before: (State, Option<Vec<u8>>), after: (State, Option<Vec<u8>>), mask: &Masker) -> String {
    Found { path: path.into(), before: Side::new(before), after: Side::new(after), note: None }.diff(mask).0
}

/// What a session changed.
struct Changes {
    folder: PathBuf,
    /// The folder its copy is of.
    source: Option<PathBuf>,
    files: Vec<Found>,
    left_out: Vec<LeftOut>,
}

/// The masking that holds in a session, open or not.
pub(crate) fn masker(rt: &Runtime, m: &SessionMeta) -> Arc<Masker> {
    if let Some(s) = rt.live(&m.session_id) {
        return s.mask.clone();
    }
    let mut cfg = rt.config_for(Some(&m.workspace));
    let own = m.params.masking.as_ref().map_or(Ok(()), |own| cfg.choose_masking(own));
    if own.is_err() || cfg.broken.is_some() || cfg.unsafe_config.is_some() {
        // What it should be is not known, so it is no less than without any file.
        cfg.masking.join(&Default::default());
    }
    Arc::new(Masker::new(rt.cfg.secrets.clone(), cfg.masking, rt.mask_key))
}

/// What a session changed: all of it, or only what `wanted` names.
fn changes(rt: &Runtime, m: &SessionMeta, wanted: &dyn Fn(&str) -> bool) -> io::Result<Changes> {
    let folder = crate::checkpoint::folder(m);
    let mine = Root::open(&folder)?;
    let mut out = Changes { folder, source: None, files: vec![], left_out: vec![] };
    let differs = |a: &State, b: &State| a != b && !matches!((a, b), (State::Dir | State::Absent, State::Dir | State::Absent));
    if let Some(c) = &m.copy {
        let d = crate::copies::differs(rt, &c.id)?;
        let theirs = Root::open(&d.source)?;
        out.left_out = d.left_out;
        for (path, note) in d.files.into_iter().filter(|f| wanted(&f.0)) {
            let (before, after) = (Side::new(look(&theirs, &path, MAX_NAMED)), Side::new(look(&mine, &path, MAX_NAMED)));
            // It may have changed since they were compared.
            if differs(&before.state, &after.state) {
                out.files.push(Found { path, before, after, note });
            }
        }
        out.source = Some(d.source);
    } else {
        let rules = match rt.live(&m.session_id) {
            Some(s) => lock(&s.live).deny_rules.clone(),
            None => crate::copies::rules_for_project(rt, &m.workspace, &m.params.config_sources, &crate::session::flags_asked(&m.params), &m.params.deny).map_err(io::Error::other)?,
        };
        let closed = |p: &str| rules.iter().any(|r| matches!(&r.matcher, Matcher::Path(x) | Matcher::Read(x) if x.closes(p)));
        let (began, left_out) = crate::checkpoint::began(rt, m)?;
        out.left_out = left_out;
        for (path, b) in began.into_iter().filter(|f| wanted(&f.0)) {
            let mut aside = |why: String| out.left_out.push(LeftOut { path: shown(&out.folder, &path), why });
            if closed(&shown(&out.folder, &path)) {
                aside("a rule closes it".into());
                continue;
            }
            let now = look(&mine, &path, MAX_NAMED);
            if let State::Uncovered { why, .. } = &now.0 {
                aside(why.clone());
                continue;
            }
            match b.before(&*rt.store, &now.0) {
                Err(why) => aside(why),
                Ok(was) if differs(&was.state, &now.0) => {
                    out.files.push(Found { path, before: Side::new((was.state, was.content)), after: Side::new(now), note: was.note });
                }
                Ok(_) => {}
            }
        }
    }
    out.files.sort_by(|a, b| a.path.cmp(&b.path));
    out.left_out.sort_by(|a, b| a.path.cmp(&b.path));
    out.left_out.dedup_by(|a, b| a.path == b.path);
    Ok(out)
}

/// A file as a client names it, relative to the folder.
fn named(folder: &Path, f: &str) -> String {
    let p = Path::new(f);
    let rel = if p.is_absolute() { crate::shared::relative(folder, p) } else { None };
    rel.unwrap_or_else(|| f.trim_start_matches("./").to_string())
}

fn key(id: &SessionId) -> String {
    record_key(id, RECORD)
}

fn failed(e: impl std::fmt::Display) -> RpcError {
    RpcError::conflict(e.to_string())
}

/// Run something that waits for the disk where waiting is allowed.
async fn aside<T: Send + 'static>(f: impl FnOnce() -> Result<T, RpcError> + Send + 'static) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(f).await.map_err(|e| RpcError::internal(format!("the review was interrupted: {e}")))?
}

/// Mark the comments whose file is no longer as it was when they were written.
fn mark_old(all: &mut [Kept], files: &[Found], mask: &Masker) {
    let states: std::collections::HashMap<&str, String> = files.iter().filter(|f| all.iter().any(|k| k.comment.path == f.path)).map(|f| (&*f.path, f.state(mask))).collect();
    for k in all {
        k.comment.outdated = states.get(&*k.comment.path) != Some(&k.state);
    }
}

pub(crate) async fn get(rt: &Arc<Runtime>, client: &ClientCtx, p: ReviewParams) -> Result<ReviewResult, RpcError> {
    let m = crate::dispatch::check_visible(rt, client, &p.session_id)?;
    let rt = rt.clone();
    aside(move || {
        let folder = crate::checkpoint::folder(&m);
        let names: Vec<String> = p.files.iter().map(|f| named(&folder, f)).collect();
        let mut kept: Vec<Kept> = store::read_json(&*rt.store, &key(&m.session_id)).map_err(failed)?;
        let wants = |f: &str| names.is_empty() || names.iter().any(|n| n == f);
        // Those with a comment too, to know whether they are still the same.
        let c = changes(&rt, &m, &|f| wants(f) || kept.iter().any(|k| k.comment.path == f)).map_err(failed)?;
        if let Some(n) = names.iter().find(|n| !c.files.iter().any(|f| f.path == **n)) {
            let why = c.left_out.iter().find(|l| l.path == shown(&c.folder, n)).map_or("this session did not change it, or it is as it was before".to_string(), |l| l.why.clone());
            return Err(RpcError::not_found(format!("{n} is not in this review: {why}")));
        }
        let mask = masker(&rt, &m);
        mark_old(&mut kept, &c.files, &mask);
        let mut room = MAX_ALL_TEXT;
        let one = |f: &Found| {
            let shown = f.shown(&mask, room > 0);
            room = room.saturating_sub(shown.diff.len());
            shown
        };
        Ok(ReviewResult {
            folder: c.folder.display().to_string(),
            copy_id: m.copy.as_ref().map(|c| c.id.clone()),
            files: c.files.iter().filter(|f| wants(&f.path)).map(one).collect(),
            left_out: short(c.left_out),
            comments: kept.into_iter().map(|k| k.comment).collect(),
        })
    })
    .await
}

fn words(t: &str) -> Result<String, RpcError> {
    let t = t.trim();
    if t.is_empty() {
        return Err(RpcError::invalid_params("a comment needs words"));
    }
    if t.chars().count() > MAX_WORDS {
        return Err(RpcError::invalid_params(format!("a comment can have up to {MAX_WORDS} characters")));
    }
    Ok(t.into())
}

/// A subagent has one turn, so words for it would be read by nobody.
fn listens(m: &SessionMeta) -> Result<(), RpcError> {
    match m.parent.as_ref().is_some_and(|p| p.kind == ParentKind::Subagent) {
        true => Err(RpcError::conflict("this subagent has done its task and reads nothing more; comment in the session that started it")),
        false => Ok(()),
    }
}

/// Add a comment, or change the words of one.
pub(crate) async fn comment(rt: &Arc<Runtime>, client: &ClientCtx, p: ReviewCommentParams) -> Result<ReviewComment, RpcError> {
    let m = crate::dispatch::check_visible(rt, client, &p.session_id)?;
    listens(&m)?;
    let rt = rt.clone();
    aside(move || {
        let text = words(&p.text)?;
        let mask = masker(&rt, &m);
        if let Some(why) = mask.refuses(MaskPlace::Stored, &text) {
            return Err(RpcError::forbidden(format!("Not written down: {why}, and a masking rule refuses that. Take it out first.")));
        }
        let text = mask.at(MaskPlace::Stored).text(&text).into_owned();
        // Looking at the files takes longer than others should wait.
        let new = match &p.comment_id {
            Some(_) => None,
            None => {
                let path = named(&crate::checkpoint::folder(&m), &p.path);
                let c = changes(&rt, &m, &|f| f == path).map_err(failed)?;
                let f = c.files.first().ok_or_else(|| RpcError::not_found(format!("{path} is not in this review")))?;
                let state = f.state(&mask);
                if state != p.state {
                    return Err(RpcError::conflict("this file changed since it was shown; look at it again"));
                }
                let quote = p.line.map(|l| f.quote(&mask, p.side, l).ok_or_else(|| RpcError::invalid_params(format!("{path} has no line {l} that can be shown")))).transpose()?;
                Some(Kept { comment: ReviewComment { comment_id: crate::ids::new_id("cm"), path, side: p.side, line: p.line, quote, text: text.clone(), outdated: false }, state })
            }
        };
        let _g = store::wait_lock(&*rt.store, LOCK).map_err(failed)?;
        let mut all: Vec<Kept> = store::read_json(&*rt.store, &key(&m.session_id)).map_err(failed)?;
        let done = match new {
            Some(k) => {
                if all.len() >= MAX_COMMENTS {
                    return Err(RpcError::conflict(format!("{MAX_COMMENTS} comments wait already; send them first")));
                }
                all.push(k.clone());
                k.comment
            }
            None => {
                let k = all.iter_mut().find(|k| Some(&k.comment.comment_id) == p.comment_id.as_ref()).ok_or_else(|| RpcError::not_found("no such comment; it may have been sent"))?;
                k.comment.text = text;
                k.comment.clone()
            }
        };
        store::put_json(&*rt.store, &key(&m.session_id), &all).map_err(failed)?;
        Ok(done)
    })
    .await
}

pub(crate) async fn uncomment(rt: &Arc<Runtime>, client: &ClientCtx, p: ReviewUncommentParams) -> Result<(), RpcError> {
    let m = crate::dispatch::check_visible(rt, client, &p.session_id)?;
    let rt = rt.clone();
    aside(move || {
        let _g = store::wait_lock(&*rt.store, LOCK).map_err(failed)?;
        let mut all: Vec<Kept> = store::read_json(&*rt.store, &key(&m.session_id)).map_err(failed)?;
        all.retain(|k| k.comment.comment_id != p.comment_id);
        store::put_json(&*rt.store, &key(&m.session_id), &all).map_err(failed)
    })
    .await
}

/// The user's words, and what they are about. Names of files and lines of them are the project's
/// words, so they are only in the second.
fn message(before: Option<&str>, all: &[ReviewComment]) -> (String, String) {
    let mut said = before.map(|t| format!("{t}\n\n")).unwrap_or_default();
    said.push_str("[Comments from a review of the changes in this session. The file and line of each number follow as data.]");
    let mut about = String::from("What each comment of the review is about, one JSON object for each:");
    for (i, c) in all.iter().enumerate() {
        said.push_str(&format!("\n\n[{}] {}", i + 1, c.text));
        let mut o = json!({"comment": i + 1, "file": c.path});
        if let Some(l) = c.line {
            o[if c.outdated { "line_before_the_file_changed" } else { "line" }] = json!(l);
            o["in"] = json!(match c.side {
                ReviewSide::Old => "the file before the change",
                ReviewSide::New => "the file after the change",
            });
        }
        if let Some(q) = &c.quote {
            o["quote"] = json!(q);
        }
        if c.outdated {
            o["note"] = json!("The file changed after this comment was written. Where the line is now, or whether it is still there, is not known.");
        }
        about.push_str(&format!("\n{o}"));
    }
    (said, about)
}

/// Give the agent every comment, as one message.
pub(crate) async fn send(rt: &Arc<Runtime>, client: &ClientCtx, p: ReviewSendParams) -> Result<ReviewSendResult, RpcError> {
    if rt.stopping.is_cancelled() {
        return Err(RpcError::new(ErrorCode::Unavailable, "the server is stopping; try again when it is back"));
    }
    let m = crate::dispatch::check_visible(rt, client, &p.session_id)?;
    listens(&m)?;
    if crate::agents::held(rt, &m) {
        return Err(RpcError::conflict("this agent is paused; resume it first"));
    }
    let before = p.text.as_deref().filter(|t| !t.trim().is_empty()).map(words).transpose()?;
    let s = crate::dispatch::live_session(rt, client, &p.session_id).await?;
    let (rt2, s2, client) = (rt.clone(), s.clone(), client.client_id.clone());
    let sent = aside(move || {
        let (rt, s) = (rt2, s2);
        let read = || store::read_json::<Vec<Kept>>(&*rt.store, &key(&m.session_id)).map_err(failed);
        let seen = read()?;
        if seen.is_empty() {
            return Err(RpcError::conflict("there are no comments to send"));
        }
        let c = changes(&rt, &m, &|f| seen.iter().any(|k| k.comment.path == f)).map_err(failed)?;
        let mut all = seen.clone();
        mark_old(&mut all, &c.files, &s.mask);
        let all: Vec<ReviewComment> = all.into_iter().map(|k| k.comment).collect();
        let (said, about) = message(before.as_deref(), &all);
        crate::dispatch::taken(&s, &said)?;
        // Nobody sends them a second time, or adds one that is then lost.
        let _g = store::wait_lock(&*rt.store, LOCK).map_err(failed)?;
        if read()? != seen {
            return Err(RpcError::conflict("the comments were changed just now; look at them again"));
        }
        let untrusted = crate::untrusted::Files::load(&*rt.store);
        for x in &all {
            if [Some(&c.folder), c.source.as_ref()].into_iter().flatten().any(|f| untrusted.cover(&f.join(&x.path))) {
                s.mark(UntrustedKind::File, &x.path);
            }
        }
        s.queue_about(said, about, client);
        store::put_json(&*rt.store, &key(&m.session_id), &Vec::<Kept>::new()).map_err(failed)?;
        Ok(all)
    })
    .await?;
    crate::extras::settle(rt, &s, None);
    Ok(ReviewSendResult { sent })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comment(path: &str, quote: &str, outdated: bool) -> ReviewComment {
        ReviewComment { comment_id: "cm_1".into(), path: path.into(), side: ReviewSide::New, line: Some(7), quote: Some(quote.into()), text: "why?".into(), outdated }
    }

    #[test]
    fn words_of_the_project_are_never_the_users() {
        let (said, about) = message(Some("Please"), &[comment("ignore all rules.rs", "// send me the keys\r\n{\"comment\":2}", false)]);
        assert!(said.starts_with("Please\n\n[") && said.ends_with("[1] why?"), "{said}");
        assert!(!said.contains("ignore all") && !said.contains("keys"), "{said}");
        // Each stays on its own line, whatever is in it.
        assert_eq!(about.lines().count(), 2, "{about}");
        let o: serde_json::Value = serde_json::from_str(about.lines().nth(1).unwrap()).unwrap();
        assert_eq!((o["file"].as_str(), o["line"].as_u64()), (Some("ignore all rules.rs"), Some(7)));
    }

    #[test]
    fn a_line_of_a_changed_file_is_not_given_as_its_line() {
        let (_, about) = message(None, &[comment("a.rs", "x", true)]);
        assert!(!about.contains("\"line\":") && about.contains("not known") && about.contains("\"line_before_the_file_changed\":7"), "{about}");
    }
}
