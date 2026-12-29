# Project checks

A project usually has its own way to find mistakes: a formatter, a type check, a linter, tests. Stewpot can run them before an
agent is done. What fails goes back to the agent, and you see what ran and how it ended:

```
$ stewpot run "rename the option and fix its callers"
  …
  Checking: tests, types
  Checked: tests failed (12 s), types passed (4 s). The agent goes on
  …
  Checking: tests
  Checked: tests passed (12 s), types passed (4 s)
```

That line comes from Stewpot, not from the model. It is also shown in the terminal interface and the web app.

## Start

```bash
stewpot checks                    # those that count in this folder, and why one does not run
stewpot checks run                # run them now; ends with 1 when one does not pass
stewpot checks run tests          # only this one, also when it is turned off
```

Without any, `stewpot checks` looks at `Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod` and the `Makefile`, and prints
a piece of configuration that fits. It runs nothing and writes nothing. Put what you want to keep into your
`~/.stewpot/config.toml`, for all your projects, or into `.stewpot/config.toml` of one project:

```toml
[checks.types]
run = "cargo check -q"
files = ["*.rs", "Cargo.toml"]

[checks.tests]
run = "cargo test -q"
files = ["*.rs", "Cargo.toml"]
timeout = 900
```

| Key | |
| --- | --- |
| `run` | The command. It runs in the shell, in the folder of the session. Passed means that it ends with 0 |
| `files` | Which files it is about; without it, all. `*` stands for anything, also over folders, and `?` for one character. A pattern without `/` is compared with the name of the file, one with `/` with its path in the project |
| `timeout` | Seconds until it is ended: 300 when you say nothing, at most 3600 |
| `when` | `"done"`, before the agent is done. `"edit"` runs it after each step that changed such files too. That is for quick ones |
| `parallel` | `false` for one that must not run together with others. Up to four of the others run at the same time |
| `before` | `true` runs it also before the first change of a session, see [below](#what-failed-before) |
| `enabled` | `false` turns it off |

To tell the agent at once when an edit breaks something, and not only at the end, use a quick command with `when = "edit"`:

```toml
[checks.types]
run = "cargo check -q"
files = ["*.rs", "Cargo.toml"]
when = "edit"
```

[Language servers](language-servers.md) do that without a command: the agent gets the errors that are new after its change.

`[checks] rounds = 3` says how often in a row an agent goes on without fewer checks failing.

## What happens

1. The agent has an answer, and files changed in this turn: by a tool, a command or a subagent.
2. The checks that are about these files run. Where nobody can say which files changed, all of them run. Without a change, none.
3. If one fails, the agent gets its name and the last 4,000 characters of what it printed, and goes on. Only those run again
   that a new change is about, and those that failed.
4. After the number of `rounds` without progress, or when the agent answers again without having done anything, the turn ends. The
   last line then says what still fails.

`Not checked` says that files changed and nothing is known about them, and why: no check is set up, none is about these files,
they are turned off, or the turn ended before. The end code of `stewpot run` stays the same. With `--json`, or from an SDK, the
last event `checks.finished` with `"when": "done"` has the name, command, outcome, time, end code and output of each.

## What failed before

A check that was broken before the agent came must not be blamed on it. With `before = true` a check also runs before the first
change of a session. If it fails there, the result says "as before the changes", and the agent is not sent on because of it.
This is off unless you ask for it, because it costs the time of the check in every session that changes something. Without it the
agent is told that nobody knows whether the check failed before, and to say so when it has nothing to do with its work.

## What holds them

- **Whose they are.** A project's checks count once you [trust](settings.md#settings-of-a-project) the folder, as its hooks do. They run without a question
  each time. A project can add checks and lower `rounds`. It cannot replace yours, or turn on one that you turned off by name.
- **What they may do.** They run in the sandbox like the agent's commands: with your deny rules, the network rules and the limits. The
  time counts against the time limit of the turn. What they print is [masked](masking.md) and goes to the agent as data, not as an
  instruction. What they change is in a [checkpoint](rewind.md), so you can take it back.
- **After untrusted content** they get no network, because the agent may have written what they run and nobody is asked. Without a
  sandbox they do not run then. Turning off [`after_untrusted`](untrusted-content.md) turns that off too.
- **An agent that changes the rules.** The configuration is read when a session starts, so an agent cannot change its own checks. It can change what
  they run, such as `package.json`. The result then says: "This session changed what decides about the checks: package.json".
  This is also said when a check changed it, because the agent may have written what that ran. Known are the settings of usual tools, `.stewpot/` and files that a command names. A changed test or a script that another
  script starts is not named; look at the changes themselves.

## Turn them off

- One, everywhere: `enabled = false` under its name in your `config.toml`.
- For a session: `stewpot run --skip-check tests`, or `--skip-check '*'`; `skip_checks` in `session/create`.
- All: `checks = false` under `[flags]`.

An administrator can lock one with `locked = ["checks.tests"]`, or all with `"checks"`; then only the
administrator's count. Locked ones run in every session, and a session that asks to go without them is refused.

## Where they run

| | |
| --- | --- |
| [Own copies](copies.md) | In the copy |
| Subagents | One with its own copy checks there. One in the same folder does not: its changes are checked when the agent that started it is done |
| Teams, webhooks, messages | Like any session. The one that gave the work gets the line with the answer |
| [Stewpot as an MCP server](mcp-server.md) | Like any session. The line is in `checks` of the answer |
| [External agents](external-agents.md) | At the end of their answer, and what fails is sent to them. Not after each edit, which Stewpot does not see. Their text counts as untrusted content, so there is no network |
| Schedules, [`stewpot eval`](evaluation.md), sessions started over ACP, A2A or AG-UI, clients that name no configuration | Only what the administrator locked. These sessions get none of your settings but the limits. The line with the answer then says that nothing was checked |
| Plan mode, [replays](replay.md) | None |
