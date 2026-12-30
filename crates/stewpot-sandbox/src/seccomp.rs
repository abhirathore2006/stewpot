//! The seccomp filter that keeps Linux commands off local Unix sockets.
//!
//! A network namespace does not cover socket files: a command that can see `/run/docker.sock`
//! and has permission to use it can connect, whatever the mounts say. The filter refuses to
//! create Unix sockets. `socketpair` still works, since it only connects a process to itself, but not for datagrams: such a
//! socket can also send to an address, such as that of the system's log.
//!
//! Two ways around it are closed as well: `io_uring` (which can open sockets without the
//! `socket` call) and system calls of another architecture or ABI, such as 32-bit programs on
//! a 64-bit kernel. Both report "not implemented".
//!
//! `bwrap --seccomp FD` reads the filter from a descriptor. The filter lives in a sealed
//! in-memory file of this process, so nothing on disk can be swapped, and a small `sh` step
//! opens it as descriptor 3 through `/proc`.

use std::fs::File;
use std::io::{self, Write as _};
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::OnceLock;

use libc::{sock_filter, BPF_ABS, BPF_ALU, BPF_AND, BPF_JEQ, BPF_JGE, BPF_JMP, BPF_K, BPF_LD, BPF_RET, BPF_W};

/// `AUDIT_ARCH_*` for this build.
#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xC000_003E;
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xC000_00B7;
#[cfg(target_arch = "riscv64")]
const ARCH: u32 = 0xC000_00F3;
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64")))]
compile_error!("the seccomp filter needs this architecture's AUDIT_ARCH value");

/// Set in x32 system call numbers, which share the x86-64 architecture value.
const X32_BIT: u32 = 0x4000_0000;

// Offsets in `struct seccomp_data`. The first argument's low half is at 16: all supported
// architectures are little-endian, and the kernel uses only the low half of `socket`'s domain.
const NR: u32 = 0;
const ARCH_OFFSET: u32 = 4;
const ARG0: u32 = 16;
const ARG1: u32 = 24;

fn filter() -> Vec<sock_filter> {
    let op = |code: u32, k: u32, jt: u8, jf: u8| sock_filter { code: code as u16, jt, jf, k };
    let load = |k| op(BPF_LD | BPF_W | BPF_ABS, k, 0, 0);
    let ret = |k| op(BPF_RET | BPF_K, k, 0, 0);
    let errno = |e: i32| libc::SECCOMP_RET_ERRNO | e as u32;
    let jeq = BPF_JMP | BPF_JEQ | BPF_K;
    let jge = BPF_JMP | BPF_JGE | BPF_K;
    vec![
        load(ARCH_OFFSET),
        op(jeq, ARCH, 0, 14), // else: not implemented
        load(NR),
        op(jge, X32_BIT, 12, 0),
        op(jeq, libc::SYS_io_uring_setup as u32, 11, 0),
        op(jeq, libc::SYS_socketpair as u32, 3, 0),
        op(jeq, libc::SYS_socket as u32, 0, 8),
        load(ARG0),
        op(jeq, libc::AF_UNIX as u32, 8, 6),
        load(ARG0), // socketpair
        op(jeq, libc::AF_UNIX as u32, 0, 4),
        load(ARG1),
        op(BPF_ALU | BPF_AND | BPF_K, 0xf, 0, 0), // without the flags
        op(jeq, libc::SOCK_STREAM as u32, 1, 0),
        op(jeq, libc::SOCK_SEQPACKET as u32, 0, 2),
        ret(libc::SECCOMP_RET_ALLOW),
        ret(errno(libc::ENOSYS)),
        ret(errno(libc::EPERM)),
    ]
}

fn create() -> io::Result<File> {
    // SAFETY: the name is a valid C string; the result is checked before use.
    let fd = unsafe { libc::memfd_create(c"stewpot-seccomp".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    if fd == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new descriptor that nothing else owns.
    let mut f = unsafe { File::from_raw_fd(fd) };
    for i in filter() {
        f.write_all(&i.code.to_ne_bytes())?;
        f.write_all(&[i.jt, i.jf])?;
        f.write_all(&i.k.to_ne_bytes())?;
    }
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    // SAFETY: plain fcntl on a descriptor we own.
    if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_ADD_SEALS, seals) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(f)
}

/// A path to the filter that child processes of this process can open.
pub(crate) fn filter_path() -> io::Result<String> {
    static FILE: OnceLock<File> = OnceLock::new();
    let f = match FILE.get() {
        Some(f) => f,
        None => {
            let new = create()?;
            FILE.get_or_init(|| new)
        }
    };
    Ok(format!("/proc/{}/fd/{}", std::process::id(), f.as_raw_fd()))
}
