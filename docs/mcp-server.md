# Stewpot as MCP server

As an MCP server, Stewpot takes work from other programs, such as Claude Code, Codex, Gemini CLI, Goose or OpenCode.

They use Stewpot as a tool, over the [Model Context Protocol](https://modelcontextprotocol.io) (MCP): they start sessions in your project, follow them, write to them and read them.

**Applies to:** programs that support MCP servers as a command, or over HTTP. The settings below follow the programs' own documentation of 27 December 2026. Stewpot was tried with a small test program, not yet with these five.

> **Note:** Permission stays with you. A program sees that a session waits for you, and for what. It has no way to answer.

## Set it up

1. In the project folder, add Stewpot to your program.

   | Program | Command or file |
   | --- | --- |
   | [Claude Code](https://code.claude.com/docs/en/mcp) | `claude mcp add --transport stdio stewpot -- stewpot mcp serve --folder "$PWD"` |
   | [Gemini CLI](https://github.com/google-gemini/gemini-cli/blob/main/docs/tools/mcp-server.md) | `gemini mcp add stewpot stewpot mcp serve -- --folder "$PWD"` |
   | [Codex](https://learn.chatgpt.com/docs/extend/mcp) | The lines below in `.codex/config.toml` of the project |
   | [OpenCode](https://opencode.ai/docs/mcp-servers/) | The lines below in `opencode.json` |
   | [Goose](https://goose-docs.ai/docs/getting-started/using-extensions) | The lines below in `~/.config/goose/config.yaml` |

2. Start the program and tell it to give Stewpot a task. The program starts `stewpot mcp serve` itself, and stops it.
3. When the session needs your permission, the program is told so. See the request in a terminal of your own:

   ```sh
   stewpot approvals
   ```

   ```text
   req_01a2c377b60c73caabb097cc41538543  session 01a2c377-b59e-7672-9fe3-c02898eabc9e wants to use core.shell
       command: date > when.txt
       why:     no allow rule matches this call
       since:   Tue 29 Dec 2026, 20:22 (UTC)
       waits:   until Tue 29 Dec 2026, 21:22 (UTC), 60 minutes more. Then it counts as rejected
   ```

4. Decide on it with `stewpot approvals answer ID`, or in the web app. The work goes on.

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

| Option of `stewpot mcp serve` | What it does |
| --- | --- |
| `--folder` | A project folder in which work may be done. Repeat it for more. Without it, the current folder, but not your home folder |
| `--mode` | `plan`, `manual` or `auto` for new sessions. Without it `manual`, whatever your config says. Never `dangerous` |
| `--model` | The model for new sessions, also `external/NAME` for one of your [external agents](external-agents.md) |
| `--approval-wait` | How long a request waits for you before it is refused, such as `30m`. Without it, an hour |
| `--remote` | Use the Stewpot on another computer that you [signed in to](remote.md) |

These sessions load your config, and that of the project if you trust it. When the program ends the command, the work it gave stops. The sessions stay, and you can go on with them.

## The tools

| Tool | What it does |
| --- | --- |
| `start` | Starts a session with a task, and waits for the answer. `read_only` lets it only look and plan. `own_copy` lets it work in a [copy of the project](copies.md) |
| `message` | Goes on with a session that a program started. Any other session, and an agent with a name, gets a message instead |
| `follow` | Waits until a session is done or needs you |
| `stop` | Stops the work of a session that a program started |
| `read` | Reads what happened in a session, page by page |
| `sessions`, `team`, `tasks` | List the sessions, agents and tasks of a project folder |
| `add_task` | Puts a task on the list that the agents of the folder share |

A call waits up to 45 seconds, or as long as the program says in `wait_seconds`, up to 1800. Then it says how to follow the work.
A program that knows the [Tasks extension](https://modelcontextprotocol.io/extensions/tasks/overview) of MCP gets a task at once instead.

## Over HTTP

With HTTP, work goes on when the program ends.

1. Start the service with the project folder.

   ```sh
   stewpot service --mcp --workspace /path/to/project
   ```

   ```text
   adapters on http://127.0.0.1:7342
   ```

   `--adapter-bind` sets another address. For other computers, use TLS, see [Deploy](deploy.md).

2. Make a token.

   ```sh
   stewpot token issue --scopes read_events,send_turns --ttl 7d
   ```

   > **Warning: exposure of secrets.** The token is shown once. Whoever has it can give work in your name until it ends.

3. Give the program the address and the token.

   ```sh
   claude mcp add --transport http stewpot http://127.0.0.1:7342/mcp --header "Authorization: Bearer $TOKEN"
   ```

   Codex takes the address as `url`, and the name of a variable with the token as `bearer_token_env_var`.

A token without `send_turns` can only look. No token lets a program give permission, loosen a mode or change settings here.
These sessions load only your deny rules and limits, not your allow rules or MCP servers.

## What holds a program

- What it writes is [untrusted content](untrusted-content.md) from the first message. A message to a session of yours is marked as coming from a program.
- [Masking](masking.md) and [guardrails](guardrails.md) hold for what it sends and what it gets.
- It sees only sessions, agents and tasks of the folders you named. For others it hears that there is no such session.
- It can stop, or go on with, only sessions that a program started.
- It can ask for `plan` mode. It cannot choose another mode, the model, rules or settings.
- At most 8 sessions of programs work at a time.
- Agents that call each other end at the fourth level. If a program in between drops the count, only the limit of 8 holds.
- It gets no tool for [memory](memory.md). The agent that it gives work to has it.
- A question of an MCP server in such a session is closed at once over stdio, as nobody is there.

> **Caution:** This holds for what a program does through MCP. A program that runs as you, without a sandbox, can read Stewpot's files and use a terminal in your name.

## Turn it off for everybody

An administrator can refuse all work from programs in `/etc/stewpot/config.toml`:

```toml
locked_flags = ["adapters.mcp"]

[flags]
"adapters.mcp" = false
```

`start` and `message` then fail. A program can still list and read sessions of its folders.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `say which project folder the program may have work done in` | The program started the command in your home folder | Add `--folder /path/to/project` |
| `this server may only work in …` | The task names another folder | Add that folder with one more `--folder` |
| `programs never get sessions in dangerous mode` | `--mode dangerous` | Use `plan`, `manual` or `auto` |
| `8 sessions that programs started are at work already` | The limit is reached | Wait for one, or have the program `stop` one |
| `missing bearer token` (401) | The header with the token is missing | Give the token as in [Over HTTP](#over-http) |
| `the administrator does not allow programs to use Stewpot` | It was turned off | Ask your administrator |
