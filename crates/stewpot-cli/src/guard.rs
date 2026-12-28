//! Ends a recorder when Stewpot cannot (DIC-6). Killed, or with its window closed, Stewpot runs nothing any more,
//! and the recorder would go on listening. So a second, small process starts the recorder and waits at a pipe that
//! only Stewpot holds: the system closes it however Stewpot ends.
//!
//! What Stewpot says there: `s` stops, `x` throws away. Nothing and the end mean that it is gone.

use std::ffi::OsString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The first argument that starts it. Then follow the most seconds, the folder of the recording or nothing, the
/// recorder and its arguments.
pub const NAME: &str = "recorder-guard";
pub const STOP: u8 = b's';
pub const DROP: u8 = b'x';
/// How long a recorder may take to end, and to finish its file.
pub const PATIENCE: Duration = Duration::from_secs(2);

static ASKED: AtomicBool = AtomicBool::new(false);

extern "C" fn asked(_: libc::c_int) {
    ASKED.store(true, Ordering::SeqCst);
}

/// Be the guard, if this process was started as one.
pub fn main() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    (args.next()? == NAME).then(|| run(args.collect()).unwrap_or(2))
}

#[derive(Clone, Copy, PartialEq)]
enum Line {
    /// Still held, and nothing was said.
    Quiet,
    Stop,
    Drop,
    /// Stewpot is gone.
    Gone,
}

/// Look at the pipe from Stewpot, for `wait` at most.
fn listen(wait: Duration) -> Line {
    let mut p = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd.
    if unsafe { libc::poll(&raw mut p, 1, wait.as_millis() as libc::c_int) } <= 0 {
        return Line::Quiet;
    }
    // Byte by byte, since a second word can follow.
    let mut b = [0u8];
    // SAFETY: a buffer of the length given.
    match unsafe { libc::read(0, b.as_mut_ptr().cast(), 1) } {
        1 if b[0] == STOP => Line::Stop,
        1 => Line::Drop,
        _ => Line::Gone,
    }
}

/// The recorder and all that it started.
struct Group {
    child: std::process::Child,
    /// Each of them holds the other end, so it closes with the last.
    held: OwnedFd,
}

impl Group {
    /// The first one is only collected at the very end. Until then its number is not given to anybody else, so a
    /// signal to the group reaches nobody else.
    fn signal(&self, s: libc::c_int) {
        // SAFETY: no memory is involved, and the group is ours, as above.
        unsafe { libc::kill(-(self.child.id() as libc::pid_t), s) };
    }

    fn over(&self) -> bool {
        // SAFETY: an all-zero siginfo is valid, and the pointers are to values that live here.
        let ended = unsafe {
            let mut i: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(libc::P_PID, self.child.id(), &raw mut i, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) == 0 && i.si_signo == libc::SIGCHLD
        };
        let mut p = libc::pollfd { fd: self.held.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        ended && unsafe { libc::poll(&raw mut p, 1, 0) } > 0
    }

    fn end(mut self, mut line: Line) -> Line {
        if line != Line::Drop {
            self.signal(libc::SIGINT);
            let until = Instant::now() + PATIENCE;
            while !self.over() && line != Line::Drop && Instant::now() < until {
                if line == Line::Gone {
                    std::thread::sleep(Duration::from_millis(20));
                } else if let l @ (Line::Drop | Line::Gone) = listen(Duration::from_millis(20)) {
                    line = l;
                }
            }
        }
        self.signal(libc::SIGKILL);
        let _ = self.child.wait();
        line
    }
}

fn run(args: Vec<OsString>) -> Option<i32> {
    let mut args = args.into_iter();
    let most = Duration::from_secs(args.next()?.to_str()?.parse().ok()?);
    let folder = args.next().filter(|f| !f.is_empty()).map(PathBuf::from);
    let program = args.next()?;
    for s in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
        // Not ignored: the recorder would inherit that.
        // SAFETY: the handler only stores a flag.
        unsafe { libc::signal(s, asked as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
    let mut line = match start(&program, args.collect()) {
        Ok(group) => {
            let until = Instant::now() + most;
            let mut line = Line::Quiet;
            while line == Line::Quiet && !group.over() && !ASKED.load(Ordering::SeqCst) && Instant::now() < until {
                line = listen(Duration::from_millis(50));
            }
            group.end(line)
        }
        Err(e) => {
            let name = std::path::Path::new(&program).file_stem().unwrap_or_default().to_string_lossy().into_owned();
            eprintln!("{name} {NOT_STARTED}: {e}");
            Line::Quiet
        }
    };
    // Stewpot takes the end of the sound for the end of all of them, and only then reads the file.
    if let Ok(nowhere) = std::fs::File::options().write(true).open("/dev/null") {
        // SAFETY: valid descriptors, and nothing here writes to these two any more.
        unsafe {
            libc::dup2(nowhere.as_raw_fd(), 1);
            libc::dup2(nowhere.as_raw_fd(), 2);
        }
    }
    while matches!(line, Line::Quiet | Line::Stop) {
        line = match listen(Duration::from_secs(60)) {
            Line::Stop => Line::Quiet,
            l => l,
        };
    }
    if let Some(f) = folder {
        let _ = std::fs::remove_dir_all(&f);
        let _ = std::fs::remove_file(f.with_extension("lock"));
    }
    Some(0)
}

/// Tests of this program have no `stewpot` to start as the guard, only themselves. So this comes before the tests.
#[cfg(test)]
#[used]
#[cfg_attr(target_os = "macos", link_section = "__DATA,__mod_init_func")]
#[cfg_attr(not(target_os = "macos"), link_section = ".init_array")]
static FIRST: extern "C" fn() = {
    extern "C" fn first() {
        if let Some(code) = main() {
            std::process::exit(code);
        }
    }
    first
};

pub const NOT_STARTED: &str = "could not be started";

fn start(program: &OsString, args: Vec<OsString>) -> std::io::Result<Group> {
    let mut ends = [0; 2];
    // SAFETY: room for two descriptors, which are owned right after.
    let (held, theirs) = unsafe {
        if libc::pipe(ends.as_mut_ptr()) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1]))
    };
    // SAFETY: a valid descriptor. The recorder gets the other end only.
    unsafe { libc::fcntl(held.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    let mut c = Command::new(program);
    c.args(args).stdin(Stdio::null()).process_group(0);
    #[cfg(target_os = "linux")]
    // SAFETY: one system call that needs no memory and is safe after a fork.
    unsafe {
        // For one that kills the guard as well.
        c.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    let child = c.spawn()?;
    drop(theirs);
    Ok(Group { child, held })
}
