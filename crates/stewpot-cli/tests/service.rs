//! `stewpot service install` and its relatives, with a stand-in for launchctl or systemctl that
//! really starts what the file says. Nothing here reaches the system's own: the stand-in comes
//! first on the PATH, and the home folder is a temporary one. `scripts/service-test.sh` does the
//! same with the real ones, on a machine that is thrown away.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

/// Starts the program of the file with its options, and answers questions about it.
#[cfg(target_os = "macos")]
const FAKE: &str = r#"#!/bin/sh
echo "$@" >> "$HOME/calls"
running() { [ -f "$HOME/pid" ] && /bin/kill -0 "$(/bin/cat "$HOME/pid")" 2>/dev/null; }
case "$1" in
print)
  [ -f "$HOME/pid" ] || { echo "Could not find service" >&2; exit 113; }
  if running; then echo "	pid = $(/bin/cat "$HOME/pid")"; echo "	last exit code = (never exited)"; else echo "	last exit code = 1"; fi ;;
bootout) /bin/kill "$(/bin/cat "$HOME/pid")"; while running; do /bin/sleep 0.1; done; /bin/rm "$HOME/pid" ;;
bootstrap)
  set --
  while a=$(/usr/libexec/PlistBuddy -c "Print :ProgramArguments:$#" "$HOME/Library/LaunchAgents/io.github.abhirathore2006.stewpot.plist" 2>/dev/null); do set -- "$@" "$a"; done
  "$@" >/dev/null 2>&1 </dev/null &
  echo $! > "$HOME/pid" ;;
esac
"#;
#[cfg(target_os = "linux")]
const FAKE: &str = r#"#!/bin/sh
echo "$@" >> "$HOME/calls"
running() { [ -f "$HOME/pid" ] && kill -0 "$(cat "$HOME/pid")" 2>/dev/null; }
stop() { running && kill "$(cat "$HOME/pid")"; while running; do sleep 0.1; done; rm -f "$HOME/pid"; }
case "$2" in
show)
  echo LoadState=loaded
  if running; then echo ActiveState=active; echo "MainPID=$(cat "$HOME/pid")"; echo Result=success
  elif [ -f "$HOME/pid" ]; then echo ActiveState=activating; echo MainPID=0; echo Result=exit-code; echo ExecMainStatus=1
  else echo ActiveState=inactive; echo MainPID=0; echo Result=success; fi ;;
stop) stop ;;
restart)
  stop
  eval "set -- $(sed -n 's/^ExecStart=//p' "$HOME/.config/systemd/user/stewpot.service" | sed 's/%%/%/g; s/\$\$/\\$/g')"
  "$@" >/dev/null 2>&1 </dev/null &
  echo $! > "$HOME/pid" ;;
esac
"#;

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Home {
        let h = Home { dir: tempfile::tempdir().unwrap() };
        std::fs::create_dir(h.path("bin")).unwrap();
        for name in ["launchctl", "systemctl"] {
            std::fs::write(h.path("bin").join(name), FAKE).unwrap();
            std::fs::set_permissions(h.path("bin").join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        place(&h.path("bin/stewpot"));
        std::fs::write(h.path("script.json"), r#"{"steps": []}"#).unwrap();
        h
    }

    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    fn file(&self) -> PathBuf {
        self.path(if cfg!(target_os = "macos") { "Library/LaunchAgents/io.github.abhirathore2006.stewpot.plist" } else { ".config/systemd/user/stewpot.service" })
    }

    fn cmd(&self, args: &[&str]) -> Command {
        // On macOS the PATH has nothing but the stand-in: the real one could never be found.
        let path = if cfg!(target_os = "macos") { self.path("bin").display().to_string() } else { format!("{}:/usr/bin:/bin", self.path("bin").display()) };
        let mut c = Command::new(self.path("bin/stewpot"));
        c.env_clear().env("HOME", self.dir.path()).env("USER", "tester").env("PATH", path).env("STEWPOT_REQUIRE_SANDBOX", "0");
        c.args(["service"]).args(args).current_dir(self.dir.path()).stdin(Stdio::null());
        c
    }

    fn run(&self, args: &[&str]) -> (bool, String) {
        said(self.cmd(args).output().unwrap())
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.path("calls")).unwrap_or_default()
    }

    fn text(&self) -> String {
        std::fs::read_to_string(self.file()).unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        if let Ok(pid) = std::fs::read_to_string(self.path("pid")) {
            let _ = Command::new("/bin/kill").args(["-9", pid.trim()]).stderr(Stdio::null()).status();
        }
    }
}

/// Put the program at `to`, and wait until it can be started. A program that another test starts during
/// the copy holds the file open for a moment, and Linux starts no file that is open for writing.
fn place(to: &std::path::Path) {
    std::fs::copy(env!("CARGO_BIN_EXE_stewpot"), to).unwrap();
    for _ in 0..500 {
        match Command::new(to).arg("--version").output() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => std::thread::sleep(std::time::Duration::from_millis(10)),
            r => return assert!(r.unwrap().status.success()),
        }
    }
    panic!("{} stays busy", to.display());
}

fn said(o: Output) -> (bool, String) {
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

#[test]
fn install_status_update_restart_and_uninstall() {
    let h = Home::new();
    std::fs::create_dir(h.path("odd $x 100% \"q\"")).unwrap();
    let options = ["--fake-model", "script.json", "--web", "127.0.0.1:0", "--workspace", "odd $x 100% \"q\"", "--ag-ui", "--adapter-bind", "127.0.0.1:0"];
    let (ok, out) = h.run(&[&["install", "--yes"][..], &options].concat());
    assert!(ok, "{out}");
    assert!(out.contains("The service runs") && out.contains("http://127.0.0.1:"), "{out}");
    assert_eq!(std::fs::metadata(h.file()).unwrap().permissions().mode() & 0o777, 0o600);

    let (ok, out) = h.run(&["status"]);
    assert!(ok, "{out}");
    // The relative paths are whole now, whatever folder the service starts in.
    assert!(out.contains("options    --web=127.0.0.1:0") && out.contains("/script.json") && out.contains("--ag-ui") && out.contains("/odd $x 100% \"q\"'"), "{out}");
    assert!(!out.contains("updated"), "{out}");
    let log = std::fs::read_to_string(h.path(".stewpot/service.log")).unwrap();
    assert!(log.contains("starts at") && log.contains("web app on"), "{log}");
    assert_eq!(std::fs::metadata(h.path(".stewpot/service.log")).unwrap().permissions().mode() & 0o777, 0o600);

    // Another build at the same place, as after an update.
    place(&h.path("bin/new"));
    std::fs::rename(h.path("bin/new"), h.path("bin/stewpot")).unwrap();
    let (ok, out) = h.run(&["status"]);
    assert!(ok && out.contains("was updated") && out.contains("stewpot service restart"), "{out}");
    let before = std::fs::read_to_string(h.path("pid")).unwrap();
    let (ok, out) = h.run(&["restart"]);
    assert!(ok, "{out}");
    assert_ne!(std::fs::read_to_string(h.path("pid")).unwrap(), before);
    assert!(!h.run(&["status"]).1.contains("was updated"));

    // Without options it keeps those from before; with some it takes only those.
    let (ok, out) = h.run(&["install", "--yes"]);
    assert!(ok && out.contains("as before") && h.text().contains("--ag-ui"), "{out}");
    let (ok, out) = h.run(&["install", "--yes", "--fake-model=script.json"]);
    assert!(ok && !h.text().contains("--ag-ui"), "{out}");

    // Moved away: nothing could start it again.
    std::fs::rename(h.path("bin/stewpot"), h.path("moved")).unwrap();
    let mut c = Command::new(h.path("moved"));
    let like = h.cmd(&[]);
    c.env_clear().envs(like.get_envs().filter_map(|(k, v)| Some((k, v?)))).args(["service", "status"]);
    let (ok, out) = said(c.output().unwrap());
    assert!(!ok && out.contains("is not there any more") && out.contains("keeps the options"), "{out}");
    std::fs::rename(h.path("moved"), h.path("bin/stewpot")).unwrap();

    let (ok, out) = h.run(&["uninstall"]);
    assert!(ok && !h.file().exists() && !h.path("pid").exists(), "{out}");
    assert!(h.path(".stewpot/service.log").exists() && h.path(".stewpot/auth").exists());
    assert_eq!(std::fs::read_dir(h.file().parent().unwrap()).unwrap().count(), 0, "nothing is left behind");
    let (ok, out) = h.run(&["status"]);
    assert!(!ok && out.contains("not installed"), "{out}");
    assert!(h.run(&["uninstall"]).0, "once more does no harm");
}

#[test]
fn nothing_is_written_without_a_yes_or_with_a_secret() {
    let h = Home::new();
    let (ok, out) = said(h.cmd(&["install", "--web=127.0.0.1:0"]).env("ANTHROPIC_API_KEY", "made-up-value").output().unwrap());
    assert!(!ok && out.contains("--yes") && out.contains("--web=127.0.0.1:0"), "{out}");
    assert!(out.contains("Not passed on") && out.contains("ANTHROPIC_API_KEY") && !out.contains("made-up-value"), "{out}");
    assert!(h.run(&["install", "--dry-run"]).0);
    let (ok, out) = h.run(&["install", "--yes", "--web=127.0.0.1:0", "--web-url=https://me:made-up@pot.example.com"]);
    assert!(!ok && out.contains("password") && !out.contains("made-up"), "{out}");
    // Options that `stewpot service` itself would refuse.
    assert!(!h.run(&["install", "--yes", "--web-url=https://pot.example.com"]).0);
    assert!(!h.run(&["--web=127.0.0.1:0", "install", "--yes"]).0);
    assert!(!h.file().exists());
    assert!(!h.calls().contains("boot") && !h.calls().contains("restart"), "{}", h.calls());

    // What the environment says about folders is kept as an option.
    let (ok, out) = said(h.cmd(&["install", "--dry-run"]).env("STEWPOT_DATA_DIR", "elsewhere").output().unwrap());
    assert!(ok && out.contains("/elsewhere") && out.contains("--data-dir="), "{out}");
}

#[test]
fn files_of_others_and_changed_ones_are_left_alone() {
    let h = Home::new();
    std::fs::create_dir_all(h.file().parent().unwrap()).unwrap();
    std::fs::write(h.file(), "somebody else's\n").unwrap();
    for args in [&["install", "--yes", "--discard-changes"][..], &["uninstall", "--discard-changes"], &["restart"], &["status"]] {
        let (ok, out) = h.run(args);
        assert!(!ok && (out.contains("was not made by Stewpot") || out.contains("did not make it")), "{args:?}: {out}");
        assert_eq!(h.text(), "somebody else's\n");
    }
    // Not even through a link to a file that would pass for ours.
    std::fs::remove_file(h.file()).unwrap();
    assert!(h.run(&["install", "--yes", "--fake-model=script.json"]).0);
    std::fs::rename(h.file(), h.path("real")).unwrap();
    std::os::unix::fs::symlink(h.path("real"), h.file()).unwrap();
    assert!(!h.run(&["uninstall", "--discard-changes"]).0 && h.path("real").exists());
    std::fs::remove_file(h.file()).unwrap();
    std::fs::rename(h.path("real"), h.file()).unwrap();

    let mine = format!("{}\n", h.text());
    std::fs::write(h.file(), &mine).unwrap();
    for args in [&["install", "--yes"][..], &["uninstall"]] {
        let (ok, out) = h.run(args);
        assert!(!ok && out.contains("changed by hand"), "{args:?}: {out}");
        assert_eq!(h.text(), mine);
    }
    assert!(h.run(&["uninstall", "--discard-changes"]).0 && !h.file().exists());
}

#[test]
fn a_service_that_cannot_start_says_why() {
    let h = Home::new();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (ok, out) = h.run(&["install", "--yes", "--fake-model=script.json", &format!("--web={}", taken.local_addr().unwrap())]);
    assert!(!ok && out.contains("did not start") && out.to_lowercase().contains("in use"), "{out}");
    let (ok, out) = h.run(&["status"]);
    assert!(!ok && out.contains("does not run"), "{out}");
}

#[test]
fn the_log_stays_small_and_hears_of_options_that_are_gone() {
    let h = Home::new();
    std::fs::create_dir(h.path(".stewpot")).unwrap();
    let log = h.path(".stewpot/service.log");
    std::fs::write(&log, vec![b'x'; (5 << 20) + 1]).unwrap();
    let o = h.cmd(&["--an-option-from-before", &format!("--log-file={}", log.display())]).output().unwrap();
    assert!(!o.status.success() && o.stderr.is_empty());
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.contains("--an-option-from-before") && text.len() < 2000, "{}", text.len());
    assert_eq!(std::fs::metadata(h.path(".stewpot/service.old.log")).unwrap().len(), (5 << 20) + 1);
}
