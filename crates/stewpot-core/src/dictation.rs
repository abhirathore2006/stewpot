//! Speaking instead of typing (DIC-1 to DIC-9): a recording becomes text for the message box, by a program
//! on this computer or a server, whichever the user named in their own settings. `docs/dictation.md` has it
//! in words.
//!
//! - Nothing is built in. A project has no say, and the administrator can forbid it.
//! - What comes back is only text. No agent gets it from here, and neither it nor the sound is in a log.

pub mod sound;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use stewpot_policy as policy;
use stewpot_protocol::dictation::{DictationBy, DictationGetResult, DictationTranscribeParams, DictationTranscribeResult, MAX_BYTES, MAX_SECONDS};
use stewpot_protocol::{ConfigSource, ErrorCode, McpServerSpec, RpcError, SandboxGrant};

use self::sound::Sound;
use crate::admin::Admin;
use crate::config::Loader;
use crate::confine::{Around, Loaded, Whose};
use crate::engine::{ClientCtx, EngineConfig};
use crate::interfaces::Speech;
use crate::runtime::Runtime;
use crate::sandbox::CommandSpec;
use crate::session::lock;
use crate::tool::{to_action, CallPlan, PlanEnv, Tool};

/// Seconds to wait for the text, by default and at most.
const TIMEOUT: u64 = 120;
const MAX_TIMEOUT: u64 = 600;
/// Characters of what somebody said in five minutes, with room.
const MAX_TEXT: usize = 20_000;
/// Bytes read of what a program prints.
const MAX_PRINTED: usize = 256 * 1024;
/// Characters of what a program says is wrong.
const MAX_WHY: usize = 300;
/// How many are turned into text at once. A model can need all of a computer.
pub(crate) const AT_ONCE: usize = 2;
/// What folders of a call are called.
const NAME: &str = "dictation-";
const LOCK: &str = "lock";
/// What the settings lack, for the user.
const UNSET: &str = "dictation is not set up; name a program or a server for it under [dictation] in config.toml on the computer that runs Stewpot, `stewpot dictation` shows how";
const NO_SERVERS: &str = "this Stewpot cannot reach servers for dictation";
const NO_PLUGIN: &str = "no plugin that is on turns speech into text under this name";
const FORBIDDEN: &str = "the administrator of this computer does not allow dictation";

/// `[dictation]` in the user's or the administrator's file: who turns speech into text.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DictationToml {
    /// A program on this computer. It prints the text.
    #[serde(default)]
    pub command: Option<String>,
    /// Its arguments. `{file}` is the recording, `{language}` the language, or `auto`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Its environment.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// What it may read besides what its arguments name.
    #[serde(default)]
    pub sandbox: Option<SandboxGrant>,
    /// Address of a server with the OpenAI API, such as `https://api.openai.com/v1`.
    #[serde(default)]
    pub base_url: Option<String>,
    /// The model to ask it for.
    #[serde(default)]
    pub model: Option<String>,
    /// The environment variable that holds its key. Otherwise the stored one counts.
    #[serde(default)]
    pub api_key_env: Option<String>,
    /// A plugin whose program does it, as `PLUGIN.NAME`.
    #[serde(default)]
    pub plugin: Option<String>,
    /// The language that is spoken, such as `en`.
    #[serde(default)]
    pub language: Option<String>,
    /// Seconds to wait for the text.
    #[serde(default)]
    pub timeout: Option<u64>,
    /// What records in the terminal.
    #[serde(default)]
    pub recorder: Option<RecorderToml>,
}

/// `[dictation.recorder]`: a program that records until it is stopped.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecorderToml {
    /// The program.
    pub command: String,
    /// Its arguments. With `{file}` it writes WAV there, without it to its output.
    #[serde(default)]
    pub args: Vec<String>,
}

impl DictationToml {
    /// What is wrong with it.
    pub(crate) fn check(&self) -> Result<(), String> {
        let no = |why: &str| Err(format!("[dictation] {why}"));
        let blank = |s: &Option<String>| s.as_ref().is_some_and(|s| s.trim().is_empty());
        if blank(&self.command) || blank(&self.base_url) || blank(&self.model) || blank(&self.api_key_env) || blank(&self.plugin) {
            return no("has a value that is empty");
        }
        if self.command.is_some() && self.base_url.is_some() {
            return no("has command and base_url; name a program or a server, not both");
        }
        if self.plugin.is_some() && self.names_own() {
            return no("has plugin and also command or base_url; name one of them");
        }
        if self.command.is_none() && (!self.args.is_empty() || !self.env.is_empty() || self.sandbox.is_some()) {
            return no("has args, env or sandbox, which belong to a command");
        }
        if self.base_url.is_none() && (self.model.is_some() || self.api_key_env.is_some()) {
            return no("has model or api_key_env, which belong to a base_url");
        }
        if self.command.is_some() && !self.args.iter().any(|a| a.contains("{file}")) {
            return no("needs {file} in args, where the program finds the recording");
        }
        if self.sandbox.as_ref().is_some_and(|s| s.off || !s.network.is_empty() || !s.write.is_empty()) {
            return no("lets its program use the network, write or leave the sandbox, which it cannot; sandbox takes only read");
        }
        if let Some(url) = &self.base_url {
            let u = url::Url::parse(url.trim()).ok().filter(|u| matches!(u.scheme(), "https" | "http") && u.has_host());
            let Some(u) = u else { return no("base_url must be an address such as https://api.openai.com/v1") };
            if !u.username().is_empty() || u.password().is_some() || u.query().is_some() || u.fragment().is_some() {
                return no("base_url holds what may be a key; use api_key_env or `stewpot login dictation`");
            }
            if self.model.is_none() {
                return no("needs model, which the server is asked for");
            }
        }
        if self.language.as_ref().is_some_and(|l| spoken(l).is_none()) {
            return no("language must be one such as en or de-DE");
        }
        if self.timeout.is_some_and(|t| t == 0 || t > MAX_TIMEOUT) {
            return no(&format!("has a timeout that is not possible; it is in seconds, up to {MAX_TIMEOUT}"));
        }
        if self.recorder.as_ref().is_some_and(|r| r.command.trim().is_empty()) {
            return Err("[dictation.recorder] needs command, the program".into());
        }
        Ok(())
    }

    fn names_own(&self) -> bool {
        self.command.is_some() || self.base_url.is_some()
    }

    fn names_one(&self) -> bool {
        self.names_own() || self.plugin.is_some()
    }
}

/// The part of a language that programs and servers know, such as `de` of `de-DE`.
fn spoken(language: &str) -> Option<String> {
    let mut parts = language.split('-');
    let first = parts.next().filter(|p| (2..=3).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphabetic()))?;
    let rest = |p: &str| (2..=8).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphanumeric());
    (language.len() <= 35 && parts.all(rest)).then(|| first.to_ascii_lowercase())
}

/// What counts of the user's and the administrator's settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dictation {
    /// The settings together.
    pub set: DictationToml,
    /// The administrator locked them and names nobody.
    pub forbidden: bool,
    /// Who turns speech into text is the administrator's choice.
    pub administrators: bool,
}

impl Dictation {
    /// Read the files. The error is for the user.
    pub fn load(data_dir: &Path, admin: &Admin) -> Result<Dictation, String> {
        let user = crate::config::user_file(data_dir, admin)?.dictation;
        let theirs = admin.cfg.dictation.clone();
        let administrators = !user.names_one() && theirs.names_one();
        // One names all of it: the key of one is not for the server of the other.
        let (mut set, other) = if administrators { (theirs, user) } else { (user, theirs) };
        // The user is asked first about the rest.
        let (first, then) = if administrators { (other.clone(), set.clone()) } else { (set.clone(), other) };
        set.language = first.language.or(then.language);
        set.timeout = first.timeout.or(then.timeout);
        set.recorder = first.recorder.or(then.recorder);
        let forbidden = !set.names_one() && admin.locked("dictation");
        Ok(Dictation { set, forbidden, administrators })
    }

    /// The name of the program, or the host of the server.
    pub fn to(&self) -> Option<String> {
        if let Some(c) = &self.set.command {
            return Some(Path::new(c).file_name().map_or_else(|| c.clone(), |n| n.to_string_lossy().into_owned()));
        }
        if let Some(p) = &self.set.plugin {
            return Some(format!("the plugin {p}"));
        }
        let u = url::Url::parse(self.set.base_url.as_deref()?.trim()).ok()?;
        Some(format!("{}{}", u.host_str()?, u.port().map(|p| format!(":{p}")).unwrap_or_default()))
    }

    /// Whether the sound stays on this computer. That of a plugin may not: what its program is allowed can change.
    pub fn local(&self) -> bool {
        let here = |u: url::Url| match u.host() {
            Some(url::Host::Domain(d)) => d == "localhost",
            Some(url::Host::Ipv4(a)) => a.is_loopback(),
            Some(url::Host::Ipv6(a)) => a.is_loopback(),
            None => false,
        };
        self.set.command.is_some() || self.set.base_url.as_ref().and_then(|u| url::Url::parse(u.trim()).ok()).is_some_and(here)
    }

    /// Why the one that the settings name cannot do it now. Better said before somebody speaks for nothing.
    pub fn problem(&self, cfg: &EngineConfig, theirs: Vec<PathBuf>) -> Option<String> {
        if let Some(c) = &self.set.command {
            let held = cfg.refuse_without_sandbox.clone().filter(|_| !cfg.sandbox.is_enforcing());
            return held.or_else(|| installed(c, self.set.env.get("PATH"), &cfg.home, theirs).err());
        }
        if let Some(p) = &self.set.plugin {
            return match cfg.admin.read() {
                Ok(a) => crate::plugins::offered_speech(&cfg.data_dir, &a).iter().all(|(plugin, n, _)| *p != format!("{plugin}.{n}")).then(|| NO_PLUGIN.into()),
                Err(e) => Some(e),
            };
        }
        let (url, Some(speech)) = (self.set.base_url.as_ref()?, &cfg.speech) else { return Some(NO_SERVERS.into()) };
        speech.key(url, self.set.api_key_env.as_deref()).err()
    }

    /// Who does it, or why nobody does.
    pub fn told(&self) -> DictationGetResult {
        let by = match &self.set {
            DictationToml { command: Some(_), .. } => DictationBy::Program,
            DictationToml { base_url: Some(_), .. } => DictationBy::Server,
            DictationToml { plugin: Some(_), .. } => DictationBy::Plugin,
            _ => DictationBy::Nobody,
        };
        let why = (by == DictationBy::Nobody).then(|| if self.forbidden { FORBIDDEN } else { UNSET }.to_string());
        let computer = if by == DictationBy::Nobody { None } else { computer() };
        DictationGetResult { by, to: self.to(), computer, model: self.set.model.clone(), local: self.local(), language: self.set.language.clone(), why, forbidden: self.forbidden, max_bytes: MAX_BYTES as u64, max_seconds: MAX_SECONDS }
    }
}

fn load(rt: &Runtime) -> Result<Dictation, String> {
    Dictation::load(&rt.cfg.data_dir, &rt.admin()?)
}

/// `dictation/get`.
pub(crate) fn get(rt: &Runtime) -> DictationGetResult {
    // Nobody knows then what is forbidden, so nothing else is used either.
    let d = match load(rt) {
        Ok(d) => d,
        Err(e) => return DictationGetResult { why: Some(e), forbidden: true, max_bytes: MAX_BYTES as u64, max_seconds: MAX_SECONDS, ..Default::default() },
    };
    let mut told = d.told();
    if told.by != DictationBy::Nobody {
        told.why = d.problem(&rt.cfg, theirs(rt));
    }
    told
}

/// Folders where an agent could have put a program.
pub(crate) fn theirs(rt: &Runtime) -> Vec<PathBuf> {
    let mut all = vec![rt.cfg.scratch_dir.clone(), rt.cfg.copies_dir.clone()];
    // Not under the lock of all sessions: others take that while they hold one of these.
    let open: Vec<_> = lock(&rt.sessions).values().cloned().collect();
    for s in open {
        all.extend([PathBuf::from(&lock(&s.meta).workspace), s.env.workspace.clone()]);
    }
    all
}

/// What this computer calls itself.
fn computer() -> Option<String> {
    #[cfg(unix)]
    let name = {
        let mut b = [0u8; 256];
        // SAFETY: a buffer of the length given. The last byte stays zero whatever is written.
        let ok = unsafe { libc::gethostname(b.as_mut_ptr().cast(), b.len() - 1) } == 0;
        ok.then(|| String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or_default()).into_owned())
    };
    #[cfg(not(unix))]
    let name = std::env::var("COMPUTERNAME").ok();
    name.map(|n| crate::questions::tidy(&n, 100)).filter(|n| !n.is_empty())
}

/// `dictation/transcribe`.
pub(crate) async fn transcribe(rt: &Arc<Runtime>, client: &ClientCtx, p: DictationTranscribeParams) -> Result<DictationTranscribeResult, RpcError> {
    let unavailable = |why: String| RpcError::new(ErrorCode::Unavailable, why);
    let d = load(rt).map_err(unavailable)?;
    if d.forbidden {
        return Err(RpcError::forbidden(FORBIDDEN));
    }
    let Some(to) = d.to() else { return Err(unavailable(UNSET.into())) };
    if let Some(why) = d.problem(&rt.cfg, theirs(rt)) {
        return Err(unavailable(why));
    }
    if p.to.as_ref().is_some_and(|t| *t != to) {
        return Err(RpcError::conflict(format!("the settings of dictation changed, and the recording would go to {to} now; nothing was sent")));
    }
    let language = match p.language.as_ref().or(d.set.language.as_ref()) {
        Some(l) => Some(spoken(l).ok_or_else(|| RpcError::invalid_params("language must be one such as en or de-DE"))?),
        None => None,
    };
    // Before it is decoded, so that no more is held than can be used.
    if p.data.len() > MAX_BYTES / 3 * 4 + 8 {
        return Err(RpcError::invalid_params(format!("the recording is larger than {} MB", MAX_BYTES >> 20)));
    }
    let bytes = B64.decode(p.data).map_err(|_| RpcError::invalid_params("data is not base64"))?;
    let sound = Sound::of(bytes).map_err(RpcError::invalid_params)?;
    let Ok(_place) = rt.dictations.try_acquire() else {
        return Err(RpcError::new(ErrorCode::RateLimited, "other recordings are being turned into text; try again in a moment"));
    };
    let wait = Duration::from_secs(d.set.timeout.unwrap_or(TIMEOUT));
    let said = match (&d.set.base_url, &d.set.plugin) {
        (_, Some(p)) => plugin(rt, client, p, &sound, language.as_deref(), wait).await,
        (Some(url), _) => tokio::select! {
            r = tokio::time::timeout(wait, server(rt, &d, url, &sound, language.as_deref(), wait)) => r.unwrap_or_else(|_| Err(format!("{to} did not answer within {} seconds", wait.as_secs()))),
            () = rt.stopping.cancelled() => Err("Stewpot is stopping".into()),
        },
        _ => program(rt, client, &d, &sound, language.as_deref(), wait).await,
    };
    // What it says about itself can hold a key.
    let clean = |e: String| crate::secrets::redact(&crate::questions::tidy(&e.replace('\n', " "), 600), &rt.cfg.secrets.known_values());
    let text = said.and_then(|t| words(&t)).map_err(|e| unavailable(clean(e)))?;
    Ok(DictationTranscribeResult { text })
}

/// Give the recording to the program of a plugin. It gets nothing else, and no session is named.
async fn plugin(rt: &Arc<Runtime>, client: &ClientCtx, name: &str, sound: &Sound, language: Option<&str>, wait: Duration) -> Result<String, String> {
    let (plugin, part) = name.split_once('.').ok_or(NO_PLUGIN)?;
    let input = serde_json::json!({"data": B64.encode(&sound.bytes), "media_type": sound.kind.media_type(), "language": language});
    let said = crate::programs::ask_for(rt, (&*client.owner, None), plugin, stewpot_protocol::ProgramPart::Speech, part, input, wait).await?;
    said["text"].as_str().map(String::from).ok_or_else(|| format!("the plugin {plugin} did not give a text"))
}

async fn server(rt: &Runtime, d: &Dictation, base_url: &str, sound: &Sound, language: Option<&str>, timeout: Duration) -> Result<String, String> {
    let Some(speech) = &rt.cfg.speech else { return Err(NO_SERVERS.into()) };
    let key = speech.key(base_url, d.set.api_key_env.as_deref())?;
    if let Some(k) = key.as_ref().filter(|k| k.len() >= 8) {
        rt.cfg.secrets.hide(k);
    }
    speech.transcribe(Speech { base_url, model: d.set.model.as_deref().unwrap_or_default(), language, key: key.as_deref(), sound, timeout }).await
}

/// The folder of one recording. It goes when the call is over, however it ends. A lock beside it, where no
/// program can write, says that somebody still uses it: it goes with the process, also with one that is killed.
pub struct Folder {
    path: PathBuf,
    lock: Option<std::fs::File>,
}

impl Folder {
    /// A new one for a recording that is made here.
    pub fn new(data_dir: &Path) -> std::io::Result<Folder> {
        Folder::hold(crate::paths::normalize(data_dir).join("servers").join(format!("{NAME}{}", uuid::Uuid::now_v7().simple())))
    }

    fn hold(path: PathBuf) -> std::io::Result<Folder> {
        crate::confine::make_private(path.parent().ok_or(std::io::ErrorKind::InvalidInput)?)?;
        let at = path.with_extension(LOCK);
        for _ in 0..5 {
            let f = std::fs::File::options().create(true).truncate(false).write(true).open(&at)?;
            match f.try_lock() {
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
                Err(std::fs::TryLockError::WouldBlock) => continue,
                Ok(()) => {}
            }
            // Whoever clears up can be faster than the lock.
            if still(&f, &at) {
                crate::confine::make_private(&path)?;
                return Ok(Folder { path, lock: Some(f) });
            }
        }
        Err(std::io::ErrorKind::WouldBlock.into())
    }

    /// Where it is.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
        // While it is held: otherwise somebody else could take it just before it goes, and would have none.
        let _ = std::fs::remove_file(self.path.with_extension(LOCK));
        self.lock = None;
    }
}

/// Whether the open file is the one at `at`. It can be deleted between opening and locking, and another one made.
fn still(f: &std::fs::File, at: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!((f.metadata(), at.metadata()), (Ok(a), Ok(b)) if (a.dev(), a.ino()) == (b.dev(), b.ino()))
    }
    #[cfg(not(unix))]
    {
        // There a name is not free while somebody has the file open.
        let _ = f;
        at.exists()
    }
}

/// Remove the recordings of processes that are gone.
pub fn clear(data_dir: &Path) {
    sweep(&crate::paths::normalize(data_dir).join("servers"));
}

pub(crate) fn sweep(servers: &Path) {
    for e in std::fs::read_dir(servers).into_iter().flatten().flatten() {
        // The lock is there before the folder is, and goes after it. A folder without one is that of a tool
        // server that has such a name.
        let (at, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
        if !name.strip_suffix(".lock").is_some_and(|n| n.starts_with(NAME) && !n.contains('.')) {
            continue;
        }
        if let Some(f) = std::fs::File::options().write(true).open(&at).ok().filter(|f| f.try_lock().is_ok() && still(f, &at)) {
            drop(Folder { path: at.with_extension(""), lock: Some(f) });
        }
    }
}

fn save(at: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new();
    f.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut f, 0o600);
    f.open(at)?.write_all(bytes)
}

fn from_home(s: &str, home: &Path) -> String {
    s.strip_prefix("~/").map_or_else(|| s.to_string(), |rest| home.join(rest).display().to_string())
}

/// A program that the user's settings name, and the `PATH` it was found on. A name means what is installed on
/// this computer, and nothing in the folders of `theirs`, where an agent could have put it.
pub fn installed(command: &str, path: Option<&String>, home: &Path, mut theirs: Vec<PathBuf>) -> Result<(String, String), String> {
    let command = from_home(command, home);
    // For somebody who works in their home folder, that would be everything they installed.
    theirs.retain(|t| !home.starts_with(t));
    let path = crate::confine::path_without(path, &theirs)?;
    if command.contains(['/', '\\']) {
        return match Path::new(&command) {
            p if !p.is_absolute() => Err(format!("{command} is neither a name nor a whole path")),
            // Windows adds it, too.
            p if !p.is_file() && cfg!(windows) && Path::new(&format!("{command}.exe")).is_file() => Ok((format!("{command}.exe"), path)),
            p if !p.is_file() => Err(format!("{command} is not there")),
            _ => Ok((command, path)),
        };
    }
    let found = crate::confine::on_path(&command, &path).or_else(|| cfg!(windows).then(|| crate::confine::on_path(&format!("{command}.exe"), &path))?);
    let found = found.ok_or_else(|| format!("{command} is not installed, or not on the PATH"))?;
    Ok((found.display().to_string(), path))
}

/// Run the user's program on the recording, as other programs of theirs run: in the sandbox. It has no
/// network, and a folder of its own that holds nothing but the recording.
async fn program(rt: &Runtime, client: &ClientCtx, d: &Dictation, sound: &Sound, language: Option<&str>, wait: Duration) -> Result<String, String> {
    let (home, written) = (&rt.cfg.home, d.set.command.as_deref().unwrap_or_default());
    let (command, path) = installed(written, d.set.env.get("PATH"), home, theirs(rt))?;
    let mut own_env = d.set.env.clone();
    own_env.insert("PATH".into(), path);
    crate::external_agents::hide_keys(rt, &own_env);

    let mut spec = McpServerSpec {
        name: format!("{NAME}{}", uuid::Uuid::now_v7().simple()),
        command: Some(command.clone()),
        args: vec![],
        env: own_env.clone(),
        url: None,
        cwd: None,
        headers: BTreeMap::new(),
        enabled_tools: vec![],
        trust: "untrusted".into(),
        instance: "per_session".into(),
        skills: false,
        sandbox: d.set.sandbox.clone(),
    };
    let own = crate::confine::own_home(&rt.cfg.data_dir, &client.owner, &Whose::User, &spec.name);
    let folder = Folder::hold(own.clone()).map_err(|e| format!("{}: {e}", own.display()))?;
    let file = own.join(format!("recording.{}", sound.kind.extension()));
    save(&file, &sound.bytes).map_err(|e| format!("the recording could not be put into a file: {e}"))?;
    let fill = |a: &String| from_home(a, home).replace("{file}", &file.display().to_string()).replace("{language}", language.unwrap_or("auto"));
    spec.args = d.set.args.iter().map(fill).collect();

    let env = PlanEnv { workspace: own.clone(), scratch: rt.cfg.scratch_dir.clone(), shared: Default::default(), home: home.clone(), project: None };
    let loaded = Loader { data_dir: &rt.cfg.data_dir, admin: &rt.admin()?, env: &env }.load(&[ConfigSource::User]);
    let deny = crate::session::deny_rules(rt, &loaded, &[], &env);
    // Who wrote the setting allowed it, but nobody allows what is denied.
    let mut pol = policy::Policy::new(crate::paths::to_policy_path(&own));
    deny.iter().for_each(|r| pol.add_deny(r.clone()));
    let argv = std::iter::once(written.to_string()).chain(d.set.args.iter().cloned()).collect();
    let decl = crate::tools::ShellTool.spec().capabilities;
    let action = to_action("dictation", "core.shell", &CallPlan { pipelines: vec![vec![argv]], ..Default::default() }, &decl);
    if let policy::Decision::Rejected(r) = policy::decide(&pol, &crate::tool::policy_capabilities(&decl, &env), &action, &[]) {
        return Err(r.reason);
    }

    let around = Around { sandbox: &rt.cfg.sandbox, home, data_dir: &rt.cfg.data_dir, owner: &client.owner, workspace: &own, deny: &deny, limits: loaded.command_limits() };
    let args = spec.args.clone();
    let run = crate::confine::server(&around, &[], &Loaded { spec, from: Whose::User, own: vec![], part: None, seal: None });
    let mut all = crate::sandbox::allowlisted_env(&[]);
    all.extend(own_env.clone());
    let mut cmd = CommandSpec { program: command, args, cwd: own.clone(), env: all, stdin: None, after_kill: None };
    if let Some(c) = &run.sandbox {
        cmd = c.wrap(cmd, &own_env).map_err(|e| e.to_string())?;
    }
    let limits = crate::sandbox::ResourceLimits { wall: wait, max_output: 0, ..run.limits };
    let (mut said, mut why) = (vec![], vec![]);
    let sink = |is_err: bool, bytes: &[u8]| {
        let to = if is_err { &mut why } else { &mut said };
        to.extend_from_slice(bytes);
        // The end says what went wrong. Of the text, one byte too many is enough to refuse it.
        if is_err && to.len() > 2 * MAX_PRINTED {
            to.drain(..MAX_PRINTED);
        } else if !is_err {
            to.truncate(MAX_PRINTED + 1);
        }
    };
    let end = crate::sandbox::run_streams(&cmd, &limits, &rt.stopping, Some(Duration::from_secs(1)), &|| Duration::ZERO, sink).await;
    drop(folder);
    let name = d.to().unwrap_or_default();
    let end = end.map_err(|e| format!("{name} could not be started: {e}"))?;
    if end.cancelled {
        return Err("Stewpot is stopping".into());
    }
    if end.timed_out {
        return Err(format!("{name} did not end within {} seconds; a smaller model is faster, and timeout in [dictation] gives it longer", wait.as_secs()));
    }
    if let Some(o) = end.over {
        return Err(format!("{name} was ended: {o}"));
    }
    if end.status != Some(0) {
        let why = String::from_utf8_lossy(&why);
        let last: Vec<&str> = why.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let last = last[last.len().saturating_sub(3)..].join(" ");
        let from = last.char_indices().rev().nth(MAX_WHY).map_or(0, |(i, _)| i);
        let code = end.status.map_or("a signal".into(), |c| format!("code {c}"));
        return Err(format!("{name} ended with {code}{}{}", if last.is_empty() { "" } else { ": " }, &last[from..]));
    }
    if said.len() > MAX_PRINTED {
        return Err(format!("{name} printed far more than anybody can say in that time"));
    }
    Ok(String::from_utf8_lossy(&said).into_owned())
}

/// The words as they go into the message box: one line of plain text that cannot be taken for a command.
fn words(said: &str) -> Result<String, String> {
    // A joiner between letters is part of how some languages are written.
    let seen = |c: &char| !crate::questions::hidden(*c) || matches!(c, '\u{200c}' | '\u{200d}');
    let line = said.split(|c: char| c.is_whitespace()).map(|w| w.chars().filter(seen).collect::<String>()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    // What whisper.cpp prints for silence.
    if line == "[BLANK_AUDIO]" {
        return Ok(String::new());
    }
    if line.chars().count() > MAX_TEXT {
        return Err("the text is far longer than anybody can say in that time".into());
    }
    // At the start of a message these run something.
    Ok(line.trim_start_matches(['/', '!', ' ']).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(user: &str, admin: &str) -> Result<Dictation, String> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), user).unwrap();
        let admin = if admin.is_empty() { Admin::default() } else { Admin::from_text(admin, Path::new("/etc/stewpot/config.toml"))? };
        Dictation::load(dir.path(), &admin)
    }

    const PROGRAM: &str = "[dictation]\ncommand = \"/opt/w/whisper-cli\"\nargs = [\"-f\", \"{file}\"]\n";
    const SERVER: &str = "[dictation]\nbase_url = \"https://speech.example.com/v1\"\nmodel = \"whisper-1\"\n";

    #[test]
    fn one_program_or_one_server_is_named() {
        let p = read(PROGRAM, "").unwrap().told();
        assert!(p.by == DictationBy::Program && p.to.as_deref() == Some("whisper-cli") && p.local && p.why.is_none());
        let s = read(SERVER, "").unwrap().told();
        assert!(s.by == DictationBy::Server && s.to.as_deref() == Some("speech.example.com") && !s.local && s.model.as_deref() == Some("whisper-1"));
        for (at, local) in [("http://127.0.0.1:8080/v1", true), ("http://localhost/v1", true), ("http://[::1]:9/v1", true), ("http://192.168.1.5/v1", false), ("https://localhost.example.com/v1", false)] {
            assert_eq!(read(&format!("[dictation]\nbase_url = \"{at}\"\nmodel = \"m\"\n"), "").unwrap().local(), local, "{at}");
        }
        assert_eq!(read("[dictation]\nbase_url = \"http://127.0.0.1:8080/v1\"\nmodel = \"m\"\n", "").unwrap().to().unwrap(), "127.0.0.1:8080");
        let none = read("", "").unwrap().told();
        assert!(none.by == DictationBy::Nobody && !none.forbidden && none.why.unwrap().contains("[dictation] in config.toml"));
    }

    #[test]
    fn mistakes_are_told() {
        for (set, says) in [
            ("command = \"w\"\nargs = [\"{file}\"]\nbase_url = \"https://a.example\"\nmodel = \"m\"", "not both"),
            ("command = \"w\"", "{file}"),
            ("args = [\"{file}\"]", "belong to a command"),
            ("base_url = \"https://a.example\"", "needs model"),
            ("model = \"m\"", "belong to a base_url"),
            ("base_url = \"https://me:secret@a.example\"\nmodel = \"m\"", "may be a key"),
            ("base_url = \"https://a.example/?key=1\"\nmodel = \"m\"", "may be a key"),
            ("base_url = \"a.example\"\nmodel = \"m\"", "must be an address"),
            ("language = \"english; rm\"", "such as en"),
            ("timeout = 601", "up to 600"),
            ("timeout = 0", "up to 600"),
            ("command = \" \"\nargs = [\"{file}\"]", "is empty"),
            ("command = \"w\"\nargs = [\"{file}\"]\n[dictation.sandbox]\nnetwork = [\"*\"]", "takes only read"),
            ("command = \"w\"\nargs = [\"{file}\"]\n[dictation.sandbox]\noff = true", "takes only read"),
            ("[dictation.recorder]\ncommand = \"\"", "needs command"),
        ] {
            let e = read(&format!("[dictation]\n{set}\n"), "").unwrap_err();
            assert!(e.contains(says), "{set}: {e}");
        }
    }

    #[test]
    fn the_administrator_decides_first() {
        // Theirs counts where the user names nobody.
        let d = read("[dictation]\nlanguage = \"de\"\n", SERVER).unwrap();
        assert!(d.administrators && d.to().as_deref() == Some("speech.example.com") && d.set.language.as_deref() == Some("de"));
        // The user's own replaces it whole.
        let key = format!("{SERVER}api_key_env = \"THEIRS\"\n");
        let d = read("[dictation]\nbase_url = \"https://mine.example/v1\"\nmodel = \"m\"\n", &key).unwrap();
        assert!(!d.administrators && d.set.api_key_env.is_none() && d.to().as_deref() == Some("mine.example"));
        let locked = format!("[admin]\nlocked = [\"dictation\"]\n{SERVER}");
        assert_eq!(read(PROGRAM, &locked).unwrap().to().as_deref(), Some("speech.example.com"));
        let none = read(PROGRAM, "[admin]\nlocked = [\"dictation\"]\n").unwrap().told();
        assert!(none.forbidden && none.by == DictationBy::Nobody && none.why.unwrap().contains("administrator"));
    }

    // On Windows the file has to belong to the administrators.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_administrator_can_forbid_it() {
        let dir = tempfile::tempdir().unwrap();
        let at = |p: &str| dir.path().join(p);
        for d in ["data", "etc"] {
            std::fs::create_dir(at(d)).unwrap();
        }
        std::fs::write(at("data/config.toml"), SERVER).unwrap();
        std::fs::write(at("etc/config.toml"), "[admin]\nlocked = [\"dictation\"]\n").unwrap();
        let mut cfg = crate::EngineConfig::from_home();
        (cfg.data_dir, cfg.scratch_dir, cfg.copies_dir, cfg.home) = (at("data"), at("scratch"), at("copies"), at("home"));
        cfg.admin = crate::admin::Place::for_tests(&at("etc/config.toml"), dir.path());
        let engine = crate::Engine::new(cfg).unwrap();
        let (outbound, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = ClientCtx { client_id: "c".into(), owner: "o".into(), scopes: vec![stewpot_protocol::Scope::SendTurns], sessions: None, agent: None, capabilities: Default::default(), outbound };
        let d = engine.handle(&client, "dictation/get", serde_json::json!({})).await.unwrap();
        assert!(d["forbidden"] == true && d["by"] == "nobody" && d["why"].as_str().unwrap().contains("administrator"), "{d}");
        let sound = B64.encode(sound::wav(16_000, &sound::tests::tone(1.0)));
        let e = engine.handle(&client, "dictation/transcribe", serde_json::json!({"data": sound})).await.unwrap_err();
        assert_eq!(e.kind(), ErrorCode::Forbidden);
        // Settings that nobody can read may forbid it too.
        std::fs::write(at("etc/config.toml"), "[admin").unwrap();
        let d = engine.handle(&client, "dictation/get", serde_json::json!({})).await.unwrap();
        assert!(d["forbidden"] == true && d["by"] == "nobody", "{d}");
    }

    #[test]
    fn words_are_one_line_of_plain_text() {
        assert_eq!(words("\n Fix the\r\n parser,\tplease. \n").unwrap(), "Fix the parser, please.");
        assert_eq!(words("a\u{1b}[31mb\u{7}\u{202e}c\u{200b}d").unwrap(), "a[31mbcd");
        assert_eq!(words("नमस्ते क्\u{200d}ष").unwrap(), "नमस्ते क्\u{200d}ष");
        assert_eq!(words(" [BLANK_AUDIO]\n").unwrap(), "");
        for command in ["/mode auto", "! rm -rf x", " / /quit", "!/quit"] {
            assert!(!words(command).unwrap().starts_with(['/', '!']), "{command}");
        }
        assert_eq!(words("look at src/main.rs!").unwrap(), "look at src/main.rs!");
        assert!(words(&"a ".repeat(MAX_TEXT)).is_err());
    }

    #[test]
    fn a_language_is_a_short_name() {
        assert_eq!(spoken("de-DE").as_deref(), Some("de"));
        assert_eq!(spoken("EN").as_deref(), Some("en"));
        for no in ["", "e", "--help", "en --file x", "en-", "../x", "english"] {
            assert_eq!(spoken(no), None, "{no}");
        }
    }

    /// Somebody clears up at the very moment when a folder begins.
    #[test]
    fn a_folder_in_use_always_has_its_lock() {
        let dir = tempfile::tempdir().unwrap();
        let over = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| while !over.load(std::sync::atomic::Ordering::Relaxed) {
                    sweep(dir.path());
                });
            }
            let bad = (0..4000).filter(|n| {
                let path = dir.path().join(format!("dictation-{n}"));
                let held = Folder::hold(path.clone());
                held.is_ok() && { std::thread::yield_now(); !path.with_extension(LOCK).exists() }
            }).count();
            over.store(true, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(bad, 0);
        });
    }

    #[test]
    fn what_a_crash_left_goes() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["dictation-left", "dictation-0123456789ab", "server-old"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::fs::write(dir.path().join("dictation-left.lock"), "").unwrap();
        // One whose folder was never made, or is gone already.
        std::fs::write(dir.path().join("dictation-early.lock"), "").unwrap();
        let used = Folder::hold(dir.path().join("dictation-used")).unwrap();
        sweep(dir.path());
        let mut left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["dictation-0123456789ab", "dictation-used", "dictation-used.lock", "server-old"], "a tool server can have that name too");
        drop(used);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
