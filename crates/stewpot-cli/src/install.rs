//! `stewpot service install`, `status`, `restart` and `uninstall`: the service as something the
//! system starts. A launchd agent on macOS, a systemd user unit on Linux; both run as the user,
//! without root.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use clap::{ArgAction, ArgMatches, Command, Subcommand, ValueHint};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{setup, Common, ServiceArgs};

const LABEL: &str = "io.github.abhirathore2006.stewpot";
const UNIT: &str = "stewpot.service";
/// How the line starts that says a file is ours. What follows is JSON.
const MARK: &str = "stewpot-service ";
/// How large the log gets before it starts anew. One older file is kept.
const LOG_MAX: u64 = 5 << 20;
/// Longer than the 20 s the service gives running turns to finish their step.
const STOP_WAIT: Duration = Duration::from_secs(35);
/// Settings that are neither secret nor an option, and that the system would not pass on.
const KEPT_ENV: &[&str] = &["PATH", "LANG", "LC_ALL", "LC_CTYPE", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "STEWPOT_MODEL"];

#[derive(Subcommand)]
pub enum ServiceCmd {
    /// Let the system start the service when you sign in, and again after a crash.
    ///
    /// Takes the options of `stewpot service` and keeps them. Shows the file it writes and asks
    /// first. Run it again to change the options; without any, it keeps those from before.
    Install {
        #[command(flatten)]
        service: Box<ServiceArgs>,
        /// Do not ask.
        #[arg(long, short)]
        yes: bool,
        /// Only show the file.
        #[arg(long, conflicts_with = "yes")]
        dry_run: bool,
        /// Also replace a file of Stewpot's that was changed by hand.
        #[arg(long)]
        discard_changes: bool,
    },
    /// Say whether it is installed and runs, with which options, and where its log is.
    ///
    /// Exits with an error if it does not run.
    Status,
    /// Stop and start it, such as after an update or a new model key.
    Restart,
    /// Stop it and remove its file. Sessions, settings and the log stay.
    Uninstall {
        /// Also remove a file of Stewpot's that was changed by hand.
        #[arg(long)]
        discard_changes: bool,
    },
}

/// What the system is to start.
#[derive(Clone, Debug, PartialEq)]
struct Plan {
    program: PathBuf,
    /// After the program, `service` first.
    args: Vec<String>,
    env: Vec<(String, String)>,
    log: PathBuf,
    data_dir: PathBuf,
}

#[derive(Debug, PartialEq)]
enum Found {
    Nothing,
    /// Ours, and as we wrote it.
    Ours(Plan),
    /// Ours, and somebody changed it since.
    Changed(Plan),
    NotOurs,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Manager {
    Launchd,
    Systemd,
}

#[derive(Debug, Default, PartialEq)]
struct State {
    loaded: bool,
    pid: Option<u32>,
    /// How the last run ended, if one did.
    ended: Option<String>,
}

impl Plan {
    fn info(&self) -> Value {
        json!({"program": self.program, "args": self.args, "env": self.env, "log": self.log, "data_dir": self.data_dir})
    }

    fn from_info(v: &Value) -> Option<Plan> {
        let take = |k: &str| serde_json::from_value(v[k].clone()).ok();
        Some(Plan {
            program: take("program")?,
            data_dir: take("data_dir")?,
            log: take("log")?,
            args: serde_json::from_value(v["args"].clone()).ok()?,
            env: serde_json::from_value(v["env"].clone()).ok()?,
        })
    }

    /// The options the user chose: without `service` and the log file, which we add.
    fn options(&self) -> Vec<String> {
        self.args.iter().skip(1).filter(|a| !a.starts_with("--log-file=")).cloned().collect()
    }
}

impl Manager {
    fn here() -> Result<Manager> {
        match std::env::consts::OS {
            "macos" => Ok(Manager::Launchd),
            "linux" => Ok(Manager::Systemd),
            _ => bail!("this works on macOS and Linux only; elsewhere, let your system's own tools start `stewpot service`"),
        }
    }

    fn file(self) -> Result<PathBuf> {
        let home = dirs::home_dir().context("no home folder")?;
        Ok(match self {
            Manager::Launchd => home.join("Library/LaunchAgents").join(format!("{LABEL}.plist")),
            Manager::Systemd => {
                let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
                config.unwrap_or_else(|| home.join(".config")).join("systemd/user").join(UNIT)
            }
        })
    }

    /// The whole file for `plan`.
    fn render(self, plan: &Plan) -> Result<String> {
        let mut all = vec![plan.program.to_str().context("the path of the program is not UTF-8")?.to_string()];
        all.extend(plan.args.iter().cloned());
        if all.iter().chain(plan.env.iter().map(|(_, v)| v)).any(|s| s.chars().any(char::is_control)) {
            bail!("an option or path has a line break or another control character in it");
        }
        let body = match self {
            Manager::Launchd => plist(&all, &plan.env),
            Manager::Systemd => unit(&all, &plan.env)?,
        };
        let mut info = plan.info();
        info["sum"] = json!(sum(&body));
        // Two dashes may not be in an XML comment.
        let info = info.to_string().replace("--", "-\\u002d");
        let (head, rest) = body.split_once('\n').unwrap_or((&body, ""));
        let note = "Made by `stewpot service install`. Run that again instead of changing this file.";
        Ok(match self {
            Manager::Launchd => format!("{head}\n<!-- {note} -->\n<!-- {MARK}{info} -->\n{rest}"),
            Manager::Systemd => format!("{head}\n# {note}\n# {MARK}{info}\n{rest}"),
        })
    }

    fn run(self, args: &[&str]) -> Result<std::process::Output> {
        let program = if self == Manager::Launchd { "launchctl" } else { "systemctl" };
        let mut c = std::process::Command::new(program);
        if self == Manager::Systemd {
            c.arg("--user");
        }
        c.args(args).stdin(std::process::Stdio::null()).output().with_context(|| format!("could not run {program}"))
    }

    fn must(self, args: &[&str]) -> Result<()> {
        let o = self.run(args)?;
        if !o.status.success() {
            let program = if self == Manager::Launchd { "launchctl" } else { "systemctl --user" };
            bail!("`{program} {}` failed: {}", args.join(" "), crate::one_line(&said(&o)));
        }
        Ok(())
    }

    /// Fail when there is nobody here who could start the service.
    fn usable(self) -> Result<()> {
        if self == Manager::Systemd {
            let o = self.run(&["show", "--property=Version"]);
            let why = match &o {
                Ok(o) if o.status.success() => return Ok(()),
                Ok(o) => crate::one_line(&said(o)),
                Err(e) => format!("{e:#}"),
            };
            bail!("systemd does not answer for your user here ({why}). Sign in as this user directly, not through sudo or su; without systemd, let your system's own tools start `stewpot service`");
        }
        Ok(())
    }

    fn state(self) -> Result<State> {
        Ok(match self {
            Manager::Launchd => {
                let o = self.run(&["print", &target()])?;
                if o.status.success() { launchd_state(&String::from_utf8_lossy(&o.stdout)) } else { State::default() }
            }
            Manager::Systemd => {
                let o = self.run(&["show", UNIT, "--property=LoadState,ActiveState,MainPID,Result,ExecMainStatus"])?;
                systemd_state(&String::from_utf8_lossy(&o.stdout))
            }
        })
    }

    fn stop(self) -> Result<()> {
        match self {
            Manager::Launchd => {
                if !self.state()?.loaded {
                    return Ok(());
                }
                let o = self.run(&["bootout", &target()])?;
                let end = Instant::now() + STOP_WAIT;
                // It may return before the process has ended.
                while self.state()?.loaded {
                    if Instant::now() > end {
                        bail!("launchd did not stop the service: {}", crate::one_line(&said(&o)));
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
                Ok(())
            }
            Manager::Systemd => self.must(&["stop", UNIT]),
        }
    }

    /// Start it with the file as it is now, also if it runs.
    fn start(self, file: &Path) -> Result<()> {
        match self {
            Manager::Launchd => {
                self.stop()?;
                self.must(&["enable", &target()])?;
                self.must(&["bootstrap", &domain(), file.to_str().context("the home folder is not UTF-8")?])
            }
            Manager::Systemd => {
                self.must(&["daemon-reload"])?;
                self.must(&["enable", UNIT])?;
                self.must(&["restart", UNIT])
            }
        }
    }
}

#[cfg(unix)]
fn uid() -> u32 {
    // SAFETY: no arguments, and it cannot fail.
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn uid() -> u32 {
    1
}

fn domain() -> String {
    format!("gui/{}", uid())
}

fn target() -> String {
    format!("{}/{LABEL}", domain())
}

fn said(o: &std::process::Output) -> String {
    let e = String::from_utf8_lossy(&o.stderr);
    if e.trim().is_empty() { String::from_utf8_lossy(&o.stdout).trim().into() } else { e.trim().into() }
}

fn sum(body: &str) -> String {
    Sha256::digest(body).iter().map(|b| format!("{b:02x}")).collect()
}

/// What a file is. `text` is all of it.
fn read(text: &str) -> Found {
    // Only where we put it, so that a file which merely mentions us is not taken for ours.
    let Some(line) = text.lines().nth(2) else { return Found::NotOurs };
    let info = line.trim_start_matches("<!-- ").trim_start_matches("# ").trim_end_matches(" -->");
    let info = info.strip_prefix(MARK).and_then(|i| serde_json::from_str::<Value>(i).ok());
    let Some((info, plan)) = info.and_then(|i| Plan::from_info(&i).map(|p| (i, p))) else { return Found::NotOurs };
    let note = text.lines().nth(1).unwrap_or("");
    let body = text.replacen(&format!("{note}\n{line}\n"), "", 1);
    if info["sum"] == json!(sum(&body)) && [Manager::Launchd, Manager::Systemd].iter().any(|m| m.render(&plan).is_ok_and(|t| t == text)) {
        Found::Ours(plan)
    } else {
        Found::Changed(plan)
    }
}

fn find(file: &Path) -> Result<Found> {
    match std::fs::symlink_metadata(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Found::Nothing),
        Err(e) => return Err(e).with_context(|| file.display().to_string()),
        // We never write a link, and what it leads to is somebody else's.
        Ok(m) if !m.is_file() => return Ok(Found::NotOurs),
        Ok(_) => {}
    }
    Ok(read(&String::from_utf8_lossy(&std::fs::read(file).with_context(|| file.display().to_string())?)))
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn plist(all: &[String], env: &[(String, String)]) -> String {
    let args: String = all.iter().map(|a| format!("    <string>{}</string>\n", xml(a))).collect();
    let env: String = env.iter().map(|(k, v)| format!("    <key>{}</key><string>{}</string>\n", xml(k), xml(v))).collect();
    // After a crash launchd waits until 30 s have passed since the last start.
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
{args}  </array>
  <key>EnvironmentVariables</key>
  <dict>
{env}  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key><false/>
  </dict>
  <key>ThrottleInterval</key><integer>30</integer>
  <key>ExitTimeOut</key><integer>30</integer>
</dict>
</plist>
"#
    )
}

fn unit(all: &[String], env: &[(String, String)]) -> Result<String> {
    // systemd reads the program's own path by other rules than the options after it.
    if all[0].contains(['"', '\'', '\\', '$']) {
        bail!("systemd cannot start a program at {}; move it to a folder without quotes, $ or \\ in its name", all[0]);
    }
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%"));
    let exec: Vec<String> = all.iter().map(|a| quote(a).replace('$', "$$")).collect();
    let env: String = env.iter().map(|(k, v)| format!("Environment={}\n", quote(&format!("{k}={v}")))).collect();
    // The pause between starts grows from 5 s to 5 minutes; before systemd 254 it stays at 5 s.
    Ok(format!(
        "[Unit]
Description=Stewpot
StartLimitIntervalSec=0

[Service]
ExecStart={}
{env}Restart=on-failure
RestartSec=5
RestartSteps=6
RestartMaxDelaySec=300
KillMode=mixed
TimeoutStopSec=30

[Install]
WantedBy=default.target
",
        exec.join(" ")
    ))
}

fn launchd_state(text: &str) -> State {
    let field = |k: &str| text.lines().find_map(|l| l.trim().strip_prefix(k)?.trim_start().strip_prefix('=').map(|v| v.trim().to_string()));
    State {
        loaded: true,
        pid: field("pid").and_then(|p| p.parse().ok()),
        ended: field("last exit code").filter(|c| c != "(never exited)").map(|c| format!("exit code {c}")).or_else(|| field("last terminating signal").map(|s| format!("signal {s}"))),
    }
}

fn systemd_state(text: &str) -> State {
    let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('=')).unwrap_or("");
    let result = field("Result");
    State {
        loaded: field("LoadState") == "loaded" && !matches!(field("ActiveState"), "inactive" | ""),
        pid: field("MainPID").parse().ok().filter(|p| *p != 0),
        ended: (!matches!(result, "" | "success")).then(|| format!("{result}, status {}", field("ExecMainStatus"))),
    }
}

/// The options given to `stewpot service install`, as the service is to get them: from the command
/// line and from the variables that stand for options. Paths become absolute.
fn chosen(mut cli: Command, m: &ArgMatches) -> Result<Vec<String>> {
    use clap::parser::ValueSource::{CommandLine, EnvVariable};
    cli.build();
    let none = "the command itself";
    let cmd = cli.find_subcommand("service").and_then(|c| c.find_subcommand("install")).context(none)?;
    let m = m.subcommand_matches("service").and_then(|m| m.subcommand_matches("install")).context(none)?;
    let mut out = vec![];
    for a in cmd.get_arguments() {
        let id = a.get_id().as_str();
        let Some(long) = a.get_long() else { continue };
        if matches!(id, "yes" | "dry_run" | "discard_changes" | "log_file" | "remote" | "help" | "version") || !matches!(m.value_source(id), Some(CommandLine | EnvVariable)) {
            continue;
        }
        if matches!(a.get_action(), ArgAction::SetTrue) {
            if m.get_flag(id) {
                out.push(format!("--{long}"));
            }
            continue;
        }
        for v in m.get_raw(id).into_iter().flatten() {
            let v = if a.get_value_hint() == ValueHint::AnyPath { std::path::absolute(v)?.into_os_string() } else { v.to_os_string() };
            let v = v.into_string().map_err(|v| anyhow::anyhow!("--{long} is not UTF-8: {}", v.to_string_lossy()))?;
            if v.split_once("://").is_some_and(|(_, rest)| rest.split(['/', '?', '#']).next().is_some_and(|host| host.contains('@'))) {
                bail!("the address in --{long} has a user name or password in it, and this file is no place for one");
            }
            out.push(format!("--{long}={v}"));
        }
    }
    Ok(out)
}

/// This program as the user started it. A package manager keeps a link at the same place while
/// what it leads to changes with each version, so the link is the better path.
fn this_program() -> Result<PathBuf> {
    let me = std::env::current_exe()?;
    let real = std::fs::canonicalize(&me)?;
    let typed = std::env::args_os().next().map(PathBuf::from).unwrap_or_default();
    let candidates: Vec<PathBuf> = if typed.components().count() > 1 {
        vec![std::path::absolute(&typed)?]
    } else {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).filter(|d| d.is_absolute()).map(|d| d.join(&typed)).collect()
    };
    Ok(candidates.into_iter().find(|c| std::fs::canonicalize(c).is_ok_and(|c| c == real)).unwrap_or(me))
}

fn environment() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = KEPT_ENV.iter().filter_map(|k| Some((k.to_string(), std::env::var(k).ok()?))).filter(|(_, v)| !v.is_empty()).collect();
    if let Some((_, path)) = env.iter_mut().find(|(k, _)| k == "PATH") {
        // A relative folder would mean another one in each project an agent works in.
        let absolute: Vec<PathBuf> = std::env::split_paths(&*path).filter(|d| d.is_absolute()).collect();
        *path = std::env::join_paths(absolute).ok().and_then(|p| p.into_string().ok()).unwrap_or_default();
    }
    // Nobody watches the service start, so it does not start without a sandbox unless told to.
    let off = std::env::var("STEWPOT_REQUIRE_SANDBOX").is_ok_and(|v| !v.trim().is_empty()) && !setup::sandbox_required();
    env.push(("STEWPOT_REQUIRE_SANDBOX".into(), if off { "0" } else { "1" }.into()));
    env
}

/// Variables that work in this shell, and that the service will not have.
fn left_out() -> Vec<String> {
    let mut names: Vec<String> = std::env::vars_os()
        .filter(|(_, v)| !v.is_empty())
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|k| ["ANTHROPIC_", "OPENAI_", "STEWPOT_"].iter().any(|p| k.starts_with(p)))
        .filter(|k| !KEPT_ENV.contains(&k.as_str()))
        // These became options, or are for this command only.
        .filter(|k| !["STEWPOT_DATA_DIR", "STEWPOT_SCRATCH_DIR", "STEWPOT_COPIES_DIR", "STEWPOT_SANDBOX_PROGRAM", "STEWPOT_LOG", "STEWPOT_REMOTE", "STEWPOT_REQUIRE_SANDBOX"].contains(&k.as_str()))
        .collect();
    names.sort();
    names
}

fn shown(words: &[String]) -> String {
    let plain = |w: &String| !w.is_empty() && w.chars().all(|c| c.is_alphanumeric() || "-_./:=,@+".contains(c));
    let words: Vec<String> = words.iter().map(|w| if plain(w) { w.clone() } else { format!("'{}'", w.replace('\'', "'\\''")) }).collect();
    words.join(" ")
}

pub fn main(common: &Common, cmd: ServiceCmd, cli: Command) -> Result<ExitCode> {
    let manager = Manager::here()?;
    if uid() == 0 {
        bail!("run this as the user whose agents it is for, not as root: the service needs no root, and agents should not have it");
    }
    let file = manager.file()?;
    let found = find(&file)?;
    let foreign = || anyhow::anyhow!("{} was not made by Stewpot, so it is left alone. Move it away first if you do not need it", file.display());
    let changed = |to: &str| anyhow::anyhow!("{} was changed by hand since Stewpot made it. To {to} it anyway, add --discard-changes", file.display());
    match cmd {
        ServiceCmd::Install { service, yes, dry_run, discard_changes } => {
            let m = cli.clone().get_matches();
            let mut options = chosen(cli, &m)?;
            let before = match found {
                Found::NotOurs => return Err(foreign()),
                Found::Changed(_) if !discard_changes && !dry_run => return Err(changed("replace")),
                Found::Ours(p) | Found::Changed(p) => Some(p),
                Found::Nothing => None,
            };
            let kept = options.is_empty() && before.as_ref().is_some_and(|b| !b.options().is_empty());
            let mut data_dir = setup::engine_config(common)?.data_dir;
            let mut log = service.log_file.map(std::path::absolute).transpose()?;
            if let Some(b) = before.as_ref().filter(|_| kept) {
                options = b.options();
                data_dir = b.data_dir.clone();
                log = log.or_else(|| Some(b.log.clone()));
            }
            let log = log.unwrap_or_else(|| data_dir.join("service.log"));
            let mut args = vec!["service".to_string()];
            args.extend(options);
            args.push(format!("--log-file={}", log.to_str().context("the data folder is not UTF-8")?));
            let plan = Plan { program: this_program()?, args, env: environment(), log, data_dir };
            let text = manager.render(&plan)?;

            println!("{}:\n", file.display());
            for l in text.lines() {
                println!("    {l}");
            }
            println!();
            if kept {
                println!("Options: as before ({}). To start without them, uninstall first.", shown(&plan.options()));
            }
            let missing = left_out();
            if !missing.is_empty() {
                println!("Not passed on, because this file is no place for keys: {}. Store a model key with `stewpot login`.", missing.join(", "));
            }
            if plan.program.components().any(|c| c.as_os_str() == "target") {
                println!("This Stewpot runs from a build folder. The service stops working when that folder is cleaned.");
            }
            if dry_run {
                println!("Nothing was written.");
                return Ok(ExitCode::SUCCESS);
            }
            if let Some(why) = crate::setup::sandbox_problem(common)?.filter(|_| plan.env.contains(&("STEWPOT_REQUIRE_SANDBOX".into(), "1".into()))) {
                bail!("the service would not start without a sandbox.\n{why}\nTo let agents' commands do everything your user may do, set STEWPOT_REQUIRE_SANDBOX=0 for this command.");
            }
            manager.usable()?;
            if !yes && !agreed("Write this file and start the service?")? {
                println!("Nothing was written.");
                return Ok(ExitCode::SUCCESS);
            }
            write(&file, &text)?;
            println!("Written.");
            start(manager, &file, &plan)
        }
        ServiceCmd::Status => status(manager, &file, found),
        ServiceCmd::Restart => match found {
            Found::Nothing => bail!("it is not installed; see `stewpot service install --help`"),
            Found::NotOurs => Err(foreign()),
            Found::Ours(p) | Found::Changed(p) => {
                program_there(&p)?;
                manager.usable()?;
                start(manager, &file, &p)
            }
        },
        ServiceCmd::Uninstall { discard_changes } => {
            let plan = match found {
                Found::Nothing => {
                    println!("It is not installed.");
                    return Ok(ExitCode::SUCCESS);
                }
                Found::NotOurs => return Err(foreign()),
                Found::Changed(_) if !discard_changes => return Err(changed("remove")),
                Found::Ours(p) | Found::Changed(p) => p,
            };
            manager.stop()?;
            if manager == Manager::Systemd {
                manager.must(&["disable", UNIT])?;
            }
            // `disable` also takes away a unit that is a link; ours is not one.
            if let Err(e) = std::fs::remove_file(&file) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(e).with_context(|| file.display().to_string());
                }
            }
            if manager == Manager::Systemd {
                manager.must(&["daemon-reload"])?;
            }
            println!("Stopped, and removed {}.", file.display());
            println!("Sessions, settings and the log are still in {}.", plan.data_dir.display());
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn agreed(question: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        bail!("nothing was written; add --yes to go ahead without being asked");
    }
    eprint!("{question} [y/N] ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

fn write(file: &Path, text: &str) -> Result<()> {
    let dir = file.parent().context("no folder")?;
    std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
    let new = dir.join(format!(".stewpot-{}.new", uuid::Uuid::now_v7().simple()));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let done = o.open(&new).and_then(|mut f| f.write_all(text.as_bytes()).and_then(|_| f.sync_all())).and_then(|_| std::fs::rename(&new, file));
    if done.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    done.with_context(|| file.display().to_string())
}

fn program_there(plan: &Plan) -> Result<()> {
    if !plan.program.is_file() {
        bail!("{} is not there any more, so the system cannot start the service. Run `stewpot service install` with the Stewpot you have now; it keeps the options", plan.program.display());
    }
    Ok(())
}

/// Start it, and wait until it answers.
fn start(manager: Manager, file: &Path, plan: &Plan) -> Result<ExitCode> {
    let had = std::fs::metadata(&plan.log).map_or(0, |m| m.len());
    manager.start(file).context("the file is there, but the service was not started")?;
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let s = manager.state()?;
        if let Some(run) = s.pid.and_then(|pid| running(plan, pid)) {
            println!("The service runs (process {}).", s.pid.unwrap_or(0));
            details(plan, &run);
            return Ok(ExitCode::SUCCESS);
        }
        if Instant::now() > end || (s.pid.is_none() && s.ended.is_some()) {
            println!("The service did not start{}. The system keeps trying. What it said:", s.ended.map(|e| format!(" ({e})")).unwrap_or_default());
            let log = std::fs::read(&plan.log).unwrap_or_default();
            tail(log.get(had as usize..).unwrap_or(&log), 10);
            println!("Its log: {}. To give up: stewpot service uninstall", plan.log.display());
            return Ok(ExitCode::FAILURE);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn tail(log: &[u8], n: usize) {
    let text = String::from_utf8_lossy(log);
    let lines: Vec<&str> = text.lines().collect();
    for l in &lines[lines.len().saturating_sub(n)..] {
        println!("    {}", crate::one_line(l));
    }
}

fn details(plan: &Plan, run: &Value) {
    if let Some(u) = run["web"].as_str() {
        println!("web app    {u} (sign a browser in with `stewpot web login`)");
    }
    println!("log        {}", plan.log.display());
    if cfg!(target_os = "linux") {
        let me = stewpot_server::current_user();
        if !Path::new("/var/lib/systemd/linger").join(&me).exists() {
            println!("It ends when you sign out. To keep it running, also from the start of the computer: loginctl enable-linger");
        }
    }
}

fn status(manager: Manager, file: &Path, found: Found) -> Result<ExitCode> {
    let (plan, changed) = match found {
        Found::Nothing => {
            println!("not installed (`stewpot service install`)");
            return Ok(ExitCode::FAILURE);
        }
        Found::NotOurs => {
            println!("not installed: {} is there, but Stewpot did not make it", file.display());
            return Ok(ExitCode::FAILURE);
        }
        Found::Ours(p) => (p, false),
        Found::Changed(p) => (p, true),
    };
    println!("file       {}{}", file.display(), if changed { " (changed by hand since)" } else { "" });
    println!("program    {}", plan.program.display());
    println!("options    {}", Some(shown(&plan.options())).filter(|o| !o.is_empty()).unwrap_or_else(|| "none".into()));
    println!("data       {}", plan.data_dir.display());
    let s = manager.state()?;
    let run = s.pid.and_then(|pid| running(&plan, pid));
    match (s.pid, &run) {
        (Some(pid), Some(r)) => {
            println!("state      runs (process {pid}, version {})", r["version"].as_str().unwrap_or("?"));
            details(&plan, r);
        }
        (Some(pid), None) => println!("state      is starting (process {pid})\nlog        {}", plan.log.display()),
        (None, _) => {
            let why = s.ended.map(|e| format!("; it last ended with {e}")).unwrap_or_default();
            println!("state      does not run{why}\nlog        {}", plan.log.display());
            tail(&std::fs::read(&plan.log).unwrap_or_default(), 5);
        }
    }
    if let Err(e) = program_there(&plan) {
        println!("\n{e}.");
        return Ok(ExitCode::FAILURE);
    }
    if run.as_ref().is_some_and(|r| r["program"] != stamp(&plan.program)) {
        println!("\nStewpot was updated since the service started, and the service still runs the old one. To change over: stewpot service restart");
    }
    Ok(if run.is_some() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// Tells one build of the program from another at the same place.
fn stamp(program: &Path) -> Value {
    let m = std::fs::metadata(program).ok();
    let at = m.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok());
    #[cfg(unix)]
    let id = m.as_ref().map(std::os::unix::fs::MetadataExt::ino);
    #[cfg(not(unix))]
    let id: Option<u64> = None;
    json!([m.map(|m| m.len()), at.map(|t| t.as_nanos().to_string()), id])
}

/// What the service with this process ID said about itself once it was ready.
fn running(plan: &Plan, pid: u32) -> Option<Value> {
    let v: Value = serde_json::from_slice(&std::fs::read(plan.data_dir.join("service.json")).ok()?).ok()?;
    (v["pid"] == pid).then_some(v)
}

/// The service is ready: leave a note for `status`.
pub fn ready(data_dir: &Path, web: Option<&str>) -> std::io::Result<()> {
    let program = std::env::current_exe().map(|p| stamp(&p)).unwrap_or_default();
    let v = json!({"pid": std::process::id(), "version": env!("CARGO_PKG_VERSION"), "program": program, "web": web});
    let new = data_dir.join(format!(".service-{}.new", std::process::id()));
    std::fs::write(&new, v.to_string())?;
    std::fs::rename(&new, data_dir.join("service.json"))
}

/// Send all that this process says to `log`, and start that file anew when it gets large.
#[cfg(unix)]
pub fn log_to(log: PathBuf) -> std::io::Result<()> {
    fn open(log: &Path) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;
        if std::fs::metadata(log).is_ok_and(|m| m.len() > LOG_MAX) {
            std::fs::rename(log, log.with_extension("old.log"))?;
        }
        let f = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(log)?;
        for to in [1, 2] {
            // SAFETY: both are open descriptors; the copy stays open when `f` is closed.
            if unsafe { libc::dup2(f.as_raw_fd(), to) } < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }
    if let Some(d) = log.parent() {
        std::fs::create_dir_all(d)?;
    }
    open(&log)?;
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(60));
        if std::fs::metadata(&log).is_ok_and(|m| m.len() > LOG_MAX) {
            let _ = open(&log);
        }
    });
    Ok(())
}

#[cfg(not(unix))]
pub fn log_to(_: PathBuf) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "--log-file works on macOS and Linux only"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(args: &[&str]) -> Plan {
        Plan {
            program: "/opt/a b/stewpot".into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: vec![("PATH".into(), "/usr/bin:/odd%h & <b>\"".into())],
            log: "/data/service.log".into(),
            data_dir: "/data".into(),
        }
    }

    const ODD: &[&str] = &["service", "--web-url=https://a.example/?a=1&b=<c>--d", "--workspace=/x/ 100% $HOME \"q\" 'r' \\n é -->", "--log-file=/data/service.log"];

    #[test]
    fn our_files_are_known_and_changes_and_others_are_told_apart() {
        for m in [Manager::Launchd, Manager::Systemd] {
            let p = plan(ODD);
            let text = m.render(&p).unwrap();
            assert_eq!(read(&text), Found::Ours(p.clone()));
            assert_eq!(p.options(), ODD[1..3]);
            // One more line, another option, or another plan in our own note.
            assert_eq!(read(&format!("{text}\n")), Found::Changed(p.clone()));
            assert_eq!(read(&text.replace("30", "1")), Found::Changed(p));
            assert!(matches!(read(&text.replacen("/data/service.log", "/etc/x", 1)), Found::Changed(_)));
            // Without the note, or with a note somewhere else, it is not ours.
            let without: String = text.lines().filter(|l| !l.contains(MARK)).map(|l| format!("{l}\n")).collect();
            assert_eq!(read(&without), Found::NotOurs);
            assert_eq!(read(&format!("# mine\n{text}")), Found::NotOurs);
        }
        assert_eq!(read(""), Found::NotOurs);
    }

    #[test]
    fn a_unit_quotes_what_systemd_would_read_as_its_own() {
        let text = Manager::Systemd.render(&plan(ODD)).unwrap();
        let exec = text.lines().find(|l| l.starts_with("ExecStart=")).unwrap();
        assert!(exec.starts_with("ExecStart=\"/opt/a b/stewpot\" \"service\" "), "{exec}");
        assert!(exec.contains(r#""--workspace=/x/ 100%% $$HOME \"q\" 'r' \\n é -->""#), "{exec}");
        assert!(text.contains(r#"Environment="PATH=/usr/bin:/odd%%h & <b>\"""#), "{text}");
        for bad in ["/a$b/stewpot", "/a\"b/stewpot", "/a\\b/stewpot"] {
            assert!(Manager::Systemd.render(&Plan { program: bad.into(), ..plan(&["service"]) }).is_err());
        }
        for m in [Manager::Launchd, Manager::Systemd] {
            assert!(m.render(&plan(&["service", "--workspace=/x\nExecStartPre=/bin/evil"])).is_err());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_launchd_file_holds_exactly_the_options() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x.plist");
        write(&file, &Manager::Launchd.render(&plan(ODD)).unwrap()).unwrap();
        let plutil = |args: &[&str]| std::process::Command::new("/usr/bin/plutil").args(args).arg(&file).output().unwrap();
        let o = plutil(&["-lint"]);
        assert!(o.status.success(), "{}", said(&o));
        let v: Value = serde_json::from_slice(&plutil(&["-convert", "json", "-o", "-"]).stdout).unwrap();
        let mut want = vec!["/opt/a b/stewpot"];
        want.extend(ODD);
        assert_eq!(v["ProgramArguments"], json!(want));
        assert_eq!(v["EnvironmentVariables"], json!({"PATH": "/usr/bin:/odd%h & <b>\""}));
        assert_eq!(v["KeepAlive"], json!({"SuccessfulExit": false}));
    }

    #[test]
    fn what_the_system_says_about_a_service() {
        let s = launchd_state("gui/501/x = {\n\tactive count = 1\n\tstate = running\n\tpid = 123\n\tlast exit code = (never exited)\n}");
        assert_eq!(s, State { loaded: true, pid: Some(123), ended: None });
        let s = launchd_state("x = {\n\tstate = not running\n\tlast exit code = 78: EX_CONFIG\n}");
        assert_eq!((s.pid, s.ended.as_deref()), (None, Some("exit code 78: EX_CONFIG")));
        let s = systemd_state("MainPID=77\nResult=success\nExecMainStatus=0\nLoadState=loaded\nActiveState=active\n");
        assert_eq!(s, State { loaded: true, pid: Some(77), ended: None });
        let s = systemd_state("MainPID=0\nResult=exit-code\nExecMainStatus=1\nLoadState=loaded\nActiveState=activating\n");
        assert_eq!((s.loaded, s.pid, s.ended.as_deref()), (true, None, Some("exit-code, status 1")));
        assert!(!systemd_state("LoadState=not-found\nActiveState=inactive\nMainPID=0").loaded);
    }
}
