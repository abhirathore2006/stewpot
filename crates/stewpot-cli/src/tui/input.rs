//! The message box: editing, history and multi-line input.

use unicode_width::UnicodeWidthChar;

use stewpot_protocol::AttachmentInput;

use super::view::Key;
use crate::attach::{word, Message};

#[derive(Clone, Default)]
pub struct Input {
    text: String,
    /// Byte position, always between characters.
    at: usize,
    history: Vec<String>,
    /// Place in the history while browsing, and what was being typed before.
    browsing: Option<(usize, String)>,
    /// Files, each with what stands for it in the text. Only those are sent that still stand there.
    files: Vec<(String, AttachmentInput)>,
}

impl Input {
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
    pub fn set(&mut self, s: &str) {
        self.text = s.into();
        self.at = s.len();
    }
    /// Empty the box and return what was in it. The files are in the order of the text, and numbered so.
    pub fn take(&mut self) -> Message {
        self.at = 0;
        self.browsing = None;
        let mut text = std::mem::take(&mut self.text);
        let mut files: Vec<_> = std::mem::take(&mut self.files).into_iter().filter_map(|(p, f)| Some((text.find(&p)?, p, f))).collect();
        files.sort_by_key(|f| f.0);
        // Without the files: they are not there any more when it is used again.
        let plain = files.iter().fold(text.clone(), |t, (_, p, _)| t.replace(p, "")).trim().to_string();
        if !plain.is_empty() && self.history.last() != Some(&plain) {
            self.history.push(plain);
        }
        // From the last to the first, so that the places stay right.
        for (i, (at, old, f)) in files.iter().enumerate().rev() {
            text.replace_range(*at..at + old.len(), &format!("[{} #{}]", word(f), i + 1));
        }
        Message { text, files: files.into_iter().map(|f| f.2).collect() }
    }
    /// Put a message back that was not sent.
    pub fn restore(&mut self, m: &Message) {
        self.files.clear();
        self.set(&m.text);
        for (i, f) in m.files.iter().enumerate() {
            let place = format!("[{} #{}]", word(f), i + 1);
            if !self.text.contains(&place) {
                self.text.push_str(&format!("{}{place}", if self.text.is_empty() { "" } else { " " }));
            }
            self.files.push((place, f.clone()));
        }
        self.at = self.text.len();
    }
    /// Add a file where the cursor is.
    pub fn attach(&mut self, f: AttachmentInput) {
        // A number is not used again: its place could still be in the text, or in the draft
        // that is kept while the history is looked at.
        if self.browsing.is_none() && !self.files.iter().any(|(p, _)| self.text.contains(p.as_str())) {
            self.files.clear();
        }
        let place = format!("[{} #{}]", word(&f), self.files.len() + 1);
        let before = self.text[..self.at].chars().next_back().is_some_and(|c| !c.is_whitespace());
        self.insert(&format!("{}{place} ", if before { " " } else { "" }));
        self.files.push((place, f));
    }
    /// What stands for a file and ends, or begins, at the cursor.
    fn file_here(&self, ends: bool) -> Option<usize> {
        let mut places = self.files.iter().map(|(p, _)| p);
        places.find(|p| if ends { self.text[..self.at].ends_with(p.as_str()) } else { self.text[self.at..].starts_with(p.as_str()) }).map(String::len)
    }
    pub fn insert(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        let s: String = s.chars().filter(|c| *c == '\n' || *c == '\t' || !c.is_control()).collect::<String>().replace('\t', "    ");
        self.text.insert_str(self.at, &s);
        self.at += s.len();
    }
    /// Put dictated words where the cursor is, apart from what stands around it. At the start of the box
    /// they never become a command, whatever they are.
    pub fn say(&mut self, words: &str) {
        let start = self.text[..self.at].trim().is_empty();
        let words = if start { words.trim_start_matches(['/', '!', ' ']) } else { words }.trim();
        let before = self.text[..self.at].chars().next_back().is_some_and(|c| !c.is_whitespace());
        let after = self.text[self.at..].chars().next().is_some_and(|c| c.is_alphanumeric());
        if !words.is_empty() {
            self.insert(&format!("{}{}{}", if before { " " } else { "" }, words.replace('\n', " "), if after { " " } else { "" }));
        }
    }
    fn prev(&self) -> usize {
        self.text[..self.at].char_indices().next_back().map_or(0, |(i, _)| i)
    }
    fn word_left(&self) -> usize {
        let t = self.text[..self.at].trim_end();
        t.rfind(char::is_whitespace).map_or(0, |i| i + t[i..].chars().next().map_or(1, char::len_utf8))
    }
    fn word_right(&self) -> usize {
        let rest = &self.text[self.at..];
        let skip = rest.len() - rest.trim_start().len();
        self.at + skip + rest[skip..].find(char::is_whitespace).unwrap_or(rest.len() - skip)
    }
    fn line_start(&self) -> usize {
        self.text[..self.at].rfind('\n').map_or(0, |i| i + 1)
    }
    fn line_end(&self) -> usize {
        self.text[self.at..].find('\n').map_or(self.text.len(), |i| self.at + i)
    }
    fn cut(&mut self, from: usize, to: usize) {
        self.text.replace_range(from..to, "");
        self.at = from;
    }
    /// Handle a key that types or moves within the text.
    pub fn edit(&mut self, k: Key) {
        match k {
            Key::Char(c) => self.insert(&c.to_string()),
            Key::Backspace => self.backspace(),
            Key::Delete | Key::Ctrl('d') => self.delete(),
            Key::DeleteWord | Key::Ctrl('w') => self.delete_word(),
            Key::Ctrl('u') => self.delete_to_start(),
            Key::Ctrl('k') => self.delete_to_end(),
            Key::Left | Key::Ctrl('b') => self.left(false),
            Key::Right | Key::Ctrl('f') => self.right(false),
            Key::WordLeft => self.left(true),
            Key::WordRight => self.right(true),
            Key::Home | Key::Ctrl('a') => self.home(),
            Key::End | Key::Ctrl('e') => self.end(),
            _ => {}
        }
    }
    pub fn backspace(&mut self) {
        // A file goes as a whole.
        self.cut(self.file_here(true).map_or(self.prev(), |n| self.at - n), self.at);
    }
    pub fn delete(&mut self) {
        if let Some(n) = self.file_here(false) {
            self.cut(self.at, self.at + n);
        } else if let Some(c) = self.text[self.at..].chars().next() {
            self.cut(self.at, self.at + c.len_utf8());
        }
    }
    pub fn delete_word(&mut self) {
        self.cut(self.file_here(true).map_or(self.word_left(), |n| self.at - n), self.at);
    }
    pub fn delete_to_start(&mut self) {
        self.cut(self.line_start(), self.at);
    }
    pub fn delete_to_end(&mut self) {
        self.cut(self.at, self.line_end());
    }
    pub fn left(&mut self, word: bool) {
        self.at = if word { self.word_left() } else { self.prev() };
    }
    pub fn right(&mut self, word: bool) {
        self.at = if word { self.word_right() } else { self.at + self.text[self.at..].chars().next().map_or(0, char::len_utf8) };
    }
    pub fn home(&mut self) {
        self.at = self.line_start();
    }
    pub fn end(&mut self) {
        self.at = self.line_end();
    }
    /// Up a line, or to the previous message from the first line.
    pub fn up(&mut self) {
        let start = self.line_start();
        if start > 0 {
            let col = self.text[start..self.at].chars().count();
            self.at = start - 1;
            self.go_to_column(col);
            return;
        }
        let i = self.browsing.as_ref().map_or(self.history.len(), |(i, _)| *i);
        if i > 0 {
            let draft = self.browsing.take().map_or_else(|| self.text.clone(), |(_, d)| d);
            self.set(&self.history[i - 1].clone());
            self.browsing = Some((i - 1, draft));
        }
    }
    /// Down a line, or to the next message from the last line.
    pub fn down(&mut self) {
        let end = self.line_end();
        if end < self.text.len() {
            let col = self.text[self.line_start()..self.at].chars().count();
            self.at = end + 1;
            self.go_to_column(col);
            return;
        }
        if let Some((i, draft)) = self.browsing.take() {
            if i + 1 < self.history.len() {
                self.set(&self.history[i + 1].clone());
                self.browsing = Some((i + 1, draft));
            } else {
                self.set(&draft);
            }
        }
    }
    fn go_to_column(&mut self, col: usize) {
        let (start, end) = (self.line_start(), self.line_end());
        self.at = self.text[start..end].char_indices().nth(col).map_or(end, |(i, _)| start + i);
    }

    /// The text broken into rows of `width`, and the cursor's (row, column).
    pub fn rows(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let mut rows = vec![String::new()];
        let (mut col, mut cursor) = (0, (0, 0));
        for (i, c) in self.text.char_indices() {
            let w = c.width().unwrap_or(0);
            if c != '\n' && col + w > width {
                rows.push(String::new());
                col = 0;
            }
            if i == self.at {
                cursor = (rows.len() - 1, col);
            }
            if c == '\n' {
                rows.push(String::new());
                col = 0;
            } else {
                rows.last_mut().expect("never empty").push(c);
                col += w;
            }
        }
        if self.at == self.text.len() {
            if col >= width {
                rows.push(String::new());
                col = 0;
            }
            cursor = (rows.len() - 1, col);
        }
        (rows, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing() {
        let mut i = Input::default();
        i.insert("héllo wörld");
        i.left(true);
        i.delete_word();
        assert_eq!(i.text(), "wörld");
        i.right(false);
        i.right(false);
        i.backspace();
        assert_eq!(i.text(), "wrld");
        i.end();
        i.insert("\r\nb\x1b\tc");
        assert_eq!(i.text(), "wrld\nb    c");
        i.home();
        i.delete_to_end();
        i.up();
        i.delete();
        assert_eq!(i.text(), "rld\n");
    }

    fn file(name: &str) -> AttachmentInput {
        AttachmentInput { name: Some(name.into()), data: if name.ends_with("pdf") { "JVBERi0x" } else { "iVBO" }.into() }
    }

    #[test]
    fn files_stand_in_the_text_and_go_with_it() {
        let mut i = Input::default();
        i.insert("see");
        i.attach(file("a.png"));
        i.attach(file("b.pdf"));
        i.attach(file("c.png"));
        assert_eq!(i.text(), "see [Image #1] [PDF #2] [Image #3] ");
        // The first is taken out as a whole, and the others move up.
        i.home();
        i.right(true);
        i.right(false);
        i.delete();
        i.insert("now");
        let m = i.take();
        assert_eq!(m.text, "see now [PDF #1] [Image #2] ");
        assert_eq!(m.files, [file("b.pdf"), file("c.png")]);
        assert!(i.is_empty() && i.take().files.is_empty());
        // What comes back from the history has no file, and does not claim one.
        i.up();
        assert!(!i.text().contains('#'), "{}", i.text());
        // A message that was not sent is there again, with its files.
        i.restore(&m);
        i.backspace();
        i.backspace();
        assert_eq!(i.text(), "see now [PDF #1] ");
        assert_eq!(i.take().files, [file("b.pdf")]);
        i.restore(&Message { text: "from the command line".into(), files: vec![file("a.png")] });
        assert_eq!(i.text(), "from the command line [Image #1]");
        i.delete_word();
        assert_eq!(i.text(), "from the command line ");
        assert!(i.take().files.is_empty());
    }

    #[test]
    fn history_keeps_the_draft() {
        let mut i = Input::default();
        for t in ["one", "two"] {
            i.insert(t);
            i.take();
        }
        i.insert("draft");
        i.up();
        i.up();
        i.up();
        assert_eq!(i.text(), "one");
        i.down();
        assert_eq!(i.text(), "two");
        i.down();
        assert_eq!(i.text(), "draft");
    }

    #[test]
    fn rows_and_cursor() {
        let mut i = Input::default();
        i.insert("abcdef\n日本");
        assert_eq!(i.rows(4), (vec!["abcd".into(), "ef".into(), "日本".into(), String::new()], (3, 0)));
        i.left(false);
        assert_eq!(i.rows(4).1, (2, 2));
    }
}
