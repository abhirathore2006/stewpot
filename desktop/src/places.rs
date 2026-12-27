//! Which Stewpots there are, and which addresses may be opened.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::{Host, Url};

/// A Stewpot on another computer. The user's own needs no entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub name: String,
    /// Scheme, host and port, and nothing else.
    pub url: String,
}

/// The names of the choices in `ui/theme.js`. The first of each counts when nothing was chosen.
pub const THEMES: [&str; 5] = ["auto", "light", "dark", "light-high-contrast", "dark-high-contrast"];
pub const VISIONS: [&str; 4] = ["default", "red-green", "blue-yellow", "monochrome"];
pub const TEXTS: [&str; 4] = ["usual", "small", "large", "largest"];

/// How the web app looks. The page says it, so it only counts when it is one of the names.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(into = "[String; 3]")]
pub struct Look {
    pub theme: &'static str,
    pub vision: &'static str,
    pub text: &'static str,
}

impl Default for Look {
    fn default() -> Self {
        Look { theme: THEMES[0], vision: VISIONS[0], text: TEXTS[0] }
    }
}

impl From<[String; 3]> for Look {
    fn from([theme, vision, text]: [String; 3]) -> Self {
        let one = |all: &[&'static str], said: &str| all.iter().copied().find(|n| *n == said).unwrap_or(all[0]);
        Look { theme: one(&THEMES, &theme), vision: one(&VISIONS, &vision), text: one(&TEXTS, &text) }
    }
}

impl<'de> Deserialize<'de> for Look {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        <[String; 3]>::deserialize(d).map(Look::from)
    }
}

impl From<Look> for [String; 3] {
    fn from(l: Look) -> Self {
        [l.theme.into(), l.vision.into(), l.text.into()]
    }
}

/// What the app remembers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    /// Address of the one that is open. `None`: the user's own, on this computer.
    pub chosen: Option<String>,
    pub places: Vec<Place>,
    pub notify: bool,
    /// The colours chosen in the web app, for the app's own page and its title bars.
    pub look: Look,
}

impl Default for Saved {
    fn default() -> Self {
        Saved { chosen: None, places: vec![], notify: true, look: Look::default() }
    }
}

pub fn file(dir: &Path) -> PathBuf {
    dir.join("places.json")
}

impl Saved {
    /// What was saved. Addresses are checked again, because the file can be edited.
    pub fn load(dir: &Path) -> Saved {
        let mut s: Saved = std::fs::read(file(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let same = |url: &str| address(url).is_ok_and(|a| a.origin == url && a.code.is_none());
        s.places.retain(|p| same(&p.url));
        s.chosen = s.chosen.filter(|c| same(c));
        s
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let part = dir.join(".places.json.part");
        std::fs::write(&part, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(part, file(dir))
    }
}

/// An address someone typed or pasted.
#[derive(Debug, PartialEq)]
pub struct Address {
    pub origin: String,
    /// From a link of `stewpot web login`.
    pub code: Option<String>,
}

/// Whether a host is this computer, judged by its name alone.
pub fn is_here(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(d)) => d == "localhost",
        Some(Host::Ipv4(a)) => a.is_loopback(),
        Some(Host::Ipv6(a)) => a.is_loopback(),
        None => false,
    }
}

/// `https`, or `http` when it stays on this computer.
pub fn is_safe(url: &Url) -> bool {
    url.scheme() == "https" || (url.scheme() == "http" && is_here(url))
}

/// Read an address: only a host, or a whole sign-in link.
pub fn address(text: &str) -> Result<Address, String> {
    let text = text.trim();
    let full = if text.contains("://") { text.to_string() } else { format!("https://{text}") };
    let bad = || "That is not an address like https://pot.example.com.".to_string();
    let url = Url::parse(&full).map_err(|_| bad())?;
    if url.host().is_none() || !url.username().is_empty() || url.password().is_some() || url.path() != "/" || url.query().is_some() {
        return Err(bad());
    }
    if !is_safe(&url) {
        return Err("Only https:// is safe for another computer. Without it, others on the way could take over your sign-in.".into());
    }
    let code = match url.fragment() {
        None | Some("") => None,
        Some(f) => {
            let plain = |c: &str| (16..=128).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
            Some(f.strip_prefix("code=").filter(|c| plain(c)).ok_or_else(bad)?.to_string())
        }
    };
    Ok(Address { origin: url.origin().ascii_serialization(), code })
}

/// Places that `stewpot connect` signed in to, as far as they have a web app. Only names and
/// addresses are taken: the app signs in by itself, and can be signed out by itself.
pub fn connected(data_dir: &Path) -> Vec<Place> {
    let Ok(all) = stewpot_auth::remotes(data_dir) else { return vec![] };
    all.into_iter().filter(|(_, r)| r.cookie.is_some()).filter_map(|(name, r)| Some(Place { name, url: address(&r.url).ok()?.origin })).collect()
}

/// Where a page wants to go.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Go {
    /// Stays in the window.
    Here,
    /// Belongs in the browser.
    Browser,
    Nowhere,
}

/// Only the chosen Stewpot is shown in the window. Everything else, such as a published artifact,
/// opens in the browser, and nothing but web pages does.
pub fn go(url: &Url, chosen: Option<&str>) -> Go {
    if chosen.is_some_and(|c| url.origin().ascii_serialization() == c) {
        return Go::Here;
    }
    // A blob: address counts as its origin above. A foreign one is of no use anywhere.
    if is_safe(url) && url.username().is_empty() && url.password().is_none() { Go::Browser } else { Go::Nowhere }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_safe_addresses_are_taken() {
        let ok = |t: &str| address(t).unwrap();
        for (typed, origin) in [
            ("pot.example.com", "https://pot.example.com"),
            (" https://Pot.Example.com:443/ ", "https://pot.example.com"),
            ("https://pot.example.com:8443", "https://pot.example.com:8443"),
            ("http://127.0.0.1:7343", "http://127.0.0.1:7343"),
            ("http://localhost:7343/", "http://localhost:7343"),
            ("http://[::1]:7343", "http://[::1]:7343"),
        ] {
            assert_eq!(ok(typed), Address { origin: origin.into(), code: None }, "{typed}");
        }
        let code = "c".repeat(43);
        assert_eq!(ok(&format!("https://pot.example.com/#code={code}")).code, Some(code.clone()));
        for bad in [
            "", "http://pot.example.com", "http://10.0.0.1:7343", "http://127.0.0.1.example.com", "http://localhost.example.com", "ftp://pot.example.com",
            "javascript:alert(1)", "file:///etc/passwd", "tauri://localhost", "https://me@pot.example.com", "https://me:pw@pot.example.com", "https://pot.example.com/a",
            "https://pot.example.com/?a=b", "https://pot.example.com/#/team", "https://", "https://pot.example.com/#code=x", &format!("https://pot.example.com/#code={code}&now=1"),
        ] {
            assert!(address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn pages_stay_where_they_belong() {
        let at = |u: &str, c: Option<&str>| go(&Url::parse(u).unwrap(), c);
        let pot = Some("http://127.0.0.1:7343");
        for here in ["http://127.0.0.1:7343/", "http://127.0.0.1:7343/#/team", "blob:http://127.0.0.1:7343/8f0c"] {
            assert_eq!(at(here, pot), Go::Here, "{here}");
        }
        // Another port is another program: that is where artifacts are published.
        for out in ["http://127.0.0.1:7344/a/x", "http://localhost:7343/", "https://127.0.0.1:7343/", "https://example.com/"] {
            assert_eq!(at(out, pot), Go::Browser, "{out}");
        }
        for no in [
            "http://example.com/", "file:///etc/passwd", "javascript:alert(1)", "data:text/html,x", "about:blank", "tauri://localhost/places.html", "ipc://localhost/places",
            "blob:https://example.com/8f0c", "vscode://x", "https://me:pw@example.com/",
        ] {
            assert_eq!(at(no, pot), Go::Nowhere, "{no}");
        }
        assert_eq!(at("http://127.0.0.1:7343/", None), Go::Browser);
    }

    #[test]
    fn what_was_saved_is_checked_again() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(Saved::load(t.path()), Saved::default());
        let place = |url: &str| Place { name: "x".into(), url: url.into() };
        let s = Saved { chosen: Some("https://a.example".into()), places: vec![place("https://a.example"), place("http://a.example"), place("https://a.example/#code=0123456789abcdef")], notify: false, look: Look::from(["dark", "monochrome", "large"].map(String::from)) };
        s.save(t.path()).unwrap();
        assert_eq!(Saved::load(t.path()), Saved { places: vec![place("https://a.example")], ..s });
        Saved { chosen: Some("file:///etc/passwd".into()), ..Default::default() }.save(t.path()).unwrap();
        assert_eq!(Saved::load(t.path()).chosen, None);
    }
}
