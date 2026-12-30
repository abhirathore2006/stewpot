//! `stewpot storage` with the real binary: between folders everywhere, and against the servers that
//! CI starts for `crates/stewpot-storage/tests/real.rs`, which says which variables name them.

use std::path::PathBuf;
use std::process::Command;

struct Pot(tempfile::TempDir);

impl Pot {
    fn new() -> Pot {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("ws")).unwrap();
        std::fs::create_dir_all(t.path().join("data")).unwrap();
        std::fs::write(t.path().join("script.json"), r#"{"steps":[{"text":"kept well"}]}"#).unwrap();
        Pot(t)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    /// Run a command; whether it succeeded, and all it said.
    fn run(&self, args: &[&str]) -> (bool, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stewpot"));
        c.arg("--data-dir").arg(self.path("data")).arg("--scratch-dir").arg(self.path("scratch")).arg("--fake-model").arg(self.path("script.json"));
        let o = c.args(args).current_dir(self.path("ws")).output().unwrap();
        let said = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        for secret in ["STEWPOT_POSTGRES_PASSWORD", "STEWPOT_S3_SECRET_ACCESS_KEY"].iter().filter_map(|v| std::env::var(v).ok()).filter(|v| !v.is_empty()) {
            assert!(!said.contains(&secret), "{args:?} shows a password");
        }
        (o.status.success(), said)
    }

    fn ok(&self, args: &[&str]) -> String {
        let (ok, said) = self.run(args);
        assert!(ok, "{args:?}: {said}");
        said
    }
}

#[test]
fn files_move_to_another_folder() {
    let p = Pot::new();
    p.ok(&["run", "--json", "hello"]);
    std::fs::write(p.path("data/config.toml"), "# mine\n[storage]\nmemory = \"~/m\" # there\n").unwrap();
    let to = p.path("new").display().to_string();
    let (ok, said) = p.run(&["storage", "move", "--state", "files"]);
    assert!(!ok && said.contains("where everything is already"), "{said}");
    let (ok, said) = p.run(&["storage", "move", "--state", "postgres"]);
    assert!(!ok && said.contains("[storage.postgres]"), "{said}");
    let said = p.ok(&["storage", "move", "--state", "files", "--folder", &to]);
    assert!(said.contains("moved 1 session with"), "{said}");
    let config = std::fs::read_to_string(p.path("data/config.toml")).unwrap();
    assert!(config.contains("# mine") && config.contains("# there"), "{config}");
    assert!(p.ok(&["storage", "show"]).contains(&to));
    assert!(p.ok(&["storage", "check"]).contains("every hash chain holds"));
    assert_eq!(p.ok(&["sessions"]).lines().count(), 1, "the session is there: {}", p.ok(&["sessions"]));
    assert!(p.path("data/sessions").exists(), "the old copy stays");
    // With the old setting, the old copy is not taken for the real one.
    std::fs::write(p.path("data/config.toml"), "").unwrap();
    let (ok, said) = p.run(&["run", "hello"]);
    assert!(!ok && said.contains("only an old copy is left"), "{said}");
}

#[test]
fn a_session_lives_in_the_database_and_comes_back() {
    let (Ok(pg), Ok(s3)) = (std::env::var("STEWPOT_TEST_POSTGRES"), std::env::var("STEWPOT_TEST_S3")) else {
        assert!(std::env::var_os("STEWPOT_REQUIRE_STORAGE").is_none());
        eprintln!("skipped: no servers");
        return;
    };
    let p = Pot::new();
    let (at, rest) = pg.split_once('/').unwrap();
    let ((host, port), (database, user)) = (at.split_once(':').unwrap(), rest.split_once('/').unwrap());
    let (url, bucket) = s3.split_once(' ').unwrap();
    let name = format!("cli_{}", uuid::Uuid::now_v7().simple());
    let config = format!(
        "[storage.postgres]\nhost = {host:?}\nport = {port}\ndatabase = {database:?}\nuser = {user:?}\nschema = {name:?}\n\n[storage.s3]\nurl = {url:?}\nbucket = {bucket:?}\nprefix = {name:?}\n"
    );
    p.ok(&["run", "--json", "before"]);
    std::fs::write(p.path("data/config.toml"), &config).unwrap();
    assert!(p.ok(&["storage", "show"]).contains("files in"), "describing it does not switch");
    assert!(p.ok(&["storage", "move", "--state", "postgres", "--large", "s3"]).contains("moved 1 session with"));
    p.ok(&["run", "--json", "after"]);
    assert!(p.ok(&["storage", "check"]).contains("2 sessions"));
    assert!(p.ok(&["doctor"]).contains("Postgres at"));
    let tar = p.path("backup.tar").display().to_string();
    assert!(p.ok(&["backup", &tar]).contains("backed up 2 sessions"));

    // Its health check and its lists say that the database is away, not that there is nothing.
    let away = config.replace(&format!("port = {port}"), "port = 1");
    std::fs::write(p.path("data/config.toml"), format!("[storage]\nstate = \"postgres\"\nlarge = \"s3\"\n\n{away}")).unwrap();
    let (ok, said) = p.run(&["sessions"]);
    assert!(!ok && said.contains("does not answer"), "{said}");
    let (ok, said) = p.run(&["storage", "show"]);
    assert!(!ok && said.contains("does not answer"), "{said}");

    std::fs::write(p.path("data/config.toml"), format!("[storage]\nstate = \"postgres\"\nlarge = \"s3\"\n\n{config}")).unwrap();
    let back = p.path("back").display().to_string();
    assert!(p.ok(&["storage", "move", "--state", "files", "--folder", &back]).contains("moved 2 sessions"));
    assert!(p.ok(&["storage", "check"]).contains("2 sessions"));
}
