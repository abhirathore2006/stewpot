//! Addresses and places in files, as the Language Server Protocol writes them. What a server sends is
//! read strictly: what is not plainly a file on this computer is nothing.

use std::path::{Component, Path, PathBuf};

/// Longest address of a file.
const MAX_URI: usize = 8192;

/// What a server counts columns in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Encoding {
    /// Bytes.
    Utf8,
    /// What JavaScript counts: most characters are one, an emoji is two.
    Utf16,
}

impl Encoding {
    /// The one that a server chose. Without a word it is UTF-16.
    pub(super) fn named(name: Option<&str>) -> Option<Encoding> {
        match name {
            None | Some("utf-16") => Some(Encoding::Utf16),
            Some("utf-8") => Some(Encoding::Utf8),
            _ => None,
        }
    }

    fn width(self, c: char) -> usize {
        match self {
            Encoding::Utf8 => c.len_utf8(),
            Encoding::Utf16 => c.len_utf16(),
        }
    }

    /// The column of a server as a number of characters. One within a character is where that starts,
    /// and one after the end is the end.
    pub(super) fn chars(self, line: &str, column: u32) -> usize {
        let (mut at, mut n) = (0usize, 0);
        for c in line.chars() {
            at += self.width(c);
            if at > column as usize {
                break;
            }
            n += 1;
        }
        n
    }

    /// The column for a server, from a place in bytes.
    pub(super) fn column(self, line: &str, byte: usize) -> u32 {
        line[..byte].chars().map(|c| self.width(c)).sum::<usize>() as u32
    }
}

/// The address of a file.
pub(super) fn uri(p: &Path) -> String {
    let path = p.to_string_lossy();
    let path = if cfg!(windows) { format!("/{}", path.replace('\\', "/")) } else { path.into_owned() };
    let mut out = String::from("file://");
    for b in path.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The file that an address stands for: `file:`, on this computer, whole, and without `..`, control
/// characters, a query or a fragment.
pub(super) fn path(uri: &str) -> Option<PathBuf> {
    let rest = uri.get(..7).filter(|s| s.eq_ignore_ascii_case("file://")).map(|_| &uri[7..])?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if uri.len() > MAX_URI || !rest.starts_with('/') || rest.contains(['?', '#', '\\']) {
        return None;
    }
    let (mut bytes, mut from) = (vec![], rest.bytes());
    while let Some(b) = from.next() {
        let hex = |b: Option<u8>| (b? as char).to_digit(16);
        bytes.push(if b == b'%' { (hex(from.next())? * 16 + hex(from.next())?) as u8 } else { b });
    }
    let text = String::from_utf8(bytes).ok()?;
    if text.chars().any(char::is_control) || text.starts_with("//") || text.split('/').any(|p| p == ".." || p == ".") {
        return None;
    }
    let p = if cfg!(windows) { drive(text.strip_prefix('/')?)? } else { PathBuf::from(text) };
    (p.is_absolute() && p.components().all(|c| !matches!(c, Component::ParentDir))).then_some(p)
}

/// Servers write a drive in small or capital letters. Here it is a capital one, as the system has it.
fn drive(text: &str) -> Option<PathBuf> {
    let (d, rest) = text.split_once(':')?;
    let plain = d.len() == 1 && d.chars().all(|c| c.is_ascii_alphabetic()) && rest.starts_with('/') && !rest.contains(':');
    plain.then(|| PathBuf::from(format!("{}:{}", d.to_uppercase(), rest.replace('/', "\\"))))
}

/// What a server wants to know a kind of file by.
pub(super) fn language(p: &Path) -> String {
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "rs" => "rust",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "typescriptreact",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "javascriptreact",
        "py" | "pyi" => "python",
        "h" => "c",
        "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => "cpp",
        "rb" => "ruby",
        "cs" => "csharp",
        "kt" | "kts" => "kotlin",
        "sh" | "bash" => "shellscript",
        "yml" => "yaml",
        "md" => "markdown",
        "" => "plaintext",
        other => other,
    }
    .into()
}

/// The first place where `name` stands by itself in `line`, in bytes.
pub(super) fn word(line: &str, name: &str) -> Option<usize> {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    line.match_indices(name).map(|(i, _)| i).find(|i| !line[..*i].chars().next_back().is_some_and(part) && !line[i + name.len()..].chars().next().is_some_and(part))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_are_counted_as_the_server_does() {
        // A letter of two bytes, an emoji of four bytes and two units, and one made of several.
        let line = "é😀x👩‍💻y";
        for (c, utf8, utf16, chars) in [('é', 0, 0, 0), ('😀', 2, 1, 1), ('x', 6, 3, 2), ('y', 18, 9, 6)] {
            let byte = line.find(c).unwrap();
            assert_eq!((Encoding::Utf8.column(line, byte), Encoding::Utf16.column(line, byte)), (utf8, utf16), "{c}");
            assert_eq!((Encoding::Utf8.chars(line, utf8), Encoding::Utf16.chars(line, utf16)), (chars, chars), "{c}");
        }
        // In the middle of the emoji, and far away.
        assert_eq!((Encoding::Utf8.chars(line, 4), Encoding::Utf16.chars(line, 2), Encoding::Utf16.chars(line, u32::MAX)), (1, 1, 7));
        assert_eq!((Encoding::named(None), Encoding::named(Some("utf-8")), Encoding::named(Some("utf-32"))), (Some(Encoding::Utf16), Some(Encoding::Utf8), None));
    }

    #[cfg(unix)]
    #[test]
    fn addresses_are_read_strictly() {
        for p in ["/a/b.rs", "/a b/ü😀.rs", "/a/50%25#x?.rs", "/a/c:d"] {
            assert_eq!(path(&uri(Path::new(p))).as_deref(), Some(Path::new(p)), "{p}");
        }
        assert_eq!(path("FILE://localhost/a/b").as_deref(), Some(Path::new("/a/b")));
        for no in [
            "", "/a/b", "file:/a/b", "file://", "file://host/a", "file://localhostile/a", "file:///a/../b", "file:///a/%2e%2e/b", "file:///a/./b", "file:////host/a", "file:///a%00b", "file:///a%0ab",
            "file:///a%zz", "file:///a%f", "file:///a%ff", "file:///a?x", "file:///a#x", "http://a/b", "untitled:x", "file:///a\\..\\b", "fil\u{e9}:///a",
        ] {
            assert_eq!(path(no), None, "{no}");
        }
        assert_eq!(path(&format!("file:///{}", "a".repeat(MAX_URI))), None);
    }

    #[test]
    fn drives_are_read_strictly() {
        assert_eq!(drive("c:/a/b"), Some(PathBuf::from("C:\\a\\b")));
        for no in ["c:a", "cc:/a", "/a", "c:/a:b", "1:/a"] {
            assert_eq!(drive(no), None, "{no}");
        }
    }

    #[test]
    fn a_name_stands_by_itself() {
        assert_eq!(word("let main_x = main;", "main"), Some(13));
        assert_eq!((word("domain", "main"), word("é.main()", "main")), (None, Some(3)));
    }
}
