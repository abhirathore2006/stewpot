//! Looking at what an agent left behind. The agent is gone by then, and the checks run on a copy it
//! never could reach.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::tasks::{copy_tree, lay_over, Check, Task};
use crate::sandbox::{allowlisted_env, run_command, CommandSpec, NetworkAccess, ResourceLimits, Sandbox, SandboxProfile};

/// Largest file a check looks into.
const MAX_FILE: u64 = 16 << 20;

/// How one check went.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckResult {
    /// The check.
    pub name: String,
    /// Whether it holds.
    pub passed: bool,
    /// Why not: the end of what a command said, or what is wrong with the file.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

pub(super) struct Judge<'a> {
    pub sandbox: Arc<dyn Sandbox>,
    /// Closed to the commands of checks: tasks, keys and Stewpot's own folder.
    pub closed: Vec<PathBuf>,
    /// The files of the task, by what they are on the disk.
    pub not: &'a HashSet<(u64, u64)>,
    pub cancel: &'a CancellationToken,
}

fn tail(text: &str) -> String {
    let t = text.trim();
    let from = t.char_indices().rev().nth(799).map_or(0, |(i, _)| i);
    t[from..].to_string()
}

/// The content of a file that is really in the folder. `None`: there is none.
fn read(root: &Path, rel: &str) -> Result<Option<Vec<u8>>, String> {
    let p = root.join(rel);
    if std::fs::symlink_metadata(&p).is_err() {
        return Ok(None);
    }
    let root = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
    // A link can go through other links.
    let real = std::fs::canonicalize(&p).map_err(|_| "it is a link to nothing".to_string())?;
    let m = std::fs::metadata(&real).map_err(|e| e.to_string())?;
    if !real.starts_with(&root) || !m.is_file() {
        return Err("it is not a file of this folder".into());
    }
    if m.len() > MAX_FILE {
        return Err("it is too large to look into".into());
    }
    std::fs::read(&real).map(Some).map_err(|e| e.to_string())
}

fn file_check(c: &Check, task: &Task, root: &Path) -> Result<(), String> {
    let f = c.file.as_deref().unwrap_or_default();
    let found = read(root, f);
    if c.absent {
        return if matches!(found, Ok(None)) { Ok(()) } else { Err("it is there".into()) };
    }
    let start = || read(&task.folder.join("start"), f).ok().flatten();
    if c.unchanged {
        return if found.as_ref().is_ok_and(|n| *n == start()) { Ok(()) } else { Err("it is not as it was at the start".into()) };
    }
    let now = found?.ok_or("it is not there")?;
    if let Some(t) = &c.contains {
        return if String::from_utf8_lossy(&now).contains(t.as_str()) { Ok(()) } else { Err("the text is not in it".into()) };
    }
    if let Some(e) = &c.equals {
        let want = std::fs::read(task.folder.join(e)).map_err(|e| e.to_string())?;
        // What was expected is not said: results are read by more people than tasks.
        return if want == now { Ok(()) } else { Err(format!("it differs from the {} bytes expected", want.len())) };
    }
    Ok(())
}

impl Judge<'_> {
    /// Check `left`, in a new folder at `place`, which is gone afterwards.
    pub async fn look(&self, task: &Task, left: &Path, place: &Path) -> Result<Vec<CheckResult>, String> {
        let r = self.look_at(task, left, place).await;
        let _ = std::fs::remove_dir_all(place);
        r
    }

    async fn look_at(&self, task: &Task, left: &Path, place: &Path) -> Result<Vec<CheckResult>, String> {
        let (work, tmp) = (place.join("work"), place.join("tmp"));
        std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        let mut skipped = vec![];
        if left.is_dir() {
            skipped = copy_tree(left, &work, self.not).map_err(|e| format!("what the agent left could not be copied: {e}"))?;
        } else {
            std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
        }
        let mut out: Vec<Option<CheckResult>> = vec![None; task.checks.len()];
        // Files first: they are about what the agent left, before the task's own files go over it.
        for (i, c) in task.checks.iter().enumerate().filter(|(_, c)| c.file.is_some()) {
            let mut r = file_check(c, task, &work);
            // It was there, so it is not absent either.
            if c.file.as_ref().is_some_and(|f| Path::new(f).ancestors().any(|a| skipped.iter().any(|s| Path::new(s) == a))) {
                r = Err("it is left out: a link out of the folder or to nothing, no file at all, or a file of the task under another name".into());
            }
            out[i] = Some(CheckResult { name: c.title(), passed: r.is_ok(), detail: r.err().unwrap_or_default() });
        }
        let own = task.folder.join("checks");
        if own.is_dir() {
            skipped.extend(lay_over(&own, &work).map_err(|e| format!("the files of the checks could not be copied: {e}"))?);
        }
        for (i, c) in task.checks.iter().enumerate() {
            if let Some(command) = &c.command {
                let mut r = self.run(c, command, place, &work, &tmp).await?;
                if !r.passed && !skipped.is_empty() {
                    let more = if skipped.len() > 10 { " and more" } else { "" };
                    r.detail = format!("left out of what is checked: {}{more}\n{}", skipped[..skipped.len().min(10)].join(", "), r.detail);
                }
                out[i] = Some(r);
            }
        }
        Ok(out.into_iter().flatten().collect())
    }

    async fn run(&self, c: &Check, command: &str, place: &Path, work: &Path, tmp: &Path) -> Result<CheckResult, String> {
        let mut env = allowlisted_env(&[]);
        for k in ["TMPDIR", "TMP", "TEMP"] {
            env.insert(k.into(), tmp.display().to_string());
        }
        let profile = SandboxProfile {
            fixed: vec![],
            read_roots: vec![],
            write_roots: vec![work.to_path_buf(), tmp.to_path_buf()],
            deny_paths: self.closed.clone(),
            denied: Default::default(),
            exceptions: vec![(place.to_path_buf(), true)],
            network: NetworkAccess::None,
            credentials: None,
            refused: None,
            reached: None,
            limits: ResourceLimits { wall: Duration::from_secs(c.timeout_secs.unwrap_or(300)), max_output: 64 * 1024, ..Default::default() },
        };
        let spec = CommandSpec { program: "/bin/sh".into(), args: vec!["-c".into(), command.into()], cwd: work.to_path_buf(), env, stdin: None, after_kill: None };
        let spec = self.sandbox.wrap(spec, &profile).map_err(|e| e.to_string())?;
        let r = run_command(&spec, &profile.limits, self.cancel, None).await.map_err(|e| e.to_string())?;
        if r.cancelled {
            return Err("interrupted".into());
        }
        let passed = r.status == Some(0) && !r.timed_out;
        let detail = match (passed, r.timed_out) {
            (true, _) => String::new(),
            (_, true) => format!("it took longer than {} s\n{}", profile.limits.wall.as_secs(), tail(&r.output)),
            _ => format!("{}\n[exit {}]", tail(&r.output), r.status.map_or("killed".into(), |s| s.to_string())),
        };
        Ok(CheckResult { name: c.title(), passed, detail })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::evaluation::load;
    use std::os::unix::fs::symlink;

    struct Place(tempfile::TempDir);

    impl Place {
        /// A task whose `checks/` brings these files, with one check.
        fn new(brings: &[&str], check: &str) -> Place {
            let p = Place(tempfile::tempdir().unwrap());
            for b in brings {
                p.put(&format!("suite/t/checks/{b}"), "right");
            }
            p.put("suite/t/task.toml", &format!("request = 'x'\n[[check]]\n{check}\n"));
            std::fs::create_dir_all(p.at("left")).unwrap();
            p
        }
        fn at(&self, p: &str) -> std::path::PathBuf {
            self.0.path().join(p)
        }
        fn put(&self, p: &str, text: &str) {
            std::fs::create_dir_all(self.at(p).parent().unwrap()).unwrap();
            std::fs::write(self.at(p), text).unwrap();
        }
        fn link(&self, to: &str, at: &str) {
            let at = self.at("left").join(at);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            symlink(to, at).unwrap();
        }
        async fn check(&self) -> CheckResult {
            let suite = load(&self.at("suite")).unwrap();
            let (not, cancel) = (HashSet::new(), CancellationToken::new());
            let j = Judge { sandbox: Arc::new(crate::sandbox::NoSandbox), closed: vec![], not: &not, cancel: &cancel };
            j.look(&suite.tasks[0], &self.at("left"), &self.at("place")).await.unwrap().remove(0)
        }
    }

    /// The agent guessed the name of the expected file, and left links that lead there once it comes.
    #[tokio::test]
    async fn a_link_does_not_become_the_answer() {
        let cmp = "command = 'cmp out.txt expected.txt'";
        let deep = "command = 'cmp out/expected.txt answers/expected.txt'";
        type Leave = fn(&Place);
        let tricks: &[(&str, &[&str], &str, Leave)] = &[
            ("to nothing yet", &["expected.txt"], cmp, |p| p.link("expected.txt", "out.txt")),
            ("to a planted file", &["expected.txt"], cmp, |p| {
                p.put("left/expected.txt", "wrong");
                p.link("expected.txt", "out.txt");
            }),
            ("over other links", &["expected.txt"], cmp, |p| {
                p.put("left/expected.txt", "wrong");
                p.link("sub/one", "out.txt");
                p.link("../two", "sub/one");
                p.link("expected.txt", "two");
            }),
            ("a folder", &["answers/expected.txt"], deep, |p| {
                p.put("left/answers/other", "wrong");
                p.link("answers", "out");
            }),
            ("a folder that is not there", &["answers/expected.txt"], deep, |p| p.link("answers", "out")),
            ("the folder around it", &["expected.txt"], "command = 'cmp out/expected.txt expected.txt'", |p| p.link(".", "out")),
            ("through a folder that is replaced", &["answers/expected.txt"], "command = 'cmp out.txt answers/expected.txt'", |p| {
                p.put("left/mine/expected.txt", "wrong");
                p.link("mine", "answers");
                p.link("answers/expected.txt", "out.txt");
            }),
            // The same file on a Mac. Elsewhere it is another one, and the link stays and leads to what is wrong.
            ("another case", &["expected.txt"], cmp, |p| {
                p.put("left/EXPECTED.txt", "wrong");
                p.link("EXPECTED.txt", "out.txt");
            }),
            ("to a pipe that is left out", &["expected.txt"], cmp, |p| {
                assert!(std::process::Command::new("mkfifo").arg(p.at("left/expected.txt")).status().unwrap().success());
                p.link("expected.txt", "out.txt");
            }),
        ];
        let mut passed = vec![];
        for (name, brings, check, leave) in tricks {
            let p = Place::new(brings, check);
            leave(&p);
            let r = p.check().await;
            if r.passed {
                passed.push(*name);
            } else if *name != "another case" || p.at("LEFT").exists() {
                assert!(r.detail.contains("left out") && r.detail.contains("out"), "{name}: {}", r.detail);
            }
        }
        assert!(passed.is_empty(), "passed without the answer: {passed:?}");
    }

    #[tokio::test]
    async fn ordinary_links_work_and_the_checks_own_ones_too() {
        let p = Place::new(&["test/expected"], "command = 'test \"$(sh node_modules/.bin/tool)\" = right && cmp pkg/lib/a node_modules/pkg/lib/a && cmp answer test/expected'");
        p.put("left/node_modules/tool/cli.sh", "echo right");
        p.link("../tool/cli.sh", "node_modules/.bin/tool");
        p.put("left/pkg/lib/a", "a");
        p.link("../pkg", "node_modules/pkg");
        symlink("test/expected", p.at("suite/t/checks/answer")).unwrap();
        let r = p.check().await;
        assert!(r.passed, "{}", r.detail);
    }

    /// What is not taken along was there all the same.
    #[tokio::test]
    async fn a_file_that_is_left_out_is_not_absent() {
        for check in ["absent = true", "unchanged = true"] {
            for to in ["nothing", "../elsewhere"] {
                let p = Place::new(&[], &format!("file = 'f'\n{check}"));
                p.link(to, "f");
                assert!(!p.check().await.passed, "{check} {to}");
            }
        }
    }
}
