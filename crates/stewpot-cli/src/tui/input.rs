//! The message box: editing, history and multi-line input.

use unicode_width::UnicodeWidthChar;

use super::view::Key;

#[derive(Clone, Default)]
pub struct Input {
    text: String,
    /// Byte position, always between characters.
    at: usize,
    history: Vec<String>,
    /// Place in the history while browsing, and what was being typed before.
    browsing: Option<(usize, String)>,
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
    /// Empty the box and return what was in it.
    pub fn take(&mut self) -> String {
        self.at = 0;
        self.browsing = None;
        let t = std::mem::take(&mut self.text);
        if !t.trim().is_empty() && self.history.last() != Some(&t) {
            self.history.push(t.clone());
        }
        t
    }
    pub fn insert(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        let s: String = s.chars().filter(|c| *c == '\n' || *c == '\t' || !c.is_control()).collect::<String>().replace('\t', "    ");
        self.text.insert_str(self.at, &s);
        self.at += s.len();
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
        self.cut(self.prev(), self.at);
    }
    pub fn delete(&mut self) {
        if let Some(c) = self.text[self.at..].chars().next() {
            self.cut(self.at, self.at + c.len_utf8());
        }
    }
    pub fn delete_word(&mut self) {
        self.cut(self.word_left(), self.at);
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
