//! Reading and changing files below one folder without ever leaving it.
//!
//! The harness is not in the sandbox, and a command that still runs may swap a folder for a link
//! at any moment. So every step goes from a folder that is already open to a name in it, and no
//! link is followed. Paths are relative, with `/` between names.

use std::io;
use std::path::{Path, PathBuf};

/// What is at a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Dir,
    Link,
    Other,
}

/// What a path looks like without reading it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Meta {
    pub kind: Kind,
    pub size: u64,
    /// Permission bits. Zero where there are none.
    pub mode: u32,
    /// File number, and the times of the last change of the content and of anything, in nanoseconds.
    pub sig: (u64, i64, i64),
}

/// The names of a relative path, unless it could lead out.
fn parts(rel: &str) -> io::Result<Vec<&str>> {
    let v: Vec<&str> = rel.split('/').collect();
    let bad = |n: &&str| n.is_empty() || *n == "." || *n == ".." || n.contains('\0') || cfg!(windows) && n.contains(['\\', ':']);
    if v.iter().any(bad) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{rel:?} is not a path below the folder")));
    }
    Ok(v)
}

fn split(rel: &str) -> io::Result<(Vec<&str>, &str)> {
    let mut v = parts(rel)?;
    let name = v.pop().unwrap_or_default();
    Ok((v, name))
}

/// Let a file that changed a moment ago become a little older. Linux counts these times in steps of
/// some milliseconds, and sets them when a write starts: a second write within the same step, or the
/// rest of the first, would leave no trace. Files of the same moment wait together, not each.
/// A single write that is held up for longer than this is still seen half done, as it then is on the disk.
fn settle(changed: i64) {
    let age = crate::shared::now_ns().saturating_sub(changed);
    if (0..SETTLED).contains(&age) {
        std::thread::sleep(std::time::Duration::from_nanos((SETTLED - age) as u64));
    }
}

/// Longer than a step of the clock that stamps files, and than writing a small file takes.
const SETTLED: i64 = 20_000_000;

fn temporary() -> String {
    format!(".stewpot-{}.tmp", uuid::Uuid::now_v7().simple())
}

/// A file that was copied: its SHA-256, what it looks like now, and whether the disk shares it with
/// the first one.
pub(crate) struct Copied {
    pub hash: String,
    pub meta: Meta,
    pub shares: bool,
}

fn not_a_file() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "it is not a file")
}

fn hash_of(f: &mut std::fs::File) -> io::Result<String> {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    io::copy(f, &mut h)?;
    Ok(hex::encode(h.finalize()))
}

pub(crate) use imp::Root;

#[cfg(unix)]
mod imp {
    use super::*;
    use rustix::fd::{AsFd, OwnedFd};
    use rustix::fs::{self, AtFlags, FileType, Mode, OFlags, Stat};
    use std::io::{Read, Write};

    /// An open folder.
    pub(crate) struct Root {
        path: PathBuf,
        fd: OwnedFd,
    }

    const FOLDER: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::CLOEXEC);

    // The fields of `Stat` have different types on Linux and on a Mac.
    #[allow(clippy::unnecessary_cast)]
    fn meta(st: &Stat) -> Meta {
        let kind = match FileType::from_raw_mode(st.st_mode) {
            FileType::RegularFile => Kind::File,
            FileType::Directory => Kind::Dir,
            FileType::Symlink => Kind::Link,
            _ => Kind::Other,
        };
        let ns = |s: i64, n: i64| s.saturating_mul(1_000_000_000).saturating_add(n);
        Meta {
            kind,
            size: st.st_size as u64,
            mode: st.st_mode as u32 & 0o777,
            sig: (st.st_ino as u64, ns(st.st_mtime as i64, st.st_mtime_nsec as i64), ns(st.st_ctime as i64, st.st_ctime_nsec as i64)),
        }
    }

    impl Root {
        pub fn open(path: &Path) -> io::Result<Root> {
            Ok(Root { path: path.into(), fd: fs::open(path, FOLDER, Mode::empty())? })
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        fn dir(&self, names: &[&str]) -> io::Result<OwnedFd> {
            let mut at = self.fd.try_clone()?;
            for n in names {
                at = fs::openat(&at, *n, FOLDER | OFlags::NOFOLLOW, Mode::empty())?;
            }
            Ok(at)
        }

        /// The names in a folder; `None` for one that is not text. `""` is the root.
        pub fn list(&self, rel: &str) -> io::Result<super::Names> {
            Ok(self.list_up_to(rel, usize::MAX)?.unwrap_or_default())
        }

        /// The same; `None` for a folder that holds more than `most`.
        pub fn list_up_to(&self, rel: &str, most: usize) -> io::Result<Option<super::Names>> {
            let dir = if rel.is_empty() { self.dir(&[])? } else { self.dir(&parts(rel)?)? };
            let mut out = vec![];
            for e in fs::Dir::read_from(&dir)? {
                let e = e?;
                let name = e.file_name();
                if matches!(name.to_bytes(), b"." | b"..") {
                    continue;
                }
                // It may be gone by now.
                let Ok(st) = fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) else { continue };
                if out.len() == most {
                    return Ok(None);
                }
                out.push((name.to_str().ok().map(String::from), meta(&st)));
            }
            Ok(Some(out))
        }

        /// What is at a path; `None` when nothing is.
        pub fn meta(&self, rel: &str) -> io::Result<Option<Meta>> {
            let (dirs, name) = split(rel)?;
            let st = self.dir(&dirs).and_then(|d| Ok(fs::statat(&d, name, AtFlags::SYMLINK_NOFOLLOW)?));
            match st {
                Ok(st) => Ok(Some(meta(&st))),
                // A file, or a link, where the path has a folder: nothing is below it.
                Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP)) => Ok(None),
                Err(e) => Err(e),
            }
        }

        /// The content of a file, and what it looked like while nothing changed it.
        /// `None` when it kept changing, or is not a file any more.
        pub fn read(&self, rel: &str, max: u64) -> io::Result<Option<(Vec<u8>, Meta)>> {
            let (dirs, name) = split(rel)?;
            let dir = self.dir(&dirs)?;
            for _ in 0..3 {
                // Without NONBLOCK a pipe put in its place would block for ever.
                let fd = fs::openat(&dir, name, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())?;
                let first = meta(&fs::fstat(&fd)?);
                settle(first.sig.2);
                let before = meta(&fs::fstat(&fd)?);
                if before.kind != Kind::File || before.size > max {
                    return Ok(None);
                }
                let mut f = std::fs::File::from(fd);
                let mut bytes = Vec::with_capacity(before.size as usize);
                (&mut f).take(max + 1).read_to_end(&mut bytes)?;
                // Changed during the wait: that change has not settled.
                if first == before && meta(&fs::fstat(&f)?) == before && bytes.len() as u64 == before.size {
                    return Ok(Some((bytes, before)));
                }
            }
            Ok(None)
        }

        /// Where a link points.
        pub fn link(&self, rel: &str) -> io::Result<Option<String>> {
            let (dirs, name) = split(rel)?;
            let to = fs::readlinkat(self.dir(&dirs)?, name, Vec::new())?;
            Ok(to.into_string().ok())
        }

        /// Put a file at a path, whole, in place of a file or link that is there.
        pub fn write(&self, rel: &str, bytes: &[u8], mode: u32) -> io::Result<()> {
            let (dirs, name) = split(rel)?;
            let dir = self.dir(&dirs)?;
            let tmp = temporary();
            let how = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let done = (|| {
                let mut f = std::fs::File::from(fs::openat(&dir, tmp.as_str(), how, Mode::RUSR | Mode::WUSR)?);
                f.write_all(bytes)?;
                fs::fchmod(&f, Mode::from_raw_mode((mode & 0o777) as _))?;
                Ok(fs::renameat(&dir, tmp.as_str(), &dir, name)?)
            })();
            self.or_clean(&dir, &tmp, done)
        }

        /// Put a link at a path, in place of a file or link that is there.
        pub fn put_link(&self, rel: &str, to: &str) -> io::Result<()> {
            let (dirs, name) = split(rel)?;
            let dir = self.dir(&dirs)?;
            let tmp = temporary();
            let done = fs::symlinkat(to, &dir, tmp.as_str()).and_then(|()| fs::renameat(&dir, tmp.as_str(), &dir, name));
            self.or_clean(&dir, &tmp, done.map_err(Into::into))
        }

        fn or_clean(&self, dir: impl AsFd, tmp: &str, done: io::Result<()>) -> io::Result<()> {
            if done.is_err() {
                let _ = fs::unlinkat(dir, tmp, AtFlags::empty());
            }
            done
        }

        /// Open a file, which must be one.
        fn file(&self, rel: &str) -> io::Result<(std::fs::File, Meta)> {
            let (dirs, name) = split(rel)?;
            // Without NONBLOCK a pipe put in its place would block for ever.
            let fd = fs::openat(self.dir(&dirs)?, name, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())?;
            let m = meta(&fs::fstat(&fd)?);
            if m.kind != Kind::File {
                return Err(not_a_file());
            }
            Ok((fd.into(), m))
        }

        /// The content of a file as it is now.
        pub fn bytes(&self, rel: &str) -> io::Result<Vec<u8>> {
            let mut out = vec![];
            self.file(rel)?.0.read_to_end(&mut out)?;
            Ok(out)
        }

        /// The SHA-256 of a file of any size, and what it looked like while nothing changed it.
        /// `None` when it kept changing.
        pub fn hash(&self, rel: &str) -> io::Result<Option<(String, Meta)>> {
            for _ in 0..3 {
                let (mut f, first) = self.file(rel)?;
                settle(first.sig.2);
                let before = meta(&fs::fstat(&f)?);
                let hash = hash_of(&mut f)?;
                if first == before && meta(&fs::fstat(&f)?) == before {
                    return Ok(Some((hash, before)));
                }
            }
            Ok(None)
        }

        /// Put a copy of a file in another folder at a path, whole, in place of a file or link that
        /// is there. The two share the disk space where the file system can do that. With `expect`,
        /// only content with that hash is put there, as a change of now.
        pub fn copy_from(&self, rel: &str, from: &Root, source: &str, expect: Option<&str>) -> io::Result<Copied> {
            let (mut src, was) = from.file(source)?;
            let (dirs, name) = split(rel)?;
            let dir = self.dir(&dirs)?;
            let tmp = temporary();
            let mut done = None;
            let made = (|| {
                let (mut f, shares) = match share(&src, &dir, &tmp)? {
                    Some(f) => (f, true),
                    None => {
                        let how = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
                        let mut f = std::fs::File::from(fs::openat(&dir, tmp.as_str(), how, Mode::RUSR | Mode::WUSR)?);
                        let shares = share_into(&f, &src);
                        if !shares {
                            io::copy(&mut src, &mut f)?;
                            io::Seek::rewind(&mut f)?;
                        }
                        (f, shares)
                    }
                };
                let hash = hash_of(&mut f)?;
                if let Some(e) = expect {
                    if e != hash {
                        return Err(io::Error::other("it changed a moment ago"));
                    }
                    // Tools such as make go by the time.
                    f.set_modified(std::time::SystemTime::now())?;
                }
                fs::fchmod(&f, Mode::from_raw_mode((was.mode & 0o777) as _))?;
                fs::renameat(&dir, tmp.as_str(), &dir, name)?;
                done = Some(Copied { hash, meta: meta(&fs::fstat(&f)?), shares });
                Ok(())
            })();
            self.or_clean(&dir, &tmp, made)?;
            done.ok_or_else(not_a_file)
        }

        /// Remove a file or link.
        pub fn remove(&self, rel: &str) -> io::Result<()> {
            let (dirs, name) = split(rel)?;
            Ok(fs::unlinkat(self.dir(&dirs)?, name, AtFlags::empty())?)
        }

        pub fn make_dir(&self, rel: &str) -> io::Result<()> {
            let (dirs, name) = split(rel)?;
            Ok(fs::mkdirat(self.dir(&dirs)?, name, Mode::from_raw_mode(0o777))?)
        }

        /// Remove a folder that is empty.
        pub fn remove_dir(&self, rel: &str) -> io::Result<()> {
            let (dirs, name) = split(rel)?;
            Ok(fs::unlinkat(self.dir(&dirs)?, name, AtFlags::REMOVEDIR)?)
        }
    }

    /// A new file `tmp` that shares the content of `src`, if this disk can do that.
    #[cfg(target_vendor = "apple")]
    fn share(src: &std::fs::File, dir: &OwnedFd, tmp: &str) -> io::Result<Option<std::fs::File>> {
        if fs::fclonefileat(src, dir, tmp, fs::CloneFlags::NOFOLLOW | fs::CloneFlags::NOOWNERCOPY).is_err() {
            return Ok(None);
        }
        Ok(Some(fs::openat(dir, tmp, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?.into()))
    }

    #[cfg(not(target_vendor = "apple"))]
    fn share(_: &std::fs::File, _: &OwnedFd, _: &str) -> io::Result<Option<std::fs::File>> {
        Ok(None)
    }

    #[cfg(target_os = "linux")]
    fn share_into(f: &std::fs::File, src: &std::fs::File) -> bool {
        fs::ioctl_ficlone(f, src).is_ok()
    }

    #[cfg(not(target_os = "linux"))]
    fn share_into(_: &std::fs::File, _: &std::fs::File) -> bool {
        false
    }

    /// Bytes free on the disk that holds `path`.
    pub(crate) fn free_space(path: &Path) -> Option<u64> {
        let v = fs::statvfs(path).ok()?;
        Some(v.f_bavail.saturating_mul(v.f_frsize))
    }
}

/// What a folder holds: names, `None` for one that is not text, and what is there.
pub(crate) type Names = Vec<(Option<String>, Meta)>;

/// Without open folders: the parents are looked at just before each step.
#[cfg(not(unix))]
mod imp {
    use super::*;

    pub(crate) struct Root {
        path: PathBuf,
    }

    fn meta(m: &std::fs::Metadata) -> Meta {
        let t = m.file_type();
        let kind = match () {
            _ if t.is_symlink() => Kind::Link,
            _ if t.is_dir() => Kind::Dir,
            _ if t.is_file() => Kind::File,
            _ => Kind::Other,
        };
        let ns = |t: io::Result<std::time::SystemTime>| t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i64);
        Meta { kind, size: m.len(), mode: 0, sig: (0, ns(m.modified()), ns(m.created())) }
    }

    impl Root {
        pub fn open(path: &Path) -> io::Result<Root> {
            std::fs::read_dir(path)?;
            Ok(Root { path: path.into() })
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        fn at(&self, rel: &str) -> io::Result<PathBuf> {
            let (dirs, name) = split(rel)?;
            let mut p = self.path.clone();
            for d in dirs {
                p.push(d);
                if !std::fs::symlink_metadata(&p)?.is_dir() {
                    return Err(io::Error::new(io::ErrorKind::NotFound, format!("{} is not a folder", p.display())));
                }
            }
            p.push(name);
            Ok(p)
        }

        pub fn list(&self, rel: &str) -> io::Result<super::Names> {
            Ok(self.list_up_to(rel, usize::MAX)?.unwrap_or_default())
        }

        /// The same; `None` for a folder that holds more than `most`.
        pub fn list_up_to(&self, rel: &str, most: usize) -> io::Result<Option<super::Names>> {
            let dir = if rel.is_empty() { self.path.clone() } else { self.at(rel)? };
            let mut out = vec![];
            for e in std::fs::read_dir(dir)? {
                let e = e?;
                let Ok(m) = std::fs::symlink_metadata(e.path()) else { continue };
                if out.len() == most {
                    return Ok(None);
                }
                out.push((e.file_name().into_string().ok(), meta(&m)));
            }
            Ok(Some(out))
        }

        pub fn meta(&self, rel: &str) -> io::Result<Option<Meta>> {
            match self.at(rel).and_then(std::fs::symlink_metadata) {
                Ok(m) => Ok(Some(meta(&m))),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        }

        pub fn read(&self, rel: &str, max: u64) -> io::Result<Option<(Vec<u8>, Meta)>> {
            let p = self.at(rel)?;
            for _ in 0..3 {
                settle(meta(&std::fs::symlink_metadata(&p)?).sig.1);
                let before = meta(&std::fs::symlink_metadata(&p)?);
                if before.kind != Kind::File || before.size > max {
                    return Ok(None);
                }
                let bytes = std::fs::read(&p)?;
                if meta(&std::fs::symlink_metadata(&p)?) == before && bytes.len() as u64 == before.size {
                    return Ok(Some((bytes, before)));
                }
            }
            Ok(None)
        }

        pub fn bytes(&self, rel: &str) -> io::Result<Vec<u8>> {
            let p = self.at(rel)?;
            if std::fs::symlink_metadata(&p)?.is_file() { std::fs::read(p) } else { Err(not_a_file()) }
        }

        pub fn hash(&self, rel: &str) -> io::Result<Option<(String, Meta)>> {
            let p = self.at(rel)?;
            for _ in 0..3 {
                settle(meta(&std::fs::symlink_metadata(&p)?).sig.1);
                let before = meta(&std::fs::symlink_metadata(&p)?);
                if before.kind != Kind::File {
                    return Err(not_a_file());
                }
                let hash = hash_of(&mut std::fs::File::open(&p)?)?;
                if meta(&std::fs::symlink_metadata(&p)?) == before {
                    return Ok(Some((hash, before)));
                }
            }
            Ok(None)
        }

        pub fn copy_from(&self, rel: &str, from: &Root, source: &str, expect: Option<&str>) -> io::Result<Copied> {
            let (src, p) = (from.at(source)?, self.at(rel)?);
            if meta(&std::fs::symlink_metadata(&src)?).kind != Kind::File {
                return Err(not_a_file());
            }
            let tmp = p.with_file_name(temporary());
            let done = (|| {
                std::fs::copy(&src, &tmp)?;
                let hash = hash_of(&mut std::fs::File::open(&tmp)?)?;
                if let Some(e) = expect {
                    if e != hash {
                        return Err(io::Error::other("it changed a moment ago"));
                    }
                    std::fs::File::options().write(true).open(&tmp)?.set_modified(std::time::SystemTime::now())?;
                }
                std::fs::rename(&tmp, &p)?;
                Ok(Copied { hash, meta: meta(&std::fs::symlink_metadata(&p)?), shares: false })
            })();
            if done.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            done
        }

        pub fn link(&self, rel: &str) -> io::Result<Option<String>> {
            Ok(std::fs::read_link(self.at(rel)?)?.into_os_string().into_string().ok())
        }

        pub fn write(&self, rel: &str, bytes: &[u8], _: u32) -> io::Result<()> {
            let p = self.at(rel)?;
            let tmp = p.with_file_name(temporary());
            let done = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, &p));
            if done.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            done
        }

        pub fn put_link(&self, _: &str, _: &str) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::Unsupported, "links cannot be restored on this system"))
        }

        pub fn remove(&self, rel: &str) -> io::Result<()> {
            std::fs::remove_file(self.at(rel)?)
        }

        pub fn make_dir(&self, rel: &str) -> io::Result<()> {
            std::fs::create_dir(self.at(rel)?)
        }

        pub fn remove_dir(&self, rel: &str) -> io::Result<()> {
            std::fs::remove_dir(self.at(rel)?)
        }
    }

    pub(crate) fn free_space(_: &Path) -> Option<u64> {
        None
    }
}

pub(crate) use imp::free_space;

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn nothing_leads_out_of_the_folder() {
        let t = tempfile::tempdir().unwrap();
        let (ws, out) = (t.path().join("ws"), t.path().join("out"));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("secret"), "s").unwrap();
        symlink(&out, ws.join("dir")).unwrap();
        symlink(out.join("secret"), ws.join("file")).unwrap();
        let r = Root::open(&ws).unwrap();
        for bad in ["../out/secret", "/etc/passwd", "a/../../out/x", "", ".", "a//b"] {
            assert!(r.write(bad, b"x", 0o644).is_err(), "{bad}");
            assert!(r.remove(bad).is_err(), "{bad}");
        }
        assert!(r.read("dir/secret", 100).is_err());
        assert!(r.read("file", 100).is_err());
        assert!(r.write("dir/new", b"x", 0o644).is_err());
        assert!(r.remove("dir/secret").is_err() && r.make_dir("dir/sub").is_err() && r.put_link("dir/l", "x").is_err());
        assert_eq!(r.meta("dir/secret").unwrap(), None);
        // A link is replaced, not written through.
        r.write("file", b"mine", 0o755).unwrap();
        assert_eq!(std::fs::read_to_string(out.join("secret")).unwrap(), "s");
        assert_eq!(std::fs::read_to_string(ws.join("file")).unwrap(), "mine");
        assert_eq!(std::fs::metadata(ws.join("file")).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(&ws).unwrap().count(), 2, "no temporary file stays");
    }

    #[test]
    fn a_pipe_does_not_block() {
        let t = tempfile::tempdir().unwrap();
        let c = std::ffi::CString::new(t.path().join("p").to_str().unwrap()).unwrap();
        // SAFETY: `c` is a valid path that ends with a zero.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let r = Root::open(t.path()).unwrap();
        assert_eq!(r.meta("p").unwrap().unwrap().kind, Kind::Other);
        assert!(r.read("p", 100).unwrap().is_none());
    }

    /// Content is only taken when it belongs together, never half of one version and half of another,
    /// unless one write of the other program was held up for so long that nobody can tell.
    #[test]
    fn a_file_that_changes_while_it_is_read_is_whole_or_left_out() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f");
        const SIZE: usize = 300_000;
        std::fs::write(&f, vec![b'a'; SIZE]).unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (s2, f2) = (stop.clone(), f.clone());
        let writer = std::thread::spawn(move || {
            use std::os::unix::fs::FileExt;
            let file = std::fs::File::options().write(true).open(f2).unwrap();
            let (mut n, mut slowest) = (0u8, std::time::Duration::ZERO);
            while !s2.load(std::sync::atomic::Ordering::Relaxed) {
                n = (n + 1) % 26;
                let bytes = vec![b'a' + n; SIZE];
                let started = std::time::Instant::now();
                file.write_all_at(&bytes, 0).unwrap();
                slowest = slowest.max(started.elapsed());
            }
            slowest
        });
        let r = Root::open(t.path()).unwrap();
        let mut mixed = 0;
        for _ in 0..200 {
            if let Some((b, _)) = r.read("f", 1 << 20).unwrap() {
                assert_eq!(b.len(), SIZE);
                mixed += usize::from(b.iter().any(|c| *c != b[0]));
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let slowest = writer.join().unwrap();
        // The time stamp may be up to 10 ms behind when a write starts.
        assert!(mixed == 0 || slowest.as_nanos() as i64 > SETTLED - 10_000_000, "{mixed} times two versions in one, although no write took longer than {slowest:?}");
    }
}
