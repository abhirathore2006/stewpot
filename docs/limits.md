# Resource limits

Limits end work that uses too much: one command, a whole session, or too many subagents. You set them in `~/.stewpot/config.toml`.

## Limits for a session

> **Caution: cost.** A session has no limit on tokens or money unless you set one.

```toml
[budgets]
max_cost_usd = 5.0
max_tokens = 2000000
```

| Key in `[budgets]` | Unit | What it limits | Default |
| --- | --- | --- | --- |
| `max_cost_usd` | US dollars | The estimated cost of the session | No limit |
| `max_tokens` | Tokens | Input and output of the session together | No limit |
| `max_turns` | Turns | The number of your requests that the session works on | No limit |
| `max_steps_per_turn` | Model calls | The steps for one request | 200 |
| `max_wall_secs` | Seconds | The time for one request, without the time that Stewpot waits for a person | No limit |
| `max_age_secs` | Seconds | The time after the start of the session at which its work ends | No limit |
| `max_idle_secs` | Seconds | The time without work after which the session is closed. You can resume it. Not for subagents and named agents | No limit |

> **Caution:** `max_cost_usd` works only for models whose price Stewpot knows. `stewpot usage` and `/usage` say when a cost is not known. Use `max_tokens` for
> other models.

Stewpot checks the limits before each call of the model. The last call can therefore go over a limit.

For one session, use `stewpot run --max-cost 5 --max-tokens 2000000`. In the terminal interface, `/limits` shows the limits, and this changes them for the open
session:

```text
/limits cost=5 tokens=200000
/limits cost=none
```

A session that you start in the web app takes a limit in **Stop at $**. Runs of a [schedule](schedules.md) take `--max-cost` and `--max-tokens`.

The names in `/limits` are `cost`, `tokens`, `turns`, `steps` and `seconds`. `/limits` shows `no limit` for steps that you did not set; 200 counts then. Named agents also have [daily limits](agents.md).

## Limits for one command

```toml
[limits]
memory = "6 GB"
cpu = "90m"
processes = 300
time = "30m"
```

| Key in `[limits]` | What it limits | Allowed values | Default |
| --- | --- | --- | --- |
| `memory` | Memory of the command and all it starts | A size in `MB` or `GB`, or `"off"` | Three quarters of the memory of the computer or container. Below about 10.7 GB, all of it up to 8 GB |
| `cpu` | Processor time over all cores | A time such as `"90m"` or `"4h"`, or `"off"` | Two hours for each core |
| `processes` | Processes at the same time | A number, or `"off"` | 1024, or 16 for each core if that is more, but at most half of what the system lets your user have |
| `time` | The longest time that a call may ask for. A command that asks for none gets 2 minutes. Commands in the background have up to 4 hours | A time up to one day | 10 minutes |
| `subagents` | [Subagents](subagents.md) that a session may start | A number, or `"off"` | 16 |
| `subagent_depth` | How deep subagents may start others | 1 to 8 | 3 |

When a command goes over a limit, Stewpot ends it with all it started. You and the agent are told which limit it was:

```text
Stopped by Stewpot: the command and what it started used more than 6.0 GB of memory, the most one command may use here.
```

## Limits for scratchpads

Each session has a scratchpad, a folder for its notes and temporary files. See [scratchpads](sessions.md#scratchpads).

## Who can change a limit

The settings of the administrator, in `/etc/stewpot/config.toml`, can hold for everybody. A project can lower a limit and never raise it.

## An agent that repeats itself

Stewpot compares the calls of a turn. When the same calls give the same results again and again, or fail with the same error, Stewpot first tells the agent, and then ends the turn with
`Stopped, because this went in circles`. Your next message continues the session. No setting changes this.

## What the limits do not do

- Stewpot looks at the processes two to ten times a second, because neither macOS nor Linux can limit a group of processes everywhere without root. A command that
  takes gigabytes within a tenth of a second gets further than its limit.
- A local MCP server can run for days, so the limit on processor time counts for each request to it: from the start of the oldest one that it works on, or else of the last one. Hooks, language servers and external agents that keep running have limits on memory and processes only.
- On Windows only time and output are limited.
