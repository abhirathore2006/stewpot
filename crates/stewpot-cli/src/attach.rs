//! Files that the user adds to a message at this computer: by path, dropped on the window, or from the
//! clipboard (ATT-1). They are read here with the user's rights, and only their content goes on, also
//! to a Stewpot elsewhere.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, Result};
use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{json, Value};
use stewpot_core::EngineConfig;
use stewpot_protocol::AttachmentInput;

use crate::Common;

/// Most bytes that a program of the clipboard may give: a file of 10 MB, written in hex.
const MAX_OUTPUT: u64 = 21 << 20;

/// Words and the files that go with them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Message {
    pub text: String,
    pub files: Vec<AttachmentInput>,
}

impl From<&str> for Message {
    fn from(s: &str) -> Self {
        s.to_string().into()
    }
}

impl From<String> for Message {
    fn from(text: String) -> Self {
        Message { text, files: vec![] }
    }
}

impl Message {
    /// Put it into the parameters of `turn/send` or `turn/steer`.
    pub fn into_params(self, p: &mut Value) {
        p["text"] = json!(self.text);
        if !self.files.is_empty() {
            p["attachments"] = json!(self.files);
        }
    }
}

/// `Image` or `PDF`, by the first bytes of the content.
pub fn word(f: &AttachmentInput) -> &'static str {
    if f.data.starts_with("JVBERi0") { "PDF" } else { "Image" }
}

/// Where the clipboard is read. Tests have their own.
#[async_trait]
pub trait Clipboard: Send + Sync {
    /// The picture or file in it, if there is one.
    async fn picture(&self) -> Result<Option<Found>, String>;
}

/// What is in a clipboard.
#[derive(Debug, PartialEq)]
pub enum Found {
    /// A file that was copied.
    File(PathBuf),
    /// A picture.
    Bytes(Vec<u8>),
}

/// Reads files for a message.
pub struct Reader {
    cfg: EngineConfig,
    /// The folder whose rules hold.
    folder: PathBuf,
    clipboard: Box<dyn Clipboard>,
}

impl Reader {
    /// `folder`: the project, if it is on this computer.
    pub fn new(common: &Common, folder: Option<&str>) -> Result<Reader> {
        let folder = folder.map_or_else(std::env::current_dir, |f| Ok(f.into()))?;
        Ok(Reader { cfg: crate::setup::engine_config(common)?, folder, clipboard: Box::new(System) })
    }

    #[cfg(test)]
    pub fn for_tests(cfg: EngineConfig, folder: &Path, clipboard: Box<dyn Clipboard>) -> Reader {
        Reader { cfg, folder: folder.into(), clipboard }
    }

    /// The microphone of this computer. Its recorder is no program from the same folder.
    pub fn microphone(&self) -> crate::dictation::System {
        crate::dictation::System { cfg: self.cfg.clone(), folder: self.folder.clone() }
    }

    pub fn read(&self, path: &Path) -> Result<AttachmentInput> {
        // As in a shell: from the folder the user is in, which can be another than the project.
        stewpot_core::attachments::read_local(&self.cfg, &self.folder, &std::path::absolute(path)?).map_err(|e| anyhow!("{e}"))
    }

    pub fn read_all(&self, paths: &[PathBuf]) -> Result<Vec<AttachmentInput>> {
        paths.iter().map(|p| self.read(p)).collect()
    }

    /// The picture in the clipboard.
    pub async fn clipboard(&self) -> Result<Option<AttachmentInput>> {
        Ok(match self.clipboard.picture().await.map_err(|e| anyhow!("{e}"))? {
            Some(Found::File(p)) => Some(self.read(&p)?),
            Some(Found::Bytes(b)) => Some(AttachmentInput { name: Some("clipboard.png".into()), data: base64::engine::general_purpose::STANDARD.encode(b) }),
            None => None,
        })
    }
}

/// The paths in a pasted text, when it is nothing but paths of pictures and PDFs that are there. This is
/// what a terminal sends for files that are dropped on it.
pub fn dropped(pasted: &str, home: Option<&Path>) -> Option<Vec<PathBuf>> {
    let there = |s: &str| {
        let p = match s.strip_prefix("file://") {
            Some(u) => PathBuf::from(unescape_url(u.strip_prefix("localhost").unwrap_or(u))?),
            None => match (s.strip_prefix("~/"), home) {
                (Some(rest), Some(h)) => h.join(rest),
                _ => PathBuf::from(s),
            },
        };
        // The name of another computer: to look whether it is there would sign in to that one on Windows.
        if remote(&p) {
            return None;
        }
        let ending = p.extension()?.to_str()?.to_ascii_lowercase();
        (p.is_absolute() && ["png", "jpg", "jpeg", "gif", "webp", "pdf"].contains(&ending.as_str()) && p.is_file()).then_some(p)
    };
    let s = pasted.trim();
    if s.is_empty() || s.len() > 20_000 {
        return None;
    }
    // A name with spaces that nobody escaped.
    if let Some(p) = there(s) {
        return Some(vec![p]);
    }
    let words = words(s)?;
    words.iter().map(|w| there(w)).collect::<Option<Vec<_>>>().filter(|v| !v.is_empty())
}

/// Whether a path names another computer on Windows, or cannot be read as text.
fn remote(p: &Path) -> bool {
    p.to_str().is_none_or(|p| p.chars().take(2).filter(|c| "/\\".contains(*c)).count() == 2)
}

/// The words of a text, as a shell takes them apart.
fn words(s: &str) -> Option<Vec<String>> {
    let (mut out, mut word, mut quote) = (vec![], None::<String>, None);
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            // On Windows it stands between folders.
            (None, '\\') if !cfg!(windows) => word.get_or_insert_default().push(chars.next()?),
            (None, c) if c.is_whitespace() => out.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    quote.is_none().then_some(out)
}

fn unescape_url(s: &str) -> Option<String> {
    let (b, mut out, mut i) = (s.as_bytes(), vec![], 0);
    while i < b.len() {
        if b[i] == b'%' {
            out.push(u8::from_str_radix(s.get(i + 1..i + 3)?, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The clipboard of this computer, through the programs that come with the system. None of them needs a
/// permission that a terminal does not have.
struct System;

/// Run a program that is part of the system, and take what it prints. `None` when it is not there or
/// has nothing to say.
async fn output(program: &str, args: &[&str]) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;
    let mut c = tokio::process::Command::new(program);
    c.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).kill_on_drop(true);
    let mut child = c.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let read = async {
        let mut out = vec![];
        stdout.take(MAX_OUTPUT).read_to_end(&mut out).await.ok()?;
        child.wait().await.ok()?.success().then_some(out)
    };
    tokio::time::timeout(Duration::from_secs(10), read).await.ok()?
}

#[async_trait]
impl Clipboard for System {
    async fn picture(&self) -> Result<Option<Found>, String> {
        if cfg!(target_os = "macos") {
            let script = |s: &'static str| async move { output("/usr/bin/osascript", &["-e", s]).await.and_then(|b| String::from_utf8(b).ok()) };
            // It names what there is. Asking for something else would turn a text into it.
            let has = script("clipboard info").await.unwrap_or_default();
            if has.contains("«class furl»") {
                let path = script("POSIX path of (the clipboard as «class furl»)").await.unwrap_or_default();
                return Ok(Some(path.trim_end_matches('\n')).filter(|p| !p.is_empty()).map(|p| Found::File(p.into())));
            }
            if !["PNGf", "TIFF", "JPEG", "GIF"].iter().any(|t| has.contains(t)) {
                return Ok(None);
            }
            return Ok(script("the clipboard as «class PNGf»").await.as_deref().and_then(from_osascript).map(Found::Bytes));
        }
        if cfg!(windows) {
            return Err("Stewpot cannot read a picture from the clipboard on Windows yet. Drop the file here, or type /attach and its path.".into());
        }
        let found = match std::env::var_os("WAYLAND_DISPLAY").filter(|v| !v.is_empty()) {
            Some(_) => output("wl-paste", &["--no-newline", "--type", "image/png"]).await,
            None => None,
        };
        let found = match found {
            Some(b) => Some(b),
            None => output("xclip", &["-selection", "clipboard", "-t", "image/png", "-o"]).await,
        };
        Ok(found.filter(|b| !b.is_empty()).map(Found::Bytes))
    }
}

/// `«data PNGf89504E47…»`
fn from_osascript(s: &str) -> Option<Vec<u8>> {
    let hex = s.trim().strip_prefix("«data PNGf")?.strip_suffix('»')?.as_bytes();
    let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    hex.chunks(2).map(|p| Some(digit(p[0])? << 4 | digit(*p.get(1)?)?)).collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// One pixel.
    pub fn png() -> Vec<u8> {
        let b = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABc3UBGAAAAABJRU5ErkJggg==";
        base64::engine::general_purpose::STANDARD.decode(b).unwrap()
    }

    pub struct Holds(pub Option<Vec<u8>>);

    #[async_trait]
    impl Clipboard for Holds {
        async fn picture(&self) -> Result<Option<Found>, String> {
            Ok(self.0.clone().map(Found::Bytes))
        }
    }

    #[test]
    fn only_a_paste_that_is_all_paths_is_a_drop() {
        let t = tempfile::tempdir().unwrap();
        let at = |n: &str| t.path().join(n);
        for n in ["a.png", "my shot (1).PNG", "b.pdf", "notes.txt"] {
            std::fs::write(at(n), "x").unwrap();
        }
        let d = |s: &str| dropped(s, Some(t.path()));
        // A path that starts with two slashes is on another computer on Windows. Here it would be found.
        let a = at("a.png").display().to_string();
        if a.starts_with('/') {
            assert!(d(&a).is_some() && d(&format!("/{a}")).is_none() && d(&format!("file:///{a}")).is_none());
        }
        // Windows takes either slash.
        assert!([r"\\host\s\x.png", r"/\host\s\x.png", r"\/host/s/x.png"].iter().all(|p| remote(Path::new(p))) && !remote(Path::new("/x.png")));
        let (a, spaced, b) = (at("a.png"), at("my shot (1).PNG"), at("b.pdf"));
        let (sa, ss, sb) = (a.display().to_string(), spaced.display().to_string(), b.display().to_string());
        assert_eq!(d(&format!("{sa}\n")), Some(vec![a.clone()]));
        assert_eq!(d(&ss), Some(vec![spaced.clone()]), "not escaped");
        assert_eq!(d(&format!("'{ss}' \"{sb}\"")), Some(vec![spaced.clone(), b.clone()]));
        assert_eq!(d("~/b.pdf"), Some(vec![b]));
        if !cfg!(windows) {
            assert_eq!(d(&ss.replace(' ', "\\ ").replace('(', "\\(").replace(')', "\\)")), Some(vec![spaced.clone()]));
            assert_eq!(d(&format!("file://{}", ss.replace(' ', "%20"))), Some(vec![spaced]));
        }
        for text in [format!("look at {sa}"), format!("{sa} please"), at("gone.png").display().to_string(), at("notes.txt").display().to_string(), "a.png".into(), "it's".into(), String::new()] {
            assert_eq!(d(&text), None, "{text}");
        }
    }

    /// What a client reads is what the rules allow, and only a picture or a PDF.
    #[tokio::test]
    async fn the_clipboard_and_paths_give_files() {
        let t = tempfile::tempdir().unwrap();
        let mut cfg = EngineConfig::from_home();
        (cfg.data_dir, cfg.home, cfg.scratch_dir) = (t.path().join("data"), t.path().join("home"), t.path().join("scratch"));
        std::fs::create_dir_all(t.path().join("home/.ssh")).unwrap();
        for p in ["a.png", "home/.ssh/b.png"] {
            std::fs::write(t.path().join(p), png()).unwrap();
        }
        let r = |has| Reader::for_tests(cfg.clone(), t.path(), Box::new(Holds(has)));
        let f = r(Some(png())).clipboard().await.unwrap().unwrap();
        assert_eq!((f.name.as_deref(), word(&f)), (Some("clipboard.png"), "Image"));
        assert_eq!(r(None).clipboard().await.unwrap(), None);
        assert_eq!(r(None).read(&t.path().join("a.png")).unwrap().data, f.data);
        let e = r(None).read_all(&[t.path().join("a.png"), t.path().join("home/.ssh/b.png")]).unwrap_err().to_string();
        assert!(e.contains("closes it to reading"), "{e}");
    }

    #[test]
    fn a_picture_that_a_script_prints() {
        assert_eq!(from_osascript("«data PNGf89504E47»\n"), Some(vec![0x89, 0x50, 0x4e, 0x47]));
        assert_eq!((from_osascript("«data PNGf895»"), from_osascript("«data TIFF00»"), from_osascript("hello")), (None, None, None));
    }
}
