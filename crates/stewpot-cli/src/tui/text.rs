//! Styled text: colours, wrapping, Markdown, and cleaning of untrusted content.

use pulldown_cmark::{CodeBlockKind, Event as Md, HeadingLevel, Options, Parser, Tag, TagEnd};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::look::{nearest, palette, ColorVision};

/// Colours by meaning. [`Theme`] turns them into terminal colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    /// Something needs the user, or is not as it should be.
    Ember,
    /// Something went well.
    Herb,
    /// Something went wrong.
    Red,
    /// Plan mode, links, and what runs.
    Blue,
    /// Code in text.
    Code,
    /// Text on an ember or brand background.
    Ink,
    /// Background of the user's messages.
    UserBg,
    /// Background of added lines.
    AddBg,
    /// Background of removed lines.
    DelBg,
    /// The brand: the prompt, the pot, headings, auto mode.
    Brand,
}

/// How a piece of text looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub fg: Option<Color>,
    pub bg: Option<Color>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
}

/// Text in one style.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub style: Style,
}

/// One line on the screen.
pub type Line = Vec<Span>;

pub fn span(text: impl Into<String>, style: Style) -> Span {
    Span { text: text.into(), style }
}
pub fn plain(text: impl Into<String>) -> Span {
    span(text, Style::default())
}
pub fn dim(text: impl Into<String>) -> Span {
    span(text, Style { dim: true, ..Style::default() })
}
pub fn bold(text: impl Into<String>) -> Span {
    span(text, Style { bold: true, ..Style::default() })
}
pub fn colored(text: impl Into<String>, fg: Color) -> Span {
    span(text, Style { fg: Some(fg), ..Style::default() })
}

pub fn width(line: &[Span]) -> usize {
    line.iter().map(|s| s.text.width()).sum()
}

/// Which escape codes to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub color: bool,
    pub truecolor: bool,
    pub light: bool,
    /// With more contrast.
    pub high: bool,
    pub vision: ColorVision,
    /// Those of the user's own theme, in the order of [`palette`].
    pub own: Option<[u32; 11]>,
}

impl Theme {
    pub fn colors(self) -> [u32; 11] {
        self.own.unwrap_or_else(|| palette(self.light, self.high, self.vision))
    }

    fn code(self, c: usize, bg: bool) -> String {
        let rgb = self.colors()[c];
        let base = if bg { 48 } else { 38 };
        if self.truecolor {
            format!("{base};2;{};{};{}", rgb >> 16, (rgb >> 8) & 255, rgb & 255)
        } else {
            format!("{base};5;{}", nearest(rgb))
        }
    }

    /// The line as terminal output.
    pub fn paint(self, line: &[Span]) -> String {
        let mut out = String::new();
        for s in line {
            let st = s.style;
            let mut codes: Vec<String> = vec![];
            // Without colours, what went wrong stands out by its weight.
            let heavy = st.fg == Some(Color::Red) && (self.vision == ColorVision::Monochrome || !self.color);
            for (on, code) in [(st.bold || heavy, "1"), (st.dim, "2"), (st.italic, "3"), (st.underline, "4"), (st.strike, "9")] {
                if on {
                    codes.push(code.into());
                }
            }
            if self.color {
                // The terminal's own colour of text may not fit a background of ours.
                codes.extend(st.fg.map(|c| c as usize).or(st.bg.map(|_| 10)).map(|c| self.code(c, false)));
                codes.extend(st.bg.map(|c| self.code(c as usize, true)));
            }
            if codes.is_empty() {
                out.push_str(&s.text);
            } else {
                out.push_str(&format!("\x1b[{}m{}\x1b[0m", codes.join(";"), s.text));
            }
        }
        out
    }
}

use stewpot_protocol::limits::unseen;

/// Parts of emoji and of some scripts, without which these look different.
fn joins(c: char) -> bool {
    matches!(c, '\u{200c}' | '\u{200d}' | '\u{fe0f}')
}

/// Text from a model, tool or file, safe to print: escape sequences and control characters are
/// removed, so it cannot recolour, move around or overwrite the screen.
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            // A colour code or other terminal command, up to its last character.
            '\x1b' => match it.next() {
                // Never past the end of a line: a file could hide what follows it that way.
                Some('[') => {
                    while it.next_if(|c| ('\x20'..='\x3f').contains(c)).is_some() {}
                    let _ = it.next_if(|c| ('\x40'..='\x7e').contains(c));
                }
                Some(']') => {
                    while let Some(c) = it.next_if(|c| *c != '\n') {
                        if c == '\x07' || (c == '\x1b' && it.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                Some('\n') => out.push('\n'),
                _ => {}
            },
            c if unseen(c) && !joins(c) => {}
            c => out.push(c),
        }
    }
    out
}

/// Text the user is about to approve: hidden characters are shown, not removed.
pub fn reveal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut before = ' ';
    for c in s.chars() {
        // One after a sign is part of it. More of them, or after a letter, can be words for a model.
        let part = joins(c) && !before.is_ascii() && !unseen(before);
        before = c;
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if unseen(c) && !part => out.push_str(&format!("<{:x}>", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn regroup(chars: &[(char, Style)]) -> Line {
    let mut line: Line = vec![];
    for (c, st) in chars {
        match line.last_mut() {
            Some(s) if s.style == *st => s.text.push(*c),
            _ => line.push(span(*c, *st)),
        }
    }
    line
}

fn break_lines(spans: &[Span], width: usize, words: bool) -> Vec<Line> {
    let width = width.max(1);
    let chars: Vec<(char, Style)> = spans.iter().flat_map(|s| s.text.chars().map(|c| (c, s.style))).collect();
    let mut out = vec![];
    for para in chars.split(|(c, _)| *c == '\n') {
        let mut start = 0;
        loop {
            let (mut end, mut w) = (start, 0);
            while end < para.len() {
                let cw = para[end].0.width().unwrap_or(0);
                if w + cw > width && end > start {
                    break;
                }
                w += cw;
                end += 1;
            }
            if end == para.len() {
                out.push(regroup(&para[start..]));
                break;
            }
            let mut next = end;
            if words {
                if para[end].0 == ' ' {
                    next = end + 1;
                } else if let Some(i) = para[start..end].iter().rposition(|(c, _)| *c == ' ') {
                    // Not at the indentation: that would leave an empty line.
                    if para[start..start + i].iter().any(|(c, _)| *c != ' ') {
                        end = start + i;
                        next = end + 1;
                    }
                }
            }
            out.push(regroup(&para[start..end]));
            start = next;
        }
    }
    out
}

/// Break text into lines at spaces.
pub fn wrap(spans: &[Span], width: usize) -> Vec<Line> {
    break_lines(spans, width, true)
}

/// Break text into lines anywhere, keeping every space: for commands and code.
pub fn chop(spans: &[Span], width: usize) -> Vec<Line> {
    break_lines(spans, width, false)
}

/// The start of `s` that fits, with an ellipsis when it was cut.
pub fn fit(s: &str, width: usize) -> String {
    let one = s.replace('\n', " ");
    if one.width() <= width {
        return one;
    }
    let (mut out, mut w) = (String::new(), 0);
    for c in one.chars() {
        w += c.width().unwrap_or(0);
        if w + 1 > width {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// Put `first` before the first line and `rest` before the others.
pub fn prefix(lines: Vec<Line>, first: Line, rest: Line) -> Vec<Line> {
    let mut p = Some(first);
    lines
        .into_iter()
        .map(|l| {
            let mut out = p.take().unwrap_or_else(|| rest.clone());
            out.extend(l);
            out
        })
        .collect()
}

/// Render Markdown.
pub fn markdown(text: &str, width: usize) -> Vec<Line> {
    let mut r = Renderer { width, ..Renderer::default() };
    for ev in Parser::new_ext(&clean(text), Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS) {
        r.event(ev);
    }
    r.flush();
    r.out
}

#[derive(Default)]
struct Renderer {
    width: usize,
    out: Vec<Line>,
    text: Line,
    styles: Vec<Style>,
    /// Open lists: the next number, or none for bullets.
    lists: Vec<Option<u64>>,
    /// What the next line of the innermost item starts with, until it is used.
    marker: Option<String>,
    quotes: usize,
    code: bool,
    link: Option<(String, usize)>,
    table: Option<Vec<Vec<Line>>>,
}

impl Renderer {
    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_default()
    }
    fn push_style(&mut self, f: impl FnOnce(&mut Style)) {
        let mut s = self.style();
        f(&mut s);
        self.styles.push(s);
    }
    fn indent(&self) -> Line {
        let mut l = vec![];
        if self.quotes > 0 {
            l.push(dim("│ ".repeat(self.quotes)));
        }
        l
    }
    fn gap(&mut self) {
        // Items of a list stay together.
        if self.lists.is_empty() && self.out.last().is_some_and(|l| !l.is_empty()) {
            self.out.push(vec![]);
        }
    }
    fn flush(&mut self) {
        if self.text.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.text);
        self.emit(&text);
    }
    fn emit(&mut self, text: &[Span]) {
        let depth = self.lists.len();
        let pad = "  ".repeat(depth.saturating_sub(1));
        let (mut first, mut rest) = (self.indent(), self.indent());
        match self.marker.take() {
            Some(m) => {
                rest.push(plain(format!("{pad}{}", " ".repeat(m.width()))));
                first.push(plain(pad));
                first.push(colored(m, Color::Brand));
            }
            None if depth > 0 => {
                first.push(plain(format!("{pad}  ")));
                rest.push(plain(format!("{pad}  ")));
            }
            None => {}
        }
        let w = self.width.saturating_sub(super::text::width(&rest)).max(10);
        let lines = if self.code { chop(text, w) } else { wrap(text, w) };
        self.out.extend(prefix(lines, first, rest));
    }
    fn event(&mut self, ev: Md) {
        match ev {
            Md::Start(tag) => match tag {
                Tag::Paragraph => self.gap(),
                Tag::Heading { level, .. } => {
                    self.flush();
                    self.gap();
                    self.push_style(|s| {
                        s.bold = true;
                        if level == HeadingLevel::H1 {
                            s.fg = Some(Color::Brand);
                        }
                    });
                }
                Tag::BlockQuote(_) => {
                    self.gap();
                    self.quotes += 1;
                }
                Tag::CodeBlock(kind) => {
                    self.flush();
                    self.gap();
                    if let CodeBlockKind::Fenced(lang) = kind {
                        if !lang.is_empty() {
                            let l = self.indent().into_iter().chain([dim(format!("  {lang}"))]).collect();
                            self.out.push(l);
                        }
                    }
                    self.code = true;
                }
                Tag::List(start) => {
                    self.flush();
                    self.gap();
                    self.lists.push(start);
                }
                Tag::Item => {
                    self.flush();
                    self.marker = Some(match self.lists.last_mut() {
                        Some(Some(n)) => {
                            *n += 1;
                            format!("{}. ", *n - 1)
                        }
                        _ => "• ".into(),
                    });
                }
                Tag::Emphasis => self.push_style(|s| s.italic = true),
                Tag::Strong => self.push_style(|s| s.bold = true),
                Tag::Strikethrough => self.push_style(|s| s.strike = true),
                Tag::Link { dest_url, .. } => {
                    self.link = Some((dest_url.to_string(), self.text.len()));
                    self.push_style(|s| {
                        s.underline = true;
                        s.fg = Some(Color::Blue);
                    });
                }
                Tag::Table(_) => {
                    self.gap();
                    self.table = Some(vec![]);
                }
                Tag::TableHead | Tag::TableRow => {
                    if let Some(t) = &mut self.table {
                        t.push(vec![]);
                    }
                }
                _ => {}
            },
            Md::End(tag) => match tag {
                TagEnd::Paragraph | TagEnd::Item => self.flush(),
                TagEnd::Heading(_) => {
                    self.flush();
                    self.styles.pop();
                }
                TagEnd::BlockQuote(_) => {
                    self.flush();
                    self.quotes -= 1;
                }
                TagEnd::CodeBlock => self.code = false,
                TagEnd::List(_) => {
                    self.flush();
                    self.lists.pop();
                }
                TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                    self.styles.pop();
                }
                TagEnd::Link => {
                    self.styles.pop();
                    if let Some((url, from)) = self.link.take() {
                        // Show where a link really goes.
                        let shown: String = self.text[from.min(self.text.len())..].iter().map(|s| s.text.as_str()).collect();
                        if shown != url {
                            self.text.push(dim(format!(" ({url})")));
                        }
                    }
                }
                TagEnd::TableCell => {
                    let cell = std::mem::take(&mut self.text);
                    if let Some(row) = self.table.as_mut().and_then(|t| t.last_mut()) {
                        row.push(cell);
                    }
                }
                TagEnd::Table => {
                    if let Some(t) = self.table.take() {
                        self.draw_table(&t);
                    }
                }
                _ => {}
            },
            Md::Text(t) if self.code => {
                for l in t.trim_end_matches('\n').split('\n') {
                    self.emit(&[plain("  "), colored(l, Color::Code)]);
                }
            }
            Md::Text(t) | Md::Html(t) | Md::InlineHtml(t) => {
                let st = self.style();
                self.text.push(span(t.to_string(), st));
            }
            Md::Code(t) => {
                let st = Style { fg: Some(Color::Code), ..self.style() };
                self.text.push(span(t.to_string(), st));
            }
            Md::SoftBreak => self.text.push(plain(" ")),
            Md::HardBreak => self.text.push(plain("\n")),
            Md::Rule => {
                self.gap();
                self.out.push(vec![dim("─".repeat(self.width.min(40)))]);
            }
            Md::TaskListMarker(done) => self.marker = Some(if done { "☑ ".into() } else { "☐ ".into() }),
            _ => {}
        }
    }
    fn draw_table(&mut self, rows: &[Vec<Line>]) {
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if cols == 0 {
            return;
        }
        let mut w: Vec<usize> = (0..cols).map(|c| rows.iter().filter_map(|r| r.get(c)).map(|l| width(l)).max().unwrap_or(0).max(3)).collect();
        let room = self.width.saturating_sub(3 * (cols - 1)).max(cols * 3);
        // Narrow the widest column until everything fits.
        while w.iter().sum::<usize>() > room {
            let i = (0..cols).max_by_key(|i| w[*i]).unwrap_or(0);
            w[i] -= 1;
        }
        let wrapped = rows.iter().skip(1).any(|r| r.iter().zip(&w).any(|(c, w)| wrap(c, *w).len() > 1));
        for (n, row) in rows.iter().enumerate() {
            let cells: Vec<Vec<Line>> = (0..cols)
                .map(|c| {
                    let mut cell = row.get(c).cloned().unwrap_or_default();
                    if n == 0 {
                        cell.iter_mut().for_each(|s| s.style.bold = true);
                    }
                    wrap(&cell, w[c])
                })
                .collect();
            let tall = cells.iter().map(Vec::len).max().unwrap_or(0);
            // Rows of several lines need a gap to be told apart.
            let gap = usize::from(n > 0 && n + 1 < rows.len() && wrapped);
            for k in 0..tall + gap {
                let mut line: Line = vec![];
                for (c, cell) in cells.iter().enumerate() {
                    if c > 0 {
                        line.push(dim(" │ "));
                    }
                    let part = cell.get(k).cloned().unwrap_or_default();
                    let pad = w[c].saturating_sub(width(&part));
                    line.extend(part);
                    if c + 1 < cols {
                        line.push(plain(" ".repeat(pad)));
                    }
                }
                self.out.push(line);
            }
            if n == 0 {
                self.out.push(vec![dim(w.iter().map(|w| "─".repeat(*w)).collect::<Vec<_>>().join("─┼─"))]);
            }
        }
    }
}

#[cfg(test)]
pub fn flat(lines: &[Line]) -> String {
    lines.iter().map(|l| l.iter().map(|s| s.text.as_str()).collect::<String>().trim_end().to_string()).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_content_cannot_control_the_terminal() {
        assert_eq!(clean("a\x1b]\nevil\n\x07b\x1b[\nc\x1b\nd\x1b[3\u{e9}"), "a\nevil\nb\nc\nd\u{e9}", "no line is lost");
        assert_eq!(clean("\x1b[31mred\x1b[0m\r\n\x1b]0;title\x07ok\u{202e}x\x1b[2J"), "red\nokx");
        assert_eq!(reveal("rm -rf ~ \x1b[2K\rls\u{202e}"), "rm -rf ~ <1b>[2K<d>ls<202e>");
        // Letters that only a model reads, and emoji as they are.
        assert_eq!((reveal("ls\u{e0061}\u{3164} ✔\u{fe0f}\u{fe0f}"), clean("ls\u{e0061}\u{3164} ✔\u{fe0f}")), ("ls<e0061><3164> ✔\u{fe0f}<fe0f>".into(), "ls ✔\u{fe0f}".into()));
        let link = flat(&markdown("[bank.com](http://evil.test)", 60));
        assert_eq!(link, "bank.com (http://evil.test)");
    }

    #[test]
    fn wrapping() {
        assert_eq!(flat(&wrap(&[plain("one two three")], 7)), "one two\nthree");
        assert_eq!(flat(&wrap(&[plain("abcdefghij")], 4)), "abcd\nefgh\nij");
        assert_eq!(flat(&chop(&[plain("a  b  c")], 4)), "a  b\n  c");
        assert_eq!(flat(&wrap(&[plain("日本語です")], 4)), "日本\n語で\nす");
        assert_eq!(fit("abcdef", 4), "abc…");
        for w in 1..30 {
            for l in wrap(&[plain("some words, a_very_long_identifier 日本語")], w) {
                assert!(width(&l) <= w.max(2));
            }
        }
    }

    #[test]
    fn markdown_blocks() {
        let md = "# Title\nSome **bold** and `code`.\n\n- one\n- two\n  - deep\n\n1. first\n2. second\n\n```rust\nlet a = 1;\n```\n\n| a | b |\n|---|---|\n| 1 | long cell |\n";
        let want = "Title\n\nSome bold and code.\n\n• one\n• two\n  • deep\n\n1. first\n2. second\n\n  rust\n  let a = 1;\n\na   │ b\n────┼──────────\n1   │ long cell";
        assert_eq!(flat(&markdown(md, 60)), want);
        for w in 12..50 {
            for l in markdown(md, w) {
                assert!(width(&l) <= w, "{w}: {l:?}");
            }
        }
    }
}
