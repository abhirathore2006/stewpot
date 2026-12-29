//! Snapshots of a whole project (CLD-6): its files as they were at one moment, for going back to later.
//!
//! A snapshot is a copy in the data folder, which no tool can reach. It has what an own copy has, but for Git's data. Going
//! back takes a snapshot of the present first, so that this can be undone, and changes nothing that a rule closes.

use super::*;
use stewpot_protocol::{SnapshotCreateParams, SnapshotDiffResult, SnapshotInfo, SnapshotRestoreParams, SnapshotRestoreResult};

/// Most snapshots of one folder that somebody asked for.
const MAX_KEPT: usize = 100;
/// Those that were taken before going back: the newest stay.
const BEFORE_KEPT: usize = 5;
/// Characters of a name.
const MAX_NAME: usize = 100;
/// After this long, what was begun is not finished any more.
const CUT_SHORT: Duration = Duration::from_secs(24 * 3600);

/// What is known about a snapshot, but for its files.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Saved {
    id: String,
    owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    workspace: String,
    created_at: String,
    /// Taken before going back to another one, whose name it has.
    #[serde(default)]
    before: bool,
    files: u64,
    bytes: u64,
    #[serde(default)]
    skipped: Skipped,
    /// Files that had untrusted content in them.
    #[serde(default)]
    untrusted: Vec<String>,
}

impl Saved {
    fn info(&self) -> SnapshotInfo {
        SnapshotInfo {
            snapshot_id: self.id.clone(),
            name: self.name.clone(),
            workspace: self.workspace.clone(),
            created_at: self.created_at.clone(),
            before_restore: self.before,
            files: self.files,
            bytes: self.bytes,
        }
    }
}

/// The snapshots of this data folder.
pub(crate) struct Snapshots {
    dir: PathBuf,
    /// One is taken, or gone back to, at a time.
    one: Mutex<()>,
}

fn well_formed(id: &str) -> bool {
    id.strip_prefix("snap_").is_some_and(|r| r.len() == 32 && r.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl Snapshots {
    pub fn new(cfg: &crate::EngineConfig) -> Self {
        Snapshots { dir: cfg.data_dir.join("project-snapshots"), one: Mutex::new(()) }
    }

    fn at(&self, id: &str, what: &str) -> PathBuf {
        self.dir.join(id).join(what)
    }

    fn read(&self, id: &str) -> io::Result<Option<Saved>> {
        if !well_formed(id) {
            return Ok(None);
        }
        match std::fs::read(self.at(id, "about.json")) {
            Ok(b) => serde_json::from_slice::<Saved>(&b).map(|s| Some(s).filter(|s| s.id == id)).map_err(say),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Of an owner, oldest first.
    fn all(&self, owner: &str, workspace: Option<&str>) -> Vec<Saved> {
        let mut ids: Vec<String> = std::fs::read_dir(&self.dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        // Their IDs go by time.
        ids.sort();
        let read = |id: &String| self.read(id).inspect_err(|e| tracing::error!("could not read the snapshot {id}: {e}")).ok().flatten();
        ids.iter().filter_map(read).filter(|s| s.owner == owner && workspace.is_none_or(|w| w == s.workspace)).collect()
    }

    fn files(&self, id: &str) -> io::Result<Files> {
        serde_json::from_slice(&std::fs::read(self.at(id, "files.json"))?).map_err(say)
    }

    fn remove(&self, id: &str) -> io::Result<()> {
        // Without this it is none any more, whatever comes of the rest.
        std::fs::remove_file(self.at(id, "about.json"))?;
        remove_all(&self.dir.join(id))
    }

    /// Delete what a crash left of others.
    fn clean(&self) {
        for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|t| t > CUT_SHORT));
            if old && well_formed(&e.file_name().to_string_lossy()) && !e.path().join("about.json").exists() {
                let _ = remove_all(&e.path());
            }
        }
    }

    fn take(&self, rt: &Runtime, owner: &str, workspace: &Path, name: Option<String>, before: bool, closed: &Closed) -> io::Result<(Saved, Files)> {
        if self.dir.starts_with(workspace) {
            return Err(say("Stewpot's own data is in this folder, so no snapshot of it can be taken"));
        }
        let from = Root::open(workspace)?;
        let all = list(&from, &|p| closed.reading(&shown(workspace, p)))?;
        private_dir(&self.dir)?;
        self.clean();
        let id = crate::ids::new_id("snap");
        private_dir(&self.dir.join(&id))?;
        let made = (|| {
            let folder = self.at(&id, "files");
            private_dir(&folder)?;
            let to = Root::open(&folder)?;
            for d in &all.folders {
                to.make_dir(d)?;
            }
            let (mut files, lost) = copy_all(&from, &to, &all.files, &self.dir)?;
            // How the files of the project look, so that those which stay so are not read again.
            for (p, m) in &all.files {
                files.entry(p.clone()).and_modify(|k| k.sig = m.sig);
            }
            std::thread::sleep(Duration::from_millis(20));
            let marked = crate::untrusted::Files::load(&*rt.store);
            let untrusted = files.keys().filter(|p| marked.cover(&workspace.join(p))).cloned().collect();
            let bytes = files.values().map(|k| if let State::File { size, .. } = k.state { size } else { 0 }).sum();
            let mut skipped = all.skipped;
            skipped.extend(lost);
            let s = Saved { id: id.clone(), owner: owner.into(), name, workspace: workspace.display().to_string(), created_at: crate::ids::now(), before, files: files.len() as u64, bytes, skipped, untrusted };
            put(&self.at(&id, "files.json"), &serde_json::to_vec(&files)?)?;
            put(&self.at(&id, "about.json"), &serde_json::to_vec(&s)?)?;
            Ok((s, files))
        })();
        if made.is_err() {
            let _ = remove_all(&self.dir.join(&id));
        }
        made
    }

    /// What going back would change, given how the project is now.
    fn differing(&self, s: &Saved, was: &Files, now: &Files, skipped: &Skipped, closed: &Closed) -> Vec<Item> {
        let root = Path::new(&s.workspace);
        let state = |f: &Files, p: &String| f.get(p).map_or(State::Absent, |k| k.state.clone());
        let paths: BTreeSet<&String> = was.keys().chain(now.keys()).collect();
        let one = |p: &String| {
            let (mine, theirs) = (state(was, p), state(now, p));
            let conflict = if closed.writing(&shown(root, p)) || closed.reading(&shown(root, p)) {
                Some("a rule forbids to write it")
            } else if !now.contains_key(p) && !covered(p, skipped) {
                Some("nobody can look at what is there now")
            } else if !was.contains_key(p) && !covered(p, &s.skipped) {
                Some("the snapshot does not have it, though it was there")
            } else {
                None
            };
            (mine != theirs).then(|| Item { path: p.clone(), mine, theirs, conflict: conflict.map(|c| (c.into(), false)), by_setup: false })
        };
        paths.into_iter().filter_map(one).collect()
    }
}

/// The rules of the user, the administrator and the project about the files of a folder.
fn closed_in(rt: &Runtime, workspace: &Path) -> io::Result<Closed> {
    let rules = rules_for_project(rt, &workspace.display().to_string(), &[ConfigSource::User, ConfigSource::Project], &[]).map_err(say)?;
    Ok(Closed::new(&rules))
}

fn visible(rt: &Runtime, client: &ClientCtx, id: &str) -> Result<Saved, RpcError> {
    rt.saved.read(id).map_err(failed)?.filter(|s| s.owner == client.owner).ok_or_else(|| RpcError::not_found("no such snapshot"))
}

pub(crate) async fn create(rt: &Arc<Runtime>, client: &ClientCtx, p: SnapshotCreateParams) -> Result<SnapshotInfo, RpcError> {
    let name = p.name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    if name.as_ref().is_some_and(|n| n.chars().count() > MAX_NAME || n.chars().any(char::is_control)) {
        return Err(RpcError::invalid_params(format!("a name is one line of at most {MAX_NAME} characters")));
    }
    let workspace = normalize(Path::new(&p.workspace));
    if !Path::new(&p.workspace).is_absolute() || !workspace.is_dir() {
        return Err(RpcError::invalid_params(format!("{} is not a folder", p.workspace)));
    }
    let (rt, owner) = (rt.clone(), client.owner.clone());
    let done = aside(move || {
        let _one = lock(&rt.saved.one);
        let folder = workspace.display().to_string();
        if rt.saved.all(&owner, Some(&folder)).iter().filter(|s| !s.before).count() >= MAX_KEPT {
            return Err(say(format!("this folder has {MAX_KEPT} snapshots; delete some first")));
        }
        Ok(rt.saved.take(&rt, &owner, &workspace, name, false, &closed_in(&rt, &workspace)?)?.0.info())
    });
    done.await.map_err(RpcError::internal)?.map_err(failed)
}

pub(crate) async fn listed(rt: &Arc<Runtime>, client: &ClientCtx, workspace: Option<String>) -> Result<Vec<SnapshotInfo>, RpcError> {
    let of = workspace.map(|w| normalize(Path::new(&w)).display().to_string());
    let (rt, owner) = (rt.clone(), client.owner.clone());
    aside(move || rt.saved.all(&owner, of.as_deref()).iter().map(Saved::info).collect()).await.map_err(RpcError::internal)
}

pub(crate) async fn differences(rt: &Arc<Runtime>, client: &ClientCtx, id: &str, files: Vec<String>) -> Result<SnapshotDiffResult, RpcError> {
    let s = visible(rt, client, id)?;
    let rt = rt.clone();
    let done = aside(move || {
        let (root, closed) = (PathBuf::from(&s.workspace), closed_in(&rt, Path::new(&s.workspace))?);
        let (was, theirs, mine) = (rt.saved.files(&s.id)?, Root::open(&root)?, Root::open(&rt.saved.at(&s.id, "files"))?);
        let (now, skipped) = look(&theirs, &[&was], &|p| closed.reading(&shown(&root, p)))?;
        let items = Wanted { files, overwrite: vec![] }.pick(rt.saved.differing(&s, &was, &now, &skipped, &closed), &root)?;
        // What a rule closes by now is not shown out of the snapshot either.
        let (open, shut): (Vec<Item>, Vec<Item>) = items.into_iter().partition(|i| !closed.reading(&shown(&root, &i.path)));
        let mut all = changes(&open, Some((&mine, &theirs)), &rt.mask());
        all.extend(changes(&shut, None, &rt.mask()));
        all.sort_by(|a, b| a.path.cmp(&b.path));
        Ok::<_, io::Error>(SnapshotDiffResult { snapshot: s.info(), changes: all, left_out: short(left_out(&root, &skipped)) })
    });
    done.await.map_err(RpcError::internal)?.map_err(failed)
}

/// Nobody works in the folder, above it or below it.
async fn quiet(rt: &Runtime, folder: &Path) -> Result<(), RpcError> {
    let all: Vec<_> = lock(&rt.sessions).values().cloned().collect();
    for s in all.into_iter().filter(|s| s.env.workspace.starts_with(folder) || folder.starts_with(&s.env.workspace)) {
        if s.at_work().await || !lock(&s.around_tasks).is_empty() {
            return Err(RpcError::conflict(format!("session {} is working in this folder; wait for it or stop it first", s.id)));
        }
    }
    Ok(())
}

pub(crate) async fn restore(rt: &Arc<Runtime>, client: &ClientCtx, p: SnapshotRestoreParams) -> Result<SnapshotRestoreResult, RpcError> {
    let s = visible(rt, client, &p.snapshot_id)?;
    let root = PathBuf::from(&s.workspace);
    quiet(rt, &root).await?;
    let rt = rt.clone();
    let done = aside(move || {
        let _one = lock(&rt.saved.one);
        let closed = closed_in(&rt, &root)?;
        let was = rt.saved.files(&s.id)?;
        let (undo, now) = rt.saved.take(&rt, &s.owner, &root, s.name.clone(), true, &closed)?;
        let done = put_back(&rt, &s, &was, &now, &undo, &closed, p.files);
        let kept = matches!(&done, Ok((items, _)) if items.iter().any(|i| i.conflict.is_none()));
        if !kept {
            // Nothing to undo.
            rt.saved.remove(&undo.id)?;
        }
        let (items, left) = done?;
        let old: Vec<Saved> = rt.saved.all(&s.owner, Some(&s.workspace)).into_iter().filter(|o| o.before && o.id != s.id).collect();
        for o in &old[..old.len().saturating_sub(BEFORE_KEPT)] {
            rt.saved.remove(&o.id)?;
        }
        let files = items.iter().filter(|i| i.conflict.is_none()).map(|i| i.path.clone()).collect();
        Ok::<_, io::Error>(SnapshotRestoreResult { files, changes: changes(&items, None, &rt.mask()), left_out: short(left), undo: kept.then_some(undo.id) })
    });
    done.await.map_err(RpcError::internal)?.map_err(failed)
}

/// Once the first file is written, what does not work is said of its file. An error means that nothing changed.
fn put_back(rt: &Runtime, s: &Saved, was: &Files, now: &Files, undo: &Saved, closed: &Closed, files: Vec<String>) -> io::Result<(Vec<Item>, Vec<LeftOut>)> {
    let root = Path::new(&s.workspace);
    let (mine, theirs) = (Root::open(&rt.saved.at(&s.id, "files"))?, Root::open(root)?);
    let mut items = Wanted { files, overwrite: vec![] }.pick(rt.saved.differing(s, was, now, &undo.skipped, closed), root)?;
    let shared = rt.shared(root)?;
    let paths: Vec<String> = items.iter().map(|i| i.path.clone()).collect();
    let busy = || say("a session is writing these files; try again");
    let _held = shared.hold(&paths, PATIENCE)?.ok_or_else(busy)?;
    let _one_at_a_time = shared.turn_to_record().ok_or_else(busy)?;
    // What goes makes room first, such as a file where there was a folder.
    items.sort_by_key(|i| i.mine != State::Absent);
    for i in items.iter_mut().filter(|i| i.conflict.is_none()) {
        let there = state(&theirs, &i.path);
        // A folder that is empty now has no file of its own in the list.
        let same = there == i.theirs || i.theirs == State::Absent && there == State::Dir && theirs.remove_dir(&i.path).is_ok();
        let done = if same { place_file(i, &mine, &theirs) } else { Err(say("it changed a moment ago")) };
        i.conflict = done.err().map(|e| (format!("it could not be put back: {e}"), false));
    }
    items.sort_by(|a, b| a.path.cmp(&b.path));
    let marked = items.iter().filter(|i| i.conflict.is_none() && s.untrusted.contains(&i.path)).map(|i| root.join(&i.path)).collect::<Vec<_>>();
    if !marked.is_empty() {
        crate::untrusted::add_files(&*rt.store, &s.owner, root, marked);
    }
    Ok((items, left_out(root, &undo.skipped)))
}

pub(crate) async fn delete(rt: &Arc<Runtime>, client: &ClientCtx, id: &str) -> Result<(), RpcError> {
    let s = visible(rt, client, id)?;
    let rt = rt.clone();
    aside(move || {
        let _one = lock(&rt.saved.one);
        rt.saved.remove(&s.id)
    }).await.map_err(RpcError::internal)?.map_err(failed)
}
