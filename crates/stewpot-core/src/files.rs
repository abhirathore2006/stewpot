//! The files of the folder a session works in, for a person to look at (FIL-1 to FIL-3).
//!
//! What the deny rules close is not named and not read, whatever is asked for: a client gets no more here
//! than the session's agent could. Links are named and never followed. Values that masking hides in the
//! log are hidden here too. All that comes out is text of the project, so clients show it as text.

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use stewpot_policy::{Matcher, Rule};
use stewpot_protocol::{ErrorCode, FileEntry, FileFindParams, FileFindResult, FileKind, FileListResult, FileReadResult, FileRef, MaskPlace, RpcError, Scope};

use crate::copies::MAX_TEXT;
use crate::denied::Denied;
use crate::engine::ClientCtx;
use crate::runtime::Runtime;
use crate::session::{lock, SessionMeta};
use crate::shared::{shown, MADE_BY_TOOLS, MARKS};
use crate::tree::{Kind, Meta, Root};

/// Entries of one folder in an answer.
const MAX_ENTRIES: usize = 2_000;
/// Entries looked at for one search, and the longest it takes.
const MAX_LOOKED: usize = 50_000;
const MAX_TIME: Duration = Duration::from_secs(2);
/// Results of a search.
const MAX_FOUND: usize = 50;

/// The folder of a session, and what is closed in it.
struct Open {
    root: Root,
    rules: Vec<Rule>,
    denied: Denied,
}

impl Open {
    fn new(rt: &Runtime, m: &SessionMeta) -> io::Result<Open> {
        let rules = match (rt.live(&m.session_id), &m.copy) {
            (Some(s), _) => lock(&s.live).deny_rules.clone(),
            (None, Some(c)) => crate::copies::rules_in(rt, &c.id)?,
            (None, None) => crate::copies::rules_of_session(rt, m).map_err(io::Error::other)?,
        };
        Ok(Open { root: Root::open(&crate::checkpoint::folder(m))?, denied: Denied::new(&rules), rules })
    }

    fn closed(&self, rel: &str) -> bool {
        let p = shown(self.root.path(), rel);
        self.denied.path(&p, false) || self.rules.iter().any(|r| matches!(&r.matcher, Matcher::Path(x) | Matcher::Read(x) if x.closes(&p)))
    }

    /// The entries of a folder that may be named.
    fn entries(&self, rel: &str) -> io::Result<Vec<(String, Meta)>> {
        let too_many = || io::Error::other(format!("a folder with more than {MAX_LOOKED} entries is not shown"));
        let named = self.root.list_up_to(rel, MAX_LOOKED)?.ok_or_else(too_many)?.into_iter().filter_map(|(n, m)| Some((n?, m)));
        Ok(named.filter(|(n, _)| !self.closed(&below(rel, n))).collect())
    }

    /// What is at a path, step by step from the top. Each name has to be the one that is on the disk: on
    /// many disks `KEYS` opens `keys` too, and a rule may name only one of them.
    fn at(&self, rel: &str) -> io::Result<Option<Meta>> {
        let (mut dir, mut last) = (String::new(), None);
        for name in rel.split('/') {
            if last.as_ref().is_some_and(|m: &Meta| m.kind != Kind::Dir) {
                return Ok(None);
            }
            let Some((_, m)) = self.entries(&dir)?.into_iter().find(|(n, _)| n == name) else { return Ok(None) };
            dir = below(&dir, name);
            last = Some(m);
        }
        Ok(last)
    }
}

fn below(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.into() } else { format!("{dir}/{name}") }
}

fn kind(m: &Meta) -> FileKind {
    match m.kind {
        Kind::File => FileKind::File,
        Kind::Dir => FileKind::Folder,
        Kind::Link => FileKind::Link,
        Kind::Other => FileKind::Other,
    }
}

fn failed(e: io::Error) -> RpcError {
    RpcError::conflict(e.to_string())
}

/// The same words for what is closed and what is not there: that it is there is a finding too.
fn none(path: &str) -> RpcError {
    RpcError::not_found(format!("{path} is not in this folder, or a rule closes it"))
}

/// Run `f` on the folder of a session where waiting for the disk is allowed.
async fn with<T: Send + 'static>(
    rt: &Arc<Runtime>, client: &ClientCtx, id: &stewpot_protocol::SessionId, f: impl FnOnce(&Runtime, &SessionMeta, Open) -> Result<T, RpcError> + Send + 'static,
) -> Result<T, RpcError> {
    // The scope of these methods is that for what an agent does. What is in a file is for those who may read as well.
    if !client.has(Scope::ReadEvents) {
        return Err(RpcError::new(ErrorCode::Forbidden, "missing scope read_events"));
    }
    let (m, rt) = (crate::dispatch::check_visible(rt, client, id)?, rt.clone());
    let done = tokio::task::spawn_blocking(move || f(&rt, &m, Open::new(&rt, &m).map_err(failed)?));
    done.await.map_err(|e| RpcError::internal(format!("looking at the files was interrupted: {e}")))?
}

pub(crate) async fn list(rt: &Arc<Runtime>, client: &ClientCtx, p: FileRef) -> Result<FileListResult, RpcError> {
    with(rt, client, &p.session_id, move |rt, m, o| {
        let rel = p.path.trim_matches('/');
        if !rel.is_empty() && !o.at(rel).map_err(failed)?.is_some_and(|m| m.kind == Kind::Dir) {
            return Err(none(&p.path));
        }
        let mask = crate::review::masker(rt, m);
        let at = mask.at(MaskPlace::Stored);
        let mut all: Vec<FileEntry> = o.entries(rel).map_err(failed)?.into_iter().map(|(name, m)| FileEntry { size: (m.kind == Kind::File).then_some(m.size), kind: kind(&m), name }).collect();
        // A name that holds a hidden value could not be opened by what is shown.
        all.retain(|e| at.text(&e.name) == e.name.as_str());
        all.sort_by_cached_key(|e| (e.kind != FileKind::Folder, e.name.to_lowercase(), e.name.clone()));
        let more = all.len().saturating_sub(MAX_ENTRIES) as u64;
        all.truncate(MAX_ENTRIES);
        Ok(FileListResult { folder: o.root.path().display().to_string(), entries: all, more })
    })
    .await
}

pub(crate) async fn read(rt: &Arc<Runtime>, client: &ClientCtx, p: FileRef) -> Result<FileReadResult, RpcError> {
    with(rt, client, &p.session_id, move |rt, m, o| {
        let rel = p.path.trim_matches('/');
        let meta = o.at(rel).map_err(failed)?.ok_or_else(|| none(&p.path))?;
        let not = |why: &str| Ok(FileReadResult { content: None, size: meta.size, hidden: false, why: Some(why.into()) });
        match meta.kind {
            Kind::File if meta.size > MAX_TEXT => return not("it is too large to show"),
            Kind::File => {}
            Kind::Dir => return not("it is a folder"),
            Kind::Link => return not("it is a link, and links are not followed"),
            Kind::Other => return not("it is not a file"),
        }
        let Some((bytes, now)) = o.root.read(rel, MAX_TEXT).map_err(failed)? else { return not("it is being changed") };
        let Some(text) = String::from_utf8(bytes).ok().filter(|t| !t.contains('\0')) else { return not("it is not text") };
        let mask = crate::review::masker(rt, m);
        let content = mask.at(MaskPlace::Stored).text(&text).into_owned();
        Ok(FileReadResult { hidden: content != text, content: Some(content), size: now.size, why: None })
    })
    .await
}

/// How well a path fits what was typed: its letters in order, better in the name and in one piece.
fn fit(path: &str, typed: &str) -> Option<i64> {
    let (low, name) = (path.to_lowercase(), path.rfind('/').map_or(0, |i| i + 1));
    let short = -(path.len() as i64);
    if let Some(i) = low.rfind(typed) {
        let whole = if low.len() - i == typed.len() { 500 } else { 0 };
        return Some(10_000 + short + whole + if i == name { 3_000 } else if i > name { 2_000 } else { 0 });
    }
    let mut left = typed.chars().peekable();
    low.chars().for_each(|c| {
        left.next_if_eq(&c);
    });
    left.peek().is_none().then_some(short)
}

pub(crate) async fn find(rt: &Arc<Runtime>, client: &ClientCtx, p: FileFindParams) -> Result<FileFindResult, RpcError> {
    if p.query.len() > 200 {
        return Err(RpcError::invalid_params("too much to look for"));
    }
    with(rt, client, &p.session_id, move |rt, m, o| {
        let typed = p.query.trim().to_lowercase();
        let (began, mut looked, mut whole) = (Instant::now(), 0, true);
        let mut found: Vec<(i64, String)> = vec![];
        // Folder by folder, those near the top first.
        let mut folders = std::collections::VecDeque::from([String::new()]);
        'all: while let Some(dir) = folders.pop_front() {
            // One that cannot be read, or holds too much, is left out.
            let Ok(entries) = o.entries(&dir) else {
                whole = false;
                continue;
            };
            if !dir.is_empty() && entries.iter().any(|(n, _)| MARKS.contains(&n.as_str())) {
                continue;
            }
            for (name, m) in entries {
                looked += 1;
                if looked > MAX_LOOKED || began.elapsed() > MAX_TIME {
                    whole = false;
                    break 'all;
                }
                let path = below(&dir, &name);
                match m.kind {
                    Kind::Dir if name != ".git" && !MADE_BY_TOOLS.contains(&name.as_str()) => folders.push_back(path),
                    Kind::File => found.extend(fit(&path, &typed).map(|f| (f, path))),
                    _ => {}
                }
            }
        }
        found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mask = crate::review::masker(rt, m);
        let at = mask.at(MaskPlace::Stored);
        let paths = found.into_iter().map(|f| f.1).filter(|p| at.text(p) == p.as_str()).take(MAX_FOUND).collect();
        Ok(FileFindResult { paths, complete: whole })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn the_name_counts_more_than_the_folders() {
        let mut all = vec!["app/lib/x.rs", "src/app.rs", "src/apple_pie.rs", "a/p/p.rs", "zzz"];
        all.retain(|p| fit(p, "app").is_some());
        all.sort_by_key(|p| -fit(p, "app").unwrap());
        assert_eq!(all, ["src/app.rs", "src/apple_pie.rs", "app/lib/x.rs", "a/p/p.rs"]);
        assert!(fit("src/app.rs", "").is_some() && fit("src/app.rs", "sppa").is_none());
    }
}
