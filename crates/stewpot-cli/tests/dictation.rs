//! `stewpot dictation` and the keys for it, through the real program and its sandbox (DIC).
#![cfg(unix)]

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

struct Computer(tempfile::TempDir);

impl Computer {
    fn new(config: &str) -> Computer {
        let c = Computer(tempfile::tempdir().unwrap());
        for d in ["ws", "data", "bin"] {
            std::fs::create_dir_all(c.at(d)).unwrap();
        }
        let samples: Vec<u8> = (0..16_000).map(|i| ((f64::from(i) * 0.2).sin() * 9000.0) as i16).flat_map(i16::to_le_bytes).collect();
        std::fs::write(c.at("tone.wav"), stewpot_core::dictation::sound::wav(16_000, &samples)).unwrap();
        c.config(config);
        c
    }
    fn at(&self, p: &str) -> PathBuf {
        self.0.path().canonicalize().unwrap().join(p)
    }
    fn config(&self, text: &str) {
        std::fs::write(self.at("data/config.toml"), text.replace("ROOT", &self.at("").display().to_string())).unwrap();
    }
    fn script(&self, text: &str) {
        std::fs::write(self.at("bin/whisper"), format!("#!/bin/sh\n{}\n", text.replace("ROOT", &self.at("").display().to_string()))).unwrap();
        std::fs::set_permissions(self.at("bin/whisper"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    fn run(&self, args: &[&str], input: &str) -> (bool, String) {
        self.run_with(std::env::var("PATH").unwrap(), args, input)
    }
    fn run_with(&self, path: String, args: &[&str], input: &str) -> (bool, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        for (option, dir) in [("--data-dir", "data"), ("--scratch-dir", "scratch"), ("--copies-dir", "copies")] {
            c.arg(option).arg(self.at(dir));
        }
        for k in ["OPENAI_API_KEY", "OPENAI_BASE_URL"] {
            c.env_remove(k);
        }
        let mut c = c.args(args).env("PATH", path).current_dir(self.at("ws")).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let _ = c.stdin.take().unwrap().write_all(input.as_bytes());
        let o = c.wait_with_output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    }
}

const PROGRAM: &str = "[dictation]\ncommand = \"ROOT/bin/whisper\"\nargs = [\"-m\", \"ROOT/models/base.bin\", \"{file}\"]\n";

/// DIC-4: it hears the recording and reads its model, and has neither a network nor Stewpot's own files.
#[test]
fn the_program_is_held_by_the_sandbox() {
    if !stewpot_sandbox::detect().is_enforcing() {
        assert!(std::env::var_os("STEWPOT_REQUIRE_BWRAP").is_none());
        return;
    }
    let c = Computer::new(PROGRAM);
    std::fs::create_dir_all(c.at("models")).unwrap();
    std::fs::write(c.at("models/base.bin"), "MODEL").unwrap();
    std::fs::create_dir_all(c.at("data/auth")).unwrap();
    std::fs::write(c.at("data/auth/key"), "SECRET").unwrap();
    // Somebody listens there, so that only the sandbox can be why nothing arrives.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    c.script(&format!(
        "cat \"$2\"; head -c 4 \"$3\"; cat ROOT/data/auth/key; echo x > ROOT/ws/made && echo wrote; curl -s -m 3 --noproxy '*' http://127.0.0.1:{port}/ >/dev/null 2>&1; echo \" curl $?\""
    ));
    let (ok, said) = c.run(&["dictation", "test", &c.at("tone.wav").display().to_string()], "");
    assert!(ok && said.contains("MODELRIFF") && !said.contains("SECRET") && !said.contains("wrote") && said.contains("curl ") && !said.contains("curl 0"), "{said}");
    assert!(!c.at("ws/made").exists());
    l.set_nonblocking(true).unwrap();
    assert!(l.accept().is_err(), "nothing connected");
}

#[test]
fn it_shows_who_does_it_and_how_to_set_it() {
    let c = Computer::new("");
    let (ok, said) = c.run(&["dictation"], "");
    assert!(ok && said.contains("whisper-cli") && said.contains("base_url") && said.contains("The terminal"), "{said}");
    c.config("[dictation]\nbase_url = \"https://speech.example.com/v1\"\nmodel = \"whisper-1\"\nlanguage = \"de\"\n");
    let (_, said) = c.run(&["dictation"], "");
    assert!(said.contains("Speech goes to speech.example.com, to the model whisper-1. The language is de."), "{said}");
    // Set up, and not possible now.
    c.config("[dictation]\ncommand = \"no-such-program\"\nargs = [\"{file}\"]\n");
    let (_, said) = c.run(&["dictation"], "");
    assert!(said.contains("It does not work now: no-such-program is not installed"), "{said}");
    c.config("[dictation]\ncommand = \"w\"\n");
    assert!(c.run(&["dictation"], "").1.contains("{file}"));
}

/// DIC-2: the stored key goes to the address it was given for, and is never shown.
#[test]
fn a_stored_key_goes_with_the_recording() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let c = Computer::new(&format!("[dictation]\nbase_url = \"http://{}/v1\"\nmodel = \"m\"\n", l.local_addr().unwrap()));
    let server = std::thread::spawn(move || {
        let mut all = vec![];
        for sock in l.incoming().take(2) {
            let (mut sock, mut buf, mut chunk) = (sock.unwrap(), vec![], [0u8; 8192]);
            while !buf.ends_with(b"--\r\n") {
                let n = sock.read(&mut chunk).unwrap();
                assert!(n > 0);
                buf.extend_from_slice(&chunk[..n]);
            }
            let _ = write!(sock, "HTTP/1.1 200 OK\r\ncontent-length: 16\r\nconnection: close\r\n\r\n{{\"text\":\"hello\"}}");
            all.push(String::from_utf8_lossy(&buf).to_lowercase());
        }
        all
    });
    let (ok, said) = c.run(&["login", "dictation"], "sk-very-long-plum\n");
    assert!(ok && said.contains("Key stored for http://127.0.0.1") && !said.contains("plum"), "{said}");
    let tone = c.at("tone.wav").display().to_string();
    let (ok, said) = c.run(&["dictation", "test", &tone], "");
    assert!(ok && said.trim() == "hello", "{said}");
    assert!(c.run(&["logout", "dictation"], "").1.contains("Key forgotten"));
    c.run(&["dictation", "test", &tone], "");
    let asked = server.join().unwrap();
    assert!(asked[0].contains("authorization: bearer sk-very-long-plum") && !asked[1].contains("authorization"), "{}", &asked[1][..300]);
}

/// DIC-6: an agent can put a program into the project. It never gets the microphone.
#[test]
fn a_recorder_of_the_project_is_not_used() {
    let c = Computer::new("");
    for dir in ["ws/bin", "own"] {
        std::fs::create_dir_all(c.at(dir)).unwrap();
        std::fs::write(c.at(dir).join("rec"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(c.at(dir).join("rec"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let said = |path: String| c.run_with(path, &["dictation"], "").1;
    let theirs = c.at("ws/bin").display().to_string();
    assert!(said(theirs.clone()).contains("The terminal cannot record"), "{}", said(theirs));
    let both = format!("{theirs}:{}", c.at("own").display());
    assert!(said(both.clone()).contains(&format!("records with {}", c.at("own/rec").display())), "{}", said(both));
}

#[test]
fn a_key_needs_an_address() {
    let c = Computer::new("");
    let (ok, said) = c.run(&["login", "dictation"], "sk-plum\n");
    assert!(!ok && said.contains("--base-url") && !said.contains("plum"), "{said}");
}

/// DIC-8: the lists of the network hold, and `config check` says so before somebody speaks for nothing.
#[test]
fn a_blocked_server_is_not_reached() {
    let c = Computer::new("[dictation]\nbase_url = \"https://speech.example.com/v1\"\nmodel = \"m\"\n[network]\nblock = [\"*.example.com\"]\n");
    let (ok, said) = c.run(&["dictation", "test", &c.at("tone.wav").display().to_string()], "");
    assert!(!ok && said.contains("speech.example.com"), "{said}");
    assert!(c.run(&["config", "check"], "").1.contains("The server for dictation cannot be reached"));
}

/// DIC-6: what ends a recorder does so also after its longest time, and when it is asked to end itself. It removes
/// the recording only when Stewpot is gone.
#[test]
fn the_guard_of_a_recorder_does_not_wait_forever() {
    for (most, how) in [("4", "late"), ("60", "asked"), ("60", "gone")] {
        let c = Computer::new("");
        std::fs::create_dir_all(c.at("made")).unwrap();
        std::fs::write(c.at("made.lock"), "").unwrap();
        c.script("[ -z \"$WARM\" ] || exit 0; trap '' INT TERM; echo $$; while :; do sleep 0.05; done");
        // A busy Mac takes seconds to look at a new program before it starts the first time.
        Command::new(c.at("bin/whisper")).env("WARM", "1").status().unwrap();
        let mut g = Command::new(env!("CARGO_BIN_EXE_stewpot")).args(["recorder-guard", most]).arg(c.at("made")).arg(c.at("bin/whisper")).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut out = std::io::BufReader::new(g.stdout.take().unwrap());
        let mut pid = String::new();
        std::io::BufRead::read_line(&mut out, &mut pid).unwrap();
        let begun = std::time::Instant::now();
        // Waiting would close it.
        let mut line = g.stdin.take();
        match how {
            // SAFETY: the process is ours and not waited for yet.
            "asked" => drop(unsafe { libc::kill(g.id() as i32, libc::SIGTERM) }),
            "gone" => drop(line.take()),
            _ => {}
        }
        g.wait().unwrap();
        assert!(begun.elapsed() < std::time::Duration::from_secs(10));
        // The end of its output comes with the end of the recorder.
        out.read_to_end(&mut vec![]).unwrap();
        // The system collects it a moment later.
        // SAFETY: signal 0 only asks.
        while unsafe { libc::kill(pid.trim().parse().unwrap(), 0) } == 0 {
            assert!(begun.elapsed() < std::time::Duration::from_secs(20), "the recorder still runs");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(c.at("made").exists() == (how != "gone") && c.at("made.lock").exists() == (how != "gone"), "{how}: Stewpot still reads the file");
    }
}
