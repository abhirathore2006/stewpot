# Schedules

```sh
stewpot schedules add nightly "Check the build and tell me what broke." --cron "0 3 * * *"
stewpot schedules add tidy "Sort the inbox." --every 6h --resume builder    # go on in an agent's session
stewpot schedules list
stewpot schedules show nightly                # with its latest runs
stewpot schedules change nightly --cron "30 6 * * 1-5" --zone Europe/Berlin
stewpot schedules run nightly
stewpot schedules pause nightly               # until: stewpot schedules resume nightly
stewpot schedules remove nightly
```

`stewpot service` has to run, and does the work. Without `--zone`, times are those of the computer you type on. A run keeps to
your deny rules, but does not load your allow rules or MCP servers. In the default mode it asks before it changes anything, and
waits for you, unless the schedule has rules of its own:

```sh
stewpot schedules change nightly --allow "command:cargo test" --allow "write:workspace/reports" --tools core.read,core.search,core.shell,core.edit
```

An agent can propose a schedule. You are always asked, also in auto and dangerous mode, and its runs can do no more than the
session it came from. [Times, clock changes, rules and pausing](#times).

## Times

`stewpot schedules add` makes a schedule. Its `--cron`, `--every` and `--at` are the three kinds of time in the protocol: `cron:`,
`every:` and `once:`.

`cron:` takes the usual five fields: minute, hour, day of month, month, day of week. `time_zone` is an
[IANA name](https://www.iana.org/time-zones) such as `Europe/Berlin`, `UTC`, or an offset such as `+05:30`. Without one it is UTC;
the command line and the web app fill in the zone of the computer you use them on.

When clocks change, schedules do what Vixie cron does:

| Schedule | An hour is skipped | An hour comes twice |
|---|---|---|
| For certain hours, such as `30 2 * * *` | Runs once, as much later as the clock jumped: 03:30 | Runs once, the first time |
| Hour field starts with `*`, such as `*/30 * * * *` | Nothing for the skipped times | Runs in both |

Names and rules come from the system's time zone data, or from a copy in the binary where there is none.

### Pausing one

`stewpot schedules pause NAME`, or **Pause** in the web app, stops a schedule from running at its times until you resume it.

- A run that is going on goes on. One that waits for it to end is left out.
- `stewpot schedules run` and **Run now** still work: you asked for that run.
- It stays paused after a restart, after a change to it, and in a restored backup. Pausing twice changes nothing.
- Times that pass meanwhile are missed times, treated on resuming like those without the service, by the schedule's `--missed`:

| `--missed` | When you resume it |
|---|---|
| `once` (default) | Runs once at once, if any time passed |
| `all` | Runs at once for each time that passed, at most 10 |
| `skip` | Waits for its next time |

To resume without a run, first `stewpot schedules change NAME --missed skip`. Any change to a schedule also forgets the times
that passed before it. A one-time schedule whose time passed runs on resuming, or with `skip` never.

`schedules = false` under `[flags]` in your settings turns all of them off. None runs, and none can be made or changed. Times that pass
meanwhile are skipped and not made up for. You can still list, pause and delete them.

It needs what changing a schedule needs: the scopes `manage_schedules` and `send_turns`, a token that is not limited to some
sessions, and to resume one in auto or dangerous mode also `change_mode`. In the protocol these are `schedule/pause` and
`schedule/resume`; `paused_at` says since when, and `next_fire` is missing meanwhile.

## Rules of schedules

A schedule keeps the mode, tools and rules it was made with, and every run starts with those:

| Setting | In the protocol | What it does |
| --- | --- | --- |
| `--mode` | `mode` | `change_mode` is needed for auto and dangerous |
| `--tools core.read,core.edit` | `tools` | Runs have no other tools |
| `--allow RULE` | `allow` | Runs do this without asking. It answers approvals in advance, so it needs `answer_approvals` |
| `--deny RULE` | `deny` | Runs never do this |
| `--after-untrusted` | `after_untrusted` | How strict runs are after [untrusted content](untrusted-content.md): `review` or `ask`. `off` and `review` need `change_mode`. A change can only make it stricter |
| | `review_all` | In auto mode, the reviewer sees every call |

A rule is `tool:NAME`, `command:PROGRAM ARG…`, `read:PATH`, `write:PATH`, `path:PATH` or `host:NAME`. Whoever changes or resumes a
schedule needs the scopes for what it holds. What you and the administrator deny is read again for each run and wins. A schedule
that goes on in a session that exists already uses that session's rules; it is refused if it has limits which that session lacks.

An agent proposes a schedule with `core.schedule`. No mode, rule, hook, reviewer or lead agent can approve it, only you or a
client with `answer_approvals`, each time. The question shows the times, the instructions, the mode and what the runs may do
without asking. The schedule gets the tools, rules and model of the session, in manual mode unless the agent asks for another one
that is no looser. The session's budgets are not carried over. Subagents cannot propose one. When the session had read
[untrusted content](untrusted-content.md), the question says so, and every run counts as having read it too.
