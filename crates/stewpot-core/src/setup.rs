//! The commands that prepare a new copy of a project, such as `npm ci`, before an agent starts in it
//! (CPS-1 to CPS-8). `docs/copies.md` has the rules in words.
//!
//! - The configuration of the user, or of a project the user trusts, names them. That is what allows
//!   them, as it allows a check's.
//! - They run once in each copy, before the first turn of whichever session comes first. Others that
//!   work in the same copy wait. Interrupted ones run again.
//! - They run as checks do, and may use besides what the user gave them: hosts and folders.
//! - What they leave is how the copy started. It is no change of the agent, so it is not brought back
//!   and calls for no checks.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use stewpot_policy as policy;
use stewpot_protocol::{AfterUntrusted, CheckOutcome, EventKind, FlagState, Provenance, SandboxGrant, SetupOutcome, SetupResult};
use tokio_util::sync::CancellationToken;

use crate::checks::{left, shell, Check, CheckToml, Place, Ran};
use crate::config::LoadedConfig;
use crate::confine::{widened, AllowToml, Around};
use crate::copies::{ready, Outcome, Ready, Unprepared};
use crate::eventlog::EventMeta;
use crate::runtime::Runtime;
use crate::sandbox::NetworkAccess;
use crate::session::{lock, Session};
use crate::tool::{to_action, Tool, ToolResult};
use crate::tools::ShellTool;

/// Seconds one may take, by default and at most.
const TIMEOUT: u64 = 600;
const MAX_TIMEOUT: u64 = 3600;
/// Where the project itself is, as other tools tell it to such a command.
const ROOT_VAR: &str = "STEWPOT_ROOT_PATH";
/// Where package managers keep what they loaded. In the user's home the sandbox lets nothing write, and a
/// place that several copies share would let one leave something for the next.
const CACHES: [&str; 9] =
    ["npm_config_cache", "npm_config_store_dir", "YARN_CACHE_FOLDER", "YARN_GLOBAL_FOLDER", "BUN_INSTALL_CACHE_DIR", "PIP_CACHE_DIR", "UV_CACHE_DIR", "POETRY_CACHE_DIR", "COMPOSER_CACHE_DIR"];
// ------------------------------------------------------------------ configuration

fn yes() -> bool {
    true
}

/// `[setup]` as written: the commands by name.
pub type SetupToml = BTreeMap<String, SetupDef>;

/// One command as written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupDef {
    /// The command, for a shell. 0 means that it worked.
    #[serde(default)]
    pub run: String,
    /// Only for projects that have one of these files, as paths in the project with `*`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Seconds it may take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// Variables for it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Hosts and folders it may use besides. Not in a project's file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxGrant>,
    /// Keep its network also after untrusted content. Not in a project's file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub after_untrusted: bool,
    /// `false` turns off one with this name.
    #[serde(default = "yes")]
    pub enabled: bool,
}

/// What is wrong with `[setup]`.
pub(crate) fn check(t: &SetupToml) -> Result<(), String> {
    for (name, c) in t {
        let no = |why: &str| Err(format!("[setup.{name}] {why}"));
        if name.is_empty() || name.len() > 40 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) {
            return no("has a name that is not possible; use letters, digits, - and _");
        }
        if c.run.trim().is_empty() && c.enabled {
            return no("needs run, the command");
        }
        if c.timeout.is_some_and(|t| t == 0 || t > MAX_TIMEOUT) {
            return no(&format!("has a timeout that is not possible; it is in seconds, up to {MAX_TIMEOUT}"));
        }
        if let Some(f) = c.files.iter().find(|f| f.trim().is_empty() || f.starts_with(['!', '/', '~']) || f.contains(['{', '['])) {
            return no(&format!("names files as {f:?}; only * and ? stand for others, and paths start in the project"));
        }
        if let Some(k) = c.env.keys().find(|k| k.is_empty() || k.contains(['=', '\0'])) {
            return no(&format!("has {k:?} in env, which is no name of a variable"));
        }
        if c.sandbox.as_ref().is_some_and(|s| s.off) {
            return no("cannot be let out of the sandbox; name the hosts and folders it needs");
        }
    }
    Ok(())
}

/// One of a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    /// Its name.
    pub name: String,
    /// What it does.
    pub def: SetupDef,
    /// Which configuration it is from.
    pub origin: String,
    /// The folder whose configuration names it, if it is a project's.
    pub from: Option<PathBuf>,
}

/// Those of all configuration together.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Setups(BTreeMap<String, Named>);

impl Setups {
    /// What the user lets them use.
    pub(crate) fn grants(&self) -> impl Iterator<Item = &SandboxGrant> {
        self.0.values().filter_map(|n| n.def.sandbox.as_ref())
    }

    /// Add those of one file. The user may replace what the administrator did not lock. A project,
    /// whose folder is `weak`, adds its own and changes none of theirs. Returns each name, with what
    /// did not count of it.
    pub(crate) fn add(&mut self, t: SetupToml, origin: &str, weak: Option<&Path>) -> Vec<(String, Option<String>)> {
        let mut said = vec![];
        for (name, mut def) in t {
            if let Some(n) = self.0.get(&name).filter(|_| weak.is_some()) {
                said.push((name, Some(format!("the {} configuration decides about this setup command", n.origin))));
                continue;
            }
            if weak.is_some() && def.sandbox.take().is_some() {
                said.push((name.clone(), Some("project config cannot say what the sandbox allows; the user can, with [[sandbox.allow]]".into())));
            }
            if weak.is_some() && std::mem::take(&mut def.after_untrusted) {
                said.push((name.clone(), Some("after_untrusted does not count in a project's file".into())));
            }
            said.push((name.clone(), None));
            self.0.insert(name.clone(), Named { name, def, origin: origin.into(), from: weak.map(Path::to_path_buf) });
        }
        said
    }

    /// All that are named, also those that are turned off.
    pub fn all(&self) -> impl Iterator<Item = &Named> {
        self.0.values()
    }

    /// Leave only these.
    pub(crate) fn only(&mut self, keep: impl Fn(&str) -> bool) {
        self.0.retain(|name, _| keep(name));
    }

    /// For a session that runs nothing by itself.
    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    /// The administrator decides alone what the sandbox allows.
    pub(crate) fn narrow(&mut self) -> Vec<(String, String)> {
        let theirs = self.0.values_mut().filter(|n| n.origin != "system");
        theirs.filter_map(|n| n.def.sandbox.take().map(|_| (n.name.clone(), n.origin.clone()))).collect()
    }
}

/// Those that count with these flags. What the administrator locked cannot be turned off.
fn active(cfg: &LoadedConfig, flags: &[FlagState]) -> Vec<Named> {
    let on = stewpot_protocol::flags::is_on(flags, "setup");
    cfg.setup.all().filter(|n| n.def.enabled && (on || cfg.admin.locked(&format!("setup.{}", n.name)))).cloned().collect()
}

impl Named {
    fn limit(&self) -> Duration {
        Duration::from_secs(self.def.timeout.unwrap_or(TIMEOUT))
    }

    fn fits(&self, files: &[String]) -> bool {
        self.def.files.is_empty() || self.def.files.iter().any(|f| files.iter().any(|p| policy::glob_match(f.trim_start_matches("./"), p)))
    }

    /// What the user gave it: with the command, or for the project it is from.
    fn grant(&self, allow: &[AllowToml]) -> SandboxGrant {
        let mut g = self.def.sandbox.clone().unwrap_or_default();
        let from = self.from.as_ref().map(|f| f.display().to_string());
        for a in allow.iter().filter(|a| from.as_ref() == Some(&a.from) && a.setup.as_ref() == Some(&self.name)) {
            g.network.extend(a.network.iter().cloned());
            g.read.extend(a.read.iter().cloned());
            g.write.extend(a.write.iter().cloned());
        }
        g
    }

    /// What to write to let it reach a host.
    fn setting(&self) -> String {
        let quoted = |s: &str| toml::Value::from(s).to_string();
        match &self.from {
            None => format!("sandbox = {{ network = [\"HOST\"] }} under [setup.{}]", self.name),
            Some(f) => format!("[[sandbox.allow]] with from = {}, setup = {} and network = [\"HOST\"] in your own config.toml", quoted(&f.display().to_string()), quoted(&self.name)),
        }
    }
}

/// What an agent in a copy is told at the start.
pub(crate) fn notice(cfg: &LoadedConfig, flags: &[FlagState]) -> Option<String> {
    let names: Vec<String> = active(cfg, flags).into_iter().map(|n| n.name).collect();
    (!names.is_empty()).then(|| {
        format!(
            " Before you start, Stewpot runs the project's setup commands that fit it ({}), so look at what is there before you install anything. \
             You are told if one fails. What they changed does not count as your work.",
            names.join(", ")
        )
    })
}

// ------------------------------------------------------------------ running

/// Files of the project that one line names.
const MAX_CHANGED: usize = 20;
const NO_TIME: &str = "the time limit of the turn was reached";

/// Before a turn: if the session works in a copy that nobody prepared yet, do that first.
pub(crate) async fn prepare(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, cancel: &CancellationToken) {
    if s.set_up.load(Ordering::Relaxed) {
        return;
    }
    let Some(copy) = lock(&s.meta).copy.clone() else { return };
    let failed = |why: String| {
        let message = format!("the setup of the copy could not run: {why}");
        s.emit(EventKind::Error { code: stewpot_protocol::ErrorCode::Internal, message, retryable: false }, meta.clone());
    };
    let no_time = || left(s).is_some_and(|l| l.is_zero());
    loop {
        // The turn ends by itself then, before the agent starts.
        if cancel.is_cancelled() || no_time() {
            return;
        }
        let mine = match ready(rt, &copy).await {
            Err(why) => return failed(why),
            Ok(Ready::Now(u)) => u,
            Ok(Ready::Over(broken, untrusted)) => {
                // Unless its log says that it knows, as when it is opened again or a fork.
                if !broken.is_empty() {
                    let words = words(&broken);
                    let knows = |e: &stewpot_protocol::Event| matches!(&e.kind, EventKind::InputAdded { text, .. } if *text == words && e.provenance == Provenance::System);
                    if !s.log.read_from(1).unwrap_or_default().iter().any(knows) {
                        untrusted.iter().for_each(|o| s.mark(o.kind, &o.name));
                        tell(s, &broken);
                    }
                }
                return s.set_up.store(true, Ordering::Relaxed);
            }
            Ok(Ready::Busy) => {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                    _ = cancel.cancelled() => {}
                }
                continue;
            }
        };
        let due: Vec<Named> = active(&s.cfg, &s.flags).into_iter().filter(|n| n.fits(&mine.files) && !mine.done(&n.name)).collect();
        if due.is_empty() {
            match mine.nothing().await {
                // What did not work in an earlier turn is told as to anybody else.
                Ok(()) => continue,
                Err(why) => return failed(why),
            }
        }
        let mine = match mine.begin().await {
            Ok(m) => m,
            Err(why) => return failed(why),
        };
        if all(rt, s, meta, mine, &due, cancel).await {
            return;
        }
    }
}

/// Run those that are due. True when there is no more to do in this turn.
async fn all(rt: &Arc<Runtime>, s: &Arc<Session>, meta: &EventMeta, mine: Box<Unprepared>, due: &[Named], cancel: &CancellationToken) -> bool {
    s.emit(EventKind::SetupStarted { names: due.iter().map(|n| n.name.clone()).collect() }, meta.clone());
    let (mut results, mut said, mut o) = (vec![], vec![], Outcome::default());
    for n in due {
        let room = left(s);
        let (mut r, ran) = match room {
            // Not started, so it did not fail.
            Some(l) if l.is_zero() => {
                let command = s.clean(&n.def.run);
                (SetupResult { name: n.name.clone(), command, outcome: SetupOutcome::Cancelled, duration_ms: 0, exit_code: None, output: String::new(), note: Some(NO_TIME.into()) }, None)
            }
            _ => {
                let (r, ran) = run(rt, s, &mine, n, cancel).await;
                (r, Some(ran))
            }
        };
        if r.outcome == SetupOutcome::Timeout && room.is_some_and(|l| l < n.limit()) {
            // Once more in the next turn, which has all its time for it. Not for ever.
            if mine.cut(&n.name) {
                r.note = Some(format!("{NO_TIME} for the second time, so it is not tried again"));
            } else {
                r.note = Some(format!("{NO_TIME}; it runs once more before the next turn"));
                r.outcome = SetupOutcome::Cancelled;
                o.cut.push(n.name.clone());
            }
        }
        let over = r.outcome == SetupOutcome::Cancelled;
        results.push(r);
        said.push(ran);
        if over || cancel.is_cancelled() {
            break;
        }
    }
    // Only what they printed comes to the agent, and that only of those that did not work. Not before
    // all ran: what one printed says nothing about the next.
    for (r, ran) in results.iter().zip(said).filter_map(|(r, ran)| Some((r, ran?))) {
        if let Some(a) = ran.action.as_ref().filter(|_| r.broke()) {
            crate::untrusted::after(rt, s, &shell(), a, ran.reached.as_ref(), &ran.network, &Ok(ToolResult::ok(ran.raw)));
        }
        if let Some(x) = ran.reached {
            x.release();
        }
    }
    // One that just ended when the interrupt came is done, but the others are not.
    o.again = results.len() < due.len() || results.iter().any(|r| r.outcome == SetupOutcome::Cancelled);
    o.done = results.iter().filter(|r| r.outcome != SetupOutcome::Cancelled).map(|r| r.name.clone()).collect();
    o.broken = results.iter().filter(|r| r.broke()).cloned().collect();
    if !o.broken.is_empty() {
        o.untrusted.clone_from(&lock(&s.live).untrusted);
    }
    let (again, broken) = (o.again, o.broken.clone());
    let (mut changed, lost) = match mine.end(o).await {
        Ok(changed) => (changed, false),
        Err(why) => {
            let message = format!("what the setup of the copy changed could not be told from changes of the agent, so it shows as one: {why}");
            s.emit(EventKind::Error { code: stewpot_protocol::ErrorCode::Internal, message, retryable: false }, meta.clone());
            (vec![], true)
        }
    };
    let changed_more = changed.len().saturating_sub(MAX_CHANGED) as u64;
    changed.truncate(MAX_CHANGED);
    s.emit(EventKind::SetupFinished { results, changed, changed_more }, meta.clone());
    // The record may still say that it has to run. Not again and again in this session.
    if lost && !again {
        s.set_up.store(true, Ordering::Relaxed);
        if !broken.is_empty() {
            tell(s, &broken);
        }
    }
    again || lost
}

async fn run(rt: &Arc<Runtime>, s: &Session, mine: &Unprepared, n: &Named, cancel: &CancellationToken) -> (SetupResult, Ran) {
    let spec = shell();
    let input = json!({"command": n.def.run});
    // A command that names a file with untrusted content takes it along. That decides about its network.
    if let Ok(plan) = ShellTool.plan(&input, &s.env) {
        crate::untrusted::before(s, &spec, &to_action("check", &spec.name, &plan, &spec.capabilities), &input);
    }
    let deny = lock(&s.live).deny_rules.clone();
    let (data_dir, owner) = (rt.cfg.data_dir.clone(), lock(&s.meta).owner.clone());
    let around = Around { sandbox: &rt.cfg.sandbox, home: &s.env.home, data_dir: &data_dir, owner: &owner, workspace: &s.env.workspace, deny: &deny, limits: s.cfg.command_limits() };
    let (mut profile, astray) = widened(&around, &n.grant(&s.cfg.sandbox_allow), vec![], s.profile_for(&spec));
    // What was closed in the other profile is not in this one.
    profile.deny_paths.extend(s.env.shared.joined.iter().map(|x| x.1.clone()));
    s.open_named(&mut profile, &n.def.run);
    profile.write_roots.push(mine.cache.clone());
    let had = profile.network != NetworkAccess::None;
    let (mut closed, mut refused) = (None, None);
    // Nobody is asked, and what it runs may be what that text wants. So it gets no way out, unless the
    // user said beforehand that it may (SEC-5).
    let may = n.def.after_untrusted && s.cfg.after_untrusted != AfterUntrusted::Ask;
    if s.cfg.after_untrusted != AfterUntrusted::Off && !may {
        let why = match s.has_untrusted() {
            true => Some("this session has read untrusted content".to_string()),
            // Any file: an install can run every one of the project, by its scripts and what those load.
            false => crate::untrusted::held_here(s).map(|f| format!("{f} may hold untrusted content; `stewpot untrusted` lists such files, and forgets one that you looked at")),
        };
        if let Some(why) = why {
            if !rt.cfg.sandbox.is_enforcing() {
                refused = Some(format!("{why}, and no sandbox holds the command"));
            } else if had {
                profile.network = NetworkAccess::None;
                closed = Some(format!("it ran without network, because {why}"));
            }
        }
    }
    let project = lock(&s.meta).workspace.clone();
    let cache = mine.cache.display().to_string();
    let mut vars: BTreeMap<String, String> = CACHES.iter().map(|k| (k.to_string(), cache.clone())).chain([(ROOT_VAR.to_string(), project)]).collect();
    vars.extend(n.def.env.clone());
    // It is the user's command and not the agent's, and it changes only the copy. So it runs in plan mode
    // too, and no turn after that has to wait for it. What rules deny stays denied.
    let mut rules = lock(&s.live).policy.clone();
    if rules.mode() == policy::Mode::Plan {
        let _ = rules.set_mode(policy::Mode::Manual, policy::Origin::User);
    }
    let opened = profile.write_roots.clone();
    // What it brings counts only when the agent reads it, so the session gets no mark from here.
    let place = Place { rt, env: s.env.clone(), policy: rules, profile, mask: s.mask.clone(), closed, refused, vars, opened, session: None, parts: Default::default() };
    let c = Check { name: n.name.clone(), def: CheckToml { run: n.def.run.clone(), files: vec![], timeout: Some(n.limit().as_secs()), when: Default::default(), parallel: false, before: false, enabled: true }, origin: n.origin.clone(), program: None };
    let ran = place.run(&c, &|| left(s), cancel).await;
    let mut r = ran.result.clone();
    let outcome = match r.outcome {
        CheckOutcome::Passed => SetupOutcome::Succeeded,
        CheckOutcome::Failed => SetupOutcome::Failed,
        CheckOutcome::Timeout => SetupOutcome::Timeout,
        CheckOutcome::Refused => SetupOutcome::Refused,
        CheckOutcome::Cancelled => SetupOutcome::Cancelled,
        CheckOutcome::Error => SetupOutcome::Error,
    };
    if outcome != SetupOutcome::Succeeded && r.exit_code.is_some() {
        let mut more = vec![];
        if !had && rt.cfg.sandbox.is_enforcing() {
            more.push(format!("it had no network; if it has to load something, name the host with {}", n.setting()));
        }
        if !astray.is_empty() {
            more.push(format!("{} leads elsewhere through a link in the project, and was not opened", astray.join(", ")));
        }
        r.note = r.note.into_iter().chain(more).reduce(|a, b| format!("{a}; {b}"));
    }
    s.mask.count(&r.output, &mut lock(&s.found));
    (SetupResult { name: r.name, command: r.command, outcome, duration_ms: r.duration_ms, exit_code: r.exit_code, output: r.output, note: r.note }, ran)
}

/// Stewpot's own words about what did not work. They count like those of the user, so there is nothing
/// in them that a project, a file name or a command could choose.
fn words(broken: &[SetupResult]) -> String {
    format!(
        "[Stewpot: not all setup commands of this project worked in your copy: {}. Below is the end of what they printed. The copy may lack what they install, so a build or a test can fail for \
         that reason and not for your changes. Go on as well as you can, and say in your answer what you could not do or check because of it.]",
        broken.iter().map(SetupResult::how).collect::<Vec<_>>().join(", ")
    )
}

/// Tell the agent. What a command prints and why it was held back can hold anything, so it is data (P-8).
fn tell(s: &Session, broken: &[SetupResult]) {
    s.queue(words(broken), Provenance::System, None);
    for r in broken {
        let out = if r.output.is_empty() { "(it printed nothing)" } else { &r.output };
        let note = r.note.as_ref().map(|n| format!("\n[{n}]")).unwrap_or_default();
        s.queue_passing(format!("Setup {}: $ {}\n{out}{note}", r.name, r.command), Provenance::Tool);
    }
}

/// For whoever started an agent in a copy of its own: that the setup of it failed.
pub(crate) fn line<'a>(events: impl Iterator<Item = &'a stewpot_protocol::Event>) -> Option<String> {
    let of = |e: &'a stewpot_protocol::Event| match &e.kind {
        EventKind::SetupFinished { results, .. } => results.iter().filter(|r| r.broke()).map(SetupResult::how).collect(),
        _ => vec![],
    };
    let broken: Vec<String> = events.flat_map(of).collect();
    (!broken.is_empty()).then(|| format!("Setup of its copy: {}. It went on all the same", broken.join(", ")))
}

// ------------------------------------------------------------------ for people

/// The setup commands that new copies of this folder get, each with why it does not run, if so.
pub fn list(cfg: &LoadedConfig, files: &dyn Fn(&str) -> bool) -> Vec<(Named, Option<String>)> {
    let (flags, _) = stewpot_protocol::flags::resolve(&cfg.flags, &cfg.locked_flags);
    let on = active(cfg, &flags);
    let off = |n: &Named| match () {
        _ if !n.def.enabled => Some(format!("turned off in the {} configuration", n.origin)),
        _ if !on.contains(n) => Some("the feature setup is off".into()),
        // Patterns are looked at when a copy is made.
        _ if !n.def.files.is_empty() && n.def.files.iter().all(|f| !f.contains(['*', '?']) && !files(f)) => Some("this folder has none of these files".into()),
        _ => None,
    };
    cfg.setup.all().map(|n| (n.clone(), off(n))).collect()
}

/// Setup commands that fit the lock files of a project, as a piece of configuration. Files are looked
/// for and nothing is run.
pub fn suggest(dir: &Path) -> Option<String> {
    let has = |n: &str| dir.join(n).is_file();
    let mut out = vec![];
    let mut add = |name: &str, lock: &str, run: &str, hosts: &[&str], more: &str| {
        let hosts: Vec<String> = hosts.iter().map(|h| format!("\"{h}\"")).collect();
        out.push(format!("[setup.{name}]\nrun = \"{run}\"\nfiles = [\"{lock}\"]\n{more}sandbox = {{ network = [{}] }}\n", hosts.join(", ")));
    };
    let npm = ["registry.npmjs.org"];
    let bun = ["bun.lock", "bun.lockb"].into_iter().find(|f| has(f));
    // A project uses one of these, also when a lock file of another was left behind.
    if has("pnpm-lock.yaml") {
        add("pnpm", "pnpm-lock.yaml", "pnpm install --frozen-lockfile", &npm, "");
    } else if has("yarn.lock") {
        match has(".yarnrc.yml") {
            true => add("yarn", "yarn.lock", "yarn install --immutable", &["registry.yarnpkg.com"], ""),
            false => add("yarn", "yarn.lock", "yarn install --frozen-lockfile", &["registry.yarnpkg.com", npm[0]], ""),
        }
    } else if let Some(lock) = bun {
        add("bun", lock, "bun install --frozen-lockfile", &npm, "");
    } else if let Some(lock) = ["package-lock.json", "npm-shrinkwrap.json"].into_iter().find(|f| has(f)) {
        add("npm", lock, "npm ci", &npm, "");
    }
    let pypi = ["pypi.org", "files.pythonhosted.org"];
    if has("uv.lock") {
        add("uv", "uv.lock", "uv sync --frozen", &pypi, "");
    } else if has("poetry.lock") {
        add("poetry", "poetry.lock", "poetry install", &pypi, "env = { POETRY_VIRTUALENVS_IN_PROJECT = \"true\" }\n");
    }
    if has("Gemfile.lock") {
        add("bundler", "Gemfile.lock", "bundle install", &["rubygems.org", "index.rubygems.org"], "env = { BUNDLE_PATH = \"vendor/bundle\" }\n");
    }
    if has("composer.lock") {
        add("composer", "composer.lock", "composer install", &["repo.packagist.org", "api.github.com", "codeload.github.com"], "");
    }
    (!out.is_empty()).then(|| out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toml(text: &str) -> SetupToml {
        let t: SetupToml = toml::from_str(text).unwrap();
        check(&t).unwrap();
        t
    }

    #[test]
    fn mistakes_are_told() {
        for bad in [
            "[a]\nfiles = [\"x\"]", "[a]\nrun = \"x\"\ntimeout = 0", "[a]\nrun = \"x\"\ntimeout = 99999", "[\"a b\"]\nrun = \"x\"", "[a]\nrun = \"x\"\nfiles = [\"../{x}\"]",
            "[a]\nrun = \"x\"\nenv = { \"A=B\" = \"c\" }", "[a]\nrun = \"x\"\nsandbox = { off = true }",
        ] {
            assert!(check(&toml::from_str::<SetupToml>(bad).unwrap()).is_err(), "{bad}");
        }
        for bad in ["run = \"npm ci\"", "[a]\nrum = \"x\"", "[a]\nrun = \"x\"\nsandbox = { netwrok = [] }"] {
            assert!(toml::from_str::<SetupToml>(bad).is_err(), "{bad}");
        }
        assert!(!toml("[a]\nenabled = false")["a"].enabled);
    }

    #[test]
    fn a_command_goes_by_files_from_the_top() {
        let n = |files: &[&str]| Named { name: "a".into(), def: SetupDef { files: files.iter().map(|f| f.to_string()).collect(), ..toml("[a]\nrun = \"x\"")["a"].clone() }, origin: "user".into(), from: None };
        let there = ["web/package-lock.json".to_string(), "uv.lock".into()];
        for (files, fits) in [(&[][..], true), (&["uv.lock"], true), (&["package-lock.json"], false), (&["*/package-lock.json"], true), (&["./uv.lock"], true)] {
            assert_eq!(n(files).fits(&there), fits, "{files:?}");
        }
    }

    #[test]
    fn a_project_gives_itself_nothing() {
        let mut all = Setups::default();
        all.add(toml("[a]\nrun = \"admin\"\nsandbox = { network = [\"a.test\"] }"), "system", None);
        all.add(toml("[b]\nrun = \"user\"\n[c]\nenabled = false\n[e]\nrun = \"x\"\nsandbox = { network = [\"e.test\"] }"), "user", None);
        let theirs = "[a]\nrun = \"p\"\n[c]\nrun = \"p\"\n[d]\nrun = \"p\"\nafter_untrusted = true\nsandbox = { network = [\"*\"] }";
        let said = all.add(toml(theirs), "project", Some(Path::new("/p")));
        assert_eq!(said.iter().filter(|s| s.1.is_some()).map(|s| s.0.as_str()).collect::<Vec<_>>(), ["a", "c", "d", "d"]);
        let d = all.0["d"].clone();
        assert!(d.def.sandbox.is_none() && !d.def.after_untrusted && all.0["a"].def.run == "admin" && !all.0["c"].def.enabled);
        // The user can, for this project and this name only.
        let allow = |from: &str, setup: &str| AllowToml { from: from.into(), setup: Some(setup.into()), network: vec!["r.test".into()], ..Default::default() };
        for (a, hosts) in [(allow("/p", "d"), 1), (allow("/q", "d"), 0), (allow("/p", "b"), 0)] {
            assert_eq!(d.grant(std::slice::from_ref(&a)).network.len(), hosts, "{a:?}");
        }
        // Where the administrator decides about the sandbox, the user cannot either.
        assert_eq!(all.narrow(), [("e".to_string(), "user".to_string())]);
        assert!(all.0["a"].def.sandbox.is_some() && all.0["e"].def.sandbox.is_none());
    }

    #[test]
    fn suggestions_come_from_lock_files() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(suggest(dir.path()), None);
        let put = |n: &str| std::fs::write(dir.path().join(n), "").unwrap();
        put("package-lock.json");
        put("uv.lock");
        let s = suggest(dir.path()).unwrap();
        assert!(s.contains("[setup.npm]\nrun = \"npm ci\"\nfiles = [\"package-lock.json\"]\nsandbox = { network = [\"registry.npmjs.org\"] }") && s.contains("uv sync --frozen"), "{s}");
        for (lock, run) in [("bun.lock", "bun install"), ("yarn.lock", "yarn install --frozen-lockfile"), (".yarnrc.yml", "yarn install --immutable"), ("pnpm-lock.yaml", "pnpm install"), ("Gemfile.lock", "bundle install"), ("composer.lock", "composer install"), ("poetry.lock", "uv sync")] {
            put(lock);
            let s = suggest(dir.path()).unwrap();
            // What is suggested can be used as it is.
            let t: toml::Table = s.parse().unwrap();
            check(&t["setup"].clone().try_into().unwrap()).unwrap();
            assert!(s.contains(run) && !s.contains("npm ci"), "{lock} {s}");
        }
    }
}
