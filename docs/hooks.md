# Hooks

Hooks are programs of yours that Stewpot runs at certain moments, such as before a tool call. Stewpot follows formats that other
agents use, so that what you wrote for them works here too:

| Format | Specification | Support |
| --- | --- | --- |
| Hooks of Claude Code | [Hooks reference](https://code.claude.com/docs/en/hooks.md) | 13 events, command hooks. See below. |
| Hooks of Codex | [Hooks](https://learn.chatgpt.com/docs/hooks) and its [schemas](https://github.com/openai/codex/tree/main/codex-rs/hooks/schema/generated) | The same events. Tool names and inputs are Claude Code's. |
| Hooks of Cursor | [Hooks](https://cursor.com/docs/agent/hooks) | 14 of its 21 events, command hooks. See [below](#hooks-of-cursor). |
| Agent Plugins | [Specification](https://agent-plugins.org/specification) | Versions 1.0.0 and 1.1.0: skills, MCP servers and hooks. See [below](plugins.md#plugins). |

One rule holds for all of them: **a hook can refuse, have you asked, or add context. It can never allow.** The deny
list, the mode, the reviewer and your own approval decide as if the hook had said nothing.

A program that uses an SDK can have [its own functions asked](sdks.md#hooks-of-yours) before the calls of a session. They keep to the
same rule.

## Use a project's Claude Code, Codex or Cursor hooks

```sh
stewpot trust                      # once per project
stewpot hooks                      # what is there, what it runs, and from which file
stewpot hooks approve 651a4c54e7a8 # or --all
stewpot run --import claude "…"    # or --import codex, --import cursor
```

Stewpot reads `.claude/settings.json`, `.claude/settings.local.json`, `.codex/hooks.json` and `[hooks]` in
`.codex/config.toml`, and `.cursor/hooks.json`, in the project and in your home folder. None of them runs before you approve it. An approval is for
the hook as you saw it, with the content of the scripts it names in the project or your home folder: change either, and it
stops. If a script changes during a session, the hook fails instead, which refuses the tool call. Files that a script
loads itself are not checked, and neither are programs elsewhere on the computer.

## Or write them in Stewpot's own config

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

## Events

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

## Hooks of Cursor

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

## Tool names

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

## Input and output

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

Hooks of an [Agent Plugins](write-plugins.md#agent-plugins) plugin follow the schemas of that specification instead.

## Where Stewpot differs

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

## What a hook may do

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

A project or a plugin cannot do that for its own hooks. A hook that fails, and whose output looks as if something was refused,
says what to write. One that hides its errors does not. One that writes
elsewhere, uses the network or talks to other programs needs a setting. On Windows, and on Linux without Bubblewrap, hooks
run as you, without a sandbox. Approve only what you have read.

**A hook that is [WebAssembly](write-plugins.md#webassembly)** gets nothing of this by itself, and no network at all. Give it folders with `sandbox = { read = ["workspace"] }`.

## Stewpot's own events

`session_start`, `session_end`, `user_prompt`, `pre_model`, `post_model`, `pre_tool`, `post_tool`, `pre_compact`,
`subagent_start`, `subagent_stop` and `stop` keep working. Their input has `event`, `session_id` and a few fields; they answer
`{"decision": "reject", "reason": "…", "add_context": "…"}` or exit code 2, their matchers are globs on Stewpot's tool names,
and they have 10 seconds unless `timeout_ms` says otherwise. For something new, use the shared names.

Two have no shared name: `task_updated`, when a background task starts or ends (`task`), and `message_received`, when a message
from another session or an event from outside comes in (`from`, `text`). They only hear of it: nothing waits for them, and what
they answer changes nothing. Two of them can run at the same time, so go by the `state` of the task and not by which came first.
