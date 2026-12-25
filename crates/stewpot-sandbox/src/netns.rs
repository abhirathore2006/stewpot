//! A private network namespace whose only way out is one listening socket (Linux, SBX-5).
//!
//! [`NetNs::create`] forks a small holder process that moves itself into a new user and network
//! namespace, brings loopback up, listens on `127.0.0.1` there and passes the listener back.
//! The egress proxy accepts on that socket while connecting out from the host's network.
//! Commands join the namespace through `nsenter`; it has no other interface, so a command that
//! ignores the proxy variables has nowhere to go.
//!
//! The holder keeps none of the parent's files open, and exits when the [`NetNs`] is dropped or
//! the parent process ends.

use std::ffi::CStr;
use std::io;
use std::net::TcpListener;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

/// A running holder process and its namespace.
#[derive(Debug)]
pub(crate) struct NetNs {
    pid: libc::pid_t,
    /// Our end of the socket pair. The holder exits when it closes.
    _alive: OwnedFd,
}

impl NetNs {
    /// The holder's process ID, for `nsenter -t`.
    pub(crate) fn pid(&self) -> i32 {
        self.pid
    }

    /// Create a namespace and a loopback listener inside it.
    pub(crate) fn create() -> io::Result<(NetNs, TcpListener)> {
        // Everything that allocates happens before the fork.
        // SAFETY: these calls have no preconditions.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let uid_map = format!("{uid} {uid} 1");
        let gid_map = format!("{gid} {gid} 1");

        let mut fds = [0; 2];
        // SAFETY: `fds` has room for the two descriptors.
        cvt(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0, fds.as_mut_ptr()) })?;
        // SAFETY: socketpair returned two new descriptors that nothing else owns.
        let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };

        // SAFETY: the child calls only `holder`, which is async-signal-safe and never returns.
        let pid = cvt(unsafe { libc::fork() })?;
        if pid == 0 {
            // SAFETY: we are in the forked child.
            unsafe { holder(theirs.as_raw_fd(), uid_map.as_bytes(), gid_map.as_bytes()) }
        }
        drop(theirs);
        // From here on, dropping `ns` ends and reaps the holder.
        let ns = NetNs { pid, _alive: ours };
        let listener = receive(ns._alive.as_raw_fd())?;
        Ok((ns, listener))
    }
}

impl Drop for NetNs {
    fn drop(&mut self) {
        // SAFETY: `pid` is our child and has not been reaped, so it cannot have been reused.
        unsafe {
            libc::kill(self.pid, libc::SIGKILL);
            while libc::waitpid(self.pid, std::ptr::null_mut(), 0) == -1
                && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
            {}
        }
    }
}

fn cvt(r: libc::c_int) -> io::Result<libc::c_int> {
    if r == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

/// Room for one descriptor in a control message, aligned as `cmsghdr` needs.
#[repr(C, align(8))]
struct Control([u8; 64]);

/// A one-`c_int` message with room for one descriptor. The pointers must outlive its use.
fn message(iov: &mut libc::iovec, control: &mut Control) -> libc::msghdr {
    // SAFETY: an all-zero msghdr is valid.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.0.as_mut_ptr().cast();
    // SAFETY: CMSG_SPACE only computes a size.
    msg.msg_controllen = unsafe { libc::CMSG_SPACE(size_of::<RawFd>() as u32) } as _;
    msg
}

/// Read the holder's status and, on success, the listener.
fn receive(sock: RawFd) -> io::Result<TcpListener> {
    let mut status: libc::c_int = 0;
    let mut iov = libc::iovec { iov_base: (&raw mut status).cast(), iov_len: size_of::<libc::c_int>() };
    let mut control = Control([0; 64]);
    let mut msg = message(&mut iov, &mut control);
    let n = loop {
        // SAFETY: `msg` points at live buffers of the stated sizes.
        let n = unsafe { libc::recvmsg(sock, &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n >= 0 {
            break n as usize;
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    };
    if n != size_of::<libc::c_int>() {
        return Err(io::Error::other("the network namespace holder died"));
    }
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    // SAFETY: the kernel filled `msg`; the header is checked before its data is read, and the
    // received descriptor is new and owned by nobody else.
    unsafe {
        let c = libc::CMSG_FIRSTHDR(&msg);
        if c.is_null() || (*c).cmsg_level != libc::SOL_SOCKET || (*c).cmsg_type != libc::SCM_RIGHTS {
            return Err(io::Error::other("the network namespace holder sent no listener"));
        }
        let fd = std::ptr::read_unaligned(libc::CMSG_DATA(c).cast::<RawFd>());
        Ok(TcpListener::from_raw_fd(fd))
    }
}

/// The holder process: set up, send the listener, then wait for the parent to go away.
///
/// # Safety
/// Call only in a freshly forked child. The parent may be multi-threaded, so nothing here may
/// allocate, lock or panic.
unsafe fn holder(sock: RawFd, uid_map: &[u8], gid_map: &[u8]) -> ! {
    // Keep only the socket, as descriptor 0: inherited files could hold session locks or keep
    // the parent's output pipes open.
    if libc::dup2(sock, 0) == -1 {
        libc::_exit(1);
    }
    if libc::syscall(libc::SYS_close_range, 1u32, u32::MAX, 0u32) == -1 {
        let max = libc::sysconf(libc::_SC_OPEN_MAX).clamp(1024, 1 << 20) as RawFd;
        for fd in 1..max {
            libc::close(fd);
        }
    }
    // Leave the terminal's process group, so Ctrl-C does not reach the holder.
    libc::setsid();

    let (mut status, listener) = match setup(uid_map, gid_map) {
        Ok(fd) => (0, fd),
        Err(errno) => (errno, -1),
    };
    let mut iov = libc::iovec { iov_base: (&raw mut status).cast(), iov_len: size_of::<libc::c_int>() };
    let mut control = Control([0; 64]);
    let mut msg = message(&mut iov, &mut control);
    if listener >= 0 {
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(c).cast::<RawFd>(), listener);
    } else {
        msg.msg_control = std::ptr::null_mut();
        msg.msg_controllen = 0;
    }
    if libc::sendmsg(0, &msg, libc::MSG_NOSIGNAL) == -1 || listener < 0 {
        libc::_exit(1);
    }
    // Only the proxy should hold the listener, so it closes when the proxy stops.
    libc::close(listener);

    // The parent never writes: this returns only when its end closes.
    let mut byte = 0u8;
    while libc::read(0, (&raw mut byte).cast(), 1) == -1 && *libc::__errno_location() == libc::EINTR {}
    libc::_exit(0)
}

/// Enter the namespaces and open the listener. Same rules as [`holder`].
unsafe fn setup(uid_map: &[u8], gid_map: &[u8]) -> Result<RawFd, libc::c_int> {
    let check = |r: libc::c_int| if r == -1 { Err(*libc::__errno_location()) } else { Ok(r) };

    check(libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET))?;
    write_file(c"/proc/self/setgroups", b"deny")?;
    write_file(c"/proc/self/uid_map", uid_map)?;
    write_file(c"/proc/self/gid_map", gid_map)?;

    let s = check(libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0))?;
    let mut ifr: libc::ifreq = std::mem::zeroed();
    ifr.ifr_name[0] = b'l' as libc::c_char;
    ifr.ifr_name[1] = b'o' as libc::c_char;
    ifr.ifr_ifru.ifru_flags = libc::IFF_UP as libc::c_short;
    check(libc::ioctl(s, libc::SIOCSIFFLAGS as _, &ifr))?;

    let mut addr: libc::sockaddr_in = std::mem::zeroed();
    addr.sin_family = libc::AF_INET as libc::sa_family_t;
    addr.sin_addr.s_addr = u32::from_ne_bytes([127, 0, 0, 1]);
    check(libc::bind(s, (&raw const addr).cast(), size_of::<libc::sockaddr_in>() as libc::socklen_t))?;
    check(libc::listen(s, 128))?;
    Ok(s)
}

unsafe fn write_file(path: &CStr, data: &[u8]) -> Result<(), libc::c_int> {
    let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
    if fd == -1 {
        return Err(*libc::__errno_location());
    }
    let n = libc::write(fd, data.as_ptr().cast(), data.len());
    let errno = *libc::__errno_location();
    libc::close(fd);
    if n == data.len() as isize {
        Ok(())
    } else {
        Err(errno)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_the_namespace_ends_the_holder() {
        let (ns, listener) = match NetNs::create() {
            Ok(x) => x,
            Err(e) => {
                assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none(), "{e}");
                eprintln!("cannot create a network namespace here: {e}; skipping");
                return;
            }
        };
        assert!(listener.local_addr().unwrap().ip().is_loopback());
        let proc_dir = format!("/proc/{}", ns.pid());
        let theirs = std::fs::read_link(format!("{proc_dir}/ns/net")).unwrap();
        assert_ne!(theirs, std::fs::read_link("/proc/self/ns/net").unwrap());
        // Nothing of ours stays open in the holder but its socket.
        let open = || std::fs::read_dir(format!("{proc_dir}/fd")).unwrap().count();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while open() != 1 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(open(), 1);
        drop(ns);
        assert!(!std::path::Path::new(&proc_dir).exists());
    }
}
