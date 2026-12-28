use std::path::PathBuf;

use async_trait::async_trait;
use serde_json::{json, Value};
use stewpot_protocol::{CapabilityDecl, Effect, ExecDecl, ToolKind, ToolRole, ToolSpec};

use super::{str_arg, u64_arg};
use crate::sandbox::CommandSpec;
use crate::shellparse::{parse, ParsedCommand};
use crate::tool::{CallPlan, PlanEnv, Tool, ToolContext, ToolError, ToolResult};

/// `core.shell`: run a shell command in the workspace, inside the sandbox.
pub struct ShellTool;

/// Programs that only read, when used without writing redirections.
const READ_ONLY: &[&str] = &[
    "ls", "cat", "head", "tail", "less", "more", "wc", "grep", "rg", "egrep", "fgrep", "ag", "pwd", "echo", "printf",
    "which", "whereis", "type", "stat", "file", "tree", "du", "df", "uname", "date", "whoami", "id", "env", "printenv",
    "true", "false", "test", "[", "basename", "dirname", "realpath", "readlink", "sort", "uniq", "cut", "tr", "diff",
    "cmp", "comm", "jq", "md5sum", "sha256sum", "shasum", "nl", "column", "fold", "seq", "sleep", "hostname", "cd",
];
const GIT_READ_ONLY: &[&str] = &["status", "log", "diff", "show", "rev-parse", "ls-files", "blame", "describe"];
/// Programs whose non-flag arguments are paths they write.
const WRITERS: &[&str] = &["rm", "rmdir", "mv", "cp", "touch", "mkdir", "tee", "chmod", "chown", "chgrp", "ln", "truncate", "dd", "install", "shred", "unlink"];

/// Classify a parsed command: its effect, and the paths it appears to read and write.
pub fn classify_command(p: &ParsedCommand) -> (Effect, Vec<String>, Vec<String>) {
    let mut reads = p.redirect_reads.clone();
    let mut writes = p.redirect_writes.clone();
    let mut read_only = !p.opaque && writes.is_empty() && p.assigns.is_empty();
    let mut destructive = false;
    for argv in p.pipelines.iter().flatten() {
        let Some(prog) = argv.first() else { continue };
        let name = prog.rsplit('/').next().unwrap_or(prog);
        let args: Vec<&String> = argv.iter().skip(1).filter(|a| !a.starts_with('-')).collect();
        let ro = is_the_systems(prog) && is_read_only(name, argv);
        if !ro {
            read_only = false;
        }
        if WRITERS.contains(&name) {
            let targets: Vec<String> = match name {
                "cp" | "install" | "ln" => args.last().map(|s| vec![(*s).clone()]).unwrap_or_default(),
                "dd" => argv.iter().filter_map(|a| a.strip_prefix("of=").map(String::from)).collect(),
                _ => args.iter().map(|s| (*s).clone()).collect(),
            };
            writes.extend(targets);
            if name == "dd" {
                reads.extend(argv.iter().filter_map(|a| a.strip_prefix("if=").map(String::from)));
            }
            if name == "cp" || name == "install" {
                reads.extend(args.iter().take(args.len().saturating_sub(1)).map(|s| (*s).clone()));
            }
        } else if name == "sed" && argv.iter().any(|a| a.starts_with("--i") || short(a, "i")) {
            writes.extend(args.iter().skip(1).map(|s| (*s).clone()));
        } else {
            // Arguments that look like paths are reads, so deny rules on paths apply (POL-4).
            reads.extend(argv.iter().skip(1).filter_map(|a| path_in(a)));
        }
        if name == "rm" && argv.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && (a.contains('r') || a.contains('R') || a.contains('f')))
            || matches!(name, "shred" | "mkfs" | "dd")
            || (name == "git" && argv.iter().any(|a| a == "--force" || a == "-f" || a == "reset" && argv.iter().any(|b| b == "--hard")))
        {
            destructive = true;
        }
    }
    let effect = if destructive || p.opaque {
        Effect::Destructive
    } else if read_only {
        Effect::ReadOnly
    } else {
        Effect::Mutating
    };
    (effect, reads, writes)
}

/// Whether a program is the one that its name says: a name alone, or a path to where the system has its programs.
/// A `./bin/ls` is whatever the project put there.
fn is_the_systems(program: &str) -> bool {
    program.rsplit_once('/').is_none_or(|(dir, _)| ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"].contains(&dir))
}

/// Whether one of the names leads to a program of the project or the scratchpad, as with an activated environment
/// or a `./node_modules/.bin` in the user's `PATH`.
fn replaced(p: &ParsedCommand, path: &std::ffi::OsStr, env: &PlanEnv) -> bool {
    let all = || p.pipelines.iter().flatten().filter_map(|a| a.first());
    // A folder that is not written out is another one after it.
    let moves = all().any(|n| n == "cd");
    let theirs = [env.workspace.clone(), env.scratch.clone()];
    all().filter(|n| !n.contains('/')).any(|name| {
        for dir in std::env::split_paths(path) {
            if !dir.is_absolute() && moves {
                return true;
            }
            let program = env.workspace.join(&dir).join(name);
            if program.is_file() {
                return !dir.is_absolute() || crate::confine::inside(&program, &theirs);
            }
        }
        false
    })
}

/// Whether this command surely stays on this computer: it only reads or moves files.
pub(crate) fn is_local(argv: &[String]) -> bool {
    let program = argv.first().map(String::as_str).unwrap_or_default();
    if !is_the_systems(program) {
        return false;
    }
    let name = program.rsplit('/').next().unwrap_or(program);
    name == "(redirect)" || WRITERS.contains(&name) || is_read_only(name, argv)
}

/// Whether `a` is a group of one-letter options containing any of `letters`.
fn short(a: &str, letters: &str) -> bool {
    a.starts_with('-') && !a.starts_with("--") && a.contains(|c| letters.contains(c))
}

/// Whether this command only reads. Many readers can also write, or run another
/// program, when given the right option; long options can be abbreviated.
fn is_read_only(name: &str, argv: &[String]) -> bool {
    let args = argv.get(1..).unwrap_or_default();
    let no = |letters: &str, long: &[&str]| !args.iter().any(|a| short(a, letters) || long.iter().any(|l| a.starts_with(l)));
    // `-` is an operand (standard input), and so is everything after `--`.
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let operands = || args[..end].iter().filter(|a| *a == "-" || !a.starts_with('-')).chain(args.iter().skip(end + 1));
    match name {
        "git" => git_read_only(args),
        "find" => no("", &["-delete", "-exec", "-ok", "-fprint", "-fls"]),
        "sed" => sed_read_only(args),
        "sort" => no("o", &["--o", "--co"]),
        "uniq" => operands().count() <= 1,
        "tree" => no("oR", &["--o"]),
        "file" => no("C", &["--c"]),
        "rg" => no("", &["--pre", "--hostname-bin"]),
        "ag" => no("", &["--pa"]),
        "less" | "more" => no("oO", &["--log", "--LOG", "+"]),
        "printf" => no("v", &[]),
        "date" => no("s", &["--s"]) && operands().all(|a| a.starts_with('+')),
        "hostname" => no("Fb", &["--f", "--b"]) && operands().count() == 0,
        _ => READ_ONLY.contains(&name),
    }
}

/// Whether `sed` has only harmless scripts, and only `-n`, `-E`, `-r`, `-s`, `-u` or `-e` options.
fn sed_read_only(args: &[String]) -> bool {
    let mut scripts = vec![];
    let mut first = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "-e" {
            scripts.extend(it.next());
        } else if a.starts_with('-') && a.len() > 1 {
            if a.starts_with("--") || !a[1..].chars().all(|c| "nErsu".contains(c)) {
                return false;
            }
        } else if first.is_none() {
            first = Some(a);
        }
    }
    if scripts.is_empty() {
        scripts.extend(first);
    }
    !scripts.is_empty() && scripts.iter().all(|s| sed_script_reads(s))
}

/// Whether a `sed` script is only line selections (`1,5p`, `$d`) or one plain
/// substitution. Others may write files (`w`) or run commands (`e`).
fn sed_script_reads(s: &str) -> bool {
    if let Some(rest) = s.strip_prefix('s') {
        let Some(d) = rest.chars().next().filter(|c| c.is_ascii_punctuation() && *c != '\\') else { return false };
        if rest.contains(['\n', '\\']) {
            return false;
        }
        let parts: Vec<&str> = rest[1..].split(d).collect();
        return parts.len() == 3 && parts[2].chars().all(|c| c.is_ascii_digit() || matches!(c, 'g' | 'p' | 'i' | 'I'));
    }
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || matches!(c, ',' | '$' | ';' | ' ' | 'p' | 'd' | 'q' | '='))
}

fn git_read_only(args: &[String]) -> bool {
    let Some((sub, rest)) = args.split_first() else { return false };
    let only = |ok: &[&str]| rest.iter().all(|a| ok.contains(&a.as_str()));
    match sub.as_str() {
        "branch" => only(&["-a", "-r", "-v", "-vv", "--all", "--remotes", "--verbose", "--list", "--show-current", "--no-color"]),
        "tag" => only(&["-l", "--list", "-n"]),
        "remote" => only(&["-v", "--verbose"]) || rest.first().is_some_and(|a| a == "get-url"),
        s => GIT_READ_ONLY.contains(&s) && !rest.iter().any(|a| a.starts_with("--ou") || a.starts_with("--ext")),
    }
}

/// The path an argument names, including `--opt=path` and `-Xpath`.
fn path_in(a: &str) -> Option<String> {
    let v = match (a.starts_with('-'), a.split_once('=')) {
        (true, Some((_, v))) => v,
        (true, None) if !a.starts_with("--") => &a[a.find('/')?..],
        (true, None) => return None,
        _ => a,
    };
    looks_like_path(v).then(|| v.to_string())
}

fn looks_like_path(a: &str) -> bool {
    (a.contains('/') || a.starts_with('.') || a.starts_with('~')) && !a.contains("://") && !a.starts_with('@')
}

fn expand(env: &PlanEnv, cwd: &std::path::Path, p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        crate::paths::normalize(&env.home.join(rest))
    } else if p == "~" {
        env.home.clone()
    } else {
        let pb = PathBuf::from(p);
        crate::paths::normalize(&if pb.is_absolute() { pb } else { cwd.join(pb) })
    }
}

#[async_trait]
impl Tool for ShellTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "core.shell".into(),
            description: "Run a shell command in the workspace inside the sandbox. Returns combined stdout and \
                          stderr and the exit code. Use the scratchpad (scratch: paths) for temporary files."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "timeout_ms": {"type": "integer", "minimum": 100, "description": "Override the default timeout, up to the maximum"},
                    "background": {"type": "boolean", "description": "Run as a background task: returns a task ID at once and you are told when it finishes"}
                },
                "required": ["command"],
                "additionalProperties": false
            }),
            output_schema: None,
            capabilities: CapabilityDecl {
                fs_read: vec!["/".into()],
                fs_write: vec!["workspace".into(), "scratch".into()],
                network: vec![],
                exec: ExecDecl { allowed: true, binaries: vec![] },
                effect: Effect::Destructive,
                idempotent: false,
                parallel: false,
                long_running: false,
                secrets: vec![],
                timeout_ms: Some(120_000),
                max_output: Some(64 * 1024),
            },
            role: Some(ToolRole::Shell),
            kind: ToolKind::Builtin,
        }
    }

    fn plan(&self, input: &Value, env: &PlanEnv) -> Result<CallPlan, ToolError> {
        let command = str_arg(input, "command").ok_or_else(|| ToolError::InvalidInput("command is required".into()))?;
        if command.trim().is_empty() {
            return Err(ToolError::InvalidInput("command is empty".into()));
        }
        let parsed = parse(command);
        let (mut effect, reads, writes) = classify_command(&parsed);
        if effect == Effect::ReadOnly && replaced(&parsed, &std::env::var_os("PATH").unwrap_or_default(), env) {
            effect = Effect::Mutating;
        }
        let mut pipelines = parsed.pipelines.clone();
        // An allow rule must cover every entry here, so list what runs besides plain commands.
        // A rule for `git` then does not allow `git $(…)`, `PATH=. git` or `git log > file`.
        if parsed.opaque {
            pipelines.push(vec![vec!["(unparsed)".into()]]);
        }
        pipelines.extend(parsed.assigns.iter().map(|a| vec![vec!["(assignment)".into(), a.clone()]]));
        pipelines.extend(parsed.redirect_writes.iter().map(|w| vec![vec!["(redirect)".into(), w.clone()]]));
        if pipelines.is_empty() {
            pipelines.push(vec![vec!["sh".into()]]);
        }
        let cwd = env.workspace.clone();
        let mut short: String = command.chars().take(120).collect();
        if short.len() < command.len() {
            // Say that there is more: clients show this next to the question to allow it.
            short.push_str(" … (cut; see the full command)");
        }
        let background = if input.get("background").and_then(Value::as_bool) == Some(true) { "[background] " } else { "" };
        Ok(CallPlan {
            summary: format!("{background}$ {short}"),
            reads: reads.iter().map(|r| expand(env, &cwd, r)).collect(),
            writes: writes.iter().map(|w| expand(env, &cwd, w)).collect(),
            pipelines,
            effect: Some(effect),
            ..Default::default()
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let command = str_arg(&input, "command").unwrap_or_default().to_string();
        let mut ctx = ctx;
        if let Some(ms) = u64_arg(&input, "timeout_ms") {
            let max = std::time::Duration::from_secs(600);
            ctx.profile.limits.wall = std::time::Duration::from_millis(ms).min(max);
        }
        let (program, args) = if cfg!(windows) {
            ("cmd".to_string(), vec!["/C".to_string(), command.clone()])
        } else {
            ("/bin/sh".to_string(), vec!["-c".to_string(), command.clone()])
        };
        let spec = CommandSpec { program, args, cwd: ctx.env.workspace.clone(), env: Default::default(), stdin: None };
        if input.get("background").and_then(Value::as_bool) == Some(true) {
            return crate::tasks::spawn_shell(ctx, spec, &command, u64_arg(&input, "timeout_ms"));
        }
        let out = ctx.run(spec).await?;
        let mut text = out.output.clone();
        if out.truncated {
            text.push_str(&format!("\n… output truncated ({} bytes total)", out.total_bytes));
        }
        if out.timed_out {
            return Err(ToolError::Timeout);
        }
        if out.cancelled {
            return Err(ToolError::Cancelled);
        }
        let code = out.status.map(|c| c.to_string()).unwrap_or_else(|| "killed".into());
        let body = if text.trim().is_empty() { "(no output)".to_string() } else { text };
        if let Some(over) = out.over {
            return Ok(ToolResult::error(format!("{body}\n[{over}]")));
        }
        Ok(ToolResult { output: format!("{body}\n[exit {code}]"), is_error: out.status != Some(0), ..Default::default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classify(s: &str) -> (Effect, Vec<String>, Vec<String>) {
        classify_command(&parse(s))
    }

    #[test]
    fn a_name_that_leads_into_the_project_is_not_the_systems() {
        let t = tempfile::tempdir().unwrap();
        let at = |p: &str| t.path().canonicalize().unwrap().join(p);
        for d in ["ws/bin", "ws/empty", "scratch", "tools"] {
            std::fs::create_dir_all(at(d)).unwrap();
        }
        for f in ["ws/bin/ls", "scratch/ls", "tools/ls"] {
            std::fs::write(at(f), "").unwrap();
        }
        let env = PlanEnv { workspace: at("ws"), scratch: at("scratch"), home: at("") };
        let is = |c: &str, path: &[PathBuf]| replaced(&parse(c), &std::env::join_paths(path).unwrap(), &env);
        let tools = at("tools");
        for first in [at("ws/bin"), at("scratch"), "bin".into(), "./bin".into()] {
            assert!(is("cat a | ls", &[first.clone(), tools.clone()]), "{first:?}");
            assert!(!is("ls", &[tools.clone(), first]), "the first one counts");
        }
        assert!(!is("ls", &[at("ws/empty"), "empty".into(), tools.clone()]) && !is("wc", &[at("ws/bin")]));
        assert!(is("cd x && ls", &["empty".into(), tools]), "it is another folder there");
    }

    #[test]
    fn a_program_of_the_project_is_not_what_it_is_called() {
        for c in ["./ls", "bin/cat a", "../ls", "/work/bin/ls", "/usr/bin/../../work/ls", "$HOME/ls", "~/bin/ls", "cat a | ./sort", "env ./ls", "env ls", "command ./ls", "./git status", "PATH=. ls", "./cat a > /dev/null"] {
            if c != "env ls" {
                assert_ne!(classify(c).0, Effect::ReadOnly, "{c}");
            }
            let own = parse(c).pipelines.iter().flatten().any(|a| a.first().is_some_and(|p| p.contains('/') && !p.starts_with("/usr/bin/ls") && is_local(a)));
            assert!(!own, "{c}");
        }
        for c in ["ls", "/bin/ls", "/usr/bin/git status", "cat a | /usr/bin/sort"] {
            assert_eq!(classify(c).0, Effect::ReadOnly, "{c}");
        }
    }

    #[test]
    fn effects() {
        assert_eq!(classify("ls -la src").0, Effect::ReadOnly);
        assert_eq!(classify("git status && git diff").0, Effect::ReadOnly);
        assert_eq!(classify("cat a > b").0, Effect::Mutating);
        assert_eq!(classify("cargo test").0, Effect::Mutating);
        assert_eq!(classify("rm -rf build").0, Effect::Destructive);
        assert_eq!(classify("git push --force").0, Effect::Destructive);
        assert_eq!(classify("echo $(id)").0, Effect::Destructive);
        assert_eq!(classify("find . -name x -delete").0, Effect::Mutating);
        assert_eq!(classify("sed -n 1p f").0, Effect::ReadOnly);
    }

    #[test]
    fn readers_that_can_write_are_not_read_only() {
        for c in [
            "sort -o f a", "sort -uo f a", "sort --out=f a", "uniq a b", "uniq - b", "uniq -- a -b", "git diff --output=f", "git branch -D main", "git branch new",
            "git tag v1", "git remote add a b", "sed -n 'w f' a", "sed -ni p a", "sed 1e a", "sed 's/a/b/w f' a", "sed -f s a",
            "find . -fprintf f x", "X=-delete; find . $X", "PATH=. ls", "GIT_EXTERNAL_DIFF=x git diff", "tree -o f",
            "rg --pre x y", "env PATH=. ls", "date -s 1", "hostname x", "ls | xargs find .",
        ] {
            assert_ne!(classify(c).0, Effect::ReadOnly, "{c}");
        }
        for c in [
            "sort -u a", "uniq -c", "git branch -a", "git log --oneline -5", "git remote -v", "sed 's/a/b/g' f", "sed -n '1,5p' f",
            "sed -n -e 1p f", "date +%s", "find . -name '*.rs' | head", "env ls", "grep -rn 'x' src",
        ] {
            assert_eq!(classify(c).0, Effect::ReadOnly, "{c}");
        }
        assert_eq!(classify("grep --file=/k/id -f/k/two x").1, vec!["/k/id", "/k/two"]);
    }

    #[test]
    fn paths() {
        let (_, reads, _) = classify("cat ~/.ssh/id_rsa");
        assert_eq!(reads, vec!["~/.ssh/id_rsa"]);
        let (_, _, writes) = classify("rm -rf /var/x build");
        assert_eq!(writes, vec!["/var/x", "build"]);
        let (_, reads, writes) = classify("cp ./a ./b /out/dir");
        assert_eq!(writes, vec!["/out/dir"]);
        assert_eq!(reads, vec!["./a", "./b"]);
        let (_, _, writes) = classify("echo x >> ~/.bashrc");
        assert_eq!(writes, vec!["~/.bashrc"]);
    }
}
