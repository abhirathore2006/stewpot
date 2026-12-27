//! The way from an external agent's sandbox to the tools of its session (ADP-16).
//!
//! It is two named pipes in a folder that only this session's sandbox has open. They need no network and
//! no socket, which the sandbox has none of, and nobody has to know a secret. Stewpot makes them before the
//! program starts. When somebody came and said something, the names are gone, and nobody else can come in
//! until that one went: some agents end such a server and start it again.
//!
//! Whoever comes is the external agent or something it started. Both count as the agent: a call is worth
//! no more than a word of the agent itself.

use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use rustix::fs::{mkfifoat, openat, unlinkat, AtFlags, Mode, OFlags, CWD};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::net::unix::pipe::{Receiver, Sender};
use tokio::time::Interval;

/// What the agent starts as an MCP server, with the folder as its argument: the two pipes on standard
/// input and output. When one side ends, so does the other. It waits a little for a server before it to go.
pub const SCRIPT: &str = r#"PATH="$PATH:/usr/bin:/bin"; for i in 1 2 3; do [ -p "$1/out" ] && break; sleep 1; done
exec 3<"$1/out" 4>"$1/in" || exit 1; cat <&3 4>&- & exec cat >&4 3<&-"#;

/// The names of the pipes, as the other side sees them.
const IN: &str = "in";
const OUT: &str = "out";

/// Stewpot's side.
pub struct Door {
    /// Held open, since the program can put something else in the place of the folder, too.
    dir: OwnedFd,
    ready: Option<Pipes>,
}

/// Until somebody came, each pipe needs its other end, or it would count as closed.
struct Pipes {
    from: Receiver,
    to: Sender,
    _ends: (Sender, Receiver),
}

impl Door {
    /// Make the folder anew, and the pipes in it. No program uses it now, but an earlier one could have put
    /// a link in its place: that is removed, and never followed.
    pub fn open(dir: &Path) -> io::Result<Door> {
        use std::os::unix::fs::DirBuilderExt;
        match dir.symlink_metadata() {
            // This does not follow links either, also when one comes in between.
            Ok(m) if m.is_dir() => std::fs::remove_dir_all(dir)?,
            Ok(_) => std::fs::remove_file(dir)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        std::fs::DirBuilder::new().mode(0o700).create(dir)?;
        let dir = openat(CWD, dir, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?;
        let ready = Some(Pipes::make(&dir)?);
        Ok(Door { dir, ready })
    }

    /// Wait until somebody came and said something. After that nobody else can, until this is called again.
    pub async fn wait(&mut self) -> io::Result<(Heard, Sender)> {
        let p = match self.ready.take() {
            Some(p) => p,
            None => Pipes::make(&self.dir)?,
        };
        p.from.readable().await?;
        remove(&self.dir);
        let mut look = tokio::time::interval(Duration::from_millis(500));
        look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Ok((Heard { from: p.from, look }, p.to))
    }
}

/// What whoever came says. macOS does not wake a reader when the last writer of a named pipe goes, so this
/// looks for itself now and then.
pub struct Heard {
    from: Receiver,
    look: Interval,
}

impl AsyncRead for Heard {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if let Poll::Ready(r) = Pin::new(&mut self.from).poll_read(cx, buf) {
            return Poll::Ready(r);
        }
        while self.look.poll_tick(cx).is_ready() {
            match rustix::io::read(&self.from, buf.initialize_unfilled()) {
                Ok(n) => {
                    buf.advance(n);
                    return Poll::Ready(Ok(()));
                }
                Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
                Err(e) => return Poll::Ready(Err(e.into())),
            }
        }
        Poll::Pending
    }
}

fn remove(dir: &OwnedFd) {
    for n in [IN, OUT] {
        let _ = unlinkat(dir, n, AtFlags::empty());
    }
}

/// Open one end of a pipe, and not what a link in its place leads to.
fn end(dir: &OwnedFd, name: &str, how: OFlags) -> io::Result<std::fs::File> {
    Ok(openat(dir, name, how | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?.into())
}

impl Pipes {
    /// The program may run already and put links there, which are never followed.
    fn make(dir: &OwnedFd) -> io::Result<Pipes> {
        remove(dir);
        for n in [IN, OUT] {
            mkfifoat(dir, n, Mode::RUSR | Mode::WUSR)?;
        }
        let end = |n: &str, how: OFlags| end(dir, n, how);
        let (from, back) = (Receiver::from_file(end(IN, OFlags::RDONLY)?)?, Receiver::from_file(end(OUT, OFlags::RDONLY)?)?);
        let (hold, to) = (Sender::from_file(end(IN, OFlags::WRONLY)?)?, Sender::from_file(end(OUT, OFlags::WRONLY)?)?);
        Ok(Pipes { from, to, _ends: (hold, back) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn come(dir: &Path) -> Child {
        Command::new("/bin/sh").args(["-c", SCRIPT, "stewpot"]).arg(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap()
    }

    #[tokio::test]
    async fn one_at_a_time_comes_in_and_both_sides_end_together() {
        use std::io::{Read, Write};
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join(OUT), "left by an earlier one").unwrap();
        let mut door = Door::open(t.path()).unwrap();
        for _ in 0..2 {
            let mut c = come(t.path());
            c.stdin.as_mut().unwrap().write_all(b"hello").unwrap();
            let (mut from, mut to) = door.wait().await.unwrap();
            assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 0, "the names are gone");
            let mut b = [0; 5];
            from.read_exact(&mut b).await.unwrap();
            assert_eq!(&b, b"hello");
            // Somebody else finds nothing.
            let mut other = come(t.path());
            assert!(!tokio::task::spawn_blocking(move || other.wait()).await.unwrap().unwrap().success());
            to.write_all(b"back").await.unwrap();
            let mut out = c.stdout.take().unwrap();
            let mut b = [0; 4];
            out.read_exact(&mut b).unwrap();
            assert_eq!(&b, b"back");
            // It ends: so does this side.
            drop(c.stdin.take());
            assert_eq!(from.read(&mut [0; 1]).await.unwrap(), 0);
            // And its output ends with this side.
            drop(to);
            assert_eq!(out.read(&mut [0; 1]).unwrap(), 0);
            c.wait().unwrap();
        }
    }

    #[tokio::test]
    async fn links_in_the_place_of_the_folder_lead_nowhere() {
        let t = tempfile::tempdir().unwrap();
        let (dir, other) = (t.path().join("mine"), t.path().join("other"));
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(&other).unwrap();
        let mut door = Door::open(&dir).unwrap();
        let mut c = come(&dir);
        std::io::Write::write_all(c.stdin.as_mut().unwrap(), b"x").unwrap();
        drop(door.wait().await.unwrap());
        // As the program could, whose sandbox has the folder open.
        std::fs::rename(&dir, t.path().join("moved")).unwrap();
        std::os::unix::fs::symlink(&other, &dir).unwrap();
        std::fs::write(other.join("mine"), "x").unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_millis(100), door.wait()).await;
        // Nor for the next program: what the link leads to is not emptied.
        Door::open(&dir).unwrap();
        assert!(dir.symlink_metadata().unwrap().is_dir() && dir.join(IN).exists());
        // Nor does a link in the place of a pipe.
        std::os::unix::fs::symlink(other.join("mine"), dir.join("link")).unwrap();
        let held = std::fs::File::open(&dir).unwrap().into();
        assert!(end(&held, "link", OFlags::RDONLY).is_err() && end(&held, IN, OFlags::RDONLY).is_ok());
        assert_eq!((std::fs::read_dir(&other).unwrap().count(), std::fs::read_dir(t.path().join("moved")).unwrap().count()), (1, 2));
        drop(c.stdin.take());
        let _ = c.wait();
    }
}
