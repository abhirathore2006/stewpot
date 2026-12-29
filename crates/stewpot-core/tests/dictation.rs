//! Dictation (DIC-1 to DIC-4, DIC-7 to DIC-9), with programs and a server that stand in for real ones.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{json, Value};
use stewpot_core::dictation::sound::wav;
use stewpot_core::interfaces::{Speech, SpeechToText};
use stewpot_core::{ClientCtx, Engine, EngineConfig};
use stewpot_protocol::*;
use tokio::sync::mpsc;

/// A server that says what it was given, or waits.
#[derive(Default)]
struct Server {
    asked: Mutex<Vec<String>>,
    says: Mutex<Option<Result<String, String>>>,
    slow: bool,
}

#[async_trait]
impl SpeechToText for Server {
    fn key(&self, _: &str, variable: Option<&str>) -> Result<Option<String>, String> {
        if variable == Some("NONE") {
            return Err("NONE is not set".into());
        }
        Ok(variable.map(|v| format!("value-of-{v}")))
    }
    async fn transcribe(&self, s: Speech<'_>) -> Result<String, String> {
        self.asked.lock().unwrap().push(format!("{} {} {:?} {:?} {:?}", s.base_url, s.model, s.language, s.key, s.sound));
        if self.slow {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        self.says.lock().unwrap().clone().unwrap_or_else(|| Ok("from the server".into()))
    }
}

struct H {
    engine: Engine,
    client: ClientCtx,
    root: PathBuf,
    server: Arc<Server>,
    _dir: tempfile::TempDir,
}

fn harness_with(config: &str, change: impl FnOnce(&mut EngineConfig), server: Server) -> H {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let at = |p: &str| root.join(p);
    for d in ["ws/.stewpot", "data", "home/bin", "bin"] {
        std::fs::create_dir_all(at(d)).unwrap();
    }
    std::fs::write(at("data/config.toml"), config.replace("ROOT", &root.display().to_string())).unwrap();
    let mut cfg = EngineConfig::from_home();
    (cfg.data_dir, cfg.scratch_dir, cfg.copies_dir, cfg.home) = (at("data"), at("scratch"), at("copies"), at("home"));
    let server = Arc::new(server);
    cfg.speech = Some(server.clone());
    change(&mut cfg);
    let (tx, _rx) = mpsc::unbounded_channel();
    let client = ClientCtx { client_id: "c_test".into(), owner: "tester".into(), scopes: vec![Scope::SendTurns], sessions: None, agent: None, capabilities: Default::default(), outbound: tx };
    H { engine: Engine::new(cfg).unwrap(), client, root, server, _dir: dir }
}

fn harness(config: &str) -> H {
    harness_with(config, |_| {}, Server::default())
}

/// A second of a tone.
fn tone() -> Vec<u8> {
    wav(16_000, &(0..16_000).map(|i| ((f64::from(i) * 0.2).sin() * 9000.0) as i16).flat_map(i16::to_le_bytes).collect::<Vec<_>>())
}

impl H {
    fn script(&self, at: &str, text: &str) {
        let p = self.root.join(at);
        std::fs::write(&p, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    async fn get(&self) -> DictationGetResult {
        serde_json::from_value(self.engine.handle(&self.client, "dictation/get", json!({})).await.unwrap()).unwrap()
    }
    async fn say(&self, sound: &[u8], more: Value) -> Result<String, RpcError> {
        let mut p = json!({"data": base64::engine::general_purpose::STANDARD.encode(sound)});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        self.engine.handle(&self.client, "dictation/transcribe", p).await.map(|r| r["text"].as_str().unwrap().to_string())
    }
    /// Files in the data folder that hold `word`, and those that hold sound.
    fn kept(&self, word: &str) -> Vec<PathBuf> {
        let (mut out, mut dirs) = (vec![], vec![self.root.join("data"), self.root.join("scratch")]);
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if std::fs::read(&p).is_ok_and(|b| b.starts_with(b"RIFF") || b.windows(word.len()).any(|w| w == word.as_bytes())) {
                    out.push(p);
                }
            }
        }
        out
    }
}

const PROGRAM: &str = "[dictation]\ncommand = \"ROOT/bin/whisper\"\nargs = [\"-l\", \"{language}\", \"-f\", \"{file}\"]\n";
const SERVER: &str = "[dictation]\nbase_url = \"https://speech.example.com/v1\"\nmodel = \"m\"\napi_key_env = \"K\"\n";

#[tokio::test]
async fn a_program_writes_down_what_was_said() {
    let h = harness(PROGRAM);
    h.script("bin/whisper", "echo loading >&2\nprintf '%s %s ' \"$1\" \"$2\"\nls -l \"$4\" | cut -c1-10\nls -ld \"$(dirname \"$4\")\" | cut -c1-10\nhead -c 4 \"$4\"\nprintf ' / bell\\007'");
    let d = h.get().await;
    assert!(d.by == DictationBy::Program && d.to.as_deref() == Some("whisper") && d.local, "{d:?}");
    assert_eq!(h.say(&tone(), json!({"language": "de-DE"})).await.unwrap(), "-l de -rw------- drwx------ RIFF / bell");
    assert!(h.say(&tone(), json!({})).await.unwrap().starts_with("-l auto "));
    assert!(h.server.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn nothing_that_was_said_stays_behind() {
    let h = harness(PROGRAM);
    h.script("bin/whisper", "echo $4 > ROOT/seen; test \"$2\" = fr && { echo pomegranate >&2; exit 3; }\ntest \"$2\" = es && sleep 60\necho pomegranate".replace("ROOT", &h.root.display().to_string()).as_str());
    let seen = || PathBuf::from(std::fs::read_to_string(h.root.join("seen")).unwrap().trim().to_string());
    assert_eq!(h.say(&tone(), json!({})).await.unwrap(), "pomegranate");
    assert!(!seen().parent().unwrap().exists(), "after an answer");
    let e = h.say(&tone(), json!({"language": "fr"})).await.unwrap_err();
    assert!(e.message.contains("whisper ended with code 3: pomegranate"), "{}", e.message);
    assert!(!seen().parent().unwrap().exists(), "after a failure");
    std::fs::remove_file(h.root.join("seen")).unwrap();
    // A client that is gone before there is an answer.
    let gone = tokio::time::timeout(Duration::from_secs(2), h.say(&tone(), json!({"language": "es"}))).await;
    assert!(gone.is_err() && !seen().parent().unwrap().exists(), "after an interruption");
    assert_eq!(h.kept("pomegranate"), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn a_server_gets_what_the_settings_say() {
    let h = harness(&format!("{SERVER}language = \"en-GB\"\n"));
    assert_eq!(h.say(&tone(), json!({})).await.unwrap(), "from the server");
    assert_eq!(h.say(&tone(), json!({"language": "hi-IN"})).await.unwrap(), "from the server");
    let asked = h.server.asked.lock().unwrap().clone();
    assert_eq!(asked[0], "https://speech.example.com/v1 m Some(\"en\") Some(\"value-of-K\") Sound(Wav, 1.0 s)");
    assert!(asked[1].contains("Some(\"hi\")"));
    // What it complains about can repeat the key.
    *h.server.says.lock().unwrap() = Some(Err("value-of-K is no key".into()));
    let e = h.say(&tone(), json!({})).await.unwrap_err();
    assert!(e.kind() == ErrorCode::Unavailable && !e.message.contains("value-of-K"), "{}", e.message);
}

#[tokio::test]
async fn sound_goes_only_where_the_person_agreed() {
    let h = harness(SERVER);
    let e = h.say(&tone(), json!({"to": "elsewhere.example"})).await.unwrap_err();
    assert!(e.kind() == ErrorCode::Conflict && e.message.contains("speech.example.com"), "{}", e.message);
    assert!(h.server.asked.lock().unwrap().is_empty());
    assert!(h.say(&tone(), json!({"to": "speech.example.com"})).await.is_ok());
}

#[tokio::test]
async fn without_a_setting_it_says_what_to_set() {
    let h = harness("");
    let d = h.get().await;
    assert!(d.by == DictationBy::Nobody && !d.forbidden && d.why.as_ref().unwrap().contains("[dictation]"), "{d:?}");
    assert!(h.say(&tone(), json!({})).await.unwrap_err().message.contains("[dictation]"));
}

#[tokio::test]
async fn a_project_has_no_say() {
    let h = harness("");
    std::fs::write(h.root.join("ws/.stewpot/config.toml"), SERVER).unwrap();
    stewpot_core::config::Trust::new(&h.root.join("data")).trust(&h.root.join("ws")).unwrap();
    let env = stewpot_core::tool::PlanEnv { workspace: h.root.join("ws"), scratch: h.root.join("scratch"), shared: Default::default(), home: h.root.join("home"), project: None };
    let admin = Default::default();
    let loaded = stewpot_core::config::Loader { data_dir: &h.root.join("data"), admin: &admin, env: &env }.load(&[ConfigSource::User, ConfigSource::Project]);
    assert!(loaded.skipped.iter().any(|i| i.note.as_deref() == Some("project config cannot set dictation")), "{:?}", loaded.skipped);
    assert_eq!(h.get().await.by, DictationBy::Nobody);
    let shown = stewpot_core::effective::effective(&h.root.join("data"), &admin, &env).unwrap();
    assert!(!shown.settings.iter().any(|s| s.key == "dictation"));
}

#[tokio::test]
async fn the_settings_show_who_does_it_and_no_address() {
    let h = harness(PROGRAM);
    let env = stewpot_core::tool::PlanEnv { workspace: h.root.join("ws"), scratch: h.root.join("scratch"), shared: Default::default(), home: h.root.join("home"), project: None };
    let shown = stewpot_core::effective::effective(&h.root.join("data"), &Default::default(), &env).unwrap();
    let d = shown.settings.iter().find(|s| s.key == "dictation").unwrap();
    assert_eq!((d.value.as_str(), d.from), ("whisper", "user"));
}

#[tokio::test]
async fn what_an_agent_put_into_its_folder_is_not_run() {
    let h = harness_with("[dictation]\ncommand = \"whisper\"\nargs = [\"{file}\"]\n[dictation.env]\nPATH = \"ROOT/ws/bin:ROOT/scratch:ROOT/bin:/usr/bin:/bin\"\n", |c| {
        let mut reg = stewpot_core::provider::ProviderRegistry::new();
        reg.add(Arc::new(Silent));
        reg.set_default("silent", "m");
        c.providers = reg;
    }, Server::default());
    std::fs::create_dir_all(h.root.join("ws/bin")).unwrap();
    h.script("ws/bin/whisper", "echo from the project");
    h.script("scratch/whisper", "echo from a scratchpad");
    h.engine.handle(&h.client, "session/create", json!({"workspace": h.root.join("ws")})).await.unwrap();
    assert!(h.say(&tone(), json!({})).await.unwrap_err().message.contains("whisper is not installed"));
    h.script("bin/whisper", "echo installed");
    assert_eq!(h.say(&tone(), json!({})).await.unwrap(), "installed");
}

struct Silent;

#[async_trait]
impl stewpot_core::provider::ModelProvider for Silent {
    fn id(&self) -> &str {
        "silent"
    }
    async fn complete(&self, _: &stewpot_core::provider::ModelRequest, _: &stewpot_core::provider::DeltaSink) -> Result<stewpot_core::provider::ModelResponse, stewpot_core::provider::ProviderError> {
        unreachable!("no turn is started")
    }
}

#[tokio::test]
async fn what_is_no_recording_is_refused_before_anything_starts() {
    let h = harness(SERVER);
    for (sound, says) in [(b"\x1aE\xdf\xa3webm".to_vec(), "WAV, FLAC, Ogg and MP3"), (vec![0; dictation::MAX_BYTES + 100_000], "larger than 10 MB"), (wav(8000, &vec![0; 16_000 * 302]), "longer than 5 minutes")] {
        let e = h.say(&sound, json!({})).await.unwrap_err();
        assert!(e.kind() == ErrorCode::InvalidParams && e.message.contains(says), "{}", e.message);
    }
    let e = h.engine.handle(&h.client, "dictation/transcribe", json!({"data": "%%%"})).await.unwrap_err();
    assert!(e.message.contains("base64"));
    assert!(h.say(&tone(), json!({"language": "--output /x"})).await.unwrap_err().message.contains("such as en"));
    assert!(h.server.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn it_takes_no_longer_than_the_settings_say_and_few_at_once() {
    let h = harness_with(&format!("{SERVER}timeout = 1\n"), |_| {}, Server { slow: true, ..Default::default() });
    let (sound, begun) = (tone(), std::time::Instant::now());
    let (a, b, c) = tokio::join!(h.say(&sound, json!({})), h.say(&sound, json!({})), h.say(&sound, json!({})));
    let e: Vec<_> = [a, b, c].into_iter().map(|r| r.unwrap_err()).collect();
    assert!(e[..2].iter().all(|e| e.message.contains("within 1 seconds")), "{e:?}");
    assert!(begun.elapsed() < Duration::from_secs(10));
    assert_eq!(e[2].kind(), ErrorCode::RateLimited);

    let h = harness(&format!("{PROGRAM}timeout = 1\n"));
    h.script("bin/whisper", "sleep 30");
    let begun = std::time::Instant::now();
    assert!(h.say(&tone(), json!({})).await.unwrap_err().message.contains("did not end within 1 seconds"));
    assert!(begun.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn far_too_much_text_is_refused() {
    let h = harness(PROGRAM);
    h.script("bin/whisper", "yes word | head -c 3000000");
    assert!(h.say(&tone(), json!({})).await.unwrap_err().message.contains("far more than anybody can say"));
}

#[tokio::test]
async fn it_needs_the_right_to_write_to_agents() {
    let mut h = harness(SERVER);
    h.client.scopes = vec![Scope::ReadEvents];
    assert_eq!(h.say(&tone(), json!({})).await.unwrap_err().kind(), ErrorCode::Forbidden);
}

#[tokio::test]
async fn where_a_sandbox_is_required_no_program_runs_without_one() {
    let h = harness_with(PROGRAM, |c| c.refuse_without_sandbox = Some("there is no sandbox here".into()), Server::default());
    h.script("bin/whisper", "echo ran");
    let d = h.get().await;
    // Set up, and not possible now: that is no reason to use anybody else.
    assert!(d.by == DictationBy::Program && d.to.as_deref() == Some("whisper") && d.why.as_deref() == Some("there is no sandbox here"), "{d:?}");
    assert!(h.say(&tone(), json!({})).await.is_err());
}

#[tokio::test]
async fn what_cannot_work_is_told_before_somebody_speaks() {
    let h = harness("[dictation]\ncommand = \"no-such-program\"\nargs = [\"{file}\"]\n");
    let d = h.get().await;
    assert!(d.by == DictationBy::Program && d.why.as_deref().unwrap_or_default().contains("no-such-program is not installed"), "{d:?}");
    // PROGRAM names a whole path, and nothing is there.
    let d = harness(PROGRAM).get().await;
    assert!(d.by == DictationBy::Program && d.why.as_deref().unwrap_or_default().contains("bin/whisper is not there"), "{d:?}");
    let h = harness(&SERVER.replace("\"K\"", "\"NONE\""));
    let d = h.get().await;
    assert!(d.by == DictationBy::Server && d.why.as_deref().unwrap_or_default().contains("NONE is not set"), "{d:?}");
    assert!(harness(SERVER).get().await.why.is_none());
}

/// A service that was killed is started again at once. What it left is new, and goes all the same.
#[tokio::test]
async fn what_a_killed_one_left_goes_at_the_next_start() {
    let h = harness(PROGRAM);
    h.script("bin/whisper", "echo $4 > ROOT/seen; sleep 4; echo done".replace("ROOT", &h.root.display().to_string()).as_str());
    let left = h.root.join("data/servers/dictation-left");
    let sound = tone();
    let (said, ()) = tokio::join!(h.say(&sound, json!({})), async {
        while !h.root.join("seen").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Not earlier: the first one clears up when it starts, too.
        std::fs::create_dir_all(&left).unwrap();
        std::fs::write(left.join("recording.wav"), tone()).unwrap();
        std::fs::write(left.with_extension("lock"), "").unwrap();
        let mut cfg = EngineConfig::from_home();
        (cfg.data_dir, cfg.scratch_dir, cfg.copies_dir, cfg.home) = (h.root.join("data"), h.root.join("scratch"), h.root.join("copies"), h.root.join("home"));
        let _second = Engine::new(cfg).unwrap();
        for _ in 0..100 {
            if !left.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!left.exists(), "nobody holds it");
        assert!(std::path::Path::new(std::fs::read_to_string(h.root.join("seen")).unwrap().trim()).exists(), "one that is in use stays");
    });
    assert_eq!(said.unwrap(), "done");
    let after: Vec<_> = std::fs::read_dir(h.root.join("data/servers")).unwrap().map(|e| e.unwrap().file_name()).filter(|n| n.to_string_lossy().starts_with("dictation-")).collect();
    assert!(after.is_empty(), "{after:?}");
}

#[test]
fn sound_and_words_are_not_in_debug_output() {
    let p = DictationTranscribeParams { data: "UklGRsecret".into(), language: None, to: None };
    let r = DictationTranscribeResult { text: "pomegranate".into() };
    assert!(!format!("{p:?} {r:?}").contains("secret") && !format!("{r:?}").contains("pomegranate"));
}
