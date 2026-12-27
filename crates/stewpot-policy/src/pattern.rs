//! Matching primitives: globs, path patterns and host patterns.
//!
//! Paths are expected in resolved, absolute, forward-slash form (`/home/u/x` or
//! `C:/Users/u/x`). Resolving symlinks and relative segments is the host's job;
//! this crate rejects any path that is not already clean (see [`is_clean_abs`]).

/// Glob match with `*` (any run of characters, including `/`) and `?` (one character).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while ti < t.len() {
        // `*` first: the text may contain a `*` too, and the pattern's is still a wildcard.
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// True when `path` is absolute and has no empty, `.` or `..` segment.
pub fn is_clean_abs(path: &str) -> bool {
    let rest = if let Some(r) = path.strip_prefix('/') {
        r
    } else {
        // Windows drive form: `C:/...`
        let mut chars = path.chars();
        match (chars.next(), chars.next(), chars.next()) {
            (Some(d), Some(':'), Some('/')) if d.is_ascii_alphabetic() => &path[3..],
            _ => return false,
        }
    };
    if path.contains('\\') || path.contains('\0') {
        return false;
    }
    if rest.is_empty() {
        return true;
    }
    rest.trim_end_matches('/')
        .split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// True when `path` is `dir` itself or lies beneath it, compared by whole segments.
pub fn is_under(dir: &str, path: &str) -> bool {
    let d = dir.trim_end_matches('/');
    if d.is_empty() {
        // `/` is the root of every absolute path, including Windows drive paths (`C:/...`).
        return path.starts_with('/') || is_drive_path(path);
    }
    path == d || (path.starts_with(d) && path[d.len()..].starts_with('/'))
}

fn is_drive_path(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/'
}

/// A pattern over resolved absolute paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathPattern {
    /// Exactly this path.
    Exact(String),
    /// This directory and everything beneath it.
    Under(String),
    /// A glob over the whole path.
    Glob(String),
}

impl PathPattern {
    /// Whether `path` matches this pattern.
    pub fn matches(&self, path: &str) -> bool {
        match self {
            PathPattern::Exact(p) => p == path,
            PathPattern::Under(d) => is_under(d, path),
            PathPattern::Glob(g) => glob_match(g, path),
        }
    }

    /// Whether a rule against this pattern holds for `path`. On a Mac and on Windows `A` and `a` are
    /// nearly always the same file, so there it holds for both. Only for rules that close something: one
    /// that opens has to fit exactly.
    pub fn closes(&self, path: &str) -> bool {
        self.matches(path) || cfg!(any(target_os = "macos", windows)) && self.lower().matches(&path.to_lowercase())
    }

    fn lower(&self) -> PathPattern {
        match self {
            PathPattern::Exact(p) => PathPattern::Exact(p.to_lowercase()),
            PathPattern::Under(p) => PathPattern::Under(p.to_lowercase()),
            PathPattern::Glob(p) => PathPattern::Glob(p.to_lowercase()),
        }
    }
}

/// A pattern over host names. Matching ignores case and a trailing dot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostPattern {
    /// Every host.
    Any,
    /// Exactly this host.
    Exact(String),
    /// This domain and all of its subdomains.
    Domain(String),
}

fn norm_host(h: &str) -> String {
    h.trim_end_matches('.').to_ascii_lowercase()
}

impl HostPattern {
    /// Whether `host` matches this pattern.
    pub fn matches(&self, host: &str) -> bool {
        let h = norm_host(host);
        match self {
            HostPattern::Any => true,
            HostPattern::Exact(e) => norm_host(e) == h,
            HostPattern::Domain(d) => {
                let d = norm_host(d);
                h == d || h.ends_with(&format!(".{d}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_matches_text_with_a_star() {
        assert!(glob_match("/secrets/*", "/secrets/*.key"));
        assert!(glob_match("*b", "*ab"));
        assert!(!glob_match("*b", "*a"));
    }

    #[test]
    fn globs() {
        assert!(glob_match("*", ""));
        assert!(glob_match("r?", "rm"));
        assert!(glob_match("/ws/*.rs", "/ws/src/a.rs"));
        assert!(!glob_match("/ws/*.rs", "/ws/a.txt"));
        assert!(glob_match("a*b*c", "aXXbYYc"));
        assert!(!glob_match("abc", "abcd"));
    }

    #[test]
    fn clean_paths() {
        assert!(is_clean_abs("/"));
        assert!(is_clean_abs("/ws/a.txt"));
        assert!(is_clean_abs("C:/Users/u"));
        assert!(!is_clean_abs("ws/a.txt"));
        assert!(!is_clean_abs("/ws/../etc/passwd"));
        assert!(!is_clean_abs("/ws/./a"));
        assert!(!is_clean_abs("/ws//a"));
        assert!(!is_clean_abs("C:\\Users\\u"));
    }

    #[test]
    fn root_covers_windows_drive_paths() {
        assert!(is_under("/", "C:/Users/me/ws/README.md"));
        assert!(is_under("/", "/home/me"));
        assert!(!is_under("/", "relative/path"));
        assert!(is_under("C:/Users/me", "C:/Users/me/ws"));
        assert!(!is_under("C:/Users/me", "D:/Users/me/ws"));
    }

    #[test]
    fn under_uses_whole_segments() {
        assert!(is_under("/ws", "/ws"));
        assert!(is_under("/ws", "/ws/a"));
        assert!(is_under("/ws/", "/ws/a"));
        assert!(!is_under("/ws", "/wsx/a"));
        assert!(is_under("/", "/anything"));
    }

    #[test]
    fn what_closes_does_not_depend_on_capitals_where_files_do_not() {
        for p in [PathPattern::Under("/ws/Private".into()), PathPattern::Exact("/ws/private/A".into()), PathPattern::Glob("/WS/*/a".into())] {
            assert!(!p.matches("/ws/private/a"), "a rule that allows fits exactly");
            assert_eq!(p.closes("/ws/private/a"), cfg!(any(target_os = "macos", windows)), "{p:?}");
            assert!(!p.closes("/ws/other"));
        }
    }

    #[test]
    fn hosts() {
        assert!(HostPattern::Domain("example.com".into()).matches("API.Example.com."));
        assert!(HostPattern::Domain("example.com".into()).matches("example.com"));
        assert!(!HostPattern::Domain("example.com".into()).matches("badexample.com"));
        assert!(!HostPattern::Exact("example.com".into()).matches("api.example.com"));
    }
}
