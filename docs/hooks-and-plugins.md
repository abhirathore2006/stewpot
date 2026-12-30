# Hooks and plugins

Stewpot follows formats that other agents use, so that what you wrote for them works here too:

| Format | Specification | Support |
| --- | --- | --- |
| Hooks of Claude Code | [Hooks reference](https://code.claude.com/docs/en/hooks.md) | 13 events, command hooks. See below. |
| Hooks of Codex | [Hooks](https://learn.chatgpt.com/docs/hooks) and its [schemas](https://github.com/openai/codex/tree/main/codex-rs/hooks/schema/generated) | The same events. Tool names and inputs are Claude Code's. |
| Hooks of Cursor | [Hooks](https://cursor.com/docs/agent/hooks) | 14 of its 21 events, command hooks. See [below](#hooks-of-cursor). |
| Agent Plugins | [Specification](https://agent-plugins.org/specification) | Versions 1.0.0 and 1.1.0: skills, MCP servers and hooks. See [below](#plugins). |

One rule holds for all of them: **a hook can refuse, have you asked, or add context. It can never allow.** The deny
list, the mode, the reviewer and your own approval decide as if the hook had said nothing.

A program that uses an SDK can have [its own functions asked](sdks.md#hooks-of-yours) before the calls of a session. They keep to the
same rule.

## Hooks

### Use a project's Claude Code, Codex or Cursor hooks

```sh
stewpot trust                      # once per project
stewpot hooks                      # what is there, what it runs, and from which file
stewpot hooks approve 651a4c54e7a8 # or --all
stewpot run --import claude "…"    # or --import codex, --import cursor
```

Stewpot reads `.claude/settings.json`, `.claude/settings.local.json`, `.codex/hooks.json` and `[hooks]` in
`.codex/config.toml`, and `.cursor/hooks.json`, in the project and in your home folder. None of them runs before you approve it. An approval is for
the hook as you saw it, with the content of the scripts it names in the project or your home folder: change either, and it
does not run in new sessions, and refuses nothing there. The start of a session warns of it: "changed since you approved it". Look
at it with `stewpot hooks` and approve it again. If a script changes during a session, the hook fails instead, which refuses the tool call. Files that a script
loads itself are not checked, and neither are programs elsewhere on the computer.

### Or write them in Stewpot's own config

```toml
[[hooks]]
event = "PreToolUse"
matcher = "Bash|Write"       # names separated by |, or a regular expression
command = "./check.sh"       # add args = [...] to start it without a shell
timeout_ms = 5000
```

In place of a command, a hook of yours can have an address:

```toml
[[hooks]]
event = "PreToolUse"
url = "https://hooks.example.com/check"
bearer_env = "HOOK_TOKEN"    # optional: the variable with a token, sent as Authorization: Bearer
# allow_internal = true      # for an address on this computer or in your network, also with http://
```

It gets by POST what a command would read, without what you [mask](masking.md) for places outside, and answers with what a command would print,
or with nothing. Any other answer than one with a status of 2xx counts as a failed hook, which refuses a tool call. Redirects are not followed, and the
hosts that an administrator closed stay closed. **What your sessions do goes to that address**, so a project, a plugin or another harness's file
cannot bring such a hook.

A Rust program with the engine in it adds its own with `EngineConfig::hooks`: a `stewpot_core::hooks::Hook` has a name, an event, a matcher and a function.

### Events

| Event | When | What a hook can do |
| --- | --- | --- |
| `SessionStart` | Before the first turn after a start, resume or fork, and after a compaction | Add context, end the turn |
| `UserPromptSubmit` | You or a client send something, also during a turn | Refuse it (the model never sees it), add context |
| `PreToolUse` | Before a call is checked | Refuse, have you asked, change the input, add context, end the turn |
| `PermissionRequest` | Before you are asked | Refuse |
| `PostToolUse` | After a call ran, also when it failed | Send feedback, add context, end the turn |
| `Stop`, `SubagentStop` | The agent, or a subagent, has finished answering | Have it go on, at most 8 times without a tool call in between |
| `SubagentStart` | Before a subagent's turn | Add context, end its turn |
| `PreCompact`, `PostCompact` | Around a summary of the conversation, always `auto` | Before: refuse it, or say what it should keep |
| `SessionEnd` | A session that had a turn is closed. Leaving the program does not close it | Watch |
| `Interrupt` | You or a client stop a turn | Watch |
| `Notification` | [A notification](notifications.md) | Watch |

**Not supported**, and reported when a file has them: all other events of Claude Code, such as `PostToolUseFailure` (failed
calls go to `PostToolUse`, as in Codex), `StopFailure`, `PermissionDenied`, `Setup`, `PreModelSwitch`, `FileChanged` and
`WorktreeCreate`; Codex's `PreModelRequest` and `PostModelRequest`; handlers of type `http`, `mcp_tool`, `prompt` and
`agent`.

### Hooks of Cursor

They keep Cursor's names, input and answers; Stewpot puts them on its own events:

| Cursor's event | When | What a hook can do |
| --- | --- | --- |
| `sessionStart`, `sessionEnd` | As `SessionStart` and `SessionEnd` | At the start: `additional_context`. Not `env` |
| `beforeSubmitPrompt` | As `UserPromptSubmit` | `continue: false` refuses it |
| `preToolUse`, `beforeShellExecution`, `beforeMCPExecution` | As `PreToolUse` | `permission`: `deny` or `ask`. `preToolUse` also `updated_input` |
| `postToolUse`, `postToolUseFailure` | As `PostToolUse`, for calls that worked or failed | `additional_context`. Not `updated_mcp_tool_output` |
| `afterShellExecution`, `afterMCPExecution`, `afterFileEdit` | As `PostToolUse` | Watch |
| `subagentStart` | As `SubagentStart` | `permission: deny` ends its turn |
| `stop`, `subagentStop` | As `Stop`, when the work is done, not when it was stopped | `followup_message` has it go on, up to `loop_limit` times in a turn (5 when absent) |

Tools are called `Shell`, `Read`, `Write`, `Grep`, `Task` and `MCP:<tool>`. The fields of `tool_input` are those of the table
[below](#tool-names). These are missing in the input: Cursor's version, your email, and the address or command of an MCP server;
use `mcp_server_name`. **A `preToolUse`, `beforeShellExecution` or `beforeMCPExecution` hook that fails refuses the call**, also without
`failClosed`.

Not supported, and reported: `beforeReadFile`, because a hook that looks for keys in a content it does not get would let everything
pass, `preCompact`, `afterAgentResponse`, `afterAgentThought`, `workspaceOpen`, the two for Tab, hooks of type `prompt`, and the hooks
of a company or a team.

### Tool names

Hooks see Stewpot's tools under the names they know. A matcher can use any name in the first two columns.

| Stewpot's tool | Name for hooks | Input for hooks |
| --- | --- | --- |
| `core.shell` | `Bash` | `command`, `timeout`, `run_in_background` |
| `core.edit` with `old_string` | `Edit` (a matcher may say `apply_patch`) | `file_path`, `old_string`, `new_string`, `replace_all` |
| `core.edit` for a new file | `Write` (or `apply_patch`) | `file_path`, `content` |
| `core.read` | `Read` | `file_path`, `offset`, `limit` |
| `core.search` | `Grep` | `pattern`, `path`, `glob` |
| `core.lsp` | `LSP` | `operation`, `filePath`, `line`; the rest as it is |
| `core.agent` | `Agent` (or `Task`) | `prompt`, `description`, `subagent_type`, `run_in_background` |
| `core.skill` | `Skill` | `skill` |
| `mcp.<server>.<tool>` | `mcp__<server>__<tool>` | as it is |
| any other | its own | as it is |

Paths are absolute. A tool that replaces a built-in one keeps its own name and input, and a matcher for the built-in one
fits it.

To run the project's tests or linter before an agent is done, use [checks](checks.md): they show you how each ended.

### Input and output

A hook gets `session_id`, `cwd`, `hook_event_name`, `permission_mode`, `model`, `turn_id`, `scratchpad_dir`, for a subagent
`agent_id` and `agent_type`, and the fields of its event. It may answer with exit code 2 and a reason on stderr, or with exit
code 0 and the JSON both specifications describe: `continue`, `stopReason`, `systemMessage`, `decision`, `reason` and
`hookSpecificOutput`. Fields that Stewpot does not know are passed over.

Every field of every event is in the [protocol schema](../schema/stewpot.schema.json), and Stewpot itself writes and reads
hooks with those types. The SDKs have them under the same names, for a hook you write in TypeScript, Python or Rust:

| Hooks for | Input | Output |
| --- | --- | --- |
| The shared events | `HookInput` | `HookOutput` |
| [Stewpot's own events](#stewpots-own-events) | `OwnHookInput` | `OwnHookOutput` |

Hooks of an [Agent Plugins](#agent-plugins) plugin follow the schemas of that specification instead.

### Where Stewpot differs

- **A `PreToolUse` hook that fails or times out refuses the call.** Claude Code and Codex go on, unless `onFailure` is
  `block`. A hook with a wrong path therefore stops every call it matches.
- **`allow` and `approve` mean no opinion**, also from `PermissionRequest`. `updatedPermissions` is ignored.
- **`ask` always asks you**, in every mode, also when a rule allows the call or you allowed it for the session. An agent's
  lead cannot answer it. `defer` does the same.
- **A changed input starts the check again**: other hooks, the deny list, the mode and you see the new input. The call is
  refused when the tool cannot take the input, when two hooks want different ones, or when it changes a second time.
  `PermissionRequest` cannot change it.
- **`transcript_path` is `null`.** Stewpot's log has another form. Use `last_assistant_message`.
- **`updatedToolOutput` is not supported**: the hook counts as failed, and the model has the original output. Do not rely on
  it to hide secrets.
- Codex's input for edits is a patch in `command`; Stewpot sends the fields in the table. Codex uses every matcher as a
  regular expression; Stewpot takes a plain name as exact, as Claude Code does.
- Bash output comes in `stdout` with stderr mixed in, and with an `exit_code`. `mcp_server`, `background_tasks`, `effort`
  and other optional fields are absent.
- Hooks run one after another, and with a small environment: `PATH`, `HOME` and the like, and `CLAUDE_PROJECT_DIR`. A
  variable with a token is not passed on. A program a hook leaves behind is ended with it.
- On Windows a hook without `args` runs in `cmd`, not Git Bash.
- A regular expression that Stewpot cannot read, such as one with a lookahead, matches everything. An `if` it cannot judge
  counts as fitting.
- `asyncRewake` runs in the background but wakes nobody.

### What a hook may do

On macOS and Linux a hook runs in the sandbox and may do what the agent's own commands may: read your files, except those with
keys and what a `deny` rule closes, change files in the project and the session's scratchpad, and reach the hosts of `[sandbox]
network`. If it needs more, give it that in your own `config.toml`, or an administrator in `/etc/stewpot/config.toml`:

```toml
[[hooks]]
event = "Stop"
command = "my-log-program"
sandbox = { write = ["~/logs"], network = ["log.example.com"] }    # or off = true

[[sandbox.allow]]              # a hook you approved, by its ID in `stewpot hooks`
hook = "651a4c54e7a8"
write = ["~/logs"]

[[sandbox.allow]]              # a hook of a project's .stewpot/config.toml, or of a plugin: "plugin:NAME"
from = "/home/ann/project"
hook = "format"
network = ["*"]
```

**A grant with `from` goes by the hook's name, not by its content.** After a `git pull` or an update of the plugin, another command under that
name has the same grant, also `off = true`. So keep grants narrow, and avoid `off = true` for hooks you do not control. A grant by ID
covers the command and the files it names: when one of them changes, the hook needs a new approval and has a new ID.

**After [untrusted content](untrusted-content.md)** came into the session, a hook reaches only the hosts that you gave it by name, as above, and no longer those of
`[sandbox] network`.

A project or a plugin cannot do that for its own hooks. A hook that fails, and whose output looks as if something was refused,
says what to write. One that hides its errors does not. Before this version hooks ran outside the sandbox, so one that writes
elsewhere, uses the network or talks to other programs now needs a setting. On Windows, and on Linux without Bubblewrap, hooks
still run as you, without a sandbox. Approve only what you have read.

**A hook that is [WebAssembly](#webassembly)** gets nothing of this by itself, and no network at all. Give it folders with `sandbox = { read = ["workspace"] }`.

### Stewpot's own events

`session_start`, `session_end`, `user_prompt`, `pre_model`, `post_model`, `pre_tool`, `post_tool`, `pre_compact`,
`subagent_start`, `subagent_stop` and `stop` keep working. Their input has `event`, `session_id` and a few fields; they answer
`{"decision": "reject", "reason": "…", "add_context": "…"}` or exit code 2, their matchers are globs on Stewpot's tool names,
and they have 10 seconds unless `timeout_ms` says otherwise. For something new, use the shared names.

Two have no shared name: `task_updated`, when a background task starts or ends (`task`), and `message_received`, when a message
from another session or an event from outside comes in (`from`, `text`). They only hear of it: nothing waits for them, and what
they answer changes nothing. Two of them can run at the same time, so go by the `state` of the task and not by which came first.

## Plugins

```sh
stewpot plugin install ./my-plugin   # shows what it brings, then asks; --yes does not ask
stewpot plugin install https://git.example/acme/plugin --at v1.4.0      # or from a repository, or acme@team
stewpot plugin update                # looks for newer versions, shows each and asks
stewpot plugin list                  # with --json: what each brings and may do. Also: enable, disable, uninstall
stewpot plugin show acme             # one of them, with its settings
stewpot plugin set acme server tickets.example.com
stewpot run --without-plugin acme "…"            # not for this session
stewpot run --no-config --plugin acme "…"        # only this one, and nothing else of your configuration
```

Installing over an installed one shows what is new in it, and keeps the old one if you say no. A plugin of the same name from another
place is another plugin and is refused until you remove the first. An administrator can [name the plugins](network.md#which-plugins)
that may be used, and those that every session must have.

The web and desktop apps do the same under **Settings**, **Plugins and hooks**, once you typed a code from the computer
(`stewpot web settings`). Programs get the list with `plugin/list`. No method installs or changes one, so that no agent, token or
editor can.

A plugin is a folder with one of two manifests. With both, Stewpot uses its own.

| | `stewpot-plugin.toml` | `plugin.json` ([Agent Plugins](https://agent-plugins.org/specification)) |
| --- | --- | --- |
| Brings | Skills, command tools, hooks, MCP servers, [subagents](#subagents-of-a-plugin), deny rules | `skills/`, `mcp.json`, `hooks.json` |
| What it may do | Declared, and checked against its content | Worked out from its content |
| Works in other agents | No | In those that support the specification |

For both, installing copies the folder and records a hash of it. If the copy changes, or no longer does what you approved,
the plugin is not loaded. A plugin cannot add allow rules, change the mode or widen the sandbox. Its MCP servers are untrusted,
whatever it says, so their calls go through the usual checks. They are called `plugin_<plugin>_<server>`, so that no rule for a server
of yours fits them. Its [hooks](#what-a-hook-may-do) and
[MCP servers](mcp.md#what-a-server-on-this-computer-may-use) run in the sandbox, with the plugin's own two folders added. A
server has no network, except the hosts that a `stewpot-plugin.toml` declares, and does not see your files. **A hook does see them**, and a
program the plugin names, such as `npx`, can download others. Only install what you trust.

### Write one

```sh
stewpot plugin new acme --with tool,panel   # a folder with parts that work, to change
stewpot plugin dev ./acme                   # try it while you write it; Ctrl-C ends that
stewpot plugin check ./acme                 # what it brings, and what is wrong with it; also --json
```

`--with` knows `command` (the default), `skill`, `subagent`, `theme`, `tool`, `hook`, `guardrail`, `check`, `language-server`, `mcp-server`, `models`,
`external-agent`, and those that one program of the plugin does: `program`, `served-models`, `panel`, `page`, `channel`, `speech`, `memory` and
`telemetry`. The programs are in Python and need nothing else. Any other language does, and the [SDKs](sdks.md#the-program-of-a-plugin) make a
program shorter.

- **`dev` shows what the plugin wants, and asks.** Then it loads a copy, for new sessions of every client, and again after each change. It asks
  again when the plugin wants more, when its manifest changes in more than its texts, and when it has another name. Other changes are not asked
  about, **so an agent that writes in this folder decides what runs with these permissions**. After a mistake the version before goes on.
- It starts the plugin's program at once, and shows what that writes to its log.
- **The draft is gone when the command ends**, with its settings, keys and data. Lists and the log of each session call it a draft. It cannot take the
  place of an installed plugin: uninstall that first.
- **`check` fails** when the plugin could not be installed, or when a program named with `${PLUGIN_ROOT}` is not there or cannot be started. It also names what
  others would trip over: no description, a version that nobody can compare, a signature that no longer fits, and files that Git does not have.

### What each part may use

With `api_version = 2`, a `stewpot-plugin.toml` says for each tool, hook and server what that one needs:

```toml
api_version = 2
min_stewpot = "0.1"                  # optional
name = "acme"
version = "1.4.0"
description = "Tickets of Acme"

[settings.server]
type = "host"
about = "Your ticket server"

[settings.key]
type = "secret"
about = "Key of the ticket server"
hosts = ["${settings.server}"]
paths = ["/v1"]
env = "ACME_KEY"

[tools.tickets]                      # plugin.acme.tickets in a session
description = "Finds tickets"
command = ["${PLUGIN_ROOT}/bin/tickets", "--json"]
effect = "read_only"
permissions = { network = ["${settings.server}"] }

[[hooks]]
name = "notes"
event = "Stop"
command = "${PLUGIN_ROOT}/bin/notes"
permissions = { write = ["workspace/notes"] }
```

- **Each runs in a sandbox of its own with that and nothing else.** It reads the plugin's folder and writes in the one for its data. Without
  `permissions` it sees neither the project nor your files, and reaches no host. This holds for hooks and tools too, which with version 1 see
  what the agent's own commands do.
- `read` and `write` name `workspace`, a folder in it, or a folder in your home that starts with `~/`. Not all of the home folder.
- A tool with `effect = "read_only"` runs in auto mode without asking you, so it cannot have `write`, and the install says so. In manual mode it
  asks like the others, until you allow it. What a tool
  has in `paths` it gets as a full path, and one that starts with `-` is refused unless the tool has `allow_dash_values`. If you give such a tool
  `write` or `off` yourself, it asks like the others.
- **Without a sandbox**, as on Windows or on Linux without Bubblewrap, such a part does not run. You can let one run all the same, in your own
  `config.toml`, with `off = true`: it can then do what you can, and gets no secrets, which only a sandbox can add. The same table gives a part more than it declares:

  ```toml
  [[sandbox.allow]]
  from = "plugin:acme"
  tool = "tickets"                   # or hook, server, guardrail, check or lsp_server, with its name, or program = "main"
  read = ["~/tickets"]
  ```
- The install says so when hooks of a plugin see your conversations and it can also send something out.
- Its files are compared with those you approved each time one of its programs starts, not only when a session does.
- What this version of Stewpot does not know in such a manifest is an error, so that nothing is left out in silence.

### WebAssembly

A command that ends in `.wasm` is a WebAssembly program, which Stewpot runs itself. It is the same file on every system and processor, and it can do less than
any other program:

```toml
[tools.count]
description = "Counts words"
command = ["${PLUGIN_ROOT}/count.wasm", "{path}"]
effect = "read_only"
permissions = { read = ["workspace"] }
```

- **It has the folders it was given, and nothing else.** No network, no other programs, no variables of yours. A manifest that asks for network
  is refused. The names of the folders are those a program would use, and `${PLUGIN_ROOT}` and `${PLUGIN_DATA}` work as always.
- **Two walls.** The process that runs it is also in the sandbox of the system, with the same limits on memory and time, and there your `deny` rules
  for single files count too.
- **It runs where there is no sandbox**, as on Windows, when it asks for none of your files. With `read` or `write` it needs one, since only the
  sandbox keeps your `deny` rules. `off = true` changes nothing for it.
- It can be a tool, a hook, a guardrail, a check, an MCP server or the [program](#a-program-that-goes-on-running) of a plugin, a hook in your own
  `config.toml`, or an MCP server of yours. An external agent cannot, since it has to reach a model.
- Stewpot runs what compilers make for WASI 0.1 and 0.2: modules (`wasm32-wasip1`) and components (`wasm32-wasip2`). With Rust:

```sh
rustup target add wasm32-wasip1
cargo build --release --target wasm32-wasip1
```

It reads standard input, writes standard output and ends with an exit code, like other parts. The SDKs do not compile to WebAssembly yet, so a program that
goes on running reads and writes [the lines](sdks.md#the-program-of-a-plugin) itself. The first start of a version compiles it; the result is kept in
a folder that the program cannot reach.

### Themes and commands

```toml
[themes.dusk]
file = "themes/dusk.toml"

[commands.release]
file = "commands/release.md"
```

A [theme](themes.md) is called `acme.dusk`, a [command](commands.md) `/acme.release`. The install lists them, and refuses a plugin with one that cannot
be used. A theme changes nothing before you choose it.

### Guardrails, checks and language servers

```toml
[guardrails.codenames]               # acme.codenames
at = ["request", "answer"]
words = ["project heron"]
then = "ask"

[guardrails.licence]                 # a program instead: 0 is well, 2 found something
at = ["result"]
command = "${PLUGIN_ROOT}/bin/licence"
args = ["--strict"]

[checks.style]                       # acme.style
command = "${PLUGIN_ROOT}/bin/style"
files = ["*.css"]
permissions = { read = ["workspace"] }

[lsp_servers.css]                    # acme.css
command = "${PLUGIN_ROOT}/bin/css-server"
args = ["--stdio"]
extensions = [".css"]
permissions = { read = ["workspace"] }
```

- They work as the [guardrails](guardrails.md), [checks](checks.md) and [language servers](language-servers.md) in your `config.toml`, with the
  same fields. Only `run`, a line for a shell, is not there: a program has `command` and `args`, and `permissions` like every part.
- **A guardrail is added to yours** and can only make things stricter. It cannot choose the model that answers its question. One whose program
  cannot run refuses, as with your own.
- The log, the web app and `stewpot guardrails`, `checks` and `lsp` say which plugin each is from.
- **Turn off one check or language server** by its whole name in your `config.toml`: `[checks."acme.style"]` with `enabled = false`. Guardrails go
  only with their plugin. A project cannot do that.
- A check or language server of a plugin gets no network while [untrusted content](untrusted-content.md) is about, also when you allowed it some.

### Models

```toml
[providers.models]                   # plugin.acme/acme-large
api = "openai"                       # or "anthropic"
base_url = "https://${settings.server}/v1"
key = "settings.key"
models = ["acme-large"]
context = 200000
```

- **You choose it, nobody else does.** Its models are in the list for you to pick as `plugin.acme/acme-large`. Neither a project nor a subagent of a plugin can
  name one, and Stewpot never falls back to one by itself. It then reads all that a session says to it, which the install points out;
  [masking](masking.md) comes first, and `[approved]` holds.
- **It never decides about its own calls.** In auto mode, and for the question of a guardrail, a plugin's model is not taken only because the
  session uses it. Auto mode asks you, until you set `reviewer_model`.
- **It can sum up long conversations** once you choose it: `compaction_model = "plugin.acme/acme-large"` in your `config.toml`. With
  `served = true` the plugin's [program](sdks.md#the-program-of-a-plugin) writes the summary, whatever model the session has. If it fails, the
  model of the session does it.
- If the plugin is gone, turned off or changed, a session with its model stops with an error. It goes on with another model only if you
  named one as a fallback.
- Stewpot speaks to the address itself; no code of the plugin runs. It goes there directly, not through a [proxy](network.md) of your company.
- With `served = true` instead of `api`, `base_url` and `key`, the plugin's [program](#a-program-that-goes-on-running) answers. It gets the conversation
  and sends the answer piece by piece.

### External agents of a plugin

```toml
[external_agents.coder]              # plugin.acme.coder
description = "Writes code for Acme's framework"
command = "${PLUGIN_ROOT}/bin/coder" # speaks ACP
args = ["--acp"]
permissions = { network = ["${settings.server}"], write = ["~/.acme-coder"] }

[external_agents.reviews]            # one on another computer, that speaks A2A
description = "Reviews changes"
url = "https://${settings.server}"
key = "settings.agent_key"           # a secret without paths and methods
```

- **It is off until you turn it on**, by its name, in **Settings** in the web app or in your `config.toml`. A project cannot do that:

  ```toml
  [external_agents."plugin.acme.coder"]
  enabled = true
  ```
- Next to `enabled` you can set `own_copy`, `tools`, `user_memory` and `sandbox`, as for an [external agent](external-agents.md) of your own. What
  it is and how it starts is up to the plugin, and changes only with an update that you approve.
- It works in the project of its session, in a sandbox with that, what it declares and what you add in `sandbox`. The hosts you opened for the
  agent's commands, and your build tools, are not among it.

### A program that goes on running

The parts above start a program for each call. A plugin can also have one that stays, in any language, and does the work of several parts:

```toml
[program]
command = "${PLUGIN_ROOT}/bin/acme"
start = "startup"                    # with the service, or else the first session; "first_use" is the default
api = ["sessions.read", "notify"]    # what it may ask Stewpot for
permissions = { network = ["${settings.server}"] }

[commands.status]
description = "Shows the state of a release"
served = true                        # the program does it; also for tools, hooks, guardrails and providers

[channels.pager]                     # these four are always done by the program
about = "Calls whoever is on duty"

[speech.scribe]
about = "Writes down what you say"

[memory.graph]
about = "Keeps what is remembered as a graph"

[telemetry.tap]
about = "Draws what sessions cost"
```

```ts
import { Extension } from '@stewpot/sdk';

const pot = new Extension();
pot.command('status', async ({ text }) => `Look at the release ${text} and say what is missing.`);
pot.channel('pager', async (n) => page(n.message));
await pot.run();
```

[Python and Rust](sdks.md#the-program-of-a-plugin) have the same.

**It can show something.** A panel is described as data, and every client draws it with its own parts:

```toml
[panels.status]
title = "Releases"                   # beside the conversation, under Plugins

[panels.board]
title = "All releases"
place = "page"                       # by itself, under More
```

```ts
pot.panel('status', async ({ act, values }) => {
  if (act === 'plan') await plan(values.version);
  return [
    { type: 'text', text: 'Version 1.4 waits for its tests', tone: 'warning' },
    { type: 'table', columns: ['Step', 'State'], rows: [[{ text: 'build' }, { text: 'done', tone: 'good' }]] },
    { type: 'buttons', buttons: [{ label: 'Write the notes', command: '/acme.notes 1.4' }] },
    { type: 'form', act: 'plan', label: 'Plan a release', fields: [{ name: 'version', label: 'Version' }] },
  ];
});
```

There are headings, texts, lists, tables, progress, buttons and forms. A button or form with an `act` is told to the plugin's program and to
nobody else. One with a `command` puts a command of the same plugin into the message box, where you send it or not. The plugin is always
named, all of it is shown as text, and nothing in a panel can approve anything. To have it asked again while somebody looks, give
`{ blocks, again_secs: 30 }`; 5 is the least. Forms have no field for passwords: ask for a secret in the
[settings](#settings-of-a-plugin) instead.

In the terminal the same panel is `/panel acme.status`, and `/panel acme.status plan version=1.4` sends the form. Outside of it,
`stewpot plugin panel acme.board` does this. Programs use `panel/list`, `panel/show` and `panel/act`.

**A result of a tool can show the same parts,** except buttons and forms:

```ts
pot.tool('steps', async () => ToolOutput.blocks('The build is done, the notes are missing.', [
  { type: 'table', columns: ['Step', 'State'], rows: [[{ text: 'build' }, { text: 'done', tone: 'good' }]] },
]));
```

The model gets only the text, so that has to say what counts. With the result, a program can also give content in a format that Stewpot does not know, such as
`a2ui`, for clients that do: `new ToolOutput(text, [{ format, payload, fallback_text }])`. Others show `fallback_text`. One call can show 5 things and 128 KB. If
something cannot be shown, or a guardrail objects, it is left out, the session says so, and the result counts.

**A page of its own** is for what these parts cannot draw, such as a chart. Name an HTML file with all of its scripts and styles in it, up to
4 MB:

```toml
[panels.status]
title = "Releases"
page = "ui/status.html"
```

The web and desktop apps show it in place of the parts, and the terminal goes on with those. The page speaks
[MCP Apps](https://github.com/modelcontextprotocol/ext-apps), so its libraries work here:

- It gets what the program gives as `data`, `{ blocks, data: { days: [3, 5] } }`, as `structuredContent` of `ui/notifications/tool-result`: at the start,
  and again at each `again_secs`.
- `tools/call` with the name of an act tells the program, as a button does, and gives back its `data`.
- `ui/message` puts a command of the same plugin into the message box. `ui/open-link` shows you an address with `https://` and opens it if you agree.
  Both only right after a click or a key.
- The colours of your theme come as the standard's variables, such as `--color-text-primary`.

The browser gives the page an origin of its own, without your sign-in, without storage and **without any network**. What it needs from elsewhere, its
program gets. It cannot take the keyboard by itself. The file is part of what you approve at install.

**You choose these four.** They get what is yours, so installing the plugin does not turn them on:

| Part | It gets | You choose it with |
| --- | --- | --- |
| `channels` | Your [notifications](notifications.md#channels-of-plugins) | `stewpot notifications channel acme.pager on` |
| `speech` | What you say in [dictation](dictation.md#choose-who-does-it) | `plugin = "acme.scribe"` under `[dictation]` |
| `memory` | What is remembered of you and your projects | `stewpot memory store acme.graph`; `--copy` takes along what is there, `files` goes back |
| `telemetry` | Your [telemetry](telemetry.md#to-a-plugin) | `stewpot telemetry plugin acme.tap` |

**What it may ask for**, with `api`. All of it is about open sessions that have the plugin, and their folders. Others are not there for it.

| `api` | Allows |
| --- | --- |
| `sessions.read` | Read these sessions and their events |
| `sessions.send` | Write to them, 60 times in an hour. The words are marked as the plugin's and as [untrusted content](untrusted-content.md). Not to a session in dangerous mode |
| `sessions.start` | Start sessions, 20 in an hour and 4 open at once, and close them. They are in the mode `manual` or `plan`, have your model, your limits and none of your allow rules, and stop at 5 dollars, a million tokens or an hour at the latest |
| `files.read` | List, find and read files that the agent may read |
| `memory` | Read what is remembered of a project, and add to it, 60 times in an hour. Not what is remembered of you |
| `notify` | Send you a notification, 6 in an hour, which starts with the plugin's name. Only from the service |
| `tasks.add` | Suggest tasks for the [work board](work-board.md) of their folders, 60 in an hour. They are ideas marked as untrusted, and nothing works on one before you queue it. With an `idempotency_key` the same is added once |

It can never answer an approval or a question, change a mode or a setting, or see tokens and keys.

- **It has the sandbox of a plugin's part:** its own two folders, the hosts it declares, none of your files or keys.
- **If it ends, it is started again,** one second later at first, then later each time. After five times it stays off until you turn the plugin off and on.
  A part whose program does not answer fails and says so. A hook or guardrail then refuses the call.
- **Its log** is what it writes to its error output, and when and why it ended: `stewpot plugin logs acme`. Two files of about 1 MB at most, which no agent reads
  and which go with the plugin.
- **More than one can run.** The service has one for each user, and so has each `stewpot run`, editor or command that needs a part. They share the plugin's data
  folder, so a program has to be ready for that. The spaces of memory say whose an entry is.
- **It has to read.** One that takes nothing for 10 seconds is ended. It gets one subscription for each session, with up to 20,000 events from before.
- **A plugin's memory is with the plugin.** `stewpot backup` does not have it, and uninstalling the plugin deletes it.

### Settings of a plugin

`type` is `text`, `number`, `switch`, `choice` (with `options`), `host` or `secret`. Each has `about`, and can have a `default`, `optional = true`, and for
numbers `min` and `max`. `${settings.NAME}` puts the value into arguments, and a host also into `network`, `hosts` and the `url` of a server. It is
never read by a shell. A part whose setting is missing is left out, and the session says so. An update keeps what you set, as far as it still fits.

- **A host** is chosen by you, never by the plugin: it can have no default. Addresses inside your network need `internal = true`, which the install shows.
- **A secret never reaches the plugin.** You type it at the computer: `stewpot plugin set acme key` asks for it, or reads a pipe. It is
  kept with your [credentials](credentials.md). Stewpot adds it to HTTPS requests to its `hosts`, and only to those the part may contact, in the header
  `authorization` or the one named by `header`, for its `paths` and `methods`. The variable in `env` holds a word in its place.
- When a secret would go somewhere else, because you chose another server or an update says so, it is not used until you type it again.
- `stewpot plugin set acme server --clear` takes a value back. Removing the plugin removes its settings and keys.

### Flags of a plugin

A plugin can bring something that is not ready for everybody, and let you turn it on:

```toml
[flags.fast]
about = "Reads whole books at once"
stage = "experimental"               # the default; or beta, stable, deprecated
default = false                      # always so for an experimental one

[tools.book]
flag = "fast"                        # there only when it is on
served = true
description = "Reads a book"
```

Its name is `plugin.acme.fast`, and it works like [Stewpot's own](../README.md): in your settings under `[flags]` as `"plugin.acme.fast" = true`, with
`stewpot run --enable plugin.acme.fast`, in `STEWPOT_FLAGS`, or in `flags` of `session/create`. A project can turn one off, also one that you turned on, and none on that is off.
Your administrator can lock it as `"flags.plugin.acme.fast"`. For a plugin they require, only they set its flags.

- **Tools, commands, MCP servers and language servers can have a `flag`.** What keeps an agent from something cannot, such as hooks, guardrails,
  checks and deny rules: a project could turn it off with the flag.
- **The program is told** which are on, with each question: those of the session, or else those of your settings. See
  [the SDKs](sdks.md#the-program-of-a-plugin).
- The install shows each flag, and `flags/list` has them with the others.

### Subagents of a plugin

In a `stewpot-plugin.toml`, with the fields a subagent has in your own `config.toml`:

```toml
[agents.reviewer]                    # plugin.my-plugin.reviewer in a session
description = "Looks for mistakes in a change"
prompt = "Read the change and list what is wrong."
tools = ["core.read", "core.search"] # tools that only read when left out
mode = "plan"
```

- It is always named `plugin.<plugin>.<name>`, so it takes no name of yours. If you have one with that name, yours stays.
- The install lists each with its description, tools, model and mode, but not its prompt. Read that in the manifest.
- It never gets a looser mode or more tools than the session that starts it, whatever the plugin says. Its model has to be one the
  administrator approved. Where the administrator locked the model, it uses that one, and where `agents` is locked, it is left out.
- It may use another model than the session, which then reads what the subagent works on. It cannot hand work to an
  [external agent](external-agents.md).
- Models are told that its description and prompt are the plugin's words, not yours. That is a label, not a barrier.

### From a repository or a catalogue

```sh
stewpot plugin install git@git.example:team/tools.git --folder plugins/acme --at main
stewpot plugin catalogue add team https://git.example/team/plugins
stewpot plugin catalogue show team
stewpot plugin install acme@team
```

- **How it gets here.** Your own Git fetches one commit, over https or ssh, with the sign-in you use for that server. Nothing is checked
  out and nothing of the repository runs: no hook, no filter, no submodule. A server may send 512 MB, and a plugin may have 64 MB in
  10,000 files. The [network lists](network.md) hold for the server. On Windows, only folders work so far, and signatures only of
  plugins without programs of their own.
- **What is kept.** The place, the commit, the tag or branch you named, and the hash of the files. The install takes only what
  you were shown: the same files, place and signature. The same repository by https and by ssh as `git` is the same place. For any other
  ssh user, the name is part of it.
- **A commit by its ID** may be in no branch or tag of the repository. Then you are warned: GitHub, for one, also gives out what somebody
  has only in their own copy (a fork), under the address of the original.
- **Updates** are never installed by themselves, and Stewpot asks no server for them until you do. A plugin that you installed at a whole
  commit ID stays there.
- **A catalogue** is a git repository with a `.agents/plugins/marketplace.json` or `.claude-plugin/marketplace.json`, as Codex and Claude
  Code have them. Stewpot takes entries that are a folder of the catalogue or a git repository. It shows those from npm, an archive or a
  command, and does not install them. Where an entry names a commit (`sha`), that one is installed. None is built in.
- **A project can want plugins.** Whoever opens a trusted one is told, and `stewpot plugin install --wanted` shows them one by one. Trusting
  a folder installs nothing.

  ```toml
  # .stewpot/config.toml of the project
  [[plugins.wanted]]
  name = "acme"
  repository = "https://git.example/acme/plugin"
  commit = "0123456789abcdef0123456789abcdef01234567"
  # folder = "plugins/acme"   hash = "…"   the hash as in: stewpot plugin list --json
  ```

### Sign a plugin

```sh
stewpot plugin sign ./my-plugin --key ~/keys/plugins.key --new-key   # the first time; later without --new-key
```

This writes `stewpot-plugin.sig` into the plugin: your public key, and an Ed25519 signature of the name, the version and the hash of the
files. Sign again after each change. In a Git folder, files that Git does not know, or that can be started in only one
of the two, are named and nothing is signed, as others would get something else. Keep the key out of the plugin, and safe.

A signature that does not fit is refused. The key of the first install counts from then on: an update that is signed with another key, or
not at all, is refused until you accept it with `--new-publisher`. So is an older version with the same
key, or other files with the same version, until you accept that with `--older`, as somebody who took the repository over could bring back one with a known hole. **The first time, a signature says only that the files are what the owner of
that key signed, not who that is.** Compare the key with one that you got another way.

### What a plugin cannot bring

- **Adapters**, on purpose. They connect Stewpot to other programs and would run inside it, past the sandbox and the rules.
- For a `plugin.json`, subagents and commands: the specification has neither. A field for them in the manifest is reported and not used.

### Agent Plugins

The files are checked against the [published schemas](../crates/stewpot-core/schemas/agent-plugins). A bad `plugin.json` refuses the
plugin; a bad server, hook or skill is left out, and the install says so. Hooks and servers run in the plugin's folder, unless
`cwd` says otherwise, with `PLUGIN_ROOT`, the installed copy, and `PLUGIN_DATA`, a folder for its own files. That
folder stays when you update the plugin and goes when you uninstall it. It is not part of a backup.

Where the specification leaves a choice, or Stewpot differs:

- Links inside the plugin are replaced by what they lead to. Links that leave it are left out.
- `allow` from a `PreToolUse` hook changes nothing: your rules, the mode or you still have to allow the call.
- [Guardrails](guardrails.md) look after the hooks, so they see an input that a hook changed.
- A `PreToolUse` hook that fails refuses the call. The other hooks do nothing when they fail.
- A hook has 60 seconds. The agent goes on after `Stop` at most 8 times without a tool call in between.
- The old HTTP+SSE transport is not supported; `stdio` and `streamable-http` are.
- `tool_profile` is sent for shell commands, reading and changing files, and calls to MCP servers, for the last only before the call.
- Icons and `extensions` are not used.
- Sessions of one user share a plugin's MCP servers.
- A skill's files are copied into the session's scratchpad when the skill is loaded, with the rest of the plugin, because
  agents cannot open Stewpot's own folder.

## What was changed, and by whom

```sh
stewpot changes                    # the newest first; --limit 1000 and --json
```

Each time a plugin is installed, updated, configured, enabled, disabled or removed, and each time a hook or an MCP server is approved or an approval is
taken back, Stewpot adds a line to `changes.jsonl` in its data folder: when, which user of the computer, the hash, where it came
from, and what it may do. Of a hook or server it has the program and the files that were approved, not the arguments, because those can hold
a key. If the record cannot be written, nothing is changed. Agents cannot write there, in any mode, and hooks and servers in the
sandbox cannot either. You can, so it is no proof against yourself: an organisation has it sent to its
[collector](telemetry.md) with the audit log.

The web app shows it under **Settings**, **Plugins and hooks**, and programs get it with `change/list`. It is not part of a
backup, and restoring one, which can bring other plugins, is not in it.
