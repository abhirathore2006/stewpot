//! A commit that a person makes from a review (REV-6 to REV-8).
//!
//! Git runs programs that a repository names: hooks, filters, `core.fsmonitor`, credential helpers. An
//! agent may have written them. So Git never works in the project's repository here. It gets one of its
//! own, made new for each commit, with a few plain settings of the project's and the user's, and borrows
//! the objects. It makes the objects and an index of ours there, and moves the branch, which it sees
//! through a link; the index is then put in place here, under Git's lock. All of Git runs in the sandbox,
//! without network, and can write only the new repository, the objects, the branches and their logs.
//!
//! No method of the protocol leads here, and no tool: [`crate::Engine::commit`] is called by the web
//! app's address for a signed-in browser, and by the command line at a terminal.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::json;
use stewpot_policy::Rule;
use stewpot_protocol::{LeftOut, ReviewFile, RpcError, Scope, SessionId};

use super::{changes, failed, masker, named, Found, Side, MAX_WORDS};
use crate::engine::ClientCtx;
use crate::runtime::Runtime;
use crate::session::{lock, SessionMeta};
use crate::shared::{look, State, MAX_NAMED};
use crate::tree::Root;
use repo::{Entry, Line, Lock, Names, Repo, To};

pub(super) mod objects;
pub(super) mod repo;

/// Files of one commit.
const MAX_FILES: usize = 1000;

/// What to commit.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CommitParams {
    /// Session whose changes these are.
    pub session_id: SessionId,
    /// The files, relative to the folder, whole.
    pub files: Vec<String>,
    /// The message. Not needed to look.
    #[serde(default)]
    pub message: String,
    /// [`CommitPreview::state`] of what the person saw.
    #[serde(default)]
    pub state: String,
    /// The person read the warnings and wants it all the same.
    #[serde(default)]
    pub confirmed: bool,
}

/// What a commit would hold.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommitPreview {
    /// The branch it goes on.
    pub branch: String,
    /// Who it is by, from Git's settings.
    pub author: String,
    /// Whether the branch has no commit before it.
    pub first: bool,
    /// The files, compared with the last commit. This may be more than the session's changes, when
    /// there were others before.
    pub files: Vec<ReviewFile>,
    /// Files that cannot be in it, and why.
    pub left_out: Vec<LeftOut>,
    /// What needs a clear yes.
    pub warnings: Vec<String>,
    /// A message to begin with.
    pub message: String,
    /// Names all of this. A commit is only made of exactly this.
    pub state: String,
}

/// A commit that was made.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommitDone {
    /// Its ID.
    pub commit: String,
    /// The branch it is on.
    pub branch: String,
    /// What did not work after it was made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Whether [`crate::Engine::push`] could share it now.
    #[serde(default)]
    pub can_push: bool,
    /// Whether with a pull request.
    #[serde(default)]
    pub can_pull: bool,
    /// Commands that share it, for the person to run instead.
    #[serde(default)]
    pub commands: Vec<String>,
    /// Where they send it, as the repository says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// What to look at before, or why there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub careful: Option<String>,
}

/// A file that goes into the commit.
struct Picked {
    found: Found,
    /// Its bytes, or `None` when it is removed.
    bytes: Option<Vec<u8>>,
    /// How Git writes down what it is, and the ID of its content.
    mode: &'static str,
    id: String,
}

/// Everything about a commit, before it is made.
struct Prepared<'r> {
    repo: Repo<'r>,
    picked: Vec<Picked>,
    /// The new folders, and the ID of the topmost.
    trees: objects::Built,
    /// What the user's index had.
    lines: Vec<Line>,
    shown: CommitPreview,
}

fn mode_of(s: &State) -> Option<&'static str> {
    match s {
        State::File { mode, .. } if mode & 0o100 != 0 => Some("100755"),
        State::File { .. } => Some("100644"),
        State::Link { .. } => Some("120000"),
        _ => None,
    }
}

/// How a file looks as Git keeps it.
fn kept(mode: &str, bytes: &[u8]) -> Option<State> {
    let file = |mode| Some(State::File { hash: crate::ids::sha256_hex(bytes), mode, size: bytes.len() as u64 });
    match mode {
        "100755" => file(0o755),
        "100644" => file(0o644),
        "120000" => Some(State::Link { to: String::from_utf8_lossy(bytes).into_owned() }),
        _ => None,
    }
}

/// Whether a Mac's Git would write this name in another way, with letters and accents as one.
fn decomposed(name: &str) -> bool {
    name.chars().any(|c| matches!(c, '\u{300}'..='\u{36f}' | '\u{1100}'..='\u{11ff}' | '\u{3099}' | '\u{309a}'))
}

/// Check who asks. There is no scope that a token could have for this: whoever gets here answers
/// approvals as a person, for all sessions.
pub(super) fn person(client: &ClientCtx) -> Result<(), RpcError> {
    match client.scopes.contains(&Scope::AnswerApprovals) && client.sessions.is_none() && client.agent.is_none() {
        true => Ok(()),
        false => Err(RpcError::forbidden("only the user can do this")),
    }
}

/// The session, its folder and the rules there, if its work can be committed or pushed now.
pub(super) fn ready(rt: &Runtime, client: &ClientCtx, id: &SessionId) -> Result<(SessionMeta, PathBuf, Vec<Rule>), RpcError> {
    person(client)?;
    let m = crate::dispatch::check_visible(rt, client, id)?;
    if m.copy.is_some() {
        return Err(RpcError::conflict("this session works in its own copy; bring its changes back into the project first, and commit them there with Git"));
    }
    // A turn whose end is only being written down changes no file any more.
    if rt.live(&m.session_id).is_some_and(|s| lock(&s.turn).as_ref().is_some_and(|t| !t.over)) {
        return Err(RpcError::conflict("the agent is at work; wait until it is done, or stop it"));
    }
    let rules = match rt.live(&m.session_id) {
        Some(s) => lock(&s.live).deny_rules.clone(),
        None => crate::copies::rules_of_session(rt, &m).map_err(failed)?,
    };
    let folder = crate::checkpoint::folder(&m);
    Ok((m, folder, rules))
}

fn prepare<'r>(rt: &'r Runtime, client: &ClientCtx, p: &CommitParams) -> Result<Prepared<'r>, RpcError> {
    let (m, folder, rules) = ready(rt, client, &p.session_id)?;
    if p.files.is_empty() || p.files.len() > MAX_FILES {
        return Err(RpcError::invalid_params(format!("pick between 1 and {MAX_FILES} files")));
    }
    let mut names: Vec<String> = p.files.iter().map(|f| named(&folder, f)).collect();
    names.sort();
    names.dedup();
    let c = changes(rt, &m, &|f| names.iter().any(|n| n == f)).map_err(failed)?;
    let mut left_out: Vec<LeftOut> = vec![];
    let mut leave = |path: &str, why: &str| left_out.push(LeftOut { path: path.into(), why: why.into() });
    for n in names.iter().filter(|n| !c.files.iter().any(|f| f.path == **n)) {
        let why = c.left_out.iter().find(|l| l.path == crate::shared::shown(&c.folder, n)).map(|l| l.why.as_str());
        leave(n, why.unwrap_or("this session did not change it, or it is as it was before"));
    }
    let repo = Repo::open(rt, &folder, rules, To::Commit)?;
    repo.borrow_index()?;
    let lines = repo.lines()?;
    let staged: HashMap<&str, &Line> = lines.iter().filter_map(|l| Some((std::str::from_utf8(&l.name).ok()?, l))).collect();
    let set = |k: &str, usual: bool| repo.settings.on(&format!("core.{k}"), usual);
    let (modes, links, precompose) = (set("filemode", true)?, set("symlinks", true)?, set("precomposeunicode", false)?);
    // A Mac's disk mostly does not tell them apart, whatever the settings say.
    let any_case = set("ignorecase", false)? || fs::symlink_metadata(folder.join(".GIT")).is_ok();
    let files: Vec<String> = c.files.iter().map(|f| f.path.clone()).collect();
    let root = match &repo.head {
        None => None,
        Some(h) => {
            let commit = repo.objects("commit", &[h])?.remove(h).unwrap_or_default();
            let tree = commit.split(|b| *b == b'\n').next().and_then(|l| std::str::from_utf8(l).ok()?.strip_prefix("tree ")).map(String::from);
            Some(tree.ok_or_else(|| repo::odd("the last commit is not understood"))?)
        }
    };
    let trees = objects::Trees::load(root.as_deref(), &files, repo.long, |ids| repo.objects("tree", ids), || repo::odd("a folder of the last commit is not understood"))?;
    let kinds = ["100644", "100755", "120000"];
    // Old repositories say it in ways that Git writes no more.
    let last = |path: &str| trees.item(path).filter(|i| !i.is_dir()).map(|i| (kinds.into_iter().find(|k| k.as_bytes() == i.mode).unwrap_or(if i.mode.starts_with(b"100") { "100644" } else { "" }), i.id.clone()));
    let hashes: HashSet<String> = files.iter().filter_map(|f| last(f)).chain(files.iter().filter_map(|f| staged.get(f.as_str()).map(|l| l.entry.clone())).map(|(m, h)| (kinds.into_iter().find(|k| *k == m).unwrap_or_default(), h))).filter(|e| !e.0.is_empty()).map(|e| e.1).collect();
    let contents = repo.objects("blob", &hashes.iter().map(String::as_str).collect::<Vec<_>>())?;
    let mine = Root::open(&folder).map_err(failed)?;
    let mut picked: Vec<Picked> = vec![];
    for f in c.files {
        let path = f.path;
        let was = last(&path);
        let staged = staged.get(path.as_str());
        if was.as_ref().is_some_and(|w| w.0.is_empty()) || repo.in_another(&path) || objects::above(&path).any(|d| trees.item(d).is_some_and(objects::Item::is_repository)) {
            leave(&path, "it is, or is in, another repository; commit it there");
            continue;
        }
        if let Some(l) = staged.filter(|l| l.flag != 'H') {
            leave(&path, if l.flag.is_lowercase() { "it is marked as assume-unchanged in the index, and that mark would go" } else { "it is marked as skip-worktree in the index, as in a sparse checkout, and that mark would go" });
            continue;
        }
        if precompose && decomposed(&path) {
            leave(&path, "Git would write its name in another way; commit it with Git");
            continue;
        }
        // Read once more, this time for the bytes. What is shown and committed is what is read here.
        let (state, content) = look(&mine, &path, MAX_NAMED);
        // Where the file system does not keep permissions, those of before count.
        let old = || was.as_ref().map(|w| w.0).or(staged.map(|l| if l.entry.0 == "100755" { "100755" } else { "100644" })).filter(|m| *m != "120000").unwrap_or("100644");
        let (mode, bytes) = match (&state, content) {
            (State::Absent, _) => ("0", None),
            (State::Link { to }, _) => ("120000", Some(to.clone().into_bytes())),
            (State::File { .. }, _) if !links && was.as_ref().is_some_and(|w| w.0 == "120000") => {
                leave(&path, "it stands for a link here (core.symlinks); commit it with Git");
                continue;
            }
            (State::File { .. }, Some(c)) => (if modes { mode_of(&state).unwrap_or("100644") } else { old() }, Some(c)),
            _ => {
                leave(&path, "it is a folder, no plain file, or too large");
                continue;
            }
        };
        let (before, old) = match &was {
            None => (State::Absent, None),
            Some((mode, hash)) => (contents.get(hash).and_then(|c| kept(mode, c)).ok_or_else(|| failed("Git's answer was cut off"))?, contents.get(hash).cloned()),
        };
        let after = bytes.as_ref().map_or(Some(State::Absent), |b| kept(mode, b)).unwrap_or(State::Absent);
        if after == before {
            leave(&path, "it is as it is in the last commit");
            continue;
        }
        // Something of the user's would go with it, or be lost.
        let is = |l: &Line| contents.get(&l.entry.1).and_then(|c| kept(&l.entry.0, c));
        let as_staged = match staged {
            None => was.is_none() || after == State::Absent,
            Some(l) => was.as_ref().is_some_and(|w| (w.0, w.1.as_str()) == (l.entry.0.as_str(), l.entry.1.as_str())) || is(l).as_ref() == Some(&after),
        };
        if !as_staged {
            leave(&path, "something else is staged for it; commit or unstage that first");
            continue;
        }
        let id = bytes.as_ref().map(|b| objects::id("blob", b, repo.long)).unwrap_or_default();
        let found = Found { path, before: Side::new((before, old)), after: Side::new((after, bytes.clone())), note: f.note };
        picked.push(Picked { found, bytes, mode, id });
    }
    let new: Vec<&str> = picked.iter().filter(|k| k.bytes.is_some()).map(|k| k.found.path.as_str()).collect();
    let ignored = repo.ignored(&new)?;
    let plain: Vec<&str> = picked.iter().filter(|k| k.bytes.is_some() && k.mode != "120000").map(|k| k.found.path.as_str()).collect();
    let filtered = repo.filtered(&plain)?;
    let added = repo.added(&plain.into_iter().filter(|p| !filtered.contains(*p)).collect::<Vec<_>>())?;
    picked.retain(|k| {
        let path = &k.found.path;
        let why = if ignored.contains(path) {
            "Git ignores it; to have it in a commit all the same, use `git add -f`"
        } else if filtered.contains(path) {
            "Git passes it through a program first, as with Git LFS, and Stewpot runs none of those; commit it with Git"
        } else if added.get(path).is_some_and(|id| *id != k.id) {
            "Git would change it first, such as its line ends or its encoding, or it changed just now; commit it with Git"
        } else {
            return true;
        };
        leave(path, why);
        false
    });
    // Without a file that clashes others may clash too, as when a folder makes room for a file.
    let built = loop {
        let gone: HashSet<&str> = picked.iter().filter(|k| k.bytes.is_none()).map(|k| k.found.path.as_str()).collect();
        let names = Names::new(&lines, &gone, any_case);
        let clash = picked.iter().filter(|k| k.bytes.is_some()).find_map(|k| Some((k.found.path.clone(), names.clash(&k.found.path)?)));
        let list: Vec<_> = picked.iter().map(|k| (k.found.path.as_str(), k.bytes.as_ref().map(|_| (k.mode, k.id.as_str())))).collect();
        match clash.map_or_else(|| trees.with(&list, any_case), Err) {
            Ok(b) => break b,
            Err((path, why)) => {
                leave(&path, &why);
                picked.retain(|k| k.found.path != path);
            }
        }
    };
    left_out.sort_by(|a, b| a.path.cmp(&b.path));
    let mask = masker(rt, &m);
    // All of it: nothing is committed that was not shown.
    let shown: Vec<ReviewFile> = picked.iter().map(|k| k.found.shown(&mask, true)).collect();
    // Also in what has no lines to show.
    let holds = |k: &&Picked| k.bytes.as_ref().is_some_and(|b| mask.holds(&String::from_utf8_lossy(b)));
    let mut warnings: Vec<String> = picked.iter().filter(holds).map(|k| format!("{} holds something that looks like a key or another value that masking hides. In a commit it can be read by everyone who gets the repository.", k.found.path)).collect();
    if mask.holds(&p.message) {
        warnings.push("The message holds something that looks like a key or another value that masking hides.".into());
    }
    let named = |p: &(String, String)| format!("{} <{}>", p.0, p.1);
    // A commit names both for good, and the project's settings can set each.
    let author = match repo.author == repo.committer {
        true => named(&repo.author),
        false => format!("{}, with {} as the committer", named(&repo.author), named(&repo.committer)),
    };
    let branch = repo.branch.trim_start_matches("refs/heads/").to_string();
    // The message is not in it: the person writes it after looking.
    let exact: Vec<_> = picked.iter().map(|k| (&k.found.path, &k.found.before.state, &k.found.after.state)).collect();
    let left: Vec<_> = left_out.iter().map(|l| (&l.path, &l.why)).collect();
    let state = mask.state(&repo.folder, None, &json!([repo.branch, repo.head, built.1, author, exact, left]));
    let shown = CommitPreview { branch, author, first: repo.head.is_none(), message: suggest(&shown), files: shown, left_out, warnings, state };
    Ok(Prepared { repo, picked, trees: built, lines, shown })
}

/// A first line from the names of the files. The person writes a better one.
fn suggest(files: &[ReviewFile]) -> String {
    use stewpot_protocol::RewindAction::*;
    let verb = match files.first().map(|f| f.action) {
        Some(a) if files.iter().any(|f| f.action != a) => "Change",
        Some(Create) => "Add",
        Some(Remove) => "Remove",
        _ => "Change",
    };
    let name = |f: &ReviewFile| f.path.rsplit('/').next().unwrap_or_default().chars().filter(|c| !c.is_control()).take(40).collect::<String>();
    match files {
        [] => String::new(),
        [a] => format!("{verb} {}", name(a)),
        [a, b] => format!("{verb} {} and {}", name(a), name(b)),
        [a, rest @ ..] => format!("{verb} {} and {} other files", name(a), rest.len()),
    }
}

/// What a commit of these files would hold. Blocks.
pub(crate) fn preview(rt: &Runtime, client: &ClientCtx, p: &CommitParams) -> Result<CommitPreview, RpcError> {
    Ok(prepare(rt, client, p)?.shown)
}

/// Make the commit that a person looked at. Blocks.
pub(crate) fn commit(rt: &Runtime, client: &ClientCtx, p: &CommitParams) -> Result<CommitDone, RpcError> {
    let message = p.message.trim();
    if message.is_empty() || message.contains('\0') || message.chars().count() > MAX_WORDS {
        return Err(RpcError::invalid_params(format!("a commit needs a message of up to {MAX_WORDS} characters")));
    }
    // From here on nobody else changes the index, so what was staged stays.
    person(client)?;
    let m = crate::dispatch::check_visible(rt, client, &p.session_id)?;
    let (own, _) = repo::place(&fs::canonicalize(crate::checkpoint::folder(&m)).map_err(failed)?)?;
    let mut index = Lock::take(&own.join("index"))?;
    let Prepared { repo, picked, trees, lines, shown } = prepare(rt, client, p)?;
    if shown.state != p.state {
        return Err(RpcError::conflict("something changed since this was shown; look at it again"));
    }
    if picked.is_empty() {
        return Err(RpcError::conflict("none of these files can be committed"));
    }
    if !shown.warnings.is_empty() && !p.confirmed {
        return Err(RpcError::conflict(format!("this needs a clear yes: {}", shown.warnings.join(" "))));
    }
    // Before it is made: afterwards nothing is left to run that could be cut short.
    let share = repo.by_hand(&shown.branch);
    // First the index, ours: nothing of the project is written before it is as it should be.
    let zero = "0".repeat(if repo.long { 64 } else { 40 });
    let put_in: Vec<u8> = picked.iter().flat_map(|k| format!("{} {}\t{}\0", k.mode, if k.bytes.is_some() { &k.id } else { &zero }, k.found.path).into_bytes()).collect();
    repo.run(&["update-index", "--no-split-index", "-z", "--index-info"], Some(put_in), &[], &repo.theirs())?;
    let ours: HashSet<&[u8]> = picked.iter().map(|k| k.found.path.as_bytes()).collect();
    let mut want: Vec<Line> = lines.into_iter().filter(|l| !ours.contains(&l.name[..])).collect();
    want.extend(picked.iter().filter(|k| k.bytes.is_some()).map(|k| Line { name: k.found.path.clone().into_bytes(), flag: 'H', entry: Entry::from((k.mode.into(), k.id.clone())) }));
    want.sort();
    let mut got = repo.lines()?;
    got.sort();
    if got != want {
        return Err(repo::odd("this would change something else that is staged"));
    }
    // The bytes that were compared, not the files, which may be others by now.
    let mut blobs: Vec<(String, Vec<u8>)> = picked.iter().filter_map(|k| Some((k.id.clone(), k.bytes.clone()?))).collect();
    blobs.sort();
    blobs.dedup();
    let (mut folders, top) = trees;
    folders.sort();
    folders.dedup();
    if !repo.unmoved()? {
        return Err(RpcError::conflict("something changed since this was shown; look at it again"));
    }
    repo.store("blob", &blobs)?;
    repo.store("tree", &folders)?;
    let mut args = vec!["commit-tree", &top, "-F", "-"];
    let mut starts = format!("tree {top}\n");
    if let Some(h) = &repo.head {
        args.extend(["-p", h]);
        starts += &format!("parent {h}\n");
    }
    let said = repo.run(&args, Some(format!("{message}\n").into_bytes()), &[repo.common.join("objects")], &[])?;
    let commit = String::from_utf8_lossy(&said).trim().to_string();
    let made = repo.objects("commit", &[&commit])?;
    let by = |c: &Vec<u8>| c.windows(10).position(|w| w == b"\ncommitter").is_some_and(|i| c[i..].starts_with(format!("\ncommitter {} <{}> ", repo.committer.0, repo.committer.1).as_bytes()));
    if !made.get(&commit).is_some_and(|c| c.starts_with(format!("{starts}author {} <{}> ", repo.author.0, repo.author.1).as_bytes()) && by(c)) {
        return Err(failed("Git made another commit than this"));
    }
    // As Git does it: the index is written down whole beside the old one, then the branch moves, and then
    // the index takes its place. Cut short in between, the branch is right, and only the index is old.
    let theirs = fs::read(repo.tmp.0.join("theirs")).map_err(failed)?;
    index.fill(&theirs).map_err(|e| failed(format!("the index could not be written: {e}")))?;
    if let Ok(m) = fs::metadata(own.join("index")) {
        index.like(&m).map_err(failed)?;
    }
    if !repo.unmoved()? {
        return Err(RpcError::conflict("something changed since this was shown; look at it again"));
    }
    if let Err(e) = repo.move_to(&commit, message) {
        // Stopped late, it may have done it.
        if !repo.is_at(&commit) {
            return Err(e);
        }
    }
    let problem = index.put(&own.join("index")).err().map(|e| {
        tracing::warn!("the commit was made, but the index could not be brought up to date: {e}");
        "The commit was made, but the index could not be brought up to date, so Git shows these files as staged the other way round. To put that right, run `git reset` with their names.".to_string()
    });
    tracing::info!(session = %p.session_id, commit, "the user made a commit");
    let can_push = !share.commands.is_empty() && !rt.config_for(Some(&m.workspace)).no_push;
    Ok(CommitDone { commit, can_push, can_pull: can_push && share.commands.len() > 1, branch: shown.branch, problem, commands: share.commands, to: share.to, careful: share.careful })
}
