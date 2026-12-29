# Resume and manage sessions

A session is one conversation with an agent, with all it did. Stewpot writes each step into a log as it happens, so you can go on later, also after a crash.

## Resume a session

```sh
stewpot resume                      # the latest session in this folder
stewpot sessions                    # all sessions: ID, state, mode, last use, name, folder
stewpot resume SESSION              # one session, by its ID or name
stewpot resume SESSION "And now?"   # with the next request; ends when it is done
```

`stewpot resume "And now?"` does not work: the first word after `resume` is always the session. For the latest one write `stewpot resume last "And now?"`.

Give a session a name when you start it: `stewpot run --name parser`.

A session keeps its conversation, mode, rules, timers, scratchpad and the [features](settings.md#turn-features-on-and-off) it started with.

## Delete sessions

> **Warning: loss of data.** This deletes the log and the scratchpad of the session and of its subagents. It cannot be undone. The project stays as it is.

1. Look at what is deleted, and answer `y`.

   ```sh
   stewpot sessions delete SESSION
   ```

   `deleted 1 of 1` follows. In scripts, add `--yes`: without a terminal the command changes nothing and ends with an error.

To delete sessions by themselves when they have not been used for some time, set the number of days. Without this setting none is deleted.

```toml
[storage]
sessions_retention_days = 90
```

These stay all the same: sessions of named agents, with a timer, that a schedule continues, or of a task that is not done. An [own copy](copies.md) with changes that
were not brought back stays too.

## Save a session to a file

```sh
stewpot export SESSION -o session.md               # as Markdown
stewpot export SESSION --json -o session.ndjson    # the log as it is stored
```

> **Warning: exposure of secrets.** The log holds all that tools read. `--json` exports it as it is. Markdown, and `--json --masked`, leave out what
> [masking](masking.md) hides.

## Where things are kept

| What | Folder | Setting in `[storage]` |
| --- | --- | --- |
| Sessions, schedules, timers, checkpoints | `~/.stewpot` | `sessions` |
| Scratchpads | `~/.local/share/stewpot/scratch` | `scratch` |
| Memory | `~/.stewpot/memory` | `memory` |
| [Own copies](copies.md) of projects | `~/.local/share/stewpot/copies` | `copies` |

`stewpot doctor` shows the folders in use. `--data-dir`, `--scratch-dir` and `--copies-dir` choose others for one command. You can also use the
[XDG folders](settings.md#where-the-folders-are), or keep sessions in [Postgres and S3](storage.md).

> **Caution:** `sessions = "temporary"` keeps sessions in memory only. They are gone when the program ends.

[Encryption](storage.md#encrypted-sessions) of new sessions is off unless you set `encrypt = true`.

## Scratchpads

Each session has a scratchpad: a folder outside the project for its notes and for temporary files of commands.

| Key in `[storage]` | What it does | Default |
| --- | --- | --- |
| `scratch` | The folder for scratchpads, or `"temporary"` for the temporary folder of the system | `~/.local/share/stewpot/scratch` |
| `scratch_retention_days` | Days that the scratchpad of a closed session is kept | 14 |
| `scratch_max` | The most that one scratchpad may hold, or `"off"` | `"5 GB"` |
| `scratch_max_files` | The most files, folders and links in one, or `"off"` | 200000 |
| `scratch_total_max` | The most that all of them may hold together, or `"off"` | `"20 GB"` |

When a scratchpad is full, Stewpot deletes nothing. It refuses writes of the file tools, and ends a command that goes over the limit. `stewpot storage show` lists how much they hold.
The limits are not exact while a command runs: Stewpot measures up to five times a second, and what is written between two looks goes over.

Sessions that work together can [share a scratchpad](storage.md#shared-scratchpads).

## If something goes wrong

| What happened | What Stewpot does | Your action |
| --- | --- | --- |
| Crash or power cut | The log is complete up to the last finished step. A call that was running is reported to the agent as `Outcome unknown`, and is not run again | `stewpot resume`. The service continues its unfinished turns by itself, and gives up after three stops in a row |
| The scratchpad was deleted | The notes file comes back from the last finished turn, and the agent is told that the other files are gone | None |
| The log is damaged | The session does not open | `stewpot resume SESSION --salvage` continues from the part before the damage, as a new session |
| `no session named …` | No session has this ID or name | `stewpot sessions` lists them |
