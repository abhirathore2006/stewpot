# Schedules

A schedule gives an agent work at set times, such as a report each morning. The [service](install.md#let-the-service-start-by-itself) does the work.

## Before you start

- The service has to run. Without it, `schedules add` says `schedules need the service: start it with stewpot service`.
- Set a [default model](models.md), or give `--model`.

## Add a schedule

1. Add it in the folder where it should work.

   ```sh
   stewpot schedules add nightly "Check the build and tell me what broke." --cron "0 3 * * *"
   ```

   Stewpot shows the next time, the mode and what happens with times that were missed:

   ```text
   nightly  at "0 3 * * *", UTC time
       next Wed 30 Dec 2026, 03:00 (UTC), in 7 hours
       does     Check the build and tell me what broke.
       mode     manual
       session  a new one each time
       missed   run once for all
       overlap  leave the new run out
   ```

2. Try it now. The answer names the session.

   ```sh
   stewpot schedules run nightly
   ```

3. Look at the result.

   ```sh
   stewpot schedules show nightly      # its latest runs, with their sessions
   stewpot approvals                   # requests that wait for you
   stewpot inbox                       # runs that ended
   ```

| Option | Meaning |
| --- | --- |
| `--cron "30 6 * * 1-5"` | Minute, hour, day of the month, month, day of the week |
| `--every 6h` | Again after this time: `90m`, `6h`, `1d` |
| `--at 2027-01-02T09:00:00Z` | Once |
| `--zone Europe/Berlin` | Time zone. Without it, that of the computer on which you type |
| `--resume builder` | Goes on in the session of an [agent](agents.md), and does not start a new one each time |
| `--overlap queue` | Waits when the last run is still going. The default, `skip`, leaves the new run out |

## Say what a run may do

> **Caution:** a run keeps to your deny rules, but does not load your allow rules or your MCP servers. In manual mode it asks before each call that no rule of the schedule allows, and waits for
> you.

```sh
stewpot schedules change nightly --allow "command:cargo test" --tools core.read,core.search,core.shell
```

| Option | Effect |
| --- | --- |
| `--allow RULE` | Runs do this without asking |
| `--deny RULE` | Runs never do this |
| `--tools a,b` | Runs have no other tools |
| `--mode` | `plan`, `manual`, `auto` or `dangerous`. The default is `manual` |
| `--after-untrusted` | How strict runs are after [untrusted content](untrusted-content.md): `review` or `ask` |
| `--max-cost USD`, `--max-tokens N` | The most that one run may use. `none` lifts it. Not together with `--resume` |

Without these two, the `[budgets]` in your own [settings](limits.md) hold for each run. In the session of a named agent the use of all runs adds up, so limit the agent [per day](agents.md) instead.

A rule is `tool:NAME`, `command:PROGRAM ARG…`, `read:PATH`, `write:PATH`, `path:PATH` or `host:NAME`. What you and the administrator deny is read again for each run.

An agent can propose a schedule. You are asked each time, also in auto and dangerous mode. Its runs can do no more than the session that it came from.

## Change, pause or remove one

```sh
stewpot schedules list
stewpot schedules change nightly --cron "30 6 * * 1-5" --zone Europe/Berlin    # what you leave out stays
stewpot schedules pause nightly
stewpot schedules resume nightly
stewpot schedules remove nightly
```

While a schedule is paused, a run that is going on goes on, and `schedules run` still works.

`--missed` says what happens with times that passed while it was paused or the service did not run:

| `--missed` | Effect |
| --- | --- |
| `once` (default) | One run for all of them |
| `all` | A run for each, at most 10 |
| `skip` | None. It waits for the next time |

To resume without a run, first set `--missed skip`. Each change also forgets times that passed before it.

`"schedules" = false` below `[flags]` turns all schedules off.

## When clocks change

| Schedule | An hour is skipped | An hour comes twice |
| --- | --- | --- |
| For certain hours, such as `30 2 * * *` | Runs once, right after: at 03:30 | Runs once, the first time |
| Hour field that starts with `*`, such as `*/30 * * * *` | Nothing for the skipped times | Runs in both |

## For programs

In the protocol, `when` takes `cron:`, `every:` and `once:`, and `time_zone` is UTC when it is left out. A token needs the scopes `manage_schedules` and `send_turns`, `answer_approvals` for `allow`, and `change_mode` for auto and
dangerous mode. The [API reference](sdk-reference.md) has the methods.
