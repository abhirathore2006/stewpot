//! OS-native sandbox backends for Stewpot (SBX-1, SBX-2, SBX-5, SBX-7, POL-5, SEC-3).
//!
//! - [`SeatbeltSandbox`] (`seatbelt`): macOS, through `/usr/bin/sandbox-exec`.
//! - [`BubblewrapSandbox`] (`bubblewrap`): Linux, through `bwrap`.
//! - [`ProgramSandbox`] (`program`): a program of the user or the administrator.
//! - [`ContainerSandbox`] (`container`): a container of Docker or Podman for each command.
//! - [`HostFilterProxy`]: the egress filter that enforces `NetworkAccess::Hosts`.
//! - [`detect`] picks the best backend for this machine and [`availability_report`] says
//!   what is and is not available.
//!
//! Both backends only rewrite the command; `stewpot_core::sandbox::run_command` then runs it
//! with the allowlisted environment the caller built (SEC-3; the backends add only the proxy
//! variables) and enforces the time, CPU and output limits (SBX-6).
//!
//! Out of scope for this crate: there is no Windows backend yet (SBX-2 leaves it open; the
//! gap is reported by [`availability_report`], per P-10), and none that runs commands on another
//! computer. More plug in through the same `stewpot_core::sandbox::Sandbox` trait.

#![warn(missing_docs)]

mod bubblewrap;
mod container;
mod intercept;
#[cfg(target_os = "linux")]
mod netns;
mod paths;
mod program;
mod proxy;
mod search;
mod seatbelt;
#[cfg(target_os = "linux")]
mod seccomp;

use std::sync::Arc;

use stewpot_core::sandbox::{NoSandbox, Sandbox};

pub use bubblewrap::{find_bwrap, BubblewrapSandbox};
pub use container::{Container, ContainerSandbox};
pub use paths::canonicalize_lossy;
pub use program::ProgramSandbox;
#[cfg(fuzzing)]
pub use proxy::fuzz_request;
pub use proxy::{HostAllowlist, HostFilterProxy, ProxyHandle, ProxyPool, PROXY_USER};
pub use seatbelt::{build_profile as seatbelt_profile, sbpl_string, SeatbeltSandbox, SANDBOX_EXEC};

/// Check that `bwrap` can actually create a sandbox here, with the mounts every command gets:
/// a host may forbid user namespaces, and a container also a fresh `/proc`.
#[cfg(target_os = "linux")]
fn bwrap_works(sb: &BubblewrapSandbox) -> Result<(), String> {
    let out = std::process::Command::new(sb.program())
        .args(["--die-with-parent", "--unshare-all", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--", "true"])
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// The best backend available on this machine.
///
/// macOS: `seatbelt` when `/usr/bin/sandbox-exec` exists. Linux: `bubblewrap` when `bwrap`
/// is on PATH and can create a sandbox. Otherwise `none`, which does not confine anything;
/// the caller must then warn and require acknowledgement (SBX-7).
pub fn detect() -> Arc<dyn Sandbox> {
    #[cfg(target_os = "macos")]
    if SeatbeltSandbox::is_available() {
        return Arc::new(SeatbeltSandbox::new());
    }
    #[cfg(target_os = "linux")]
    if let Some(sb) = BubblewrapSandbox::detect() {
        if bwrap_works(&sb).is_ok() {
            return Arc::new(sb);
        }
    }
    Arc::new(NoSandbox)
}

/// Why commands cannot be confined here and what to do about it, or `None` when they can.
pub fn problem() -> Option<String> {
    if detect().is_enforcing() {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let why = match BubblewrapSandbox::detect() {
            Some(sb) => bwrap_works(&sb).err().unwrap_or_default(),
            None => "`bwrap` is not installed; install the `bubblewrap` package".into(),
        };
        let container = ["/.dockerenv", "/run/.containerenv"].iter().any(|p| std::path::Path::new(p).exists());
        let help = if container {
            "This container may not create the sandbox that agents' commands run in. Start it with the security options \
             in docker/compose.yaml, and on Ubuntu or Debian also docker/compose.apparmor.yaml. If the host does not allow them, use another host. Do not use --privileged: it \
             takes away the container's own protection."
        } else {
            "Agents' commands run in a sandbox made of user namespaces, which this system does not allow."
        };
        Some(format!("{help}\nWhat the system said: {why}"))
    }
    #[cfg(not(target_os = "linux"))]
    Some("There is no sandbox for agents' commands on this system.".into())
}

/// A human-readable description of which sandbox backends are and are not available here.
///
/// Meant to be shown at session start (SBX-7). Gaps are stated, not hidden (P-10).
pub fn availability_report() -> String {
    let mut lines = vec![format!("Sandbox backends on {} ({}):", std::env::consts::OS, std::env::consts::ARCH)];

    if cfg!(target_os = "macos") {
        if SeatbeltSandbox::is_available() {
            lines.push(format!("  seatbelt: available ({SANDBOX_EXEC})"));
        } else {
            lines.push(format!("  seatbelt: NOT available ({SANDBOX_EXEC} is missing)"));
        }
    } else {
        lines.push("  seatbelt: not applicable (macOS only)".into());
    }

    #[cfg(target_os = "linux")]
    match BubblewrapSandbox::detect() {
        Some(sb) => match bwrap_works(&sb) {
            Ok(()) => lines.push(format!("  bubblewrap: available ({})", sb.program().display())),
            Err(e) => lines.push(format!(
                "  bubblewrap: installed at {} but NOT usable (user namespaces disabled?): {e}",
                sb.program().display()
            )),
        },
        None => lines.push("  bubblewrap: NOT available (install the `bubblewrap` package to get `bwrap`)".into()),
    }
    #[cfg(not(target_os = "linux"))]
    lines.push("  bubblewrap: not applicable (Linux only)".into());

    if cfg!(target_os = "windows") {
        lines.push("  windows: NO sandbox backend exists yet; commands run unconfined".into());
    } else {
        lines.push("  windows: no backend exists yet (not relevant on this OS)".into());
    }
    lines.push("  container: with an image that you name (see https://abhirathore2006.github.io/stewpot/sandbox.html)".into());
    if cfg!(target_os = "linux") && bubblewrap::find_program("nsenter").is_none() {
        lines.push("  note: `nsenter` (util-linux) is missing, so commands limited to certain hosts cannot run".into());
    }

    let chosen = detect();
    if chosen.is_enforcing() {
        lines.push(format!("Selected backend: {}", chosen.name()));
    } else {
        lines.push(format!(
            "Selected backend: {} -- commands are NOT confined; explicit acknowledgement is required before auto or dangerous mode",
            chosen.name()
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_mentions_every_backend_and_the_choice() {
        let r = availability_report();
        for needle in ["seatbelt", "bubblewrap", "windows", "container", "Selected backend"] {
            assert!(r.contains(needle), "report lacks {needle}:\n{r}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn detect_picks_seatbelt_on_macos() {
        let sb = detect();
        assert_eq!(sb.name(), "seatbelt");
        assert!(sb.is_enforcing());
        assert!(availability_report().contains("seatbelt: available"));
    }
}
