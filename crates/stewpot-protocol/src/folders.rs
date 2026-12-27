//! Where Stewpot keeps its things when nobody names a folder (CFG-14). Here, because the desktop app has to
//! find the same place as the program.
//!
//! `~/.stewpot` counts when it is there. Without it, the folders of the XDG convention count when the user
//! asked for them, by setting one of its variables or by making a `stewpot` folder in them: settings and
//! skills in the config folder, and all else in the state folder, which only the user can read.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

const NAME: &str = "stewpot";
/// The user's settings.
pub const SETTINGS: &str = "config.toml";
/// What is lost without a word when another folder counts: the deny rules, and which projects are trusted.
const WEIGHTY: [&str; 2] = [SETTINGS, "trusted.json"];

/// The folders that may be meant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folders {
    /// `~/.stewpot`.
    pub usual: PathBuf,
    /// Settings and skills, by the convention.
    pub config: PathBuf,
    /// All else, by the convention.
    pub state: PathBuf,
    /// One of the variables is set.
    asked: bool,
}

impl Folders {
    /// Those of a home folder. `var` reads the environment.
    pub fn of(home: &Path, var: impl Fn(&str) -> Option<OsString>) -> Folders {
        // The convention says to ignore a path that is not absolute.
        let set = |name| var(name).map(PathBuf::from).filter(|p| p.is_absolute());
        let (config, state) = (set("XDG_CONFIG_HOME"), set("XDG_STATE_HOME"));
        Folders {
            usual: home.join(".stewpot"),
            asked: config.is_some() || state.is_some(),
            config: config.unwrap_or_else(|| home.join(".config")).join(NAME),
            state: state.unwrap_or_else(|| home.join(".local").join("state")).join(NAME),
        }
    }

    /// Those of the user who runs this program.
    pub fn mine(home: &Path) -> Folders {
        Self::of(home, |v| std::env::var_os(v))
    }

    /// The data folder: all but settings and skills, which are in [`Folders::config_of`] that.
    pub fn data(&self) -> &Path {
        let by_convention = !self.usual.is_dir() && (self.asked || self.config.is_dir() || self.state.is_dir());
        if by_convention { &self.state } else { &self.usual }
    }

    /// Where the settings and skills for a data folder are: in it, but for the one of the convention.
    pub fn config_of(&self, data: &Path) -> PathBuf {
        let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.into());
        // One that was named with --data-dir before there was this rule has them in it.
        let apart = (data == self.state || real(data) == real(&self.state)) && !data.join(SETTINGS).exists();
        if apart { self.config.clone() } else { data.into() }
    }

    /// Why nobody can tell which settings count, if so. Without this, deny rules could be left out with
    /// nothing said.
    pub fn unclear(&self) -> Option<String> {
        let has = |d: &Path| WEIGHTY.iter().any(|f| d.join(f).exists());
        let two = if self.usual.is_dir() && (has(&self.config) || has(&self.state)) {
            (&self.usual, if has(&self.config) { &self.config } else { &self.state })
        } else if self.config.join(SETTINGS).exists() && self.state.join(SETTINGS).exists() {
            (&self.config, &self.state)
        } else {
            return None;
        };
        Some(format!("Stewpot's settings are in {} and in {}, and only one can count. Move one of them away, or name the folder with --data-dir", two.0.display(), two.1.display()))
    }

    /// All of them, to close them to agents: one that could write into a folder that does not count yet
    /// could make it count.
    pub fn all(&self) -> [&Path; 3] {
        [&self.usual, &self.config, &self.state]
    }
}

/// Where the settings and skills for this data folder are.
pub fn config_dir(data: &Path) -> PathBuf {
    std::env::home_dir().map_or_else(|| data.into(), |h| Folders::mine(&h).config_of(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders(home: &Path, vars: &[(&str, &str)]) -> Folders {
        Folders::of(home, |v| vars.iter().find(|x| x.0 == v).map(|x| x.1.into()))
    }

    #[test]
    fn the_usual_folder_counts_when_it_is_there_and_when_nobody_asked() {
        let t = tempfile::tempdir().unwrap();
        let h = t.path();
        // Absolute on every system.
        let (c, s) = (h.join("c"), h.join("s"));
        let (c, s) = (c.to_str().unwrap(), s.to_str().unwrap());
        assert_eq!(folders(h, &[]).data(), h.join(".stewpot"));
        let asked = folders(h, &[("XDG_CONFIG_HOME", c)]);
        assert_eq!((asked.data(), asked.config_of(asked.data())), (h.join(".local/state/stewpot").as_path(), h.join("c/stewpot")));
        let asked = folders(h, &[("XDG_STATE_HOME", s)]);
        assert_eq!((asked.data(), asked.config_of(asked.data())), (h.join("s/stewpot").as_path(), h.join(".config/stewpot")));
        // Neither empty nor relative says anything.
        assert_eq!(folders(h, &[("XDG_CONFIG_HOME", ""), ("XDG_STATE_HOME", "s")]).data(), h.join(".stewpot"));
        // An app that is started without the variables finds the folder too.
        std::fs::create_dir_all(h.join(".config/stewpot")).unwrap();
        assert_eq!(folders(h, &[]).data(), h.join(".local/state/stewpot"));
        std::fs::create_dir(h.join(".stewpot")).unwrap();
        assert_eq!(folders(h, &[("XDG_CONFIG_HOME", c), ("XDG_STATE_HOME", s)]).data(), h.join(".stewpot"));
    }

    #[test]
    fn settings_are_apart_only_in_the_folders_of_the_convention() {
        let t = tempfile::tempdir().unwrap();
        let f = folders(t.path(), &[]);
        assert_eq!(f.config_of(Path::new("/elsewhere")), Path::new("/elsewhere"));
        assert_eq!(f.config_of(&f.usual), f.usual);
        assert_eq!(f.config_of(&f.state), f.config);
        std::fs::create_dir_all(&f.state).unwrap();
        assert_eq!(f.config_of(&std::fs::canonicalize(&f.state).unwrap()), f.config);
        std::fs::write(f.state.join(SETTINGS), "").unwrap();
        assert_eq!(f.config_of(&f.state), f.state);
    }

    #[test]
    fn two_places_with_settings_are_an_error() {
        let t = tempfile::tempdir().unwrap();
        let f = folders(t.path(), &[]);
        for d in f.all() {
            std::fs::create_dir_all(d).unwrap();
        }
        assert_eq!(f.unclear(), None);
        for (dir, file) in [(&f.config, SETTINGS), (&f.state, "trusted.json")] {
            std::fs::write(dir.join(file), "").unwrap();
            let why = f.unclear().unwrap();
            assert!(why.contains(&*dir.to_string_lossy()) && why.contains(&*f.usual.to_string_lossy()), "{why}");
            std::fs::remove_file(dir.join(file)).unwrap();
        }
        std::fs::remove_dir(&f.usual).unwrap();
        std::fs::write(f.config.join(SETTINGS), "").unwrap();
        assert_eq!(f.unclear(), None);
        std::fs::write(f.state.join(SETTINGS), "").unwrap();
        assert!(f.unclear().is_some());
    }
}
