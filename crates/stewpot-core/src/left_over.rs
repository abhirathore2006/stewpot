//! Ends programs that a killed Stewpot left running (STB-11). While one runs there is a note of it: a file named after
//! its process and when that started, in a folder named the same way after the Stewpot that started it. The next start
//! ends what belongs to a Stewpot that is gone. A number that another program has by now started at another time.
//! What a program left behind that ended before Stewpot did is not found: only the first of a group has a note.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static NOTES: OnceLock<Option<PathBuf>> = OnceLock::new();

/// A process and when it started, in a form that no two have.
fn known_as(pid: u32) -> Option<String> {
    (pid > 1).then(|| started(pid)).flatten().map(|at| format!("{pid}.{at}"))
}

#[cfg(target_os = "macos")]
fn started(pid: u32) -> Option<String> {
    const LEN: i32 = size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: plain numbers, for which zero is valid; the size given is that of the struct.
    let (i, got) = unsafe {
        let mut i: libc::proc_bsdinfo = std::mem::zeroed();
        let got = libc::proc_pidinfo(i32::try_from(pid).ok()?, libc::PROC_PIDTBSDINFO, 0, (&raw mut i).cast(), LEN);
        (i, got)
    };
    (got == LEN).then(|| format!("{}-{}", i.pbi_start_tvsec, i.pbi_start_tvusec))
}

#[cfg(target_os = "linux")]
fn started(pid: u32) -> Option<String> {
    // Counted from when the computer was started, so that has to be the same.
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let f: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    (f.first() != Some(&"Z")).then(|| Some(format!("{}-{}", f.get(19)?, boot.trim()))).flatten()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn started(_: u32) -> Option<String> {
    None
}

/// Goes when the program is over, and the note with it.
pub struct Note(Option<PathBuf>);

impl Drop for Note {
    fn drop(&mut self) {
        if let Some(f) = &self.0 {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// Note a program that was just started and leads its own process group.
pub fn note(pid: Option<u32>) -> Note {
    let at = NOTES.get().and_then(Option::as_ref).zip(pid.and_then(known_as)).map(|(dir, name)| dir.join(name));
    // Without a note it runs as well.
    Note(at.filter(|f| f.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && std::fs::write(f, "").is_ok()))
}

/// End what was left over, and keep notes in `data_dir` from now on.
pub(crate) fn start(data_dir: &Path) {
    let all = data_dir.join("running");
    sweep(&all);
    // For the whole process: it has one data folder, except in tests.
    NOTES.get_or_init(|| known_as(std::process::id()).map(|me| all.join(me)));
}

fn sweep(all: &Path) {
    let names = |at: &Path| std::fs::read_dir(at).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).collect::<Vec<_>>();
    let runs = |name: &str| name.split_once('.').and_then(|(pid, _)| pid.parse().ok()).filter(|pid| known_as(*pid).as_deref() == Some(name));
    for owner in names(all).into_iter().filter(|o| runs(o).is_none()) {
        let at = all.join(&owner);
        for pid in names(&at).iter().filter_map(|n| runs(n)) {
            tracing::warn!("ended process {pid}, which a Stewpot that was killed had left running");
            crate::limits::end_all(pid);
        }
        let _ = std::fs::remove_dir_all(at);
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;

    #[test]
    fn only_programs_of_a_stewpot_that_is_gone_are_ended() {
        let dir = tempfile::tempdir().unwrap();
        let all = dir.path().join("running");
        let start = || std::process::Command::new("sleep").arg("60").process_group(0).spawn().unwrap();
        let (mut left, mut reused, mut others) = (start(), start(), start());
        let me = known_as(std::process::id()).unwrap();
        for (owner, name) in [("999999.1", known_as(left.id()).unwrap()), ("999999.1", format!("{}.1", reused.id())), ("999999.1", "1.1".into()), (&*me, known_as(others.id()).unwrap())] {
            std::fs::create_dir_all(all.join(owner)).unwrap();
            std::fs::write(all.join(owner).join(name), "").unwrap();
        }
        sweep(&all);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(left.try_wait().unwrap().is_some() && reused.try_wait().unwrap().is_none() && others.try_wait().unwrap().is_none());
        assert_eq!(std::fs::read_dir(&all).unwrap().count(), 1);
        for c in [&mut reused, &mut others] {
            c.kill().unwrap();
            c.wait().unwrap();
        }
    }
}
