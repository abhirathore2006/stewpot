# External agents

External agents are other coding agents that Stewpot can give work to, such as Codex, Gemini CLI, Goose, OpenCode or Claude Agent.

Such an agent works in a session of its own, as a [subagent](subagents.md), or as a member of a [team](agents.md). Any program that speaks the [Agent Client Protocol](https://agentclientprotocol.com) (ACP) version 1 can be one, and so can an [agent on another computer](#remote-agents).

**Applies to:** macOS and Linux with a [sandbox](sandbox.md). Without one, such as on Windows, an external agent does not start unless you let it do all that you can (`sandbox = { off = true }`).

> **Warning: loss of protection.** An external agent has tools of its own and decides itself when to ask. Your rules see only what it asks for. What it does by itself is held by the sandbox alone. See [What holds it](#what-holds-it).

## Use one

1. Install its program, and sign in as its maker describes. Stewpot never reads, copies or starts that sign-in.
2. Turn it on in `~/.stewpot/config.toml`. The [known agents](#the-known-agents) need only their name, and some a key.

   ```toml
   [external_agents.codex-acp]

   [external_agents.gemini]
   key_file = "~/.keys/gemini"    # the first line is the key

   [external_agents.mine]         # any other program that speaks ACP
   command = "my-agent"
   args = ["--acp"]
   description = "Good at SQL"    # the agent that hands out work reads this
   sandbox = { network = ["api.example.com"], write = ["~/.my-agent"] }
   ```

   A key file must be readable by you only (`chmod 600`).

3. Look whether it is ready.

   ```sh
   stewpot external-agents
   ```

   ```text
   mine  Good at SQL
     ready
     give it work: stewpot run --agent mine "..."
     what it asks for goes through your rules; what it does by itself is held by the sandbox only
     works in its own copy of the project
   ```

4. Give it work.

   ```sh
   stewpot run --agent mine "fix the failing test"
   ```

   You are asked for what it asks for:

   ```text
   ? external.permission
     agent: mine
     input: {"command":"make test"}
   ```

5. It works in [its own copy](copies.md) of the project. At the end you see the commands to look at its changes and to bring them back:

   ```text
   This session works in its own copy of the project. See its changes with: stewpot copies diff copy_01a2…
   Bring them back with: stewpot copies apply copy_01a2…
   ```

In the web app, choose it under **Who does it** when you start a session. For a team: `stewpot agents create coder --model external/mine`. An agent that hands out work finds it among its subagents by its name.

## What holds it

| It | What happens |
| --- | --- |
| Asks for permission, or has Stewpot read or write a file or run a command | Goes the way of every tool call: deny rules, mode, hooks, the reviewer of auto mode, your approval. Stewpot allows a thing once only |
| Does something by itself | The sandbox lets it change the project and its own folders, and reach only the hosts it was given. Your deny rules for files and hosts hold. Shown afterwards as "did by itself", in its own words, which Stewpot did not check |
| Works in plan mode | It can change nothing |
| Says something | It is [untrusted content](untrusted-content.md). [Masking](masking.md) and [guardrails](guardrails.md) look at it before it is shown |

- What it does by itself is neither masked nor seen by guardrails. It reads files as they are, and can send what it reads to the hosts it may reach.
- It gets none of Stewpot's keys. Of your environment it gets `PATH`, the locale and the like, and what `env` says. Its home folder is one of its own.
- Its changes to files are found by comparing the project before and after, so [Rewind](rewind.md) covers them.

### What it can read

The files of the system, the folders on your `PATH`, the folder of its program, and what you name in `sandbox.read`. In addition, only for reading:

- for Rust: `~/.rustup/toolchains`, `~/.rustup/settings.toml`, `~/.cargo/registry` and `~/.cargo/git`. The rest of `~/.cargo` is closed, as sign-ins are there. To load more packages, name `index.crates.io` and `static.crates.io` in `sandbox.network`;
- for Python: the `lib` folder beside a `bin` folder on your `PATH` that has a `python3`;
- for Git in its own copy: the objects of the project's repository. If that one is a submodule or borrows objects from another, name that folder.

> **Caution:** Before you name another folder in `sandbox.read`, look whether a sign-in is kept in it.

### Who can turn one on

You and the administrator. A project can only turn one off or take tools away. One that a [plugin](write-plugins.md#external-agents-of-a-plugin) brings stays off until you turn it on. An administrator can allow no others than those in the administrator's file:

```toml
[external_agents."*"]
enabled = false
```

The administrator's lists of [hosts](network.md) and of [approved](approved.md) models hold for external agents too. With a list of hosts, `off = true` does not count.

## Stewpot's tools

An external agent on your computer also gets some of Stewpot's tools, so that agents of several makers can work together. On Windows it gets none.

| Tool | For | Name in rules |
| --- | --- | --- |
| `memory_read`, `memory_write` | [Memory](memory.md) | `core.memory_read`, `core.memory_write` |
| `agent`, `team` | Start your subagents by name | `core.agent`, `core.team` |
| `copy` | Look at what a subagent changed, and bring it back | `core.copy` |
| `message` | Write to another agent | `core.message` |
| `shared_tasks` | The task list, for an agent with a name | `core.shared_tasks` |
| `ask_user` | Ask you something, at most ten times in a turn | `external.ask` |
| `wait` | Wait for a call that took longer than 45 seconds | |

To give it fewer:

```toml
[external_agents.mine]
tools = ["memory_read", "message"]     # [] for none
```

- Each call is checked like any other call. The agent cannot approve requests, change rules or settings, or read other sessions.
- Its subagents work in their own copies and never have more rights than its session. You are asked about their requests, not the external agent.
- What it saves to memory says who saved it, and is not put into the prompt of a session. Others find it only by searching. It changes and deletes only entries of its own.
- It does not see your memory for all projects. `user_memory = true` lets it read that one.
- Any program that runs in its sandbox counts as the agent, and could use these tools with the same rights.

## The known agents

| Name | Program | Reaches | Changes besides the project | Tried |
| --- | --- | --- | --- | --- |
| `codex-acp` | `codex-acp`, from `@agentclientprotocol/codex-acp` | `api.openai.com`, `chatgpt.com`, `auth.openai.com` | `~/.codex`, without its settings | No |
| `gemini` | `gemini --acp` | `generativelanguage.googleapis.com` | Nothing | No |
| `goose` | `goose acp` | What you name | `~/.local/share/goose`, `~/.local/state/goose` | 1.64.0, on macOS |
| `opencode` | `opencode acp` | What you name | `~/.local/share/opencode`, `~/.local/state/opencode` | 1.19.6, on macOS |
| `claude-acp` | `claude-agent-acp`, from `@agentclientprotocol/claude-agent-acp` | `api.anthropic.com` | Nothing | No |

Those not tried were set up from their published source.

- **Codex:** sign in with `codex login`. Stewpot starts it in the mode in which it asks before commands and changes, and ends it when it leaves that mode. OpenAI recommends an [API key](https://developers.openai.com/codex/auth) for use by programs.
- **Gemini CLI:** works with an API key in `key_file` only. Google [does not allow](https://github.com/google-gemini/gemini-cli/blob/main/docs/resources/tos-privacy.md) its sign-in to be used through other software.
- **Goose:** name the host of its model provider in `sandbox.network`. Keep its key in its own settings, as the keychain is closed to it. It asks before every tool.
- **OpenCode:** start it once by itself first, as it writes a file into its settings folder, which the sandbox closes. Name the host of its provider. On macOS it needs `network = ["*"]`, as it speaks to a service of its own; under an administrator's list of hosts it cannot run there. It asks as its own settings say.
- **Claude Agent:** works with an Anthropic API key in `key_file` only; other sign-ins are refused ([terms](https://code.claude.com/docs/en/legal-and-compliance)). It cannot run without the sandbox. Stewpot puts it into its mode `default`, and ends it when it goes into another than `plan`. Also in `default` it does not ask for what `.claude/settings.json` in the project allows, nor for commands it takes for harmless. To use a Claude Code that you installed, name it in `env = { CLAUDE_CODE_EXECUTABLE = "…" }`.

> **Note:** On Linux a file that does not exist yet cannot be closed. If Codex makes one of its settings files, Stewpot tells you to look at it.

## Remote agents

An agent on another computer that speaks [Agent2Agent](https://a2a-protocol.org) (A2A) 1.0 is named by its address:

```toml
[external_agents.far]
url = "https://agents.example.com"     # its card is at /.well-known/agent-card.json there
key_file = "~/.keys/far"               # if it wants a key
description = "Knows our orders"
```

It can do nothing on your computer, and no sandbox holds it. What matters is what you tell it:

- Each message to it is shown to you before it is sent, as the call `external.send`. If you refuse, not even its card is read. To allow it always:

  ```toml
  [[allow]]
  id = "far"
  match = "host"
  host = "agents.example.com"
  ```

- You are asked all the same when the session read untrusted content, or when another agent wrote the words.
- It gets the words, its key, how deep agents are nested, and a trace ID with telemetry on. It does not get your name, the project or its files, so say in the task what it has to know.
- The key and the task go only to the address you named. Redirects are not followed. If its card names another address, set that as `endpoint`.
- Addresses inside your network and `http://` need `allow_internal = true`.
- With `card_keys`, nothing is sent unless its card is signed with one of your keys.
- It is told to stop when you stop the turn, and may go on all the same.

> **Warning: exposure of secrets.** Its questions are shown to you as coming from it. Never answer with a password or key.

No published agent has been tried, only one of the tests and another Stewpot. A2A 0.3, gRPC, REST, push updates and extended cards are not spoken.

## Settings

Under `[external_agents.NAME]`. How an agent is started is changed only in the file; **Settings** in the web app turns it on and off.

| Setting | Meaning |
| --- | --- |
| `enabled` | `false` turns it off |
| `description` | What it is good for |
| `command`, `args` | The program, by name or whole path. It is never taken from the project's folder |
| `env` | Variables for it |
| `key_file`, `key_env` | A file with a key, and the variable that gives it to the program |
| `sandbox` | `network`, `read`, `write` and `off`, as for [MCP servers](mcp.md#what-a-server-may-use) |
| `tools` | Which of [Stewpot's tools](#stewpots-tools) it gets |
| `user_memory` | `true` lets it read your memory for all projects |
| `own_copy` | `false` lets it work in the project itself |
| `mode` | The mode it has to work in, by its own name. It is ended when it leaves it |
| `url` | A remote agent, instead of `command` |
| `endpoint` | Where messages go, if not where its card says |
| `key_header` | The header for the key, if not `Authorization` |
| `allow_internal` | `true` allows an address in your network |
| `card_keys` | A file with public keys for its card |

## Limits

| | |
| --- | --- |
| Turn without a word from it, while it does not wait for you | 30 minutes |
| Text in a turn | 2 MiB |
| Calls in a turn, Stewpot's tools among them | 1000 |
| Time to stop when told to | 10 seconds, then it is ended |
| Without work | Ended after 10 minutes, and started again when needed |
| Agents that start each other | 3 deep |
| Card and answer of a remote agent | 1 MiB and 12 MiB |

[Limits](limits.md) on steps, time, tokens and cost hold as for any session. Tokens and cost count only if the agent reports them. An agent with a daily limit in dollars stops after the first turn whose cost is not known.

- Its session cannot be forked or replayed, and its model cannot be changed. [Rewind](rewind.md) restores files only.
- It has none of Stewpot's artifacts, skills and MCP servers.
- No real agent was seen to use Stewpot's tools yet. Some look for tools only on demand, so name them in the task.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `no external agent NAME is set up; there is: …` | It is off, or its settings are not valid | Add it to `config.toml`, and read what `stewpot external-agents` says |
| `cannot start: the program NAME was not found on the PATH; folders of the project do not count` | It is not installed, or only in the project | Install it, or give the whole path in `command` |
| `there is no sandbox here to hold what NAME does by itself` | This computer has no sandbox | Set one up, see [Sandbox](sandbox.md) |
| `NAME failed: it ended; the last it wrote: …` | Its program stopped. Often the sandbox refused something | Read the last lines. Give it the folder or host that it needs |
| `Nothing was sent to NAME: …` | You or a rule refused the message | Nothing left your computer |
