//! How a copy started, and what differs from that. For several attempts at one task (ATM-2, ATM-4).
//!
//! The list of a copy's files has hashes and no contents. What a file held at the start is looked for
//! where it can still be: in the project, in the copies of the other attempts, and among what was kept
//! when work was brought back. A content counts only when it has the hash.

use super::*;

/// A file that changed this shortly before it was read is read again the next time.
const FRESH: i64 = 1_000_000_000;
/// Copies whose files are remembered.
const MOST_READ: usize = 60;

/// What was at a path when the copy was made, or when its setup was over.
pub(super) fn of(base: &Files, p: &str) -> State {
    base.get(p).map_or(State::Absent, |k| k.start.clone().unwrap_or_else(|| k.state.clone()))
}

/// A copy as it is now, next to how it started.
pub(crate) struct Attempt {
    pub folder: PathBuf,
    source: PathBuf,
    base: Files,
    now: Files,
    skipped: Skipped,
    closed: Closed,
    /// Commits were made in it.
    pub commits: bool,
    /// Files it changed since the start.
    pub changed: BTreeSet<String>,
}

impl Attempt {
    /// Whether a rule closes it for reading, there or in the project.
    pub fn closes(&self, p: &str) -> bool {
        [&self.folder, &self.source].into_iter().any(|f| self.closed.reading(&shown(f, p)))
    }

    pub fn started(&self, p: &str) -> State {
        of(&self.base, p)
    }

    pub fn has(&self, p: &str) -> State {
        self.now.get(p).map_or(State::Absent, |k| k.state.clone())
    }

    /// Whether anybody could look at it.
    pub fn covers(&self, p: &str) -> bool {
        self.now.contains_key(p) || covered(p, &self.skipped)
    }

    pub fn left_out(&self) -> Vec<LeftOut> {
        short(left_out(&self.folder, &self.skipped))
    }
}

/// Look at the copy of an attempt. `made`: when that was made; one with another time was made anew since.
pub(crate) fn look_at(rt: &Runtime, id: &str, made: &str) -> io::Result<Attempt> {
    let r = rt.copies.record(id)?.filter(|r| r.ready && !r.discarded).ok_or_else(|| say("its copy of the project is gone: it was thrown away, or had no work in it for a week"))?;
    if r.created_at != made {
        return Err(say("its copy was made anew later, so it is not known what this attempt changed since the start"));
    }
    let (source, folder) = (r.source().to_path_buf(), PathBuf::from(&r.place.path));
    let closed = Closed::new(&rules_of(rt, &r)?);
    let base = rt.copies.base(id)?;
    let before = crate::shared::now_ns();
    let mine = Root::open(&folder).map_err(|e| say(format!("its folder is gone: {e}")))?;
    let (now, skipped) = {
        // Somebody may look every few seconds, and a large file takes longer than that to read. Whoever comes
        // meanwhile waits, and finds what the first one read.
        let read = rt.copies.read_before(id);
        let mut read = crate::session::lock(&read);
        let (now, skipped) = look(&mine, &[&base, &read], &|p| closed.reading(&shown(&folder, p)) || closed.reading(&shown(&source, p)))?;
        *read = now.iter().filter(|(p, k)| matches!(k.state, State::File { .. }) && k.sig.1.max(k.sig.2) < before - FRESH && base.get(*p).is_none_or(|b| b.sig != k.sig)).map(|(p, k)| (p.clone(), k.clone())).collect();
        (now, skipped)
    };
    let commits = !git::commits(&mine).is_subset(&r.commits);
    let mut out = Attempt { folder, source, base, now, skipped, closed, commits, changed: BTreeSet::new() };
    out.changed = out.base.keys().chain(out.now.keys()).filter(|p| out.covers(p) && out.started(p) != out.has(p)).cloned().collect();
    if let Setup::Running { others, commits, .. } = &r.setup {
        // What it makes is not the attempt's. After a crash nobody can tell, so all of it shows.
        if rt.copies.hold_setup(id)?.is_none() {
            out.changed.retain(|p| others.contains_key(p));
            out.commits = !commits.is_empty();
        }
    }
    Ok(out)
}

/// Give copies that were just made, and in which nobody has worked, the same files: those of the first.
/// They are made one after the other, and the project can change in between. Returns when each was made.
pub(crate) async fn same(rt: &Arc<Runtime>, ids: Vec<String>) -> Result<Vec<String>, String> {
    let rt = rt.clone();
    aside(move || {
        let all = ids.iter().map(|id| rt.copies.record(id)?.ok_or_else(|| say("nothing is known about the copy any more"))).collect::<io::Result<Vec<_>>>()?;
        for r in all.iter().skip(1) {
            rt.copies.follow(&all[0], r)?;
        }
        Ok::<_, io::Error>(all.into_iter().map(|r| r.created_at).collect())
    })
    .await?
    .map_err(|e| format!("the copies could not be given the same files: {e}"))
}

/// Folders that may still have the content a file had when a copy was made.
#[derive(Default)]
pub(crate) struct Places {
    /// The project and the copies.
    pub folders: BTreeSet<PathBuf>,
    /// What was kept when work was brought back: a folder for each file.
    pub kept: BTreeSet<PathBuf>,
}

impl Places {
    pub fn add(&mut self, rt: &Runtime, copy: &InCopy) {
        self.folders.extend(copy.of.first().into_iter().chain([&copy.path]).map(PathBuf::from));
        self.kept.extend(std::fs::read_dir(rt.copies.file(&copy.id, "replaced")).into_iter().flatten().flatten().map(|e| e.path()));
    }
}

impl Copies {
    /// Files of a copy that were read since it was made, and that have not changed for a while.
    fn read_before(&self, id: &str) -> Arc<Mutex<Files>> {
        let mut all = crate::session::lock(&self.read);
        if all.len() >= MOST_READ && !all.contains_key(id) {
            all.clear();
        }
        all.entry(id.into()).or_default().clone()
    }

    fn follow(&self, first: &Record, r: &Record) -> io::Result<()> {
        let (want, mut base) = (self.base(&first.place.id)?, self.base(&r.place.id)?);
        let differs = |p: &&String| want.get(*p).map(|k| &k.state) != base.get(*p).map(|k| &k.state);
        let paths: BTreeSet<String> = want.keys().chain(base.keys()).filter(differs).cloned().collect();
        if paths.is_empty() {
            return Ok(());
        }
        let (from, to) = (Root::open(Path::new(&first.place.path))?, Root::open(Path::new(&r.place.path))?);
        // What goes makes room first, such as a file where there is a folder now.
        for p in paths.iter().filter(|p| !want.contains_key(*p)) {
            to.remove(p)?;
            base.remove(p);
            let mut up = p.as_str();
            while let Some((d, _)) = up.rsplit_once('/') {
                if from.meta(d).ok().flatten().is_some_and(|m| m.kind == Kind::Dir) || to.remove_dir(d).is_err() {
                    break;
                }
                up = d;
            }
        }
        for p in &paths {
            let Some(k) = want.get(p) else { continue };
            make_parents(&to, p)?;
            match &k.state {
                State::File { hash, .. } => _ = to.copy_from(p, &from, p, Some(hash))?,
                State::Link { to: target } => to.put_link(p, target)?,
                _ => continue,
            }
            let sig = to.meta(p)?.ok_or_else(|| say("it is gone"))?.sig;
            base.insert(p.clone(), Known { sig, ..k.clone() });
        }
        // As when a copy is made.
        std::thread::sleep(Duration::from_millis(20));
        self.save_base(&r.place.id, &base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The project changed between two copies: a file, a new one, one that went, and a folder that became a file.
    #[test]
    fn copies_made_one_after_the_other_get_the_same_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join("d/e")).unwrap();
        std::fs::create_dir_all(ws.join("later")).unwrap();
        for (f, t) in [("a", "1"), ("gone", "1"), ("d/e/f", "1"), ("same", "1")] {
            std::fs::write(ws.join(f), t).unwrap();
        }
        let cfg = crate::EngineConfig { data_dir: root.join("data"), copies_dir: root.join("copies"), ..crate::EngineConfig::from_home() };
        let c = Copies::new(&cfg);
        let make = || {
            let r: Record = serde_json::from_value(json!({
                "place": c.place(&ws, None), "owner": "o", "session": "s", "project": ws, "created_at": "t", "ready": false, "config_sources": [], "deny": [],
            }))
            .unwrap();
            c.enter(r, &[]).unwrap().place.id
        };
        let one = make();
        std::fs::write(ws.join("a"), "2").unwrap();
        std::fs::remove_file(ws.join("gone")).unwrap();
        std::fs::remove_dir_all(ws.join("d/e")).unwrap();
        std::fs::write(ws.join("d/e"), "a file now").unwrap();
        std::fs::write(ws.join("later/new"), "2").unwrap();
        let two = make();
        let (a, b) = (c.record(&one).unwrap().unwrap(), c.record(&two).unwrap().unwrap());
        c.follow(&a, &b).unwrap();
        let has = |r: &Record, f: &str| std::fs::read_to_string(Path::new(&r.place.path).join(f)).ok();
        for f in ["a", "gone", "d/e/f", "same"] {
            assert_eq!(has(&b, f).as_deref(), Some("1"), "{f}");
        }
        assert_eq!(has(&b, "later/new"), None);
        // And nothing of it counts as work.
        let base = c.base(&two).unwrap();
        let (now, _) = look(&Root::open(Path::new(&b.place.path)).unwrap(), &[&base], &|_| false).unwrap();
        assert!(now.iter().all(|(p, k)| base[p].state == k.state) && now.len() == base.len(), "{now:?}");
    }
}
