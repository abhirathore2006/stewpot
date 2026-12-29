# Stewpot as MCP server

As an MCP server, Stewpot takes work from other programs that use tools. These are Claude Code, Codex, Gemini CLI, Goose, OpenCode, or anything else that uses tools over the
[Model Context Protocol](https://modelcontextprotocol.io) (MCP). They start sessions in your project, follow them, write to them
and read them, and see your named agents and their task list. You run your own program as usual, and it uses Stewpot as a tool.

**Permission stays with you.** A program sees that a session waits for you and what it asks for. It has no way to answer: you do,
in a terminal of your own with `stewpot approvals answer`, or in the web app.

## Setting it up

Run one of these in the project folder. The program then starts `stewpot mcp serve` itself when it needs it.

| Program | How |
| --- | --- |
| [Claude Code](https://code.claude.com/docs/en/mcp) | `claude mcp add --transport stdio stewpot -- stewpot mcp serve --folder "$PWD"` |
| [Codex](https://learn.chatgpt.com/docs/extend/mcp) | the lines below in `.codex/config.toml` of the project. `codex mcp add stewpot -- stewpot mcp serve --folder "$PWD"` works too, but holds for all projects |
| [Gemini CLI](https://github.com/google-gemini/gemini-cli/blob/main/docs/tools/mcp-server.md) | `gemini mcp add stewpot stewpot mcp serve -- --folder "$PWD"` |
| [OpenCode](https://opencode.ai/docs/mcp-servers/) | the lines below in `opencode.json` |
| [Goose](https://goose-docs.ai/docs/getting-started/using-extensions) | the lines below in `~/.config/goose/config.yaml` |

<!-- file: another program -->
```toml
# Codex. It gives up on a call after 60 seconds unless told otherwise.
[mcp_servers.stewpot]
command = "stewpot"
args = ["mcp", "serve", "--folder", "/path/to/project"]
tool_timeout_sec = 600
```

```json
{ "mcp": { "stewpot": { "type": "local", "command": ["stewpot", "mcp", "serve", "--folder", "/path/to/project"], "timeout": 600000 } } }
```

```yaml
# Goose
extensions:
  stewpot:
    name: Stewpot
    type: stdio
    cmd: stewpot
    args: [mcp, serve, --folder, /path/to/project]
    enabled: true
    timeout: 600
```

These follow the programs' own documentation of 27 December 2026. None of them has been run with Stewpot yet; a small test
program has, with a real model.

`stewpot mcp serve` takes:

| Option | What it does |
| --- | --- |
| `--folder` | A project folder in which work may be done; repeat it for more. Usually the current folder, but not your home folder or a folder above it |
| `--mode` | `plan`, `manual` or `auto` for new sessions. Usually `manual`, whatever your config says. Never `dangerous` |
| `--model` | The model for new sessions, also `external/NAME` for one of your [external agents](external-agents.md) |
| `--approval-wait` | How long a request waits for you before it counts as refused. Usually an hour |
| `--remote` | Use the Stewpot on another computer that you [signed in to](remote.md) |

Sessions started this way load your config, and that of the project if you trust it. When the program ends the command, the work it
gave stops; the sessions stay, and can be gone on with.

## The tools

| Tool | What it does |
| --- | --- |
| `start` | Starts a session with a task, and waits for the answer. `read_only` lets it only look and plan; `own_copy` lets it work in a [copy of the project](copies.md) |
| `message` | Goes on with a session that a program started. Any other session, and an agent of the team by name, gets a message instead |
| `follow` | Waits until a session is done or needs you |
| `stop` | Stops the work of a session that a program started |
| `read` | Reads what happened in a session, page by page |
| `sessions`, `team`, `tasks` | List the sessions, agents and tasks of a project folder |
| `add_task` | Puts a task on the list that the agents of the folder share |

A call waits up to 45 seconds unless the program asks for another time (`wait_seconds`, up to 1800), and then says how to follow
the work. A program that knows the [Tasks extension](https://modelcontextprotocol.io/extensions/tasks/overview) of MCP gets a task
at once instead, and asks after it by itself. Claude Code documents support for it from version 2.1.304. The ID of a task holds after a restart.

## Over HTTP

The service can be the server too, for programs on this computer or, with TLS, on others:

```sh
stewpot service --mcp --workspace /path/to/project                    # http://127.0.0.1:7342/mcp
stewpot token issue --scopes read_events,send_turns --ttl 7d          # prints a token once

claude mcp add --transport http stewpot http://127.0.0.1:7342/mcp --header "Authorization: Bearer $TOKEN"
```

Codex takes the address as `url` and the name of a variable that holds the token as `bearer_token_env_var`. A token without
`send_turns` can only look. Whatever scopes a token has, through this door it never gives permission, loosens a mode or changes
settings. Work goes on when the program goes away, requests show up in the web app, and [notifications](notifications.md) reach you. Sessions
load only your deny rules and limits, not your allow rules or MCP servers.

## What holds a program

- It is not you. What it writes counts as untrusted content from the first message, so risky calls are
  [checked more strictly](untrusted-content.md), and a message to one of your own sessions or agents is marked as coming from a program.
- What it sends goes through [masking](masking.md) and [guardrails](guardrails.md) like any request, and it gets back what any
  client sees.
- It sees only sessions, agents and tasks of the folders you named, and only yours. That another session exists is not said.
- It can stop, or go on with, only sessions that a program started. Yours and those of your agents are left alone.
- It cannot choose the mode, except `plan`, nor the model, rules, tools or settings.
- At most 8 sessions that programs started are at work at a time.
- Agents that call each other come to an end: Stewpot passes on how deep a call is, in `STEWPOT_DEPTH` to programs it starts and as
  the header `Stewpot-Depth` to servers, and refuses the fourth level. If a program in between drops it, the limit of 8 sessions
  still holds.
- It gets no tool for [memory](external-agents.md#stewpots-tools). Every call here is one of a client, and memory is written only
  by a call in a session, which knows what was read before. The agent that it gives work to has memory, and can be told to use it.
- Questions that MCP servers of such a session ask find nobody over stdio, and are closed at once.

Not guarded against: a program that runs as you, without a sandbox, can do anything you can. This includes reading Stewpot's files
or using a terminal in your name. What is said here holds for what it does through MCP.

An administrator can turn all this off in `/etc/stewpot/config.toml`:

```toml
locked_flags = ["adapters.mcp"]

[flags]
"adapters.mcp" = false
```
