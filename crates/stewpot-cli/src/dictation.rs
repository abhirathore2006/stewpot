//! Speaking instead of typing at this computer: the microphone for the terminal interface (DIC-5, DIC-6),
//! `stewpot dictation`, and the keys of servers that turn speech into text.

use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use base64::Engine as _;
use clap::Subcommand;
use serde_json::json;
use stewpot_core::dictation::sound::{wav, Sound};
use stewpot_core::dictation::{clear, installed, Dictation, Folder, RecorderToml};
use stewpot_core::interfaces::{Speech, SpeechToText};
use stewpot_core::EngineConfig;
use stewpot_protocol::dictation::{MAX_BYTES, MAX_SECONDS};
use stewpot_protocol::{DictationBy, DictationGetResult, DictationTranscribeResult};
use tokio::io::AsyncReadExt;

use crate::tui::clean;
use crate::Common;

/// Samples a second. Speech models work with these, so more would only be larger.
const RATE: u32 = 16_000;
/// Bytes of sound that are kept, with room for a header.
const ROOM: usize = MAX_BYTES - 4096;
/// How long a recorder may take to end after it is told to.
const PATIENCE: Duration = Duration::from_secs(2);
/// Louder than this is a sound, quieter the noise of the microphone itself.
const QUIET: f32 = 0.003;
/// What recorders need to find the microphone. Nothing else goes along, such as keys.
const SOUND_ENV: [&str; 10] = ["XDG_RUNTIME_DIR", "PULSE_SERVER", "PULSE_COOKIE", "PIPEWIRE_RUNTIME_DIR", "PIPEWIRE_REMOTE", "DBUS_SESSION_BUS_ADDRESS", "ALSA_CONFIG_PATH", "ALSA_CARD", "AUDIODEV", "AUDIODRIVER"];

/// How a recorder gives its sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gives {
    /// Plain samples to its output, as asked for.
    Samples,
    /// WAV to its output, or into the file that `{file}` stands for.
    Wav,
}

/// Programs that record until they are stopped, best first. None is run to find out.
fn usual(os: &str) -> &'static [(&'static str, &'static [&'static str], Gives)] {
    use Gives::{Samples, Wav};
    const REC: (&str, &[&str], Gives) = ("rec", &["-q", "-c", "1", "-r", "16000", "-b", "16", "-e", "signed-integer", "-L", "-t", "raw", "-"], Samples);
    const SOX: (&str, &[&str], Gives) = ("sox", &["-q", "-d", "-c", "1", "-r", "16000", "-b", "16", "-e", "signed-integer", "-L", "-t", "raw", "-"], Samples);
    match os {
        "macos" => &[REC, SOX, ("ffmpeg", &["-nostdin", "-hide_banner", "-loglevel", "error", "-f", "avfoundation", "-i", ":default", "-ac", "1", "-ar", "16000", "-f", "s16le", "pipe:1"], Samples)],
        "linux" => &[
            ("arecord", &["-q", "-t", "raw", "-f", "S16_LE", "-r", "16000", "-c", "1"], Samples),
            ("pw-record", &["--rate", "16000", "--channels", "1", "--format", "s16", "{file}"], Wav),
            REC,
            ("ffmpeg", &["-nostdin", "-hide_banner", "-loglevel", "error", "-f", "pulse", "-i", "default", "-ac", "1", "-ar", "16000", "-f", "s16le", "pipe:1"], Samples),
        ],
        _ => &[REC, SOX],
    }
}

/// A recorder that was found.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Recorder {
    /// The whole path of the program.
    program: String,
    args: Vec<String>,
    gives: Gives,
    path: String,
}

fn find(set: Option<&RecorderToml>, path: Option<&String>, home: &Path, theirs: &[PathBuf]) -> Result<Recorder, String> {
    if let Some(r) = set {
        let (program, path) = installed(&r.command, path, home, theirs.to_vec()).map_err(|e| format!("the recorder of [dictation.recorder] cannot be used: {e}"))?;
        return Ok(Recorder { program, args: r.args.clone(), gives: Gives::Wav, path });
    }
    let all = usual(std::env::consts::OS);
    let found = all.iter().find_map(|(name, args, gives)| {
        let (program, path) = installed(name, path, home, theirs.to_vec()).ok()?;
        Some(Recorder { program, args: args.iter().map(|a| a.to_string()).collect(), gives: *gives, path })
    });
    let names: Vec<&str> = all.iter().map(|a| a.0).collect();
    found.ok_or_else(|| format!("no program that records was found; install one of {}, or name one under [dictation.recorder] in config.toml", names.join(", ")))
}

/// Where the terminal interface gets sound from. Tests have their own.
pub trait Microphone: Send + Sync {
    /// Start to record. The error is for the user.
    fn start(&self) -> Result<Recording, String>;
}

/// The microphone of this computer, through a program that the user has.
pub struct System {
    pub cfg: EngineConfig,
    /// The folder of the project, if it is on this computer.
    pub folder: PathBuf,
}

impl System {
    fn recorder(&self) -> Result<Recorder, String> {
        // The administrator of this computer also decides about its microphone, wherever the text is made.
        let d = Dictation::load(&self.cfg.data_dir, &self.cfg.admin.read()?)?;
        if d.forbidden {
            return Err("the administrator of this computer does not allow dictation".into());
        }
        find(d.set.recorder.as_ref(), None, &self.cfg.home, &[self.folder.clone(), self.cfg.scratch_dir.clone(), self.cfg.copies_dir.clone()])
    }
}

impl Microphone for System {
    fn start(&self) -> Result<Recording, String> {
        // With another computer, no engine starts here that does it.
        clear(&self.cfg.data_dir);
        Recording::start(&self.recorder()?, &self.cfg.data_dir)
    }
}

/// What came so far.
#[derive(Default)]
struct Heard {
    sound: Vec<u8>,
    why: Vec<u8>,
    /// The recorder closed its output, so it ended by itself.
    ended: bool,
}

/// A recording that goes on. Dropping it ends the recorder and throws the sound away.
pub struct Recording {
    /// The recorder. Where there is a guard, that is its child, and ends it also when Stewpot cannot. Never waited
    /// for here: until it is, the number of its group is given to nobody else.
    child: tokio::process::Child,
    /// To the guard and back.
    #[cfg(unix)]
    line: std::os::unix::net::UnixStream,
    #[cfg(unix)]
    guard: Guard,
    heard: Arc<Mutex<Heard>>,
    readers: Vec<tokio::task::JoinHandle<()>>,
    /// The folder with its file, for a recorder that needs one. Private, and gone with this.
    file: Option<(Folder, PathBuf)>,
    gives: Gives,
    name: String,
    begun: Instant,
}

#[cfg(unix)]
#[derive(Clone, Copy, PartialEq)]
enum Guard {
    Watching,
    /// It said that the recorder is done.
    Done,
    /// Somebody ended it, and nobody watches the recorder.
    Lost,
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.end();
        // What escaped finds its output closed, instead of somebody who still listens.
        self.readers.iter().for_each(|r| r.abort());
    }
}

/// This program, also after an update put another file in its place.
#[cfg(unix)]
fn me() -> std::io::Result<PathBuf> {
    let own = Path::new("/proc/self/exe");
    if cfg!(target_os = "linux") && own.exists() { Ok(own.into()) } else { std::env::current_exe() }
}

fn held(h: &Mutex<Heard>) -> std::sync::MutexGuard<'_, Heard> {
    h.lock().unwrap_or_else(|e| e.into_inner())
}

impl Recording {
    fn start(r: &Recorder, data_dir: &Path) -> Result<Recording, String> {
        let name = Path::new(&r.program).file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let file = if r.args.iter().any(|a| a.contains("{file}")) {
            let dir = Folder::new(data_dir).map_err(|e| format!("there is no place for the recording: {e}"))?;
            let at = dir.path().join("recording.wav");
            Some((dir, at))
        } else {
            None
        };
        let at = file.as_ref().map(|f| f.1.display().to_string()).unwrap_or_default();
        let mut env = stewpot_core::sandbox::allowlisted_env(&SOUND_ENV.map(String::from));
        env.insert("PATH".into(), r.path.clone());
        let args = r.args.iter().map(|a| a.replace("{file}", &at));
        let cannot = |e: std::io::Error| format!("{name} could not be started: {e}");
        #[cfg(unix)]
        let (mut c, line) = {
            let (line, theirs) = std::os::unix::net::UnixStream::pair().map_err(cannot)?;
            line.set_nonblocking(true).map_err(cannot)?;
            let mut c = tokio::process::Command::new(me().map_err(cannot)?);
            // Stewpot ends it before. This is for one that hangs.
            c.arg(crate::guard::NAME).arg((MAX_SECONDS + 5).to_string()).arg(file.as_ref().map_or(Path::new(""), |f| f.0.path())).arg(&r.program);
            c.arg0("stewpot").stdin(std::os::fd::OwnedFd::from(theirs)).process_group(0);
            (c, line)
        };
        #[cfg(not(unix))]
        let mut c = {
            let mut c = tokio::process::Command::new(&r.program);
            c.stdin(Stdio::null()).kill_on_drop(true);
            c
        };
        c.args(args).env_clear().envs(env).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().map_err(cannot)?;
        // It holds the other end of the line, which has to close with the guard.
        drop(c);
        let heard = Arc::new(Mutex::new(Heard::default()));
        let mut readers = vec![];
        if let (Some(mut out), Some(mut err)) = (child.stdout.take(), child.stderr.take()) {
            let (a, b) = (heard.clone(), heard.clone());
            readers.push(tokio::spawn(async move {
                let mut buf = vec![0; 16 * 1024];
                while let Ok(n @ 1..) = out.read(&mut buf).await {
                    let mut h = held(&a);
                    let n = n.min(ROOM - h.sound.len());
                    h.sound.extend_from_slice(&buf[..n]);
                }
                held(&a).ended = true;
            }));
            readers.push(tokio::spawn(async move {
                let mut buf = vec![0; 4096];
                while let Ok(n @ 1..) = err.read(&mut buf).await {
                    let mut h = held(&b);
                    h.why.extend_from_slice(&buf[..n]);
                    // The end says what went wrong.
                    let over = h.why.len().saturating_sub(4096);
                    h.why.drain(..over);
                }
            }));
        }
        Ok(Recording { child, #[cfg(unix)] line, #[cfg(unix)] guard: Guard::Watching, heard, readers, file, gives: r.gives, name, begun: Instant::now() })
    }

    /// Whether there will be no more: the longest time is over, there is no more room, or the recorder ended.
    pub fn over(&mut self) -> bool {
        #[cfg(unix)]
        if self.watched() == Guard::Lost {
            self.end();
            return true;
        }
        let written = self.file.as_ref().and_then(|f| f.1.metadata().ok()).map_or(0, |m| m.len() as usize);
        let h = held(&self.heard);
        self.begun.elapsed() >= Duration::from_secs(MAX_SECONDS) || h.ended || h.sound.len().max(written) >= ROOM
    }

    /// What the guard said, or that it is gone.
    #[cfg(unix)]
    fn watched(&mut self) -> Guard {
        use std::io::{ErrorKind, Read};
        if self.guard == Guard::Watching {
            self.guard = match self.line.read(&mut [0; 8]) {
                Ok(1..) => Guard::Done,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => Guard::Watching,
                _ => Guard::Lost,
            };
        }
        self.guard
    }

    /// End the recorder, and what it started, at once.
    fn end(&mut self) {
        #[cfg(unix)]
        if let Some(group) = self.child.id().and_then(|p| i32::try_from(p).ok()).filter(|p| *p > 1) {
            // SAFETY: no memory is involved. The guard leads this group and is not waited for, so the number is
            // still its own, whoever of them is gone already.
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
        #[cfg(not(unix))]
        let _ = self.child.start_kill();
    }

    /// End it, and look at what was recorded. The error is for the user.
    pub async fn stop(mut self) -> Result<Sound, String> {
        // Of its own accord before it was stopped: then what it says is why.
        let early = held(&self.heard).ended;
        #[cfg(unix)]
        {
            use std::io::Write;
            // One byte always fits, and that nobody hears it is noticed below.
            let _ = self.line.write_all(&[crate::guard::STOP]);
            // The file is whole when they are done.
            let until = Instant::now() + 2 * PATIENCE;
            while self.watched() == Guard::Watching && Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        self.end();
        for r in &mut self.readers {
            let _ = tokio::time::timeout(PATIENCE, r).await;
        }
        #[cfg(unix)]
        if self.guard == Guard::Lost {
            return Err("The process that watches the recorder was ended from outside. So the recorder was stopped too, and what you said was thrown away.".into());
        }
        let (mut sound, why) = {
            let mut h = held(&self.heard);
            (std::mem::take(&mut h.sound), String::from_utf8_lossy(&h.why).into_owned())
        };
        if let Some((_, at)) = &self.file {
            use std::io::Read;
            if let Ok(f) = std::fs::File::open(at) {
                sound.clear();
                let _ = f.take(ROOM as u64).read_to_end(&mut sound);
            }
        }
        let name = &self.name;
        let why = why.lines().map(str::trim).filter(|l| !l.is_empty()).map(clean).collect::<Vec<_>>();
        let why = why[why.len().saturating_sub(2)..].join(" ").chars().take(300).collect::<String>();
        if sound.is_empty() && why.contains(" could not be started: ") {
            return Err(why);
        }
        if sound.is_empty() {
            let end = if early { "ended without recording anything" } else { "recorded nothing" };
            return Err(format!("{name} {end}{}. {}", if why.is_empty() { String::new() } else { format!(": {}", why.trim_end_matches('.')) }, allowed()));
        }
        let sound = Sound::of(if self.gives == Gives::Samples { wav(RATE, &sound) } else { sound }).map_err(|e| format!("{name}: {e}"))?;
        match sound.peak() {
            // Even a quiet room is not this quiet.
            Some(0.0) => Err(format!("The recording holds no sound at all. {}", allowed())),
            Some(p) if p < QUIET => Err("Nothing was heard. Is the right microphone chosen in the settings of this computer?".into()),
            _ => Ok(sound),
        }
    }
}

/// What to look at when a system lets nobody listen.
fn allowed() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS may refuse the microphone to this terminal: see System Settings, Privacy & Security, Microphone."
    } else if cfg!(windows) {
        "Windows may refuse the microphone to desktop apps: see Settings, Privacy & security, Microphone."
    } else {
        "Is a microphone there, and may you use it? Over SSH, it is that of the other computer."
    }
}

/// Parameters of `dictation/transcribe`.
pub fn params(sound: &Sound, to: &str) -> serde_json::Value {
    json!({"data": base64::engine::general_purpose::STANDARD.encode(&sound.bytes), "to": to})
}

/// Where the user of this computer agreed that what they say may go.
fn agreements(data_dir: &Path) -> PathBuf {
    data_dir.join("dictation.json")
}

fn places(data_dir: &Path) -> Vec<String> {
    std::fs::read(agreements(data_dir)).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).and_then(|v| serde_json::from_value(v["agreed"].clone()).ok()).unwrap_or_default()
}

pub fn agreed(data_dir: &Path, place: &str) -> bool {
    places(data_dir).iter().any(|p| p == place)
}

/// Do not ask about this place again. `stewpot dictation forget` takes it back.
pub fn agree(data_dir: &Path, place: &str) -> Result<()> {
    let mut all = places(data_dir);
    all.push(place.into());
    std::fs::create_dir_all(data_dir)?;
    std::fs::write(agreements(data_dir), serde_json::to_string_pretty(&json!({"agreed": all}))? + "\n")?;
    Ok(())
}

const KEY: &str = "dictation";

/// Asks servers for dictation, with the keys that are stored on this computer.
pub struct Server(pub PathBuf);

fn same(a: &str, b: &str) -> bool {
    a.trim().trim_end_matches('/') == b.trim().trim_end_matches('/')
}

#[async_trait]
impl SpeechToText for Server {
    fn key(&self, base_url: &str, variable: Option<&str>) -> Result<Option<String>, String> {
        let var = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        if let Some(v) = variable {
            return var(v).map(Some).ok_or_else(|| format!("api_key_env of [dictation] names {v}, which is not set where Stewpot runs"));
        }
        // A key goes to the address it was given for, and nowhere else.
        let stored = |name: &str| stewpot_auth::model_key(&self.0, name).map_err(|e| e.to_string());
        if let Some(k) = stored(KEY)?.filter(|k| k.base_url.as_ref().is_some_and(|u| same(u, base_url))) {
            return Ok(Some(k.key));
        }
        let usual = stewpot_providers::DEFAULT_OPENAI_BASE_URL;
        if let Some(k) = var("OPENAI_API_KEY") {
            let at = var("OPENAI_BASE_URL").unwrap_or_else(|| usual.into());
            return Ok(if same(&at, base_url) { Some(k) } else { None });
        }
        Ok(stored("openai")?.filter(|k| same(k.base_url.as_deref().unwrap_or(usual), base_url)).map(|k| k.key))
    }

    async fn transcribe(&self, speech: Speech<'_>) -> Result<String, String> {
        stewpot_providers::speech::transcribe(speech).await
    }
}

/// The address that `stewpot login dictation` stores a key for: the one given, or that of the settings.
pub fn address(data_dir: &Path, given: Option<String>) -> Result<String> {
    if let Some(u) = given {
        return Ok(u);
    }
    let admin = EngineConfig::from_home().admin.read().map_err(anyhow::Error::msg)?;
    let set = Dictation::load(data_dir, &admin).map_err(anyhow::Error::msg)?.set.base_url;
    set.ok_or_else(|| anyhow!("set base_url under [dictation] in config.toml first, or name the server here with --base-url"))
}

#[derive(Subcommand)]
pub enum DictationCmd {
    /// Turn a recording into text, as dictation would. It goes to the program or server that is set.
    Test {
        /// The recording: WAV, FLAC, Ogg or MP3.
        file: PathBuf,
    },
    /// Ask again before what you say in this terminal goes to a server.
    Forget,
}

const HOW: &str = r#"Nobody turns speech into text yet. Add one of these to config.toml:

    # A program on this computer, such as whisper.cpp. The sound stays here.
    [dictation]
    command = "whisper-cli"
    args = ["-m", "~/models/ggml-base.bin", "-l", "{language}", "-nt", "-np", "-f", "{file}"]

    # Or a server with the OpenAI API. The sound goes there.
    [dictation]
    base_url = "https://api.openai.com/v1"
    model = "whisper-1"

The key of a server is stored with: stewpot login dictation"#;

pub async fn main(common: &Common, cmd: Option<DictationCmd>) -> Result<ExitCode> {
    let cfg = crate::setup::engine_config(common)?;
    let d = Dictation::load(&cfg.data_dir, &cfg.admin.read().map_err(anyhow::Error::msg)?).map_err(anyhow::Error::msg)?;
    if let Some(DictationCmd::Forget) = cmd {
        let at = agreements(&cfg.data_dir);
        if at.exists() {
            std::fs::remove_file(at)?;
        }
        println!("The terminal asks again before it sends what you say to a server.");
        return Ok(ExitCode::SUCCESS);
    }
    let Some(DictationCmd::Test { file }) = cmd else {
        if common.remote().is_some() {
            // The settings of the service count, not those here.
            let (backend, _rx) = crate::setup::Backend::open(common, crate::setup::Patience::Waiting).await?;
            let r = backend.call("dictation/get", json!({})).await;
            backend.shutdown().await;
            let t: DictationGetResult = serde_json::from_value(r.map_err(|e| anyhow!("{}", clean(&e.message)))?)?;
            println!("{}", clean(&match (t.to, t.local) {
                (Some(to), _) if t.why.is_some() => format!("The settings there name {to}. It does not work now: {}.", t.why.unwrap_or_default()),
                (Some(to), _) if t.by == DictationBy::Plugin => format!("Speech goes there to {to}.{}", whose(t.language)),
                (Some(to), true) => format!("Speech becomes text there with {to}.{}", whose(t.language)),
                (Some(to), false) => format!("Speech goes from there to {to}, to the model {}.{}", t.model.unwrap_or_default(), whose(t.language)),
                (None, _) => t.why.unwrap_or_default(),
            }));
            return Ok(ExitCode::SUCCESS);
        }
        println!("{}", clean(&config_file(&cfg.data_dir)));
        let went = places(&cfg.data_dir);
        if !went.is_empty() {
            println!("You agreed that the terminal sends what you say to: {}.", clean(&went.join("; ")));
        }
        let problem = d.to().and_then(|_| d.problem(&cfg, vec![std::env::current_dir().unwrap_or_default(), cfg.scratch_dir.clone(), cfg.copies_dir.clone()]));
        match (d.to(), d.told()) {
            (Some(to), t) if d.set.command.is_some() => println!("Speech becomes text with {}, on this computer.{}", clean(&to), whose(t.language)),
            (Some(to), t) if t.by == DictationBy::Plugin => println!("Speech goes to {}.{}", clean(&to), whose(t.language)),
            (Some(to), t) => println!("Speech goes to {}, to the model {}.{}", clean(&to), clean(&t.model.unwrap_or_default()), whose(t.language)),
            (None, t) if t.forbidden => println!("{}", t.why.unwrap_or_default()),
            _ => println!("{HOW}"),
        }
        if let Some(why) = problem {
            println!("It does not work now: {}.", clean(&why));
        }
        let mic = System { cfg, folder: std::env::current_dir()? };
        println!("{}", clean(&match mic.recorder() {
            Ok(r) => format!("The terminal records with {}.", r.program),
            Err(e) => format!("The terminal cannot record: {e}."),
        }));
        return Ok(ExitCode::SUCCESS);
    };
    let len = std::fs::metadata(&file).map_err(|e| anyhow!("{}: {e}", file.display()))?.len();
    if len > MAX_BYTES as u64 {
        bail!("the recording is larger than {} MB", MAX_BYTES >> 20);
    }
    let bytes = std::fs::read(&file).map_err(|e| anyhow!("{}: {e}", file.display()))?;
    let (backend, _rx) = crate::setup::Backend::open(common, crate::setup::Patience::Waiting).await?;
    let p = json!({"data": base64::engine::general_purpose::STANDARD.encode(bytes)});
    let r = tokio::select! {
        r = backend.call("dictation/transcribe", p) => r.map_err(|e| anyhow!("{}", clean(&e.message))),
        _ = tokio::signal::ctrl_c() => Err(anyhow!("interrupted")),
    };
    backend.shutdown().await;
    let text = serde_json::from_value::<DictationTranscribeResult>(r?)?.text;
    println!("{}", if text.is_empty() { "Nothing was heard.".into() } else { clean(&text) });
    Ok(ExitCode::SUCCESS)
}

fn config_file(data_dir: &Path) -> String {
    format!("Settings: [dictation] in {}", stewpot_core::user_config::path(data_dir).display())
}

fn whose(language: Option<String>) -> String {
    language.map(|l| format!(" The language is {}.", clean(&l))).unwrap_or_default()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A folder with programs that stand in for recorders. None of them touches a microphone.
    struct Desk(tempfile::TempDir);

    impl Desk {
        fn new() -> Desk {
            let d = Desk(tempfile::tempdir().unwrap());
            for (name, level) in [("tone", 9000.0), ("zero", 0.0), ("hiss", 30.0)] {
                let samples: Vec<u8> = (0..16_000).map(|i| ((f64::from(i) * 0.2).sin() * level) as i16).flat_map(i16::to_le_bytes).collect();
                std::fs::write(d.at(&format!("{name}.raw")), &samples).unwrap();
                std::fs::write(d.at(&format!("{name}.wav")), wav(RATE, &samples)).unwrap();
            }
            d
        }
        fn at(&self, p: &str) -> PathBuf {
            self.0.path().canonicalize().unwrap().join(p)
        }
        fn script(&self, at: &str, text: &str) {
            let p = self.at(at);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, format!("#!/bin/sh\n{}\n", text.replace("DESK", &self.at("").display().to_string()))).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        /// It is there before anything is in it.
        fn wrote(&self, name: &str) -> bool {
            std::fs::read_to_string(self.at(name)).is_ok_and(|t| t.ends_with('\n'))
        }
        fn recorder(&self, text: &str, args: &[&str], gives: Gives) -> Recorder {
            self.script("rec", text);
            Recorder { program: self.at("rec").display().to_string(), args: args.iter().map(|a| a.to_string()).collect(), gives, path: "/usr/bin:/bin".into() }
        }
    }

    const ON: &str = "trap 'exit 0' INT; echo $$ > DESK/pid; while :; do sleep 0.05; done";

    async fn until(mut what: impl FnMut() -> bool) {
        // A busy Mac takes seconds to look at a new program before it starts.
        for _ in 0..3000 {
            if what() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("it did not happen");
    }

    fn alive(pid: &str) -> bool {
        // SAFETY: signal 0 only asks.
        unsafe { libc::kill(pid.trim().parse().unwrap(), 0) == 0 }
    }

    #[tokio::test]
    async fn a_recorder_runs_until_it_is_stopped() {
        let d = Desk::new();
        for (text, args, gives) in [
            ("cat DESK/tone.raw", &[][..], Gives::Samples),
            ("cat DESK/tone.wav", &[], Gives::Wav),
            ("cp DESK/tone.wav \"$1\"; ls -ld \"$(dirname \"$1\")\" > DESK/mode; echo \"$1\" > DESK/where", &["{file}"], Gives::Wav),
        ] {
            let _ = std::fs::remove_file(d.at("pid"));
            let mut r = Recording::start(&d.recorder(&format!("{text}\n{ON}"), args, gives), &d.at("data")).unwrap();
            until(|| d.wrote("pid")).await;
            assert!(!r.over());
            let pid = std::fs::read_to_string(d.at("pid")).unwrap();
            let s = r.stop().await.unwrap();
            assert!((s.seconds - 1.0).abs() < 0.01 && !alive(&pid), "{text}: {s:?}");
        }
        assert!(std::fs::read_to_string(d.at("mode")).unwrap().starts_with("drwx------"));
        assert!(!Path::new(std::fs::read_to_string(d.at("where")).unwrap().trim()).parent().unwrap().exists(), "the file is gone");
    }

    #[tokio::test]
    async fn one_that_is_thrown_away_leaves_nothing() {
        let d = Desk::new();
        // It does not listen when it is asked to end.
        let r = Recording::start(&d.recorder("trap '' INT TERM; cp DESK/tone.wav \"$1\"; echo \"$1\" > DESK/where; sleep 60 & echo $! > DESK/child; echo $$ > DESK/pid; while :; do sleep 0.05; done", &["{file}"], Gives::Wav), &d.at("data")).unwrap();
        until(|| d.wrote("pid")).await;
        let (pid, file) = (std::fs::read_to_string(d.at("pid")).unwrap(), std::fs::read_to_string(d.at("where")).unwrap());
        drop(r);
        until(|| !alive(&pid)).await;
        // What it started itself could hold the microphone too.
        let child = std::fs::read_to_string(d.at("child")).unwrap();
        until(|| !alive(&child)).await;
        assert!(!Path::new(file.trim()).exists());
    }

    /// A script can leave a part of itself running, and what a shell starts with `&` does not hear an interrupt.
    #[tokio::test]
    async fn stopping_ends_all_that_the_recorder_started() {
        let d = Desk::new();
        let r = Recording::start(&d.recorder("sleep 30 & echo $! > DESK/child\n(trap '' INT; while :; do sleep 0.05; [ -e DESK/end ] && exit; done) & \ntrap 'sleep 0.3; cp DESK/tone.wav \"$1\"; exit 0' INT; echo $$ > DESK/pid; while :; do sleep 0.05; done", &["{file}"], Gives::Wav), &d.at("data")).unwrap();
        until(|| d.wrote("pid")).await;
        // Its own end is waited for: the file is only whole then.
        let s = r.stop().await;
        let child = std::fs::read_to_string(d.at("child")).unwrap();
        std::fs::write(d.at("end"), "").unwrap();
        assert!((s.unwrap().seconds - 1.0).abs() < 0.01);
        until(|| !alive(&child)).await;
    }

    /// Somebody can end the guard alone. Then nothing watches the recorder but this.
    #[tokio::test]
    async fn a_recorder_ends_with_its_guard() {
        let d = Desk::new();
        let text = "trap '' INT TERM; (trap '' INT; while :; do sleep 0.05; done) & echo $! > DESK/child; echo $$ > DESK/pid; while :; do sleep 0.05; done";
        for seen in [true, false] {
            let _ = std::fs::remove_file(d.at("pid"));
            let mut r = Recording::start(&d.recorder(text, &["{file}"], Gives::Wav), &d.at("data")).unwrap();
            until(|| d.wrote("pid")).await;
            let all = [d.at("pid"), d.at("child")].map(|p| std::fs::read_to_string(p).unwrap());
            assert!(!r.over());
            // SAFETY: the guard is ours and not waited for.
            unsafe { libc::kill(r.child.id().unwrap() as i32, libc::SIGKILL) };
            if seen {
                until(|| r.over()).await;
                for p in &all {
                    until(|| !alive(p)).await;
                }
                let e = r.stop().await.unwrap_err();
                assert!(e.contains("ended from outside"), "{e}");
            } else {
                drop(r);
                for p in &all {
                    until(|| !alive(p)).await;
                }
            }
        }
    }

    #[tokio::test]
    async fn it_is_said_why_nothing_was_recorded() {
        let d = Desk::new();
        for (text, says) in [
            ("cat DESK/zero.raw", "no sound at all"),
            ("cat DESK/hiss.raw", "Nothing was heard"),
            ("echo 'device refused\u{1b}[31m' >&2; exit 1", "rec ended without recording anything: device refused"),
            ("head -c 100 DESK/tone.raw", "too short"),
        ] {
            let mut r = Recording::start(&d.recorder(text, &[], Gives::Samples), &d.at("data")).unwrap();
            // It ended by itself, and that is noticed.
            until(|| r.over()).await;
            let e = r.stop().await.unwrap_err();
            assert!(e.contains(says) && !e.contains('\u{1b}'), "{e}");
        }
    }

    #[tokio::test]
    async fn a_recorder_gets_no_keys_and_no_more_room_than_there_is() {
        let d = Desk::new();
        std::env::set_var("STEWPOT_TEST_SOME_KEY", "k");
        let mut r = Recording::start(&d.recorder("env > DESK/env; yes | tr 'y\\n' '\\100\\100' | head -c 30000000", &[], Gives::Samples), &d.at("data")).unwrap();
        until(|| r.over()).await;
        assert!(held(&r.heard).sound.len() <= ROOM);
        assert!(!std::fs::read_to_string(d.at("env")).unwrap().contains("STEWPOT_TEST_SOME_KEY"));
        let e = r.stop().await.unwrap_err();
        assert!(e.contains("longer than 5 minutes"), "{e}");
    }

    #[test]
    fn a_recorder_is_one_that_is_installed_and_never_of_the_project() {
        let d = Desk::new();
        let path = format!("{}:{}", d.at("ws/bin").display(), d.at("bin").display());
        let (home, theirs) = (d.at("home"), [d.at("ws")]);
        let find = |set: Option<&RecorderToml>| find(set, Some(&path), &home, &theirs);
        d.script("ws/bin/rec", "");
        let e = find(None).unwrap_err();
        assert!(e.contains("install one of") && e.contains("[dictation.recorder]"), "{e}");
        d.script("bin/rec", "");
        assert_eq!(find(None).unwrap().program, d.at("bin/rec").display().to_string());
        // The user's own word comes first, and is not guessed around.
        let own = |c: &str| RecorderToml { command: c.into(), args: vec!["-x".into()] };
        assert!(find(Some(&own("mine"))).unwrap_err().contains("mine is not installed"));
        d.script("bin/mine", "");
        let r = find(Some(&own("mine"))).unwrap();
        assert!(r.program.ends_with("bin/mine") && r.args == ["-x"] && r.gives == Gives::Wav);
        assert!(find(Some(&own("bin/mine"))).unwrap_err().contains("neither a name nor a whole path"));
    }

    #[test]
    fn usual_recorders_are_asked_for_the_same_sound() {
        for os in ["macos", "linux", "windows"] {
            for (name, args, gives) in usual(os) {
                assert!(args.contains(&"16000") && (*gives == Gives::Samples || args.contains(&"{file}")), "{os} {name}");
            }
        }
    }

    #[test]
    fn a_key_goes_to_its_own_address_only() {
        let d = Desk::new();
        let s = Server(d.at("data"));
        let key = |k: &str, u: Option<&str>| Some(stewpot_auth::ModelKey { key: k.into(), base_url: u.map(String::from) });
        stewpot_auth::set_model_key(&s.0, "dictation", key("for-speech", Some("https://speech.example.com/v1"))).unwrap();
        assert_eq!(s.key("https://speech.example.com/v1/", None).unwrap().as_deref(), Some("for-speech"));
        assert_eq!(s.key("https://other.example.com/v1", None).unwrap(), None);
        assert!(s.key("https://speech.example.com/v1", Some("STEWPOT_TEST_NOT_SET")).unwrap_err().contains("STEWPOT_TEST_NOT_SET"));
        std::env::set_var("STEWPOT_TEST_SPEECH", " named ");
        assert_eq!(s.key("https://speech.example.com/v1", Some("STEWPOT_TEST_SPEECH")).unwrap().as_deref(), Some("named"));
        // The key for models serves dictation at the same address.
        if std::env::var_os("OPENAI_API_KEY").is_none() {
            stewpot_auth::set_model_key(&s.0, "openai", key("for-models", None)).unwrap();
            assert_eq!(s.key(stewpot_providers::DEFAULT_OPENAI_BASE_URL, None).unwrap().as_deref(), Some("for-models"));
            assert_eq!(s.key("https://other.example.com/v1", None).unwrap(), None);
        }
    }

    #[test]
    fn agreeing_is_for_one_place() {
        let d = Desk::new();
        agree(&d.at("data"), "speech.example.com").unwrap();
        assert!(agreed(&d.at("data"), "speech.example.com") && !agreed(&d.at("data"), "other.example.com"));
    }
}
