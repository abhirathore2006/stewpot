//! `stewpot theme` with the user's own themes (PLG-12).

use std::path::PathBuf;
use std::process::Command;

struct C(tempfile::TempDir);

impl C {
    fn new() -> C {
        let c = C(tempfile::tempdir().unwrap());
        std::fs::create_dir_all(c.at("data/themes")).unwrap();
        c
    }
    fn at(&self, p: &str) -> PathBuf {
        self.0.path().join(p)
    }
    fn run(&self, args: &[&str]) -> (bool, String) {
        let o = Command::new(env!("CARGO_BIN_EXE_stewpot")).arg("--data-dir").arg(self.at("data")).arg("theme").args(args).env_remove("STEWPOT_THEME").env_remove("STEWPOT_COLOR_VISION").output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    }
    fn put(&self, p: &str, text: &str) -> String {
        std::fs::write(self.at(p), text).unwrap();
        self.at(p).display().to_string()
    }
}

const DUSK: &str = "name = \"Dusk\"\nbase = \"dark\"\n[colors]\nground = \"#1e1a2b\"\n";

#[test]
fn own_themes_are_listed_chosen_and_checked() {
    let c = C::new();
    c.put("data/themes/dusk.toml", DUSK);
    c.put("data/themes/fog.toml", &DUSK.replace("#1e1a2b", "#777777"));
    let (ok, said) = c.run(&[]);
    assert!(ok && said.contains("Theme auto, color vision default") && said.contains("dusk: Dusk, dark") && said.contains("Not used: fog.toml: "), "{said}");
    let (ok, said) = c.run(&["dusk"]);
    assert!(ok && said.contains("Theme dusk, "), "{said}");
    let kept = || std::fs::read_to_string(c.at("data/terminal.json")).unwrap();
    assert!(kept().contains("\"theme\": \"dusk\""));
    // What cannot be used is not chosen, and the choice stays.
    let (ok, said) = c.run(&["fog"]);
    assert!(!ok && said.contains("fog cannot be used: ") && said.contains("is needed"), "{said}");
    let (ok, said) = c.run(&["pink"]);
    assert!(!ok && said.contains("there is no theme pink. There are auto, light, dark, light-high-contrast, dark-high-contrast, dusk."), "{said}");
    assert!(kept().contains("\"theme\": \"dusk\""));
    // A file anywhere can be checked.
    let (ok, said) = c.run(&["check", &c.put("noon.toml", DUSK)]);
    assert!(ok && said.contains("noon can be used: Dusk, dark") && said.contains("To choose it, put it in"), "{said}");
    let (ok, said) = c.run(&["check", &c.put("bad.toml", &DUSK.replace("#1e1a2b", "#999999"))]);
    assert!(!ok && said.contains("text on ground has a contrast of "), "{said}");
    std::fs::remove_file(c.at("data/themes/dusk.toml")).unwrap();
    let (ok, said) = c.run(&[]);
    assert!(ok && said.contains("Your theme dusk is not there any more"), "{said}");
}

#[test]
fn a_base16_file_becomes_a_theme() {
    let c = C::new();
    let colors = ["241f31", "2f2940", "443c5a", "5e5478", "a79cbf", "ded8ea", "ebe6f4", "f7f4fb", "e0637c", "e59a5c", "e3c56b", "86c07a", "6fc3c0", "6f9be0", "b68ae0", "b0765a"];
    let yaml = format!("scheme: \"Plum Orchard\"\nauthor: \"Anna\"\n{}", colors.iter().enumerate().map(|(i, c)| format!("base{i:02X}: \"{c}\"\n")).collect::<String>());
    let file = c.put("plum.yaml", &yaml);
    let (ok, said) = c.run(&["import", &file]);
    assert!(ok && said.contains("comment: #5e5478 is now #") && said.contains("stewpot theme plum-orchard"), "{said}");
    assert!(c.run(&["plum-orchard"]).0);
    let made = std::fs::read_to_string(c.at("data/themes/plum-orchard.toml")).unwrap();
    // Nothing is written over, and nothing outside the folder.
    let (ok, said) = c.run(&["import", &file]);
    assert!(!ok && said.contains("already"), "{said}");
    for name in ["../plum", "dark", "Plum", ""] {
        let (ok, said) = c.run(&["import", &file, "--name", name]);
        assert!(!ok && said.contains("give one with --name"), "{name}: {said}");
    }
    assert!(c.run(&["import", &file, "--name", "plum"]).0);
    assert_eq!(std::fs::read_to_string(c.at("data/themes/plum.toml")).unwrap(), made);
}
