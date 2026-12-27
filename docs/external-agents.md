# External agents

Stewpot can give work to other coding agents on your computer: Codex, Gemini CLI, Goose, OpenCode, Claude Agent, or any
program that speaks the [Agent Client Protocol](https://agentclientprotocol.com) (ACP) version 1. Such an agent works in a
session like any other: as a subagent, as a member of a team, or by itself. Stewpot starts it, passes messages on, asks you
when it wants something, keeps its limits, and shows what it did. Agents on other computers work too, see
[remote agents](#remote-agents).

None is on until you say so in `~/.stewpot/config.toml`:

```toml
[external_agents.codex-acp]            # a known one needs nothing more

[external_agents.gemini]
key_file = "~/.keys/gemini"       # first line is the key; only you may be able to read the file

[external_agents.mine]             # any other program that speaks ACP
command = "my-agent"
args = ["--acp"]
description = "Good at SQL"       # the model that hands out work reads this
sandbox = { network = ["api.example.com"], write = ["~/.my-agent"] }
```

```sh
stewpot external-agents                                                        # which there are, and what holds each
stewpot run --agent codex-acp "fix the failing test"                  # by itself
stewpot agents create coder --model external/codex-acp                      # as a member of a team
```

An agent that hands out work finds it among its subagents, by the name in the config. In the web app, choose it under "Who
does it" when you start a session, or as the model of a new agent.

**Settings** in the web app [turns one on or off](settings.md#in-the-web-app); how it is started is only changed in the file.

Only you and the administrator can add one. A project can turn one off, and nothing else; plugins and models cannot do either.
The administrator's file (`/etc/stewpot/config.toml`) wins: an entry there cannot be changed by yours, and

```toml
[external_agents."*"]
enabled = false
```

there allows no others. With `locked = ["external_agents"]` under [`[admin]`](settings.md) only those in that file count. Where
the administrator locks the model, external agents are no subagents either.

[Network control](network.md) holds for them too:

- `[network]` closes hosts for every external agent, also those in the table below and those you name. If the administrator set
  such a list, an agent on this computer runs only in the sandbox: `off = true` does not count, and without a sandbox it does
  not start. OpenCode then cannot run on macOS, as the sandbox closes its own service to it.
- In `[approved]`, an agent is the model `external/NAME` of the provider `external`. If the administrator approved models or
  providers and did not name it, it is closed.

## What holds it

Two different things, and it matters which:

- **What it asks for goes through your rules.** When it asks for permission, or has Stewpot read or write a file or run a
  command, that is checked like a tool call: deny rules, mode, hooks, the reviewer of auto mode, and your approval. Stewpot
  only ever allows a thing once. If an agent offers no answer but "always", the answer is no.
- **What it does by itself is not seen before it happens.** An external agent is a program with tools of its own, and decides by
  itself when to ask. For that there is the sandbox: it changes files in the project and in the folders below, reads the
  system's files, [what building needs](#what-its-commands-can-read) and what you name, and reaches only the hosts below. Your
  deny rules for files and hosts hold there too.

So it also works in [its own copy](copies.md) of the project, and you bring back what you want. `own_copy = false` lets it work
in the project itself. In plan mode it can change nothing.

The session, `stewpot external-agents` and the web app say which of the two applies. Without a sandbox, such as on Windows, an external
agent does not start. If you trust one with everything you can do, say `sandbox = { off = true }` for that one.

[Masking](masking.md) holds for both directions: what is to be hidden from a model is hidden from an external agent, also in the
files and output it gets through Stewpot, and what it says is stored and shown without it. An agent that writes back a file with
a hidden value keeps the value, or is refused.

[Guardrails](guardrails.md) look at your request before it gets that, at each call it asks permission for (one for
`core.shell`, `core.edit` or `core.read` counts for requests of that sort too), and at what it says. Nothing of an answer is
shown before a guardrail that can change it has looked. **What it does by itself cannot be looked at**: neither masked, nor
stopped by a guardrail. It reads files as they are, and sends what it likes to the hosts it may reach.

What it reports it did is shown as "did by itself", with the command or the files. That is its own word; Stewpot did not check
it. Some agents report a call as soon as their model begins to write it. Such a call is shown when the agent says what it is, or
when it ends. Its changes to files are found by comparing the project before and after, so [going back](rewind.md) covers them.

Everything it says counts as [untrusted content](untrusted-content.md). It gets none of Stewpot's keys, and of your environment only
`PATH`, `HOME`, the locale and the like, and what `env` says. The project's folder and your words are all it is told.

### What its commands can read

Commands of Stewpot's own `core.shell` can read every file that no rule closes. Those of an external agent get less, all of it
only for reading:

- the system's files, the folders on your `PATH`, and the folder its own program is installed in;
- for Rust, `~/.rustup/toolchains`, `~/.rustup/settings.toml`, `~/.cargo/registry` and `~/.cargo/git`. The rest of `~/.cargo`
  stays closed, as sign-ins to package registries are there. The agent has a home of its own, so `RUSTUP_HOME` and `CARGO_HOME`
  tell its commands where these are. `cargo` can use the packages that you have already. To let it load others, name
  `index.crates.io` and `static.crates.io` in `sandbox.network`; it then keeps them in its own home;
- in its own copy, the Git objects of the project's repository, which the copy's repository borrows. So `git status`, `git diff`
  and `git commit` work there. Nothing in the project's own `.git` can be changed. If that repository borrows objects from
  another one, or is a submodule, name the folder with the objects in `sandbox.read`.

Tools of other languages that are not in the system's folders have to be named in `sandbox.read`. Look first whether their
folder has a sign-in in it.

## Signing in

An external agent signs in by itself. Stewpot never reads, copies or passes on its sign-in, and never starts one: do that
yourself first, as its maker describes. The rules of its maker apply to how you use it, also for a command of your own.

**Its program is the one you installed.** A command without a path is looked up on your `PATH`, or the one in `env`, without the
folders of the project, its copies and the scratchpad, and without folders that are not written out in full. A path must be
written out. For a known agent it must not lead into those folders either, because whatever starts there gets what is open for
that agent, such as `~/.codex`.

A key can come from `key_file`, with `key_env` as the name of the variable that gives it to the program. It is hidden in logs.
Others must not be able to read the file (`chmod 600`).

## The known agents

These were read in their published source on 27 December 2026. **None of these entries has been run with Stewpot yet**: the tests
use a made-up agent. Claude Code has been run once, on 27 December 2026 on macOS, through an entry of its own
(`[external_agents.<name>]` with a `command`) and a key for another endpoint: it answered, reported its cost, and changed code in
its own copy, all in the sandbox. The entry `claude-acp` itself, and signing in with a Claude plan, have not been run.

| Name | Program | Reaches | Changes besides the project | Needs |
| --- | --- | --- | --- | --- |
| `codex-acp` | `codex-acp`, from `@agentclientprotocol/codex-acp` | `api.openai.com`, `chatgpt.com`, `auth.openai.com` | `~/.codex`, without its settings | `codex login` |
| `gemini` | `gemini --acp` | `generativelanguage.googleapis.com` | Nothing; it has a home of its own | A Gemini API key in `key_file` |
| `goose` | `goose acp` | What you name | `~/.local/share/goose`, `~/.local/state/goose` | The host of its provider in `sandbox.network`, and its key in its own files, as the system's keychain is closed to it |
| `opencode` | `opencode acp` | What you name | `~/.local/share/opencode`, `~/.local/state/opencode` | The host of its provider. On macOS all of the network (`network = ["*"]`), as it speaks to a service of its own there |
| `claude-acp` | `claude-agent-acp --hide-claude-auth`, from `@agentclientprotocol/claude-agent-acp` | `api.anthropic.com` | Nothing; it has a home of its own | An Anthropic API key in `key_file` |

What each asks for, and what its maker says about being started by other programs:

- **Codex** cannot start its own sandbox inside another one. Stewpot starts it in the mode it has for that, in which it asks
  before commands and changes. If it leaves that mode, also between two turns, it is ended. It never uses Stewpot's file or terminal methods. Its
  settings, rules, hooks, skills and `AGENTS.md` can be read but not changed, because they count the next time you start Codex
  without Stewpot. OpenAI recommends an API key for programs:
  [Codex authentication](https://developers.openai.com/codex/auth).
- **Gemini CLI** reads and writes files of the project through Stewpot, and asks before other tools. Google calls it a
  violation to use its sign-in through other software, so this entry works with an API key only, and `~/.gemini` stays closed:
  [terms of service](https://github.com/google-gemini/gemini-cli/blob/main/docs/resources/tos-privacy.md).
- **Goose** is started so that it asks before every tool. It is made to be started by other programs:
  [Goose in Zed](https://goose-docs.ai/docs/guides/zed).
- **OpenCode** asks as its own settings say. It is made to be started by other programs:
  [OpenCode ACP](https://opencode.ai/docs/acp/).
- **Claude Agent** starts in its mode `auto`, in which it decides by itself and asks nobody. Stewpot puts it into the mode
  `default`, in which it asks before changes and commands. It may go from there into `plan`, in which it changes nothing. If it
  goes into any other mode, it is ended. Also in `default` it does not ask for what its settings allow, which includes
  `.claude/settings.json` in the project, nor for commands that it takes for harmless, such as `ls`. An entry with a name of your
  own is not put into a mode, so there it asks nobody unless its settings say so. It never uses Stewpot's file or terminal
  methods, so for it the sandbox matters most. To have it start the Claude Code that you installed and not the one that came with
  the adapter, name that: `env = { CLAUDE_CODE_EXECUTABLE = "~/.local/bin/claude" }`. It must not be in the project or in
  `~/.claude`. Its temporary files go into its own home (`CLAUDE_CODE_TMPDIR`); an entry of your own has to set that variable, as
  Claude Code wants a folder in `/tmp` otherwise and does not start in the sandbox. It works with an API key only. Its entry always hides the other sign-ins,
  refuses variables that carry one, and cannot run without the sandbox, which keeps `~/.claude` and the keychain closed:
  [legal and compliance](https://code.claude.com/docs/en/legal-and-compliance).

On Linux a file that does not exist yet cannot be closed. If Codex makes one of its settings files there, Stewpot tells you to
look at it.

## Remote agents

An agent on another computer that speaks [Agent2Agent](https://a2a-protocol.org) (A2A) 1.0 is named by its address, and is
then used like the others:

```toml
[external_agents.far]
url = "https://agents.example.com"     # its card is read from /.well-known/agent-card.json there
key_file = "~/.keys/far"               # if it wants a key; sent as "Authorization: Bearer ..."
description = "Knows our orders"
```

No sandbox holds it, and it can do nothing on your computer. What matters is what you tell it:

- **Every message to it goes through your rules** as the tool `external.send`, and is shown to you before it is sent. To allow
  it always, add `{ id = "far", match = "host", host = "agents.example.com" }` to `allow`. A deny rule for the host stops it.
- If the session has read [untrusted content](untrusted-content.md), or another agent wrote the words, you are asked in spite of such
  a rule, because something else may be behind them. The agent's own earlier answers do not count for what you type yourself.
- It gets the words, its key, how deep agents are nested, and the trace if telemetry is on. Not your name, the project, its
  folder or the session's ID. So say in the task what it has to know; it cannot read your files.
- Its questions are shown to you as coming from it. Never give a password there. If it wants you to sign in somewhere, you are
  told, and do that yourself.
- Files it returns are named, not loaded.
- Masking for the place `outside` and guardrails for `@outside` hold for each message. What they hide is not sent.

The key and the task go only to the server you named. Its card cannot send them to another; if messages belong elsewhere,
name that address as `endpoint`. Redirects are not followed. Addresses inside your network, and `http://`, need
`allow_internal = true`.

What a card says is the word of its maker, and is shown as that. If the maker gave you a public key (a JSON Web Key, or a set
of them), name the file as `card_keys`. Then nothing is sent unless the card has a signature made with it. A key that the
card only points to is not fetched, as it proves nothing.

If the connection breaks, Stewpot looks after the task and goes on where it was. When you stop the turn, it is told to cancel.
It may go on all the same, also when Stewpot itself ends: that is up to the other side.

Only JSON-RPC of A2A 1.0 is spoken: no version 0.3, gRPC, REST, push updates or extended cards. An agent that insists on an
extension is refused. **No published agent has been tried**: the tests use a made-up one, and Stewpot's own A2A side. On
27 December 2026 one Stewpot gave work to another this way with a real model, by itself and as a subagent.

## Settings

| Setting | Meaning |
| --- | --- |
| `enabled` | `false` turns it off |
| `description` | What it is good for |
| `command`, `args` | The program, by name or whole path. For a known agent, `command` only says where it is |
| `env` | Variables for it |
| `key_file`, `key_env` | A file with a key, and the variable to give it in |
| `sandbox` | `network`, `read`, `write` and `off`, as for [MCP servers](mcp.md#what-a-server-on-this-computer-may-use) |
| `own_copy` | `false` lets it work in the project itself |
| `mode` | The mode it has to work in, by its own name for that, such as one in which it asks before it acts. It is ended when it leaves it |
| `url` | A remote agent, instead of `command`. Of the settings above only `enabled`, `description` and `key_file` go with it |
| `endpoint` | Where its messages go, if not where its card says |
| `key_header` | The header for the key, if not `Authorization` |
| `allow_internal` | `true` allows an address on this computer or in your network |
| `card_keys` | A file with public keys, one of which must have signed its card |

## Limits and costs

Limits on steps, time, tokens and cost hold as for any session. Each call it reports counts as a step. Tokens and cost count if
the agent reports them; if it does not, they are shown as not known, and Stewpot says so when you have set a limit on them. An
agent with a daily limit in dollars stops after the first turn whose cost is not known.

A turn ends when the agent says nothing for 30 minutes without waiting for you, sends more than 2 MB of text or 1000 calls, or
does not stop within ten seconds when told to. Then it is ended with everything it started. After ten minutes without work it
is ended too, and told the conversation when it is needed again.

For a remote agent there are also limits on the size of a card (1 MB) and an answer (12 MB), and at most ten questions in a turn.

Agents that start each other may nest at most three deep, counted through `STEWPOT_DEPTH` across programs too. Remote agents get
the count in the header `stewpot-depth`, which only another Stewpot understands.

## What does not work

- An external agent has none of Stewpot's tools: no memory, artifacts, skills or MCP servers. It cannot write to other agents
  by itself; whoever writes to it and waits gets its answer. A task from the shared list is claimed for it, and its last words
  in that turn are the result.
- Its session cannot be forked, run again or measured, and its model cannot be changed: that would make it act once more. Going
  back restores files only.
- [Pictures](attachments.md) go to agents that say that they take them, and the text of PDFs to all. Its own questions (ACP elicitation) are
  not passed on.
- ACP version 2 is a preview and is not used.
