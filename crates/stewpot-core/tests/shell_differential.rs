//! The shell parser against real shells: generated commands run in `bash` and `sh`
//! with stand-in programs that only record their name (VER-4).
//!
//! Linux only, in a temporary directory. Generated text has no `/` or `..`, loops,
//! or recursion, so a command cannot reach outside that directory or run away.
//! `STEWPOT_SHELL_CASES` sets the number of cases per test.
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use proptest::prelude::*;
use proptest::sample::select;
use proptest::strategy::ValueTree;
use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};
use stewpot_core::shellparse::parse;
use stewpot_core::tools::classify_command;
use stewpot_protocol::Effect;

const STUBS: &[&str] = &["rm", "ls", "git", "cp", "f"];
const REAL: &[&str] = &["env", "timeout", "nice", "ionice", "xargs", "stdbuf", "nohup", "setsid", "bash", "sh", "find"];

fn cases() -> usize {
    std::env::var("STEWPOT_SHELL_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(6000)
}

fn one(v: &'static [&'static str]) -> BoxedStrategy<String> {
    select(v).prop_map(String::from).boxed()
}

/// Pieces thrown together with and without spaces.
fn soup() -> BoxedStrategy<String> {
    let piece = one(&[
        "rm", "r", "m", "ls", "git", "cp", "f", "a", "x", "env", "timeout", "nice", "xargs", "exec", "eval", "command", "bash", "sh",
        "-c", "-k", "-n", "-u", "-S", "-I", "-x", "-o", "-a", "--", "5", "2", "1", "X=", "X+=1", "=", "$X", "$", "HOME=", "$HOME",
        "\\", "\\\n", "'", "\"", "'rm x'", "\"rm x\"", "$'\\x72m'", "$(rm x)", "`rm x`", "{", "}", ",", "{rm,x}", ";", "&", "&&", "|",
        "||", ">", ">>", "<", "&>", ">&", "2>&1", "<<<", "\n", "\t", "#", "!", "*", "?", "[", "]", "if", "then", "fi", "else", "time",
        "~", "%", "^", ":", "rm x", "rm", "ls", "git", ";", "env rm", "timeout 5", "nice", "bash -c 'rm x'", "-", "+", "\r", "é", "\u{a0}",
    ]);
    prop::collection::vec((piece, any::<bool>()), 1..12)
        .prop_map(|v| v.into_iter().map(|(p, sp)| if sp { format!("{p} ") } else { p }).collect::<String>())
        .boxed()
}

/// Commands that are mostly valid.
fn grammar() -> BoxedStrategy<String> {
    let prog = one(&[
        "rm", "ls", "git", "cp", "rm", "ls", "git", "cp", "rm", "ls", "git", "cp", "rm", "ls", "git", "cp", "r\\m", "'rm'", "r\"\"m", "\"r\\\nm\"", "$'\\x72m'", "~/rm", "\"$HOME\"/rm", "r?", "{rm,ls}", "$X",
        "${X:-rm}", "\\rm", "'then'", "'X=1'",
    ]);
    let arg = one(&["x", "-c", "-x", "'a b'", "\"a;b\"", "2", "if", "X=1", "$HOME", "#x", "a#b", "{", "}", "!", "*", "\\;", "'$(rm x)'"]);
    let redir = one(&["", "", "", ">f", "> f", "2>f", "2>>f", "&>f", ">&f", ">|f", "<>f", "\"2\">f", "a2>f", "2>&1", "<a", "{v}>f"]);
    let wrap = one(&[
        "", "", "", "env ", "env -u A ", "env A=1 ", "env a.b=1 ", "env -i ", "env -S ", "env --unset A ", "timeout 5 ", "timeout -k 1 5 ",
        "timeout -s 9 5 ", "timeout --signal 9 5 ", "timeout -s9 5s ", "nice ", "nice -n 5 ", "nice -5 ", "nice --adjustment 5 ",
        "ionice -c 3 ", "ionice -c3 ", "xargs ", "xargs -n 1 ", "xargs -I Z ", "stdbuf -o0 ", "stdbuf -o 0 ", "stdbuf -oL -e L ",
        "nohup ", "setsid ", "setsid -w ", "command ", "command -p ", "exec ", "exec -a ls ", "exec -ca ls ", "time ", "time -p ", "! ",
        "X=1 ", "X+=1 ", "X[0]=1 ", "A=1 B='c d' ", "builtin command ", "eval ", "eval \"X=1\" ", "\\\n", "2>&1 ", ">f ", "coproc ",
        "find . -maxdepth 0 -exec ", "command -- ", "env -- ", "env - ",
    ]);
    let simple = (wrap.clone(), wrap, prog, prop::collection::vec(arg, 0..3), redir)
        .prop_map(|(w1, w2, p, a, r)| {
            let end = if w1.starts_with("find") || w2.starts_with("find") { " \\;" } else { "" };
            format!("{w1}{w2}{p} {} {end} {r}", a.join(" "))
        })
        .boxed();
    simple
        .prop_recursive(3, 12, 3, |inner| {
            let sq = |s: String| format!("'{}'", s.replace('\'', "'\\''"));
            prop_oneof![
                (inner.clone(), one(&[";", "&&", "||", "|", "&", "\n", "|&", " # x\n"]), inner.clone()).prop_map(|(a, o, b)| format!("{a}{o}{b}")),
                (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("if {a}\nthen {b}\nelse {b}\nfi")),
                inner.clone().prop_map(|a| format!("{{ {a}\n}}")),
                inner.clone().prop_map(|a| format!("({a}\n)")),
                inner.clone().prop_map(|a| format!("for i in 1 2; do {a}\ndone")),
                inner.clone().prop_map(|a| format!("case a in a) {a}\n;; esac")),
                inner.clone().prop_map(|a| format!("fn() {{ {a}\n}}; fn")),
                inner.clone().prop_map(|a| format!("function fn {{ {a}\n}}; fn")),
                inner.clone().prop_map(|a| format!("echo $({a}\n)")),
                inner.clone().prop_map(move |a| format!("trap {} EXIT", sq(a))),
                (one(&["bash -c ", "sh -c ", "bash -ec ", "bash -c -x ", "bash -o errexit -c ", "bash +x -c ", "eval ", "bash --norc -c ", "env bash -c "]), inner.clone())
                    .prop_map(move |(w, a)| format!("{w}{}", sq(a))),
                inner.clone().prop_map(|a| format!("cat <<E | sh\n{a}\nE")),
                inner.prop_map(move |a| format!("bash <<< {}", sq(a))),
            ]
        })
        .boxed()
}

fn run(shell: &str, script: &str, dir: &Path, path: &str, home: &Path) {
    let _ = Command::new("/usr/bin/timeout")
        .args(["-k", "1", "3", shell, "-c", script])
        .current_dir(dir)
        .env_clear()
        .env("PATH", path)
        .env("HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Run `check` over generated commands on a few threads; panics with the shortest failure.
fn search(strategy: fn() -> BoxedStrategy<String>, check: impl Fn(&Path, &str) -> Result<bool, String> + Sync) {
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 4));
    let useful = AtomicUsize::new(0);
    let mut failures: Vec<String> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let (check, useful) = (&check, &useful);
                s.spawn(move || {
                    let dir = tempfile::tempdir().unwrap();
                    let mut seed = [7u8; 32];
                    seed[0] = t as u8;
                    if let Some(x) = std::env::var("STEWPOT_SHELL_SEED").ok().and_then(|v| v.parse::<u64>().ok()) {
                        seed[8..16].copy_from_slice(&x.to_le_bytes());
                    }
                    let mut runner =
                        TestRunner::new_with_rng(Config::default(), TestRng::from_seed(RngAlgorithm::ChaCha, &seed));
                    let strategy = strategy();
                    let mut bad = vec![];
                    for _ in 0..cases() / threads {
                        let c = strategy.new_tree(&mut runner).unwrap().current();
                        match check(dir.path(), &c) {
                            Ok(u) => {
                                useful.fetch_add(u as usize, Ordering::Relaxed);
                            }
                            Err(why) => bad.push(format!("{c:?}\n    {why}")),
                        }
                    }
                    bad
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    let useful = useful.into_inner();
    println!("{useful} of {} cases exercised the check", cases());
    failures.sort_by_key(String::len);
    assert!(failures.is_empty(), "{} failures, shortest first:\n{}", failures.len(), failures[..failures.len().min(25)].join("\n"));
    assert!(useful > cases() / 20, "only {useful} cases exercised the check");
}

fn every_program_is_listed(base: &Path, c: &str) -> Result<bool, String> {
    let p = parse(c);
    if p.opaque {
        return Ok(false);
    }
    let bin = base.join("bin");
    if !bin.exists() {
        std::fs::create_dir(&bin).unwrap();
        for s in STUBS {
            let f = bin.join(s);
            std::fs::write(&f, format!("#!/bin/sh\necho {s} >> \"$PWD.log\"\n")).unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        for r in REAL {
            symlink(Path::new("/usr/bin").join(r), bin.join(r)).unwrap();
        }
    }
    let listed: Vec<&str> = p.pipelines.iter().flatten().map(|a| a[0].rsplit('/').next().unwrap()).collect();
    let mut writes = classify_command(&p).2;
    writes.extend(p.redirect_writes.iter().cloned());
    let mut any = false;
    for shell in ["/bin/bash", "/bin/sh"] {
        let cwd = tempfile::Builder::new().prefix("c").tempdir_in(base).unwrap();
        std::fs::write(cwd.path().join("a"), "").unwrap();
        // One log per run: a background job may still be writing after its shell exits.
        let log = cwd.path().with_extension("log");
        run(shell, c, cwd.path(), bin.to_str().unwrap(), &bin);
        for ran in std::fs::read_to_string(&log).unwrap_or_default().lines() {
            any = true;
            if !listed.contains(&ran) {
                return Err(format!("{shell} ran {ran}, listed {listed:?}"));
            }
        }
        for e in std::fs::read_dir(cwd.path()).unwrap() {
            let name = e.unwrap().file_name().to_string_lossy().into_owned();
            // Mostly redirections, but `env -i` clears PATH, so the real `cp` can run.
            if name != "a" && !writes.contains(&name) {
                return Err(format!("{shell} wrote {name:?}, listed {writes:?}"));
            }
        }
    }
    Ok(any)
}

#[test]
fn valid_commands_list_every_program() {
    search(grammar, every_program_is_listed);
}

#[test]
fn mangled_commands_list_every_program() {
    search(soup, every_program_is_listed);
}

/// Real tools with options that may write.
fn readers() -> BoxedStrategy<String> {
    let prog = one(&[
        "sort", "uniq", "sed", "sed", "sed -n", "find .", "find .", "git diff", "git log", "git branch", "git tag", "git remote", "git show", "git status", "cat", "head",
        "tail", "tr", "cut -c1", "date", "env", "file", "tree", "diff", "cmp", "comm", "nl", "fold", "stat", "test", "echo", "printf", "wc", "grep", "du", "column",
        "seq 3", "less", "more", "basename", "readlink", "sha256sum", "rg", "jq", "git blame", "git describe", "git ls-files", "git rev-parse",
    ]);
    let arg = one(&[
        "a", "b", "f", "-o", "-uo", "-of", "-o f", "--o=f", "--output=f", "--output f", "--outp=f", "-n", "-i", "-ni", "-Ei", "-i.bak", "--in-place", "--in=f", "'w f'",
        "p", "1p", "'1e touch f'", "'s/a/touch f/e'", "'s/x/y/w f'", "'s/a/b/g'", "'s|a|b|;w f'", "'$!w f'", "-e", "-f", "-E", "-s", "-z", "-delete", "-exec touch f \\;",
        "-execdir touch f +", "-fprint f", "-fprintf f x", "-fprint0 f", "-fls f", "-ok touch f \\;", "-name a", "-D", "-d", "-m", "-M", "-c", "-v", "-vf", "-r", "-u",
        "-l", "--list", "add", "add r u", "new", "main", "-C", "--", "-", "x", "-t", "-S", "-T .", "-k1", "--compress-program=touch", "-S1", "-x f", "--ext-diff", "-O", "| sort",
        "| sort -of", "| tee f", "&& touch f", "; sed", "$HOME", "HEAD", "-S 'touch f'", "touch f", "X=1", "2>f", "2>&1", "--edit-description", "--unset-upstream",
    ]);
    (prog, prop::collection::vec(arg, 0..5)).prop_map(|(p, a)| format!("{p} {}", a.join(" "))).boxed()
}

fn snapshot(dir: &Path, root: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        let name = p.strip_prefix(root).unwrap().display().to_string();
        // `git status` refreshes its cache of file times.
        if name == ".git/index" {
            continue;
        }
        if p.is_dir() {
            out.insert(name, vec![]);
            snapshot(&p, root, out);
        } else {
            out.insert(name, std::fs::read(&p).unwrap_or_default());
        }
    }
}

/// Files that running `c` in a fresh workspace adds, changes or removes.
fn effects(base: &Path, c: &str, fresh: bool) -> Vec<String> {
    let cwd = base.join("ws");
    if fresh && cwd.exists() {
        std::fs::remove_dir_all(&cwd).unwrap();
    }
    if !cwd.exists() {
        std::fs::create_dir(&cwd).unwrap();
        // No background maintenance: it would change files while other commands run.
        let setup = "printf 'b\\na\\na\\n' > a; echo b > b; git init -q -b main . && git config gc.auto 0 && \
                     git config maintenance.auto false && git config user.name t && git config user.email t@example.com && \
                     git add a && git commit -qm x; echo c >> a";
        run("/bin/sh", setup, &cwd, "/usr/bin:/bin", base);
        assert!(cwd.join(".git/refs/heads/main").exists(), "git setup failed");
    }
    let (mut before, mut after) = Default::default();
    snapshot(&cwd, &cwd, &mut before);
    run("/bin/sh", c, &cwd, "/usr/bin:/bin", base);
    snapshot(&cwd, &cwd, &mut after);
    let changed = after.iter().filter(|(k, v)| before.get(*k) != Some(v)).map(|(k, _)| k.clone());
    let removed = before.keys().filter(|k| !after.contains_key(*k)).map(|k| format!("{k} (removed)"));
    changed.chain(removed).collect()
}

#[test]
fn read_only_commands_change_nothing() {
    search(readers, |base, c| {
        if classify_command(&parse(c)).0 != Effect::ReadOnly {
            return Ok(false);
        }
        let first = effects(base, c, false);
        if first.is_empty() {
            return Ok(true);
        }
        // The workspace is shared between cases, so check that this command is the cause.
        let alone = effects(base, c, true);
        if alone.is_empty() {
            println!("not caused by {c:?}: {first:?}");
            return Ok(true);
        }
        Err(format!("read-only command changed {alone:?}"))
    });
}

/// The check itself notices each kind of change.
#[test]
fn effects_are_noticed() {
    let base = tempfile::tempdir().unwrap();
    assert_eq!(effects(base.path(), "cat a", true), Vec::<String>::new());
    assert_eq!(effects(base.path(), "echo x > f", true), ["f"]);
    assert_eq!(effects(base.path(), "echo x > a", true), ["a"]);
    assert_eq!(effects(base.path(), "rm b", true), ["b (removed)"]);
}
