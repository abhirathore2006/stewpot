//! What one command and everything it starts may use: memory, processor time and processes (SBX-6).
//!
//! No system offers a limit for a group of processes that works everywhere without root:
//!
//! - macOS refuses `RLIMIT_AS` and `RLIMIT_DATA` outright.
//! - On Linux they count one process and address space, which Node, Java and browsers reserve by the
//!   terabyte. A cgroup counts the right thing, but making one takes a systemd user session, which
//!   containers, many servers and WSL do not have.
//! - `RLIMIT_NPROC` counts everything the user runs, not what the command started.
//!
//! So Stewpot looks at the processes itself, a few times a second, and ends them all once they are
//! over. Something that takes gigabytes within that time gets further than its limit. On Linux the
//! kernel is told to end commands before Stewpot when memory runs out, which covers that case.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::sandbox::ResourceLimits;

const GB: u64 = 1 << 30;

/// The limit a command went over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Over {
    /// Bytes of memory.
    Memory(u64),
    /// Seconds of processor time.
    Cpu(u64),
    /// Processes at once.
    Processes(u64),
    /// Bytes in the session's scratchpad.
    Scratch(u64),
    /// Files in the session's scratchpad.
    ScratchFiles(u64),
    /// Bytes in all scratchpads.
    Scratchpads(u64),
    /// It made `.git/commondir`.
    Git,
}

impl Over {
    /// For a limit on scratchpads: what is full, what to do about it, and the setting.
    pub fn scratch(&self) -> Option<String> {
        let (what, tip, key) = match self {
            Over::Scratch(b) => (format!("a scratchpad that this session uses holds more than {}", size(*b)), "Remove what is no longer needed in it, also from its folder tmp, which is where temporary files go.", "scratch_max"),
            Over::ScratchFiles(n) => (format!("a scratchpad that this session uses holds more than {n} files"), "Remove what is no longer needed in it, also from its folder tmp, which is where temporary files go.", "scratch_max_files"),
            Over::Scratchpads(b) => (format!("the scratchpads of all sessions together hold more than {}", size(*b)), "Remove what is no longer needed in this one. `stewpot storage show` lists the others for the user.", "scratch_total_max"),
            _ => return None,
        };
        Some(format!("{what}, which is the limit. Nothing was deleted. {tip} The user can change {key} under [storage] in Stewpot's config.toml."))
    }
}

impl std::fmt::Display for Over {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(s) = self.scratch() {
            return write!(f, "Stopped by Stewpot: {s}");
        }
        if *self == Over::Git {
            return f.write_str("Stopped by Stewpot: the command made .git/commondir, with which Git takes its settings and hooks from elsewhere and starts what they name outside the sandbox. The file was removed.");
        }
        let (what, tip) = match self {
            Over::Memory(b) => (format!("used more than {} of memory", size(*b)), "Do less at once, such as with fewer parallel jobs."),
            Over::Cpu(s) => (format!("used more than {} of processor time", time(*s)), "Do less in one command."),
            Over::Processes(n) => (format!("had more than {n} processes at once"), "Start fewer at once."),
            Over::Scratch(_) | Over::ScratchFiles(_) | Over::Scratchpads(_) | Over::Git => return Ok(()),
        };
        write!(f, "Stopped by Stewpot: the command and what it started {what}, the most one command may use here. {tip} The user can change this under [limits] in Stewpot's config.toml.")
    }
}

/// Bytes for people.
pub fn size(b: u64) -> String {
    match b {
        b if b >= GB => format!("{:.1} GB", b as f64 / GB as f64),
        b => format!("{} MB", b >> 20),
    }
}

fn time(s: u64) -> String {
    match s {
        s if s >= 7200 => format!("{} hours", s / 3600),
        s if s >= 120 => format!("{} minutes", s / 60),
        s => format!("{s} seconds"),
    }
}

/// Limits as written in a `[limits]` table. Unset ones are left to the default for this computer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsToml {
    /// Memory, such as `"6 GB"`, or `"off"`.
    #[serde(default, deserialize_with = "memory", serialize_with = "off", skip_serializing_if = "Option::is_none")]
    pub memory: Option<u64>,
    /// Processor time over all cores, such as `"90m"`, or `"off"`.
    #[serde(default, deserialize_with = "cpu", serialize_with = "off", skip_serializing_if = "Option::is_none")]
    pub cpu: Option<u64>,
    /// Processes at once, or `"off"`.
    #[serde(default, deserialize_with = "count", serialize_with = "off", skip_serializing_if = "Option::is_none")]
    pub processes: Option<u64>,
    /// The longest time a command may ask for, such as `"30m"`. Nothing lifts it.
    #[serde(default, deserialize_with = "longest", serialize_with = "off", skip_serializing_if = "Option::is_none")]
    pub time: Option<u64>,
    /// Subagents that a session may start while it is open, or `"off"`.
    #[serde(default, deserialize_with = "count", serialize_with = "off", skip_serializing_if = "Option::is_none")]
    pub subagents: Option<u64>,
    /// How deep subagents may nest, up to 8.
    #[serde(default, deserialize_with = "depth", serialize_with = "off", skip_serializing_if = "Option::is_none")]
    pub subagent_depth: Option<u64>,
}

/// The longest a command may ask for when nothing is set, in seconds.
const TIME: u64 = 600;

/// Stands for `"off"`.
pub(crate) const OFF: u64 = u64::MAX;

/// TOML has no number that large.
pub(crate) fn off<S: serde::Serializer>(n: &Option<u64>, s: S) -> Result<S::Ok, S::Error> {
    match n {
        Some(OFF) | None => s.serialize_str("off"),
        Some(n) => s.serialize_u64(*n),
    }
}

fn read<'de, D: serde::Deserializer<'de>>(d: D, parse: fn(&str) -> Option<u64>, hint: &str) -> Result<Option<u64>, D::Error> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Written {
        Number(u64),
        Text(String),
    }
    let bad = || serde::de::Error::custom(format!("write {hint}"));
    let n = match <Written as serde::Deserialize>::deserialize(d).map_err(|_| bad())? {
        Written::Text(t) if t.trim() == "off" => OFF,
        Written::Text(t) => parse(t.trim()).ok_or_else(bad)?,
        Written::Number(n) => n,
    };
    if n == 0 { Err(bad()) } else { Ok(Some(n)) }
}

pub(crate) fn memory<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    let parse = |t: &str| {
        let (n, unit) = t.split_at(t.find(|c: char| !c.is_ascii_digit())?);
        let by = match unit.trim().to_ascii_uppercase().as_str() {
            "MB" => 1 << 20,
            "GB" => GB,
            _ => return None,
        };
        n.parse::<u64>().ok()?.checked_mul(by)
    };
    read(d, parse, "a size such as \"6 GB\" or \"500 MB\", or \"off\"")
}

fn cpu<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    read(d, |t| crate::schedule::parse_duration(t).ok().map(|t| t.whole_seconds() as u64), "a time such as \"90m\" or \"4h\", or \"off\"")
}

pub(crate) fn count<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    read(d, |t| t.parse().ok(), "a number, or \"off\"")
}

/// A command that nothing ends would hold its turn for good, so this has no `"off"`.
fn longest<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    let hint = "a time up to a day, such as \"30m\" or \"2h\"";
    let n = read(d, |t| crate::schedule::parse_duration(t).ok().map(|t| t.whole_seconds() as u64), hint)?;
    n.filter(|n| *n <= 86_400).map(Some).ok_or_else(|| serde::de::Error::custom(format!("write {hint}")))
}

fn depth<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    let hint = "a number from 1 to 8";
    let n = read(d, |t| t.parse().ok(), hint)?;
    n.filter(|n| *n <= crate::subagent::MAX_DEPTH as u64).map(Some).ok_or_else(|| serde::de::Error::custom(format!("write {hint}")))
}

impl LimitsToml {
    /// The lower of each limit.
    pub fn tighten(&mut self, o: &LimitsToml) {
        let min = |a: Option<u64>, b: Option<u64>| a.into_iter().chain(b).min();
        *self = LimitsToml { memory: min(self.memory, o.memory), cpu: min(self.cpu, o.cpu), processes: min(self.processes, o.processes), time: min(self.time, o.time), subagents: min(self.subagents, o.subagents), subagent_depth: min(self.subagent_depth, o.subagent_depth) };
    }

    /// How many subagents a session may start, and how deep they may nest (SUB-4).
    pub fn for_subagents(&self, caps: &LimitsToml) -> (u64, usize) {
        let mut l = LimitsToml { subagents: self.subagents.or(Some(crate::subagent::USUAL.into())), subagent_depth: self.subagent_depth.or(Some(crate::subagent::USUAL_DEPTH as u64)), ..Default::default() };
        l.tighten(caps);
        (l.subagents.unwrap_or(OFF), l.subagent_depth.map_or(crate::subagent::USUAL_DEPTH, |d| d as usize))
    }

    /// What the user wrote over the defaults, but nothing above `caps`.
    pub fn for_commands(&self, caps: &LimitsToml) -> ResourceLimits {
        let d = default();
        let mut l = LimitsToml { memory: self.memory.or(d.memory), cpu: self.cpu.or(d.cpu), processes: self.processes.or(d.processes), time: self.time.or(Some(TIME)), ..Default::default() };
        l.tighten(caps);
        let on = |n: Option<u64>| n.filter(|n| *n != OFF);
        ResourceLimits { memory_bytes: on(l.memory), cpu_secs: on(l.cpu), processes: on(l.processes), longest: Duration::from_secs(l.time.unwrap_or(TIME)), ..Default::default() }.within()
    }
}

/// Limits no ordinary build comes near on this computer.
fn default() -> LimitsToml {
    static ONCE: OnceLock<LimitsToml> = OnceLock::new();
    *ONCE.get_or_init(|| {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
        LimitsToml {
            memory: sys::memory().map(memory_for),
            // A command in the background may run for hours. This is two hours of every core.
            cpu: Some(cores * 2 * 3600),
            // Half of what the system lets the user have, so that one command never takes it all.
            processes: Some((cores * 16).max(1024).min(sys::user_processes().map_or(OFF, |n| (n / 2).max(64)))),
            ..Default::default()
        }
    })
}

/// Three quarters of the memory. A small computer builds with the help of its swap space, so there
/// it is all of it, up to 8 GB.
fn memory_for(total: u64) -> u64 {
    (total / 4 * 3).max(total.min(8 * GB))
}

/// Never ends unless the command goes over a limit. Then everything it started has been ended.
///
/// `over` is set before that, because the caller may notice that the command is gone before this
/// returns.
///
/// `before` is what each of the scratchpads held before the command started.
pub(crate) async fn watch(root: u32, limits: &ResourceLimits, before: Vec<crate::scratch::Usage>, over: Arc<OnceLock<Over>>) {
    tokio::select! {
        _ = watch_every(root, limits, None, over.clone(), Duration::from_millis(500)) => {}
        _ = watch_scratch(root, limits.scratch.clone(), before, over.clone()) => {}
        _ = watch_absent(root, &limits.absent, &over) => {}
    }
}

/// Take away what must not have come to be.
pub(crate) fn undo(absent: &[std::path::PathBuf]) -> Option<Over> {
    let there: Vec<_> = absent.iter().filter(|p| p.symlink_metadata().is_ok()).collect();
    for p in &there {
        let _ = std::fs::remove_file(p).or_else(|_| std::fs::remove_dir_all(p));
    }
    (!there.is_empty()).then_some(Over::Git)
}

async fn watch_absent(root: u32, absent: &[std::path::PathBuf], over: &Arc<OnceLock<Over>>) {
    if root <= 1 || absent.is_empty() {
        return std::future::pending().await;
    }
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if absent.iter().any(|p| p.symlink_metadata().is_ok()) {
            let _ = over.set(Over::Git);
            let _ = tokio::task::spawn_blocking(move || {
                sys::end(root, &sys::look(root, None).pids);
                crate::sandbox::kill_tree(root);
            })
            .await;
            undo(absent);
            return;
        }
    }
}

/// No system limits the size of one folder for a user who is not root, so this looks at it again and
/// again. What a command writes between two looks goes over the limit.
async fn watch_scratch(root: u32, pads: Vec<crate::scratch::Pad>, before: Vec<crate::scratch::Usage>, over: Arc<OnceLock<Over>>) {
    if root <= 1 || pads.is_empty() {
        return std::future::pending().await;
    }
    let mut pause = Duration::from_millis(200);
    loop {
        tokio::time::sleep(pause).await;
        let (pads, before, told) = (pads.clone(), before.clone(), over.clone());
        let looked = tokio::task::spawn_blocking(move || {
            let start = std::time::Instant::now();
            let full = pads.iter().enumerate().find_map(|(i, p)| p.over(before.get(i).copied()));
            if let Some(o) = full {
                let _ = told.set(o);
                sys::end(root, &sys::look(root, None).pids);
                crate::sandbox::kill_tree(root);
            }
            (full.is_some(), start.elapsed())
        });
        let (ended, took) = looked.await.unwrap_or_default();
        if ended {
            return;
        }
        // At most a tenth of the time goes into looking.
        pause = (took * 10).clamp(Duration::from_millis(200), Duration::from_secs(10));
    }
}

/// As for a command, but for a program that runs for hours, such as an MCP server: it is looked at
/// every two seconds while it is far from its limits. `over` is set before it is ended.
pub async fn watch_server(root: u32, limits: &ResourceLimits, over: Arc<OnceLock<Over>>) {
    tokio::select! {
        _ = watch_every(root, limits, None, over.clone(), Duration::from_secs(2)) => {}
        _ = watch_absent(root, &limits.absent, &over) => {}
    }
}

/// As [`watch_server`], for one that answers calls: the processor time counts for each of them.
pub async fn watch_calls(root: u32, limits: &ResourceLimits, calls: Arc<Calls>, over: Arc<OnceLock<Over>>) {
    tokio::select! {
        _ = watch_every(root, limits, Some(calls), over.clone(), Duration::from_secs(2)) => {}
        _ = watch_absent(root, &limits.absent, &over) => {}
    }
}

/// The calls that a server works on. It can run for days, so its processor time counts from the start of the oldest
/// of them. After the last it counts on until the next one, so that a call cannot leave work without a limit behind.
#[derive(Default)]
pub struct Calls(std::sync::Mutex<Ids>);

#[derive(Default)]
struct Ids {
    open: std::collections::BTreeSet<u64>,
    last: u64,
}

/// One call, which is over when this is dropped.
pub struct Call(Arc<Calls>, u64);

impl Calls {
    fn ids(&self) -> std::sync::MutexGuard<'_, Ids> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A call begins.
    pub fn begin(self: &Arc<Self>) -> Call {
        let mut ids = self.ids();
        ids.last += 1;
        let id = ids.last;
        ids.open.insert(id);
        Call(self.clone(), id)
    }

    /// The processor time that counts. `from` holds what had been used when each call was first seen here.
    fn used(&self, from: &mut std::collections::BTreeMap<u64, Duration>, cpu: Duration) -> Duration {
        let ids = self.ids();
        let counts = |id: &u64| ids.open.contains(id) || (ids.open.is_empty() && *id == ids.last);
        for id in ids.open.iter().chain([&ids.last]) {
            from.entry(*id).or_insert(cpu);
        }
        from.retain(|id, _| counts(id) || *id == ids.last);
        cpu.saturating_sub(from.iter().filter(|(id, _)| counts(id)).map(|(_, c)| *c).min().unwrap_or(cpu))
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        self.0.ids().open.remove(&self.1);
    }
}

/// End a program and all it started, as far as they can be found.
pub fn end_all(root: u32) {
    if root > 1 {
        sys::end(root, &sys::look(root, None).pids);
    }
}

#[cfg(unix)]
/// Kill a program that leads its own process group, and its children in that.
pub fn kill_group(pid: u32) {
    // The server leads its own process group, so this reaches its children too.
    // Only called while the leader is still unreaped, so the group ID cannot be reused.
    if let Ok(pid) = i32::try_from(pid) {
        // SAFETY: kill(2) with a negative PID signals a process group; no memory is touched.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
/// Kill a program that leads its own process group, and its children in that.
pub fn kill_group(_pid: u32) {}

/// Whether a child has ended, without collecting it: until that, nothing else can get its process or
/// group ID.
#[cfg(unix)]
pub fn ended(pid: u32) -> bool {
    // SAFETY: `info` is plain numbers, for which zero is valid, and outlives the call.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) == 0 && info.si_pid() != 0
    }
}

/// Run `f` on a thread that never ends. On Linux the sandbox goes away with the thread that started
/// it, and the runtime ends threads that are idle.
pub fn on_lasting_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    type Job = Box<dyn FnOnce() + Send>;
    static JOBS: OnceLock<std::sync::Mutex<std::sync::mpsc::Sender<Job>>> = OnceLock::new();
    let jobs = JOBS.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        std::thread::spawn(move || {
            for job in rx {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            }
        });
        std::sync::Mutex::new(tx)
    });
    let runtime = tokio::runtime::Handle::current();
    let (tx, rx) = std::sync::mpsc::channel();
    let job = Box::new(move || {
        let _in = runtime.enter();
        let _ = tx.send(f());
    });
    let lost = "the thread that starts programs ended";
    jobs.lock().unwrap_or_else(|e| e.into_inner()).send(job).map_err(|_| lost)?;
    rx.recv().map_err(|_| lost.into())
}

async fn watch_every(root: u32, limits: &ResourceLimits, calls: Option<Arc<Calls>>, over: Arc<OnceLock<Over>>, longest: Duration) {
    let l = (limits.memory_bytes, limits.cpu_secs, limits.processes);
    if root <= 1 || l == (None, None, None) {
        return std::future::pending().await;
    }
    let mut pause = Duration::from_millis(100);
    // Its start counts like a call.
    let mut from = std::collections::BTreeMap::from([(0, Duration::ZERO)]);
    loop {
        tokio::time::sleep(pause).await;
        let (told, calls, mut seen) = (over.clone(), calls.clone(), std::mem::take(&mut from));
        let (ended, near);
        ((ended, near), from) = tokio::task::spawn_blocking(move || {
            let mut u = sys::look(root, l.0);
            if let Some(calls) = calls {
                u.cpu = calls.used(&mut seen, u.cpu);
            }
            let over = match l {
                (Some(m), _, _) if u.memory > m => Some(Over::Memory(m)),
                (_, Some(c), _) if u.cpu > Duration::from_secs(c) => Some(Over::Cpu(c)),
                (_, _, Some(p)) if u.pids.len() as u64 > p => Some(Over::Processes(p)),
                _ => None,
            };
            if let Some(o) = over {
                let _ = told.set(o);
                sys::end(root, &u.pids);
                // The slowest case for the caller, which the tests should meet every time.
                #[cfg(test)]
                std::thread::sleep(Duration::from_millis(30));
            }
            ((over.is_some(), l.0.is_some_and(|m| u.memory > m / 2) || l.2.is_some_and(|p| u.pids.len() as u64 > p / 2)), seen)
        })
        .await
        .unwrap_or_default();
        if ended {
            return;
        }
        // Looking takes a few milliseconds, so it is done less often once nothing is near.
        pause = Duration::from_millis(100).max(if near { Duration::ZERO } else { (pause * 2).min(longest) });
    }
}

/// What a command and everything it started use now.
#[derive(Default)]
struct Usage {
    memory: u64,
    /// Including processes that ended, if their parent waited for them.
    cpu: Duration,
    pids: Vec<u32>,
}

#[cfg_attr(not(any(target_os = "macos", target_os = "linux", test)), allow(dead_code))]
#[derive(Clone, Copy)]
struct Process {
    pid: u32,
    parent: u32,
    group: u32,
}

/// The processes in the group of `root`, and those below them, which may have left the group.
#[cfg_attr(not(any(target_os = "macos", target_os = "linux", test)), allow(dead_code))]
fn tree(root: u32, all: &[Process]) -> Vec<u32> {
    let mut found: std::collections::HashSet<u32> = all.iter().filter(|p| p.pid == root || p.group == root).map(|p| p.pid).collect();
    loop {
        let more: Vec<u32> = all.iter().filter(|p| found.contains(&p.parent) && !found.contains(&p.pid)).map(|p| p.pid).collect();
        if more.is_empty() {
            break;
        }
        found.extend(more);
    }
    let own = std::process::id();
    found.into_iter().filter(|p| *p > 1 && *p != own).collect()
}

#[cfg(unix)]
fn end(root: u32, pids: &[u32]) {
    crate::sandbox::kill_tree(root);
    for p in pids.iter().filter_map(|p| i32::try_from(*p).ok()).filter(|p| *p > 1) {
        // SAFETY: kill has no memory-safety preconditions.
        unsafe { libc::kill(p, libc::SIGKILL) };
    }
}

/// Processes the system lets this user have at once.
#[cfg(unix)]
fn user_processes() -> Option<u64> {
    let mut r = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: the struct outlives the call.
    let ok = unsafe { libc::getrlimit(libc::RLIMIT_NPROC, &mut r) } == 0;
    #[allow(clippy::unnecessary_cast)]
    (ok && r.rlim_cur != libc::RLIM_INFINITY).then_some(r.rlim_cur as u64)
}

#[cfg(target_os = "macos")]
mod sys {
    use super::*;
    pub(super) use super::{end, user_processes};
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};

    /// Nanoseconds in a tick, as a fraction.
    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }

    unsafe extern "C" {
        fn mach_timebase_info(info: *mut Timebase) -> i32;
    }

    pub(super) fn memory() -> Option<u64> {
        let (mut n, mut len) = (0u64, size_of::<u64>());
        // SAFETY: the name ends in NUL and `len` is the size of `n`.
        let r = unsafe { libc::sysctlbyname(c"hw.memsize".as_ptr(), (&raw mut n).cast(), &mut len, std::ptr::null_mut(), 0) };
        (r == 0 && n > 0).then_some(n)
    }

    fn all() -> Vec<Process> {
        // SAFETY: a null buffer asks for the count.
        let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) }.max(0) as usize;
        // Some may start in between.
        let mut pids = vec![0i32; n + 256];
        // SAFETY: the size given is that of the buffer.
        let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast::<c_void>(), (pids.len() * size_of::<i32>()) as i32) };
        pids.truncate(n.max(0) as usize);
        pids.into_iter()
            .filter_map(|pid| {
                const LEN: i32 = size_of::<libc::proc_bsdshortinfo>() as i32;
                // SAFETY: plain numbers, for which zero is valid; the size given is that of the struct.
                let (i, got) = unsafe {
                    let mut i: libc::proc_bsdshortinfo = zeroed();
                    let got = libc::proc_pidinfo(pid, libc::PROC_PIDT_SHORTBSDINFO, 0, (&raw mut i).cast(), LEN);
                    (i, got)
                };
                (got == LEN).then_some(Process { pid: i.pbsi_pid, parent: i.pbsi_ppid, group: i.pbsi_pgid })
            })
            .collect()
    }

    pub(super) fn look(root: u32, _: Option<u64>) -> Usage {
        let mut u = Usage { pids: tree(root, &all()), ..Default::default() };
        let mut ticks = 0u64;
        for pid in &u.pids {
            // SAFETY: plain numbers, for which zero is valid, in the form version 2 asks for.
            let r = unsafe {
                let mut r: libc::rusage_info_v2 = zeroed();
                (libc::proc_pid_rusage(*pid as i32, libc::RUSAGE_INFO_V2, (&raw mut r).cast()) == 0).then_some(r)
            };
            // Programs of other users, such as sudo, do not say.
            let Some(r) = r else { continue };
            // What Activity Monitor shows: with compressed and swapped memory, and what processes share once.
            u.memory += r.ri_phys_footprint;
            ticks += r.ri_user_time + r.ri_system_time + r.ri_child_user_time + r.ri_child_system_time;
        }
        let mut t = Timebase { numer: 0, denom: 0 };
        // SAFETY: the struct outlives the call.
        unsafe {
            mach_timebase_info(&mut t);
        }
        u.cpu = Duration::from_nanos((u128::from(ticks) * u128::from(t.numer) / u128::from(t.denom.max(1))) as u64);
        u
    }
}

#[cfg(target_os = "linux")]
mod sys {
    use super::*;
    pub(super) use super::{end, user_processes};
    use std::fs::read_to_string;

    /// The sum of the named lines, which are in kB.
    fn kb(text: &str, names: &[&str]) -> u64 {
        let of = |l: &str| l.split_once(':').filter(|(k, _)| names.contains(k)).and_then(|(_, v)| v.split_whitespace().next()?.parse::<u64>().ok());
        text.lines().filter_map(of).sum::<u64>() * 1024
    }

    /// Of the computer, or of the container.
    pub(super) fn memory() -> Option<u64> {
        let all = kb(&read_to_string("/proc/meminfo").ok()?, &["MemTotal"]);
        let own = ["/sys/fs/cgroup/memory.max", "/sys/fs/cgroup/memory/memory.limit_in_bytes"].iter().find_map(|f| read_to_string(f).ok()?.trim().parse::<u64>().ok());
        Some(own.map_or(all, |o| o.min(all))).filter(|n| *n > 0)
    }

    pub(super) fn look(root: u32, limit: Option<u64>) -> Usage {
        let mut all = vec![];
        let mut ticks = std::collections::HashMap::new();
        for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            let Ok(stat) = read_to_string(format!("/proc/{pid}/stat")) else { continue };
            // The name before the last bracket may hold anything.
            let f: Vec<&str> = stat.rsplit_once(')').map_or("", |s| s.1).split_whitespace().collect();
            let n = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            if f.first() == Some(&"Z") {
                continue;
            }
            all.push(Process { pid, parent: n(1) as u32, group: n(2) as u32 });
            ticks.insert(pid, n(11) + n(12) + n(13) + n(14));
        }
        let mut u = Usage { pids: tree(root, &all), ..Default::default() };
        // SAFETY: sysconf has no preconditions.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
        u.cpu = Duration::from_millis(u.pids.iter().filter_map(|p| ticks.get(p)).sum::<u64>() * 1000 / hz);
        let sum = |file: &str, names: &[&str]| u.pids.iter().map(|p| read_to_string(format!("/proc/{p}/{file}")).map(|t| kb(&t, names))).collect::<Vec<_>>();
        // This counts what processes share, such as after a fork, for each of them. It is quick to read.
        let rough = sum("status", &["RssAnon", "RssShmem", "VmSwap"]);
        u.memory = rough.iter().flatten().sum();
        if limit.is_some_and(|l| u.memory > l) {
            // This counts it once, and takes the kernel longer. Without it, what is known counts.
            let exact = sum("smaps_rollup", &["Pss_Anon", "Pss_Shmem", "SwapPss"]);
            u.memory = exact.into_iter().zip(rough).map(|(e, r)| e.ok().filter(|e| *e > 0).or(r.ok()).unwrap_or(0)).sum();
        }
        u
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod sys {
    use super::*;
    #[cfg(unix)]
    pub(super) use super::{end, user_processes};

    pub(super) fn memory() -> Option<u64> {
        None
    }
    pub(super) fn look(_: u32, _: Option<u64>) -> Usage {
        Usage::default()
    }
    #[cfg(not(unix))]
    pub(super) fn end(_: u32, _: &[u32]) {}
    #[cfg(not(unix))]
    pub(super) fn user_processes() -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processor_time_of_a_server_counts_for_each_call() {
        let (calls, mut from) = (Arc::new(Calls::default()), std::collections::BTreeMap::from([(0, Duration::ZERO)]));
        let mut used = |cpu| calls.used(&mut from, Duration::from_secs(cpu)).as_secs();
        assert_eq!(used(3), 3, "its start");
        let one = calls.begin();
        assert_eq!((used(5), used(9)), (0, 4));
        let two = calls.begin();
        assert_eq!((used(10), used(12)), (5, 7), "the oldest that runs");
        drop(one);
        assert_eq!(used(13), 3);
        drop(two);
        assert_eq!(used(20), 10, "what it left behind");
        // Over before anybody looked.
        drop(calls.begin());
        assert_eq!((used(21), used(24)), (0, 3));
    }

    fn written(t: &str) -> Result<LimitsToml, String> {
        toml::from_str(t).map_err(|e: toml::de::Error| e.message().to_string())
    }

    #[test]
    fn limits_are_read_as_people_write_them() {
        let l = written("memory = \"6 GB\"\ncpu = \"90m\"\nprocesses = 300").unwrap();
        assert_eq!(l, LimitsToml { memory: Some(6 * GB), cpu: Some(5400), processes: Some(300), ..Default::default() });
        assert_eq!(written("memory = \"500MB\"").unwrap().memory, Some(500 << 20));
        assert_eq!(written("memory = \"off\"").unwrap().for_commands(&LimitsToml::default()).memory_bytes, None);
        for bad in ["memory = \"6\"", "memory = \"lots\"", "memory = 0", "memory = -1", "cpu = \"soon\"", "processes = \"many\"", "disk = 1", "time = \"off\"", "time = \"2d\"", "subagent_depth = 9", "subagent_depth = \"off\""] {
            assert!(written(bad).is_err(), "{bad}");
        }
        assert!(written("memory = \"lots\"").unwrap_err().contains("6 GB"));
    }

    #[test]
    fn only_the_user_raises_a_limit() {
        let user = LimitsToml { memory: Some(100 * GB), ..Default::default() };
        assert_eq!(user.for_commands(&LimitsToml::default()).memory_bytes, Some(100 * GB));
        let cap = |m| LimitsToml { memory: Some(m), ..Default::default() };
        assert_eq!(user.for_commands(&cap(OFF)).memory_bytes, Some(100 * GB), "a cap does not raise");
        assert_eq!(user.for_commands(&cap(GB)).memory_bytes, Some(GB));
        assert_eq!(cap(OFF).for_commands(&cap(GB)).memory_bytes, Some(GB), "nor does \"off\" get past it");
        // The same for the time a command may ask for, and for subagents.
        let of = |t: &str| written(t).unwrap();
        let none = LimitsToml::default();
        let secs = |l: LimitsToml, cap: &LimitsToml| (l.for_commands(cap).longest.as_secs(), l.for_commands(cap).wall.as_secs());
        assert_eq!((secs(none, &none), secs(of("time = \"2h\""), &none)), ((600, 120), (7200, 120)));
        assert_eq!((secs(of("time = \"2h\""), &of("time = \"20m\"")), secs(none, &of("time = 30"))), ((1200, 120), (30, 30)));
        assert_eq!((none.for_subagents(&none), of("subagents = \"off\"\nsubagent_depth = 5").for_subagents(&none)), ((16, 3), (OFF, 5)));
        assert_eq!((of("subagents = 40").for_subagents(&of("subagents = 20\nsubagent_depth = 1")), none.for_subagents(&of("subagents = 99"))), ((20, 1), (16, 3)));
    }

    #[test]
    fn defaults_fit_the_computer() {
        assert_eq!([2, 8, 16, 64].map(|n| memory_for(n * GB) / GB), [2, 8, 12, 48]);
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            let l = LimitsToml::default().for_commands(&LimitsToml::default());
            assert!(l.memory_bytes.unwrap() > GB / 2 && l.processes.unwrap() >= 64 && l.cpu_secs.unwrap() >= 7200, "{l:?}");
        }
    }

    #[test]
    fn a_tree_has_those_who_left_the_group_and_no_others() {
        let p = |pid, parent, group| Process { pid, parent, group };
        // 13 made a group of its own, 14 lost its parent, 20 is somebody else's.
        let all = [p(1, 0, 1), p(10, 5, 10), p(12, 10, 10), p(13, 12, 13), p(14, 1, 10), p(15, 13, 13), p(20, 5, 20)];
        let mut found = tree(10, &all);
        found.sort_unstable();
        assert_eq!(found, [10, 12, 13, 14, 15]);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    mod running {
        use super::*;
        use crate::sandbox::{allowlisted_env, run_command, CommandSpec, ExecOutput};

        async fn sh(script: &str, limits: ResourceLimits) -> ExecOutput {
            let cmd = CommandSpec { program: "/bin/sh".into(), args: vec!["-c".into(), script.into()], cwd: std::env::temp_dir(), env: allowlisted_env(&[]), stdin: None, after_kill: None };
            run_command(&cmd, &ResourceLimits { wall: Duration::from_secs(20), ..limits }, &Default::default(), None).await.unwrap()
        }

        fn mb(n: u64) -> ResourceLimits {
            ResourceLimits { memory_bytes: Some(n << 20), ..Default::default() }
        }

        const HOLD: &str = "import sys, time; b = b'x' * (int(sys.argv[1]) << 20); time.sleep(15)";

        #[tokio::test]
        async fn memory_is_counted_over_all_the_command_started() {
            // Each is under the limit. One is in a session of its own.
            let two = format!("echo start; python3 -c \"{HOLD}\" 40 & python3 -c \"import os; os.setsid(); {HOLD}\" 40 & wait");
            let t = std::time::Instant::now();
            let out = sh(&two, mb(70)).await;
            assert_eq!((out.over, out.timed_out, out.output.as_str()), (Some(Over::Memory(70 << 20)), false, "start\n"));
            assert!(t.elapsed() < Duration::from_secs(12), "both are gone, or the output would still be open");
        }

        #[tokio::test]
        async fn memory_shared_after_a_fork_counts_once() {
            let fork = "import os, time\nb = b'x' * (40 << 20)\nfor _ in range(4):\n  if os.fork() == 0: time.sleep(1.5); os._exit(0)\nfor _ in range(4): os.wait()\nprint('fine')";
            let out = sh(&format!("python3 -c \"{fork}\""), mb(130)).await;
            assert_eq!((out.over, out.output.as_str()), (None, "fine\n"));
        }

        #[tokio::test]
        async fn a_file_that_must_not_be_there_ends_the_command_and_goes() {
            let t = tempfile::tempdir().unwrap();
            let (file, folder) = (t.path().join("a"), t.path().join("b"));
            let l = || ResourceLimits { absent: vec![file.clone(), folder.clone()], ..Default::default() };
            let began = std::time::Instant::now();
            let out = sh(&format!("echo x > '{}'; sleep 15; echo end", file.display()), l()).await;
            assert_eq!((out.over, out.output.as_str(), file.exists()), (Some(Over::Git), "", false));
            assert!(began.elapsed() < Duration::from_secs(8));
            // Also when the command is over before anybody looks.
            let out = sh(&format!("mkdir '{}'", folder.display()), l()).await;
            assert_eq!((out.over, folder.exists()), (Some(Over::Git), false));
            assert_eq!(sh("true", l()).await.over, None);
        }

        #[tokio::test]
        async fn processes_and_processor_time_are_limited() {
            let many = sh("for i in 1 2 3 4 5 6 7 8; do sleep 15 & done; wait", ResourceLimits { processes: Some(5), ..Default::default() });
            let busy = sh("(while :; do :; done) & while :; do :; done", ResourceLimits { cpu_secs: Some(1), ..Default::default() });
            let (many, busy) = tokio::join!(many, busy);
            assert_eq!((many.over, busy.over), (Some(Over::Processes(5)), Some(Over::Cpu(1))));
        }

        #[tokio::test]
        async fn the_limit_is_named_even_when_the_command_is_gone_first() {
            // Ending a command closes its output, which may be noticed before the watcher returns.
            for _ in 0..3 {
                let all = (0..5).map(|_| sh("sleep 15 & sleep 15 & sleep 15 & wait", ResourceLimits { processes: Some(2), ..Default::default() }));
                for out in futures::future::join_all(all).await {
                    assert_eq!((out.over, out.status), (Some(Over::Processes(2)), None));
                }
            }
        }
    }
}
