# Run project checks

Checks are commands of yours, such as tests or a linter, that Stewpot runs before an agent is done. When one fails, its output goes back to the agent. You see what ran and how it ended.

## Set up checks

1. In the project, see what is set up. Without any, Stewpot prints checks that fit your `Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod` or `Makefile`. It runs nothing
   and changes no file.

   ```sh
   stewpot checks
   ```

2. Copy those that you want into `.stewpot/config.toml` in the project, or into `~/.stewpot/config.toml` for all your projects.

   ```toml
   [checks.types]
   run = "cargo check -q"
   files = ["*.rs", "Cargo.toml"]
   when = "edit"

   [checks.tests]
   run = "cargo test -q"
   files = ["*.rs", "Cargo.toml"]
   timeout = 900
   ```

   A project's checks count after you [trust the project](quick-start.md#trust-the-project).

3. Try them. The command ends with exit code 1 when a check does not pass.

   ```sh
   stewpot checks run          # all; or name some
   ```

   ```text
   fmt passed (under 1 s)
   tests failed (12 s)
       …
   ```

4. Give an agent work. When it changed files, it ends like this:

   ```text
     Checking: fmt
     Checked: fmt failed (under 1 s). The agent goes on
   ```

| Key | Meaning | Default |
| --- | --- | --- |
| `run` | The command for a shell, in the folder of the session. Exit code 0 means passed | Required |
| `files` | Files that it is about, with `*` and `?`. A pattern without `/` is compared with the name, one with `/` with the path in the project | All |
| `timeout` | Seconds, up to 3600 | 300 |
| `when` | `"done"`: before the agent is done. `"edit"`: also after each step that changed such files | `"done"` |
| `parallel` | It may run at the same time as others that say so, up to 4 | `false` |
| `before` | Also run it before the first change of a session, to know what failed already | `false` |
| `enabled` | `false` turns it off | `true` |

## What happens in a turn

1. The agent has an answer, and files changed in this turn.
2. The checks for these files run. When nobody can say which files changed, all run.
3. When one fails, the agent gets the last 4,000 characters of its output and goes on.
4. After three rounds in which no fewer checks fail, or when the agent answers again without having done anything, the turn ends. `[checks] rounds` changes the three.

The last line says what still fails, or `Not checked:` with the reason. The exit code of `stewpot run` does not change.

With `before = true`, a check that failed before the first change is reported as such, and the agent is not sent on because of it.

## Go without checks

| For | How |
| --- | --- |
| One session | `stewpot run --skip-check tests`, or `--skip-check '*'` |
| One check, everywhere | `enabled = false` below its name in your `config.toml` |
| All | `"checks" = false` below `[flags]` |

An administrator can lock checks. Then they run in every session, and a session that asks to go without them is refused.

## What checks may do

> **Warning:** checks run without a question each time. Look at a project's checks before you trust it.

- They run in the sandbox, with your deny rules, network rules and [limits](limits.md). Their output is [masked](masking.md).
- What they change is in a [checkpoint](rewind.md).
- After [untrusted content](untrusted-content.md) they have no network. Without a sandbox they do not run then.
- A project can add checks and lower `rounds`. It cannot replace yours or turn on one that you turned off.
- An agent cannot change which checks its session has. It can change what they run, such as `package.json`. The result then says `This session changed what decides about the checks`. A
  changed test, or a script that another script starts, is not named. Look at the changes yourself.

## Where they run

| Session | Checks |
| --- | --- |
| With an [own copy](copies.md) | In the copy |
| A subagent with its own copy | There. Without one, its changes are checked when the agent that started it is done |
| [External agents](external-agents.md) | At the end of their answer, without network |
| Schedules, [`stewpot eval`](evaluation.md), editors, A2A and AG-UI, and SDK sessions that name no settings | Only those that the administrator locked |
| Plan mode, [replays](replay.md) | None |
