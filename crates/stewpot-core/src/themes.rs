//! Themes: colours as data, from a file of the user or a plugin (PLG-12).
//!
//! A theme is a TOML file with a name, `light` or `dark`, and a colour for some of the [`ROLES`]. There is no
//! CSS in it. What it leaves out comes from the built-in theme it is based on, whose colours are read
//! from the style sheet of the web app, so that they are written down once.
//!
//! [`load`] is the one way in. It refuses a theme whose text cannot be read, with the pair and its contrast.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::Deserialize;
use stewpot_protocol::{ThemeBase, ThemeFrom, ThemeGetResult, ThemeInfo, ThemeListResult, ThemeRefused, ThemeVision};

mod import;
pub use import::{import, Imported};

/// Most bytes of one file. A complete theme has about one thousand.
pub const MAX_BYTES: u64 = 16 << 10;
/// Most themes in the user's folder.
pub const MAX_FILES: usize = 100;
/// Most entries looked at in the folder, whatever they are.
const MAX_ENTRIES: usize = 5000;
/// Most characters of a name.
const MAX_NAME: usize = 40;
/// Problems that are told at once.
const MAX_TOLD: usize = 6;

/// Every colour a theme can set: its name, and the variable of the web app's style sheet that it is.
/// What else follows from it is in [`page_of`], and what the terminal takes in [`Theme::terminal`].
pub const ROLES: [(&str, &str); 33] = [
    ("text", "text"),
    ("quiet", "quiet"),
    ("ground", "ground"),
    ("surface", "surface"),
    ("hover", "hover"),
    ("code", "code"),
    ("line", "line"),
    ("border", "border"),
    ("accent", "strong"),
    ("on_accent", "on-strong"),
    ("focus", "focus"),
    ("side", "rim"),
    ("on_side", "on-rim"),
    ("side_quiet", "side-quiet"),
    ("side_attention", "side-hot"),
    ("attention", "ember"),
    ("on_attention", "on-ember"),
    ("warning", "waiting"),
    ("running", "running"),
    ("success", "ok"),
    ("danger", "failed"),
    ("added", "added"),
    ("removed", "removed"),
    ("added_line", "added-line"),
    ("removed_line", "removed-line"),
    ("added_word", "added-word"),
    ("removed_word", "removed-word"),
    ("comment", "t-comment"),
    ("string", "t-text"),
    ("keyword", "t-word"),
    ("number", "t-number"),
    ("type", "t-name"),
    ("function", "t-call"),
];

const VISIONS: [(ThemeVision, &str); 4] = [(ThemeVision::Default, "default"), (ThemeVision::RedGreen, "red-green"), (ThemeVision::BlueYellow, "blue-yellow"), (ThemeVision::Monochrome, "monochrome")];
/// IDs and names of the built-in themes. `auto` is no theme but a choice between them.
const BUILT_IN: [(&str, &str, ThemeBase, bool); 4] = [
    ("light", "Light", ThemeBase::Light, false),
    ("dark", "Dark", ThemeBase::Dark, false),
    ("light-high-contrast", "Light, high contrast", ThemeBase::Light, true),
    ("dark-high-contrast", "Dark, high contrast", ThemeBase::Dark, true),
];
/// Words of `stewpot theme`, which a file must not take.
const TAKEN: [&str; 5] = ["auto", "check", "import", "list", "help"];

type Colors = BTreeMap<String, u32>;

/// Why there is no such theme.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// There is no file, or no plugin that has it.
    #[error("there is no theme {0}")]
    Gone(String),
    /// It is there and cannot be used.
    #[error("{0}")]
    Bad(String),
}

impl Refused {
    /// Whether it is not there at all.
    pub fn gone(&self) -> bool {
        matches!(self, Refused::Gone(_))
    }
}

fn bad<T>(why: impl Into<String>) -> Result<T, Refused> {
    Err(Refused::Bad(why.into()))
}

/// Whose file it is. The file must be in the folder that belongs to that, also when it is a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The user's own. Its ID is the name of the file, and its folder the one the file is in.
    User,
    /// A plugin's. The ID is `plugin.name`.
    Plugin {
        /// The plugin.
        plugin: String,
        /// What its manifest calls the theme.
        name: String,
        /// Its folder.
        root: PathBuf,
    },
}

impl Origin {
    /// The ID that a plugin's theme has.
    fn shown(&self) -> String {
        match self {
            Origin::User => String::new(),
            Origin::Plugin { plugin, name, .. } => format!("{plugin}.{name}"),
        }
    }
}

/// A theme that can be read.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    /// What it is.
    pub info: ThemeInfo,
    /// What the file sets, by role.
    given: Colors,
}

/// What a file holds.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    name: String,
    base: ThemeBase,
    contrast: Option<Contrast>,
    #[serde(default)]
    colors: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Contrast {
    High,
}

/// The user's own themes.
pub fn folder(data_dir: &Path) -> PathBuf {
    stewpot_protocol::folders::config_dir(data_dir).join("themes")
}

/// Read and check the theme in `file`. For the user's files and those of plugins.
pub fn load(file: &Path, origin: &Origin) -> Result<Theme, Refused> {
    let (id, plugin, root) = match origin {
        Origin::User => {
            let id = if file.extension().is_some_and(|e| e == "toml") { file.file_stem().and_then(|s| s.to_str()).unwrap_or_default() } else { "" };
            if !is_id(id) {
                return bad("name the file with small letters, digits and hyphens, such as dusk.toml");
            }
            if !free_id(id) {
                return bad(format!("the name {id} is taken by Stewpot; give the file another one"));
            }
            (id.to_string(), None, file.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf())
        }
        Origin::Plugin { plugin, name, root } => {
            if !is_id(name) {
                return bad("the name of a theme has small letters, digits and hyphens");
            }
            (format!("{plugin}.{name}"), Some(plugin.clone()), root.clone())
        }
    };
    let text = read(file, &root).map_err(|e| if matches!(e, Refused::Gone(_)) { Refused::Gone(id.clone()) } else { e })?;
    let mut theme = parse(&text)?;
    theme.info.id = id;
    theme.info.from = if plugin.is_some() { ThemeFrom::Plugin } else { ThemeFrom::User };
    theme.info.plugin = plugin;
    Ok(theme)
}

/// Every theme that can be chosen: the built-in ones, those of the user, and those of plugins that are on and that
/// the administrator lets be used.
pub fn list(data_dir: &Path, admin: &crate::admin::Place) -> ThemeListResult {
    let mut out = own(&folder(data_dir));
    for (origin, file) in crate::plugins::theme_files(data_dir, admin) {
        match load(&file, &origin) {
            Ok(t) => out.themes.push(t.info),
            Err(e) => out.refused.push(ThemeRefused { file: origin.shown(), why: e.to_string() }),
        }
    }
    out
}

fn own(folder: &Path) -> ThemeListResult {
    let mut out = ThemeListResult { themes: BUILT_IN.iter().filter_map(|b| built_in(b.0)).map(|t| t.info).collect(), refused: vec![] };
    let files = match files(folder) {
        Ok(f) => f,
        Err(e) => {
            out.refused.push(ThemeRefused { file: "themes".into(), why: e.to_string() });
            return out;
        }
    };
    for f in files {
        match load(&f, &Origin::User) {
            Ok(t) => out.themes.push(t.info),
            Err(e) => out.refused.push(ThemeRefused { file: shown(&f.file_name().unwrap_or_default().to_string_lossy(), 60), why: e.to_string() }),
        }
    }
    out
}

/// One theme by its ID.
pub fn get(data_dir: &Path, admin: &crate::admin::Place, id: &str) -> Result<Theme, Refused> {
    if let Some(t) = built_in(id) {
        return Ok(t);
    }
    if id.contains('.') {
        let of = crate::plugins::theme_files(data_dir, admin).into_iter().find(|(o, _)| o.shown() == id);
        return of.map_or_else(|| Err(Refused::Gone(shown(id, 120))), |(o, f)| load(&f, &o));
    }
    get_own(&folder(data_dir), id)
}

fn get_own(folder: &Path, id: &str) -> Result<Theme, Refused> {
    // An ID comes from a client, and must not become a path.
    if !is_id(id) {
        return Err(Refused::Gone(shown(id, 60)));
    }
    files(folder)?;
    load(&folder.join(format!("{id}.toml")), &Origin::User)
}

/// The files of the user's folder that should be themes. With too many none counts, or which ones do would be a guess.
fn files(folder: &Path) -> Result<Vec<PathBuf>, Refused> {
    let dir = match std::fs::read_dir(folder) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return bad(format!("the folder of themes cannot be read: {e}")),
    };
    let (mut out, mut seen) = (vec![], 0);
    for e in dir.flatten() {
        seen += 1;
        let p = e.path();
        if p.extension().is_some_and(|x| x == "toml") {
            out.push(p);
        }
        if out.len() > MAX_FILES || seen > MAX_ENTRIES {
            return bad(format!("there are more than {MAX_FILES} themes in the folder, so none is used; move some away"));
        }
    }
    out.sort();
    Ok(out)
}

fn read(file: &Path, root: &Path) -> Result<String, Refused> {
    let broken = |e: std::io::Error| if e.kind() == std::io::ErrorKind::NotFound { Refused::Gone(String::new()) } else { Refused::Bad(format!("it cannot be read: {e}")) };
    let (root, real) = (root.canonicalize().map_err(broken)?, file.canonicalize().map_err(broken)?);
    if !real.starts_with(&root) {
        return bad("it is a link out of its folder; copy the file there instead");
    }
    // Opening a pipe would wait for ever.
    if !real.metadata().map_err(broken)?.is_file() {
        return bad("it is not a file");
    }
    let mut bytes = vec![];
    std::fs::File::open(&real).map_err(broken)?.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(broken)?;
    if bytes.len() as u64 > MAX_BYTES {
        return bad(format!("it is larger than {} KB, and a theme only has colors", MAX_BYTES >> 10));
    }
    String::from_utf8(bytes).or_else(|_| bad("it is not text in UTF-8"))
}

/// A theme from the text of its file, without an ID.
fn parse(text: &str) -> Result<Theme, Refused> {
    let file: File = toml::from_str(text).map_err(|e| {
        let line = e.span().map_or(String::new(), |s| format!("line {}: ", text[..s.start.min(text.len())].matches('\n').count() + 1));
        Refused::Bad(format!("{line}{}", shown(e.message(), 300)))
    })?;
    check_name(&file.name)?;
    let mut given = Colors::new();
    for (role, value) in &file.colors {
        if !ROLES.iter().any(|(r, _)| r == role) {
            return bad(format!("there is no color named {}; there are {}", shown(role, 40), ROLES.map(|r| r.0).join(", ")));
        }
        let Some(c) = hex(value) else { return bad(format!("{role} is {}, and a color is written as #1d3b4a", shown(value, 40))) };
        given.insert(role.clone(), c);
    }
    let high = file.contrast.is_some();
    let mut theme = Theme { info: ThemeInfo { name: file.name, base: file.base, high_contrast: high, ..Default::default() }, given };
    // Said first: with the wrong base nearly every pair is off, and nobody would guess why.
    let of = theme.colors();
    if (light(of["text"]) > light(of["ground"])) != (file.base == ThemeBase::Dark) {
        return bad(if file.base == ThemeBase::Dark { "its base is dark, and its text is darker than its ground" } else { "its base is light, and its text is lighter than its ground" });
    }
    let usual = theme.unreadable(ThemeVision::Default);
    if !usual.is_empty() {
        return bad(told(&usual));
    }
    theme.info.visions = VISIONS.iter().map(|v| v.0).filter(|v| theme.unreadable(*v).is_empty()).collect();
    Ok(theme)
}

/// A name is shown next to those of Stewpot, so nothing in it may be invisible or turn the text around.
fn check_name(n: &str) -> Result<(), Refused> {
    if n.trim() != n || n.is_empty() || n.chars().count() > MAX_NAME {
        return bad(format!("its name must have 1 to {MAX_NAME} characters, without spaces around it"));
    }
    if n.chars().any(hidden) {
        return bad("its name has characters that cannot be seen");
    }
    if BUILT_IN.iter().any(|b| b.1.eq_ignore_ascii_case(n)) {
        return bad(format!("the name {n} is taken by Stewpot; give it another one"));
    }
    Ok(())
}

fn hidden(c: char) -> bool {
    c.is_control()
        || (c.is_whitespace() && c != ' ')
        || matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffd}' | '\u{e0000}'..='\u{e0fff}')
}

/// Text of a file in a message: short, on one line, and nothing hidden.
fn shown(s: &str, most: usize) -> String {
    let mut out: String = s.chars().take(most).map(|c| if hidden(c) { ' ' } else { c }).collect();
    if s.chars().count() > most {
        out.push('…');
    }
    out
}

fn is_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_NAME && !s.starts_with('-') && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whether a file of the user may have this name, without `.toml`.
pub fn free_id(id: &str) -> bool {
    is_id(id) && !TAKEN.contains(&id) && built_in(id).is_none()
}

fn built_in(id: &str) -> Option<Theme> {
    let (id, name, base, high_contrast) = *BUILT_IN.iter().find(|b| b.0 == id)?;
    Some(Theme { info: ThemeInfo { id: id.into(), name: name.into(), base, high_contrast, visions: VISIONS.map(|v| v.0).into(), ..Default::default() }, given: Colors::new() })
}

impl Theme {
    /// The built-in theme it is based on.
    pub fn based_on(&self) -> &'static str {
        BUILT_IN.iter().find(|b| (b.2, b.3) == (self.info.base, self.info.high_contrast)).map_or("light", |b| b.0)
    }

    /// The color of every role.
    pub fn colors(&self) -> BTreeMap<&'static str, u32> {
        let base = sheet().of(self.based_on(), ThemeVision::Default);
        ROLES.iter().map(|(r, v)| (*r, self.given.get(*r).copied().unwrap_or_else(|| base[*v]))).collect()
    }

    /// All variables of the style sheet as they are with this setting for color vision.
    fn page(&self, vision: ThemeVision) -> Colors {
        let mut all = sheet().of(self.based_on(), vision);
        let (always, states) = page_of(&self.given, &self.colors());
        all.extend(always);
        // With a setting of the user, the colors made for it stay.
        if vision == ThemeVision::Default {
            all.extend(states);
        }
        all
    }

    /// The colors of the terminal, in the order of its palette: attention, success, danger, links, code in text, text on
    /// attention, behind the user's words, behind added and removed lines, the brand, and text on such a background.
    pub fn terminal(&self) -> [u32; 11] {
        let (all, need) = (self.colors(), if self.info.high_contrast { 7.0 } else { 4.5 });
        // The main button need not be readable as text on a terminal. What waits for the user is.
        let fits = [all["ground"]].iter().chain(terminals(self.info.base)).all(|b| contrast(all["accent"], *b) >= need);
        let brand = if fits { "accent" } else { "warning" };
        ["warning", "success", "danger", "function", "number", "ground", "hover", "added_line", "removed_line", brand, "text"].map(|r| all[r])
    }

    /// As the protocol has it.
    pub fn result(&self) -> ThemeGetResult {
        let hex = |all: Colors| all.into_iter().map(|(k, c)| (k, format!("#{c:06x}"))).collect::<BTreeMap<_, _>>();
        let (page, states) = page_of(&self.given, &self.colors());
        ThemeGetResult { theme: self.info.clone(), colors: hex(self.colors().into_iter().map(|(k, c)| (k.into(), c)).collect()), page: hex(page), page_states: hex(states) }
    }

    /// What cannot be read with a setting for color vision, one line for each pair. Empty when all is well.
    pub fn problems(&self, vision: ThemeVision) -> Vec<String> {
        self.unreadable(vision).iter().map(Pair::say).collect()
    }

    fn unreadable(&self, vision: ThemeVision) -> Vec<Pair> {
        let (all, need) = (self.page(vision), if self.info.high_contrast { 7.0 } else { 4.5 });
        let mut out: Vec<Pair> = vec![];
        let mut look = |a: &str, b: &str, front: u32, back: u32, least: f64| {
            let (has, a, b) = (contrast(front, back), role_of(a), role_of(b));
            if has >= least {
                return;
            }
            match out.iter_mut().find(|p| (p.front, p.back) == (a, b)) {
                Some(p) if p.has / p.least <= has / least => {}
                Some(p) => (p.has, p.least) = (has, least),
                None => out.push(Pair { front: a, back: b, has, least }),
            }
        };
        for (fronts, backs) in TEXT {
            fronts.iter().for_each(|a| backs.iter().for_each(|b| look(a, b, all[*a], all[*b], need)));
        }
        for (fronts, backs) in MARKS {
            fronts.iter().for_each(|a| backs.iter().for_each(|b| look(a, b, all[*a], all[*b], 3.0)));
        }
        if self.info.high_contrast {
            ["ground", "surface"].iter().for_each(|b| look("line", b, all["line"], all[*b], 3.0));
        }
        // The background of a terminal is its own, so these stand in for it. With a setting for color vision the
        // terminal has built-in colors only.
        if vision == ThemeVision::Default {
            let backs = terminals(self.info.base);
            for a in ["waiting", "ok", "failed", "t-call", "t-number"] {
                backs.iter().for_each(|b| look(a, TERMINAL, all[a], *b, need));
            }
        }
        out
    }
}

/// Two colors that are too close, by role.
#[derive(Clone, Debug, PartialEq)]
struct Pair {
    front: &'static str,
    back: &'static str,
    has: f64,
    least: f64,
}

impl Pair {
    fn say(&self) -> String {
        // Rounded down, or 4.499 would be said to be too little for 4.5 as "4.50".
        format!("{} on {} has a contrast of {:.2}, and {} is needed", self.front, self.back, (self.has * 100.0).floor() / 100.0, self.least)
    }
}

fn told(all: &[Pair]) -> String {
    let more = if all.len() > MAX_TOLD { format!("; and {} more", all.len() - MAX_TOLD) } else { String::new() };
    all.iter().take(MAX_TOLD).map(Pair::say).collect::<Vec<_>>().join("; ") + &more
}

/// Backgrounds that terminals have.
fn terminals(base: ThemeBase) -> &'static [u32] {
    if base == ThemeBase::Dark { &[0x000000, 0x1E1E1E] } else { &[0xFFFFFF] }
}

const TERMINAL: &str = "the background of a terminal";
/// Text, and what is behind it. By the variables of the style sheet, as tests/theme.test.mjs of the web app has them.
const TEXT: &[(&[&str], &[&str])] = &[
    (&["text", "quiet", "ok", "failed", "waiting", "added", "removed"], &["ground", "surface", "hover", "code"]),
    (&["t-comment", "t-text", "t-word", "t-number", "t-name", "t-call", "text"], &["code", "surface", "ground", "added-line", "removed-line", "added-word", "removed-word"]),
    (&["quiet", "added", "removed"], &["added-line", "removed-line"]),
    (&["on-strong"], &["strong", "strong-hover"]),
    (&["on-ember"], &["ember"]),
    (&["on-side-button"], &["side-button", "side-button-hover"]),
    (&["on-rim", "side-quiet", "side-hot"], &["rim", "side-hover", "side-on"]),
];
/// Signs, borders and controls, and what is behind them.
const MARKS: &[(&[&str], &[&str])] = &[
    (&["focus", "border", "running", "resting", "ember-edge"], &["ground", "surface", "hover"]),
    (&["strong"], &["ground", "surface"]),
    (&["side-focus"], &["rim", "side-on"]),
    (&["side-border", "side-button"], &["rim"]),
    (&["bar-turn", "bar-model", "bar-tool", "bar-other"], &["surface", "hover"]),
    // The mark on letters that look like others: no theme may hide it.
    (&["odd"], &["code"]),
];

/// The variables that follow from what a theme sets, and those that count only without a setting for color vision.
/// `all` has every role.
fn page_of(given: &Colors, all: &BTreeMap<&str, u32>) -> (Colors, Colors) {
    let mut out: Colors = ROLES.iter().filter_map(|(r, v)| Some((v.to_string(), *given.get(*r)?))).collect();
    let mut put = |from: &[&str], variable: &str, c: u32| {
        if from.iter().any(|r| given.contains_key(*r)) {
            out.insert(variable.into(), c);
        }
    };
    put(&["accent", "on_accent"], "strong-hover", away(all["accent"], all["on_accent"]));
    put(&["border"], "resting", all["border"]);
    put(&["border"], "bar-other", all["border"]);
    put(&["quiet"], "bar-turn", all["quiet"]);
    put(&["function"], "bar-model", all["function"]);
    put(&["success"], "bar-tool", all["success"]);
    put(&["warning"], "ember-edge", all["warning"]);
    let (side, on) = (all["side"], all["on_side"]);
    for (v, c) in [("side-hover", mix(side, on, 0.07)), ("side-on", mix(side, on, 0.14)), ("side-line", mix(side, on, 0.25)), ("side-focus", on), ("side-button", on), ("side-button-hover", away(on, side)), ("on-side-button", side)] {
        put(&["side", "on_side"], v, c);
    }
    put(&["side", "on_side", "side_quiet"], "side-border", all["side_quiet"]);
    put(&["side", "on_side"], "side-hot", all["side_attention"]);
    let (states, mut always): (Colors, Colors) = out.into_iter().partition(|(k, _)| sheet().states.contains(k));
    // The side of the built-in themes is dark, and so the colors made for who sees fewer of them are light there. On the
    // side of this theme its text can be read, and what waits is said in words too.
    if given.contains_key("side") || given.contains_key("on_side") {
        always.extend(["side-hot", "side-focus"].map(|k| (k.to_string(), on)));
    }
    (always, states)
}

/// The role a variable is, or follows, for messages.
fn role_of(variable: &str) -> &'static str {
    match variable {
        "strong-hover" => "accent",
        "resting" | "bar-other" => "border",
        "bar-turn" => "quiet",
        "bar-model" => "function",
        "bar-tool" => "success",
        "ember-edge" => "warning",
        "side-hover" | "side-on" | "on-side-button" => "side",
        "side-focus" | "side-button" | "side-button-hover" => "on_side",
        "side-border" => "side_quiet",
        "odd" => "the mark on unusual letters",
        TERMINAL => TERMINAL,
        v => ROLES.iter().find(|r| r.1 == v).map_or("a color", |r| r.0),
    }
}

// ------------------------------------------------------------------ colors

fn hex(s: &str) -> Option<u32> {
    let d = s.strip_prefix('#')?;
    (d.len() == 6 && d.bytes().all(|b| b.is_ascii_hexdigit())).then(|| u32::from_str_radix(d, 16).ok())?
}

fn parts(c: u32) -> [f64; 3] {
    [c >> 16 & 255, c >> 8 & 255, c & 255].map(f64::from)
}

/// `share` of `b` in `a`.
fn mix(a: u32, b: u32, share: f64) -> u32 {
    let (a, b) = (parts(a), parts(b));
    (0..3).fold(0, |out, i| out << 8 | (a[i] + (b[i] - a[i]) * share).round() as u32)
}

/// A little further from what is on it, or behind it, so the contrast only grows.
fn away(c: u32, from: u32) -> u32 {
    mix(c, if light(c) > light(from) { 0xFFFFFF } else { 0x000000 }, 0.12)
}

/// Relative luminance, as WCAG 2 defines it.
fn light(c: u32) -> f64 {
    let [r, g, b] = parts(c).map(|v| v / 255.0).map(|v| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn contrast(a: u32, b: u32) -> f64 {
    let (a, b) = (light(a), light(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The colors of the web app's style sheet.
struct Sheet {
    /// By theme and vision; "" is what holds in all of them.
    blocks: Vec<(String, String, Colors)>,
    /// What the settings for color vision decide.
    states: BTreeSet<String>,
}

impl Sheet {
    fn of(&self, theme: &str, vision: ThemeVision) -> Colors {
        let vision = VISIONS.iter().find(|v| v.0 == vision).map_or("", |v| v.1);
        let mut out = Colors::new();
        self.blocks.iter().filter(|(t, v, _)| (t.is_empty() || t == theme) && (v.is_empty() || v == vision)).for_each(|b| out.extend(b.2.clone()));
        out
    }
}

fn sheet() -> &'static Sheet {
    static SHEET: OnceLock<Sheet> = OnceLock::new();
    SHEET.get_or_init(|| {
        let css = include_str!("themes/theme.css");
        // `theme.css` has comments between its blocks only.
        let css: String = css.split("/*").enumerate().map(|(i, p)| if i == 0 { p } else { p.split_once("*/").map_or("", |x| x.1) }).collect();
        let named = |on: &str, what: &str| on.split_once(&format!("[data-{what}=")).and_then(|x| x.1.split_once(']')).map_or("", |x| x.0).to_string();
        let mut out = Sheet { blocks: vec![], states: BTreeSet::new() };
        for b in css.split('}') {
            let Some((on, body)) = b.split_once('{') else { continue };
            // Shadows can be seen through, and no theme sets them.
            let colors: Colors = body.split(';').filter_map(|l| l.trim().strip_prefix("--")?.split_once(':')).filter_map(|(k, v)| Some((k.trim().into(), hex(v.trim())?))).collect();
            let vision = named(on, "vision");
            if !vision.is_empty() {
                // Buttons are no state: those of a theme stay, whatever the setting.
                out.states.extend(colors.keys().filter(|k| !k.contains("strong") && !k.contains("side-button")).cloned());
            }
            out.blocks.push((named(on, "theme"), vision, colors));
        }
        out
    })
}

#[cfg(test)]
mod tests;
