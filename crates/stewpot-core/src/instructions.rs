//! Instructions of subfolders (CTX-7). The AGENTS.md at the top of a project is in the system prompt from
//! the start. One further down is given when the agent first reads or changes something in its folder, so
//! a large project costs only what is used of it.
//!
//! Rules of other harnesses that name the files they are for (XH-7) are given in the same way.
//!
//! What counts as given is what the log says since the last summary, so it holds after a restart, in a
//! fork and after a rewind.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use stewpot_protocol::{ConfigItem, ConfigSource, Event, EventKind, MaskPlace, Provenance};

use crate::config::{LoadedConfig, MAX_INSTRUCTIONS};
use crate::eventlog::EventMeta;
use crate::runtime::Runtime;
use crate::session::{lock, Session};
use crate::shared::{MADE_BY_TOOLS, MARKS};
use crate::tool::{PlanEnv, Tool};
use crate::tree::{Kind, Root};

const NAME: &str = "AGENTS.md";
/// Bytes of all of them together, until the conversation is summed up.
pub(crate) const MAX_ALL: usize = 4 * MAX_INSTRUCTIONS;
/// Folders with the code of others that a project may keep and commit.
const OF_OTHERS: [&str; 5] = ["vendor", "third_party", "third-party", "site-packages", "carthage"];
/// Largest file that is opened at all.
const MAX_FILE: u64 = 1024 * 1024;
/// Paths of one step that are looked at.
const MAX_PATHS: usize = 1_000;

/// The text of a file with instructions for the start, and where it is. A link may lead to another file of
/// the folder and not out of it: the text goes to a model, and who made the link need not be the user.
pub(crate) fn text_of(dir: &Path, name: &str) -> Result<Option<(String, PathBuf)>, String> {
    let Ok(to) = std::fs::canonicalize(dir.join(name)) else { return Ok(None) };
    let top = std::fs::canonicalize(dir).map_err(|e| e.to_string())?;
    let rel = to.strip_prefix(&top).map_err(|_| "it is a link that leads out of the project")?;
    let rel = rel.to_str().ok_or("its name is not text")?.replace(std::path::MAIN_SEPARATOR, "/");
    let read = Root::open(&top).and_then(|r| r.read(&rel, MAX_FILE)).map_err(|e| e.to_string())?;
    let (bytes, _) = read.ok_or("it is no file, or one of more than 1 MiB")?;
    Ok(Some((String::from_utf8_lossy(&bytes).into_owned(), dir.join(rel))))
}

/// What no tool may read. A rule about writing only leaves a file open here: the user may well protect their
/// instructions in that way.
pub(crate) fn closed_to_reading(cfg: &LoadedConfig, env: &PlanEnv, deny_rules: &[crate::policy::Rule]) -> crate::sandbox::SandboxProfile {
    let reading = |r: &&crate::policy::Rule| !matches!(r.matcher, crate::policy::Matcher::Write(_)) || crate::copies::guards(r).is_some();
    let rules: Vec<_> = deny_rules.iter().filter(reading).cloned().collect();
    crate::session::profile(cfg, env, &rules, vec![], &crate::tools::ReadTool.spec())
}

/// Leave out the instructions for the start that a deny rule closes to the agent.
pub(crate) fn leave_out_closed(cfg: &mut LoadedConfig, profile: &crate::sandbox::SandboxProfile) {
    for (origin, places) in std::mem::take(&mut cfg.instruction_places) {
        if !places.iter().any(|p| crate::tool::denied(profile, p, false)) {
            cfg.instruction_places.push((origin, places));
            continue;
        }
        let name = places[0].display().to_string();
        cfg.instructions.retain(|(o, _)| *o != origin);
        cfg.items.retain(|i| i.kind != "instructions" || i.origin != origin);
        cfg.skipped.push(ConfigItem { kind: "instructions".into(), name, origin, note: Some("a deny rule closes it".into()) });
    }
}

/// The agent read or changed these.
pub(crate) fn touched<'a>(s: &Session, paths: impl IntoIterator<Item = &'a PathBuf>) {
    let mut all = lock(&s.touched);
    for p in paths.into_iter().filter(|p| p.starts_with(&s.env.workspace)) {
        if all.len() >= MAX_PATHS {
            return;
        }
        all.insert(p.clone());
    }
}

/// After the calls of a step: give the agent the instructions of the folders it came to.
pub(crate) async fn give(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta) {
    let paths = std::mem::take(&mut *lock(&s.touched));
    if paths.is_empty() || s.replay.is_some() || !counts(rt, s) {
        return;
    }
    let (rt, s, meta) = (rt.clone(), s.clone(), meta.clone());
    // Reads the disk, and waits a moment for a file that was changed just now.
    let done = tokio::task::spawn_blocking(move || look(&rt, &s, &meta, &paths)).await;
    if let Err(e) = done {
        tracing::warn!("looking for instructions of subfolders was interrupted: {e}");
    }
}

/// Whether the files of the project say anything to this session. A copy is trusted as its project is.
fn counts(rt: &Runtime, s: &Session) -> bool {
    let m = lock(&s.meta).clone();
    (of_project(s) || !s.cfg.path_rules.is_empty()) && crate::config::Trust::new(&rt.cfg.data_dir).is_trusted(Path::new(&m.workspace))
}

/// Whether the session loads what the project itself says, and not only files of other harnesses.
fn of_project(s: &Session) -> bool {
    lock(&s.meta).params.config_sources.contains(&ConfigSource::Project)
}

fn look(rt: &Runtime, s: &Session, meta: &EventMeta, paths: &BTreeSet<PathBuf>) {
    let Ok(root) = Root::open(&s.env.workspace) else { return };
    let dirs = if of_project(s) { folders(&root, paths) } else { vec![] };
    let mut found: Vec<Found> = dirs.into_iter().filter_map(|dir| read(s, &root, format!("{dir}/{NAME}"))).collect();
    let files: Vec<String> = paths.iter().filter_map(|p| Some(crate::paths::to_policy_path(p.strip_prefix(root.path()).ok()?))).collect();
    let rules = s.cfg.path_rules.iter().filter(|r| files.iter().any(|f| r.is_for(f)));
    found.extend(rules.filter_map(|r| read(s, &root, r.file.clone())).map(|f| match crate::skills::parse_frontmatter(&f.text) {
        Some((_, body)) => Found { text: body, ..f },
        None => f,
    }));
    if found.is_empty() {
        return;
    }
    let Ok(events) = s.log.read_from(1) else { return };
    let (given, mut size) = given(&events);
    // Looked up only for a file that is to be given.
    let mut changed = None;
    let others = crate::untrusted::Files::load(&*s.store);
    for Found { path, real, text, cut } in found {
        let before = given.get(path.as_str());
        if before.is_some_and(|b| **b == s.mask.at(MaskPlace::Stored).text(&text)) || s.cfg.instructions.iter().any(|(_, t)| *t == text) {
            continue;
        }
        // What the agent may have written itself, or on the word of others, is no instruction of the user.
        let changed = changed.get_or_insert_with(|| crate::checks::changes_together(rt, s, &events));
        if changed.unknown.is_some() || [&path, &real].iter().any(|p| wrote(&root, changed, p) || others.cover(&s.env.workspace.join(p))) {
            continue;
        }
        if size + text.len() > MAX_ALL {
            continue;
        }
        size += text.len();
        let text = s.clean(&text);
        s.emit(EventKind::InstructionsLoaded { path, text, again: before.is_some(), cut }, meta.clone().with_provenance(Provenance::System));
    }
}

/// Whether this file is among the changed ones, also by another spelling: on some disks two are one file.
fn wrote(root: &Root, changed: &crate::checks::Changed, path: &str) -> bool {
    let small = path.to_lowercase();
    let name = small.rsplit('/').next().unwrap_or_default().to_string();
    let id = crate::paths::file_id(&root.path().join(path));
    changed.files.keys().any(|f| {
        let f_small = f.to_lowercase();
        // The disk decides about what it may see as one name and this does not.
        f_small == small || (!f.is_ascii() || f_small.ends_with(&name)) && id.is_some() && crate::paths::file_id(&root.path().join(f)) == id
    })
}

/// The folders below the top that these paths are in, those above first.
fn folders(root: &Root, paths: &BTreeSet<PathBuf>) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    let mut closed: BTreeSet<String> = BTreeSet::new();
    for p in paths {
        let Some(rel) = p.strip_prefix(root.path()).ok().and_then(Path::to_str) else { continue };
        let mut dir = String::new();
        for name in rel.split('/').filter(|n| !n.is_empty()) {
            dir = if dir.is_empty() { name.into() } else { format!("{dir}/{name}") };
            if out.contains(&dir) {
                continue;
            }
            if closed.contains(&dir) || !is_part(root, &dir, name) {
                closed.insert(dir);
                break;
            }
            out.insert(dir.clone());
        }
    }
    out.into_iter().collect()
}

/// Whether this is a folder that belongs to the project: not what a tool put there, and no project of
/// somebody else inside this one.
fn is_part(root: &Root, dir: &str, name: &str) -> bool {
    let there = |f: &str| !matches!(root.meta(&format!("{dir}/{f}")), Ok(None));
    // The name is said to the model with the text.
    let plain = !name.chars().any(|c| crate::questions::hidden(c) || matches!(c, '"' | '<' | '>'));
    plain && name != ".git" && !MADE_BY_TOOLS.contains(&name) && !OF_OTHERS.contains(&name.to_lowercase().as_str())
        && matches!(root.meta(dir), Ok(Some(m)) if m.kind == Kind::Dir)
        && !there(".git") && !MARKS.iter().any(|m| there(m))
}

/// The instructions of a folder.
struct Found {
    path: String,
    /// Where they are, when that is a link.
    real: String,
    text: String,
    /// A part is missing.
    cut: bool,
}

fn read(s: &Session, root: &Root, path: String) -> Option<Found> {
    let mut real = path.clone();
    if root.meta(&path).ok()??.kind == Kind::Link {
        // To another name in the project, and never out of it.
        let to = std::fs::canonicalize(root.path().join(&path)).ok()?;
        real = to.strip_prefix(std::fs::canonicalize(root.path()).ok()?).ok()?.to_str()?.into();
    }
    // The same rules as when the agent reads it.
    let profile = closed_to_reading(&s.cfg, &s.env, &lock(&s.live).deny_rules);
    if [&path, &real].iter().any(|p| crate::tool::denied(&profile, &root.path().join(p), false)) {
        return None;
    }
    let (bytes, _) = root.read(&real, MAX_FILE).ok()??;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    let cut = text.len() > MAX_INSTRUCTIONS;
    if cut {
        let end = (0..=MAX_INSTRUCTIONS).rev().find(|i| text.is_char_boundary(*i)).unwrap_or(0);
        text.truncate(end);
    }
    (!text.trim().is_empty()).then_some(Found { path, real, text, cut })
}

/// What the agent still has of them, the last of each, and the size of all.
fn given(events: &[Event]) -> (BTreeMap<&str, &String>, usize) {
    let from = events.iter().rposition(|e| matches!(e.kind, EventKind::ContextCompacted { .. })).unwrap_or(0);
    let (mut out, mut size) = (BTreeMap::new(), 0);
    for e in &events[from..] {
        if let EventKind::InstructionsLoaded { path, text, .. } = &e.kind {
            size += text.len();
            out.insert(path.as_str(), text);
        }
    }
    (out, size)
}

/// What the agent is told.
pub(crate) fn for_context(kind: &EventKind) -> Option<String> {
    let EventKind::InstructionsLoaded { path, text, again, cut } = kind else { return None };
    let again = if *again { " They changed: this is instead of what you had from that file." } else { "" };
    let cut = if *cut { " The file is longer; this is its beginning." } else { "" };
    let what = match path.strip_suffix(&format!("/{NAME}")) {
        Some(dir) => format!("instructions for the folder {dir}. They count for the files in it."),
        None => "rules for some of the files that you just worked with, and for others like them.".into(),
    };
    Some(format!("[The project has {what}{again}{cut}]\n<instructions origin=\"project:{path}\">\n{text}\n</instructions>"))
}
