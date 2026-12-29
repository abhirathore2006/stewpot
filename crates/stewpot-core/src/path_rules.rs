//! Rules of other harnesses that count for some files only (XH-7). Which files is said in the header of the
//! rules file, and each harness reads the patterns there in its own way.

use regex::Regex;

use crate::skills::{unquote, Frontmatter};

/// Whose patterns they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// `paths`. A pattern without a slash is for files anywhere, as in a `.gitignore`.
    Claude,
    /// `globs`. A pattern without a slash is for files at the top.
    Cursor,
}

/// A rules file that is given once the agent comes to a file it is for.
#[derive(Clone, Debug)]
pub struct PathRule {
    /// The file, from the top of the project.
    pub file: String,
    patterns: Vec<Regex>,
}

/// When a rules file counts.
#[derive(Debug)]
pub enum When {
    /// From the start.
    Always,
    /// For files like these. The patterns as written, and those that can be read.
    For(String, Vec<Regex>),
    /// Never by itself.
    Named,
}

/// Patterns of all rules files of a harness in one project, with all that braces make of them on the way.
pub const MAX_WORK: usize = 2_000;
/// Characters of one pattern.
const MAX_PATTERN: usize = 1_000;

impl PathRule {
    /// A rule of this file.
    pub fn new(file: String, patterns: Vec<Regex>) -> Self {
        PathRule { file, patterns }
    }

    /// Whether it is for this file, named from the top of the project.
    pub fn is_for(&self, file: &str) -> bool {
        self.patterns.iter().any(|p| p.is_match(file))
    }
}

/// What the header of a rules file says about when it counts. `work` is how many patterns may still be made.
pub fn when(header: Option<&Frontmatter>, dialect: Dialect, work: &mut usize) -> When {
    let Some(h) = header else { return When::Always };
    let get = |k: &str| h.get(k).map(str::trim).filter(|v| !v.is_empty());
    let written = match dialect {
        Dialect::Claude => get("paths"),
        Dialect::Cursor if get("alwaysApply") == Some("true") => None,
        Dialect::Cursor => match get("globs") {
            None if get("alwaysApply").is_some() && get("description").is_none() => return When::Named,
            globs => globs,
        },
    };
    let Some(written) = written else { return When::Always };
    let all = list(written);
    let mut out = vec![];
    for p in &all {
        out.extend(braces(p, work).iter().filter_map(|p| pattern(p, dialect)));
    }
    When::For(all.join(", "), out)
}

/// Fields of a rules file that mean nothing to Stewpot. The model gets them as they are, with the rest of the file (XH-6).
pub fn unused(header: Option<&Frontmatter>, dialect: Dialect) -> Option<String> {
    let used: &[&str] = match dialect {
        Dialect::Claude => &["paths"],
        Dialect::Cursor => &["description", "globs", "alwaysApply"],
    };
    let names: Vec<&str> = header?.fields.iter().map(|(k, _)| k.as_str()).filter(|k| !used.contains(k)).collect();
    (!names.is_empty()).then(|| format!("extra fields: {}", names.join(", ").chars().take(200).collect::<String>()))
}

/// A YAML list, or patterns with commas between them.
fn list(raw: &str) -> Vec<String> {
    let clean = |v: &str| Some(unquote(v)).filter(|v| !v.is_empty());
    if raw.lines().any(|l| l.trim_start().starts_with("- ")) {
        return raw.lines().filter_map(|l| clean(l.trim().strip_prefix("- ")?)).collect();
    }
    let raw = raw.strip_prefix('[').and_then(|r| r.strip_suffix(']')).filter(|_| raw.contains([',', '"', '\''])).unwrap_or(raw);
    let (mut out, mut one, mut deep) = (vec![], String::new(), 0);
    for c in raw.chars() {
        match c {
            '{' => deep += 1,
            '}' => deep -= 1,
            ',' if deep <= 0 => {
                out.extend(clean(&std::mem::take(&mut one)));
                continue;
            }
            _ => {}
        }
        one.push(c);
    }
    out.extend(clean(&one));
    out
}

/// `{a,b}` as two patterns. There is none if that takes more than `work`, or one is longer than any path.
fn braces(p: &str, work: &mut usize) -> Vec<String> {
    let (mut done, mut open) = (vec![], vec![p.to_string()]);
    while let Some(p) = open.pop() {
        if *work == 0 || p.len() > MAX_PATTERN {
            return vec![];
        }
        *work -= 1;
        // The innermost pair.
        let pair = p.find('}').and_then(|end| Some((p[..end].rfind('{')?, end))).filter(|(a, b)| p[*a..*b].contains(','));
        match pair {
            Some((a, b)) => open.extend(p[a + 1..b].split(',').take(*work + 1).map(|part| format!("{}{part}{}", &p[..a], &p[b + 1..]))),
            None => done.push(p),
        }
    }
    done
}

/// A pattern as a regular expression for a path from the top of the project.
fn pattern(p: &str, dialect: Dialect) -> Option<Regex> {
    let anywhere = dialect == Dialect::Claude && !p.trim_end_matches('/').contains('/');
    let p = p.strip_prefix("./").or(p.strip_prefix('/')).unwrap_or(p);
    let c: Vec<char> = p.chars().collect();
    let mut re = String::from(if anywhere { "^(?:[^/]+/)*" } else { "^" });
    let mut i = 0;
    while i < c.len() {
        let whole = c[i] == '*' && c.get(i + 1) == Some(&'*');
        match c[i] {
            _ if whole && c.get(i + 2) == Some(&'/') && (i == 0 || c[i - 1] == '/') => {
                re.push_str("(?:[^/]+/)*");
                i += 2;
            }
            _ if whole => {
                re.push_str(".*");
                i += 1;
            }
            '*' => re.push_str("[^/]*"),
            '?' => re.push_str("[^/]"),
            '[' => {
                let end = (i + 2..c.len()).find(|e| c[*e] == ']')?;
                let not = matches!(c[i + 1], '!' | '^');
                let set = &c[i + 1 + usize::from(not)..end];
                re.push_str(if not { "[^/" } else { "[" });
                for (n, x) in set.iter().enumerate() {
                    if *x == '-' && n > 0 && n + 1 < set.len() {
                        re.push('-');
                    } else {
                        re.push_str(&regex::escape(&x.to_string()));
                    }
                }
                re.push(']');
                i = end;
            }
            '\\' if i + 1 < c.len() => {
                i += 1;
                re.push_str(&regex::escape(&c[i].to_string()));
            }
            x => re.push_str(&regex::escape(&x.to_string())),
        }
        i += 1;
    }
    // A folder stands for what is in it.
    re.push_str(if p.ends_with('/') { ".+$" } else { "$" });
    regex::RegexBuilder::new(&re).size_limit(32 * 1024).dfa_size_limit(32 * 1024).build().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(header: &str, dialect: Dialect) -> PathRule {
        let (h, _) = crate::skills::parse_frontmatter(&format!("---\n{header}\n---\nx")).unwrap();
        match when(Some(&h), dialect, &mut 100) {
            When::For(_, p) => PathRule::new("r.md".into(), p),
            w => panic!("{header}: {w:?}"),
        }
    }

    /// The tables in the documentation of Claude Code and Cursor, read on 28 December 2026.
    #[test]
    fn each_harness_reads_patterns_in_its_own_way() {
        use Dialect::{Claude, Cursor};
        for (d, p, yes, no) in [
            (Claude, "**/*.ts", vec!["a.ts", "a/b/c.ts"], vec!["a.tsx", "a/ts"]),
            (Claude, "src/**/*", vec!["src/a", "src/a/b"], vec!["a", "lib/src/a", "src"]),
            (Claude, "*.md", vec!["a.md", "a/b.md"], vec!["a.mdx"]),
            (Claude, "/*.md", vec!["a.md"], vec!["a/b.md"]),
            (Claude, "src/components/*.tsx", vec!["src/components/a.tsx"], vec!["src/components/a/b.tsx", "x/src/components/a.tsx"]),
            (Claude, "src/*.{ts,tsx}", vec!["src/a.ts", "src/a.tsx"], vec!["src/a.t", "src/a.{ts,tsx}"]),
            (Claude, "docs/", vec!["docs/a", "x/docs/b"], vec!["docs"]),
            (Claude, "'photos \\[2024/**'", vec!["photos [2024/a"], vec!["photos 2/a"]),
            (Claude, "x[0-9].c", vec!["x1.c"], vec!["xa.c", "x-.c"]),
            (Cursor, "*.ts", vec!["a.ts"], vec!["a/b.ts"]),
            (Cursor, "src/**", vec!["src/a", "src/a/b"], vec!["a/src/b"]),
            (Cursor, "tailwind.config.*", vec!["tailwind.config.js"], vec!["tailwind-config.js", "a/tailwind.config.js"]),
            (Cursor, "docs/**/*.md, docs/**/*.mdx", vec!["docs/a.md", "docs/a/b.mdx"], vec!["a.md"]),
        ] {
            let r = rule(&format!("{}: {p}", if d == Claude { "paths" } else { "globs" }), d);
            for f in yes {
                assert!(r.is_for(f), "{p} is for {f}: {r:?}");
            }
            for f in no {
                assert!(!r.is_for(f), "{p} is not for {f}: {r:?}");
            }
        }
        let many = rule("paths:\n  - \"src/**/*.ts\"\n  - 'lib/*'", Claude);
        assert!(many.is_for("src/a/b.ts") && many.is_for("lib/x") && !many.is_for("lib/x/y"));
        assert!(rule("paths: [\"a/*\", \"b/*\"]", Claude).is_for("b/x"));
        // What cannot be read matches nothing, and the others go on.
        let r = rule("paths:\n  - \"a[/**\"\n  - \"b/*\"", Claude);
        assert!(!r.is_for("a[/x") && r.is_for("b/x"));
    }

    #[test]
    fn the_header_says_when_a_rule_counts() {
        let of = |header: &str, d| when(crate::skills::parse_frontmatter(&format!("---\n{header}\n---\nx")).map(|p| p.0).as_ref(), d, &mut 100);
        assert!(matches!(when(None, Dialect::Claude, &mut 100), When::Always));
        assert!(matches!(of("paths:", Dialect::Claude), When::Always));
        assert!(matches!(of("globs: a\nalwaysApply: true", Dialect::Cursor), When::Always));
        assert!(matches!(of("description: for tables\nalwaysApply: false", Dialect::Cursor), When::Always));
        assert!(matches!(of("description:\nglobs:\nalwaysApply: false", Dialect::Cursor), When::Named));
        assert!(matches!(of("globs: a/*\nalwaysApply: false", Dialect::Cursor), When::For(w, _) if w == "a/*"));
    }

    #[test]
    fn braces_do_not_grow_without_end() {
        assert_eq!(braces("{a,b}/{c,d}", &mut 10).len(), 4);
        assert_eq!(braces("{a}", &mut 10), ["{a}"]);
        // What came to nothing counts too, over all files.
        let mut work = MAX_WORK;
        assert!(braces(&"{a,b}".repeat(40), &mut work).is_empty() && work == 0);
        assert!(braces("a", &mut work).is_empty());
        // One that takes much memory is none.
        assert!(pattern(&"?".repeat(900), Dialect::Claude).is_none());
        let nested: std::collections::BTreeSet<String> = braces("{a,{b,c}}", &mut 10).into_iter().collect();
        assert_eq!(nested.into_iter().collect::<Vec<_>>(), ["a", "b", "c"]);
    }
}
