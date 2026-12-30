# Hooks

Hooks are programs of yours that Stewpot runs at certain moments, such as before a tool call.

A hook can refuse, have you asked, or add context. **It can never allow.** The deny list, the mode, the reviewer and your own approval decide as if the hook had said nothing.

**Applies to:** all sessions. Hooks written for Claude Code, Codex and Cursor work here too, with [differences](#where-stewpot-differs). To run tests or a linter before an agent is done, use [checks](checks.md).

> **Warning: loss of protection.** On Windows, and on Linux without Bubblewrap, hooks run as you, without a sandbox. Approve only what you have read.

## Write a hook

1. Write a program. It gets JSON on its standard input, and refuses with exit code 2 and a reason on standard error.

   ```sh
   #!/bin/sh
   # check.sh
   in=$(cat)
   case "$in" in *"rm -r"*) echo "No recursive deletes here." >&2; exit 2;; esac
   ```

2. Make it executable: `chmod +x check.sh`.
3. Name it in `~/.stewpot/config.toml`, with its whole path.

   ```toml
   [[hooks]]
   event = "PreToolUse"
   matcher = "Bash"             # names separated by |, or a regular expression
   command = "/home/ada/hooks/check.sh"
   timeout_ms = 5000
   ```

4. Start a new session and have the agent delete a folder. The call is refused:

   ```text
   → core.shell rm -rf old
   hook check.sh: reject (No recursive deletes here.)
   ✗ core.shell: Rejected by policy (Hook check.sh): No recursive deletes here.
   ```

A hook for `PreToolUse` that fails, is missing or takes too long **refuses the call**.

A project can have hooks in its own `.stewpot/config.toml`. They count once you [trust the folder](quick-start.md#trust-the-project).

## Hooks of other tools

Stewpot reads these files in the project and in your home folder:

| Tool | Files |
| --- | --- |
| Claude Code | `.claude/settings.json`, `.claude/settings.local.json` |
| Codex | `.codex/hooks.json`, `[hooks]` in `.codex/config.toml` |
| Cursor | `.cursor/hooks.json` |

None runs before you approve it.

1. Trust the project: `stewpot trust`.
2. List the hooks, and read the files they name.

   ```sh
   stewpot hooks
   ```

   ```text
   cf0cf032232f  PreToolUse Bash  (not approved)
       runs   $CLAUDE_PROJECT_DIR/check.sh
       file   /home/ada/shop/check.sh
       from   /home/ada/shop/.claude/settings.json (use with --import claude)
   not usable: StopFailure true: Stewpot has no such event
   ```

3. Approve one by its ID, or all with `--all`.

   ```sh
   stewpot hooks approve cf0cf032232f
   ```

4. Start a session with them: `stewpot run --import claude "…"`, or `--import codex`, `--import cursor`.

> **Warning: loss of protection.** An approval is for the hook and the content of the scripts it names. After a change it is left out of new sessions until you approve it again, and what it would have refused goes through. The start of the session warns of it in orange: `changed since you approved it, so it does not run and refuses nothing`. `stewpot hooks` shows it as `changed since you approved it, so it does not run`.

If a script changes during a session, the hook fails, which refuses the call. Files that a script loads itself, and programs elsewhere on the computer, are not looked at. `stewpot hooks revoke ID` takes an approval back. For a changed hook it also ends the approval of what it was before.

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

Not supported, and reported when a file has them: all other events of Claude Code and Codex, such as `PostToolUseFailure` (failed calls go to `PostToolUse`), `PermissionDenied` or `PreModelRequest`, and handlers of type `http`, `mcp_tool`, `prompt` and `agent`.

| Event | Time without `timeout_ms` |
| --- | --- |
| `UserPromptSubmit`, `Interrupt` | 30 seconds |
| `SessionEnd` | 1.5 seconds, never more than 60 |
| `Notification`, and [Stewpot's own events](#stewpots-own-events) | 10 seconds |
| All others | 600 seconds |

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

Paths are absolute. A tool that replaces a built-in one keeps its own name and input, and a matcher for the built-in one fits it.

## Input and output

A hook gets `session_id`, `cwd`, `hook_event_name`, `permission_mode`, `model`, `turn_id` and `scratchpad_dir`, for a subagent `agent_id` and `agent_type`, and the fields of its event.

It answers in one of two ways:

- exit code 2, with a reason on standard error;
- exit code 0, with nothing or with JSON: `continue`, `stopReason`, `systemMessage`, `decision`, `reason` and `hookSpecificOutput`, as in the [reference of Claude Code](https://code.claude.com/docs/en/hooks.md). Other fields are passed over.

This has you asked, in every mode:

```sh
echo '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"ask","permissionDecisionReason":"Look at this one."}}'
```

All fields are in the [protocol schema](../schema/stewpot.schema.json). The [SDKs](sdks.md) have them as types: `HookInput` and `HookOutput`, and `OwnHookInput` and `OwnHookOutput` for Stewpot's own events.

## What a hook may do

On macOS and Linux a hook runs in the [sandbox](sandbox.md). It can read your files, except those with keys and what a `deny` rule closes, change files in the project and the scratchpad, and reach the hosts of `[sandbox] network`. When a hook fails, its message says what to write to allow more:

```toml
[[hooks]]
event = "Stop"
command = "cat >> ~/logs/turns.txt"
sandbox = { write = ["~/logs"], network = ["log.example.com"] }

[[sandbox.allow]]              # a hook you approved, by its ID
hook = "651a4c54e7a8"
write = ["~/logs"]

[[sandbox.allow]]              # a hook of a project, or of a plugin: "plugin:NAME"
from = "/home/ada/shop"
hook = "format"
network = ["api.example.com"]
```

After [untrusted content](untrusted-content.md) came into the session, a hook reaches only the hosts that you gave it by name, no longer those of `[sandbox] network`. The same holds for a hook that starts a script which an agent wrote after reading such content.

Only you, in your `config.toml`, and an administrator can give more. `off = true` in place of the rest takes the sandbox away.

> **Warning: loss of protection.** A grant with `from` goes by the name of the hook, not by its content. After a `git pull` or an update, another command under that name has the same rights. A grant by ID covers the command and its files as they are now.

A hook that is [WebAssembly](write-plugins.md#webassembly) gets nothing of this by itself, and no network at all. Give it folders with `sandbox = { read = ["workspace"] }`.

## A hook at an address

In place of a command, a hook in your own `config.toml` can have an address:

```toml
[[hooks]]
event = "PreToolUse"
url = "https://hooks.example.com/check"
bearer_env = "HOOK_TOKEN"    # optional: the variable with a token
```

> **Warning: exposure of secrets.** What your sessions do goes to that address, without what you [mask](masking.md) for places outside.

It gets the input by POST, and answers with the same JSON, or with nothing. A status other than 2xx counts as a failed hook. Redirects are not followed. An address on this computer or in your network, and `http://`, need `allow_internal = true`. Projects and plugins cannot bring such a hook.

## Hooks of Cursor

They keep Cursor's names, input and answers:

| Cursor's event | When | What a hook can do |
| --- | --- | --- |
| `sessionStart`, `sessionEnd` | As `SessionStart` and `SessionEnd` | At the start: `additional_context`. Not `env` |
| `beforeSubmitPrompt` | As `UserPromptSubmit` | `continue: false` refuses it |
| `preToolUse`, `beforeShellExecution`, `beforeMCPExecution` | As `PreToolUse` | `permission`: `deny` or `ask`. `preToolUse` also `updated_input` |
| `postToolUse`, `postToolUseFailure` | As `PostToolUse`, for calls that worked or failed | `additional_context`. Not `updated_mcp_tool_output` |
| `afterShellExecution`, `afterMCPExecution`, `afterFileEdit` | As `PostToolUse` | Watch |
| `subagentStart` | As `SubagentStart` | `permission: deny` ends its turn |
| `stop`, `subagentStop` | As `Stop`, when the work is done, not when it was stopped | `followup_message` has it go on, up to `loop_limit` times in a turn (5 when absent) |

Tools are called `Shell`, `Read`, `Write`, `Grep`, `Task` and `MCP:<tool>`. A `preToolUse`, `beforeShellExecution` or `beforeMCPExecution` hook that fails refuses the call, also without `failClosed`.

- Missing in the input: Cursor's version, your email, and the address or command of an MCP server. Use `mcp_server_name`.
- Not supported, and reported: `beforeReadFile`, `preCompact`, `afterAgentResponse`, `afterAgentThought`, `workspaceOpen`, the two for Tab, hooks of type `prompt`, and hooks of a company or a team.

## Where Stewpot differs

| | In Stewpot |
| --- | --- |
| A `PreToolUse` hook that fails or times out | Refuses the call. Claude Code and Codex go on, unless `onFailure` is `block` |
| `allow`, `approve` | No opinion, also from `PermissionRequest`. `updatedPermissions` is ignored |
| `ask`, `defer` | Ask you, also when a rule allows the call. An agent's lead cannot answer |
| A changed input | Is checked again by the other hooks, the deny list, the mode and you. The call is refused when the tool cannot take it, when two hooks want different ones, or when it changes a second time. `PermissionRequest` cannot change it |
| `updatedToolOutput` | Not supported: the hook counts as failed, and the model has the original output. Do not use it to hide secrets; use [masking](masking.md) |
| `transcript_path` | `null`. Use `last_assistant_message` |
| Edits, for hooks of Codex | Come as the fields in the [table](#tool-names), not as a patch |
| Matchers | A plain name is exact. A regular expression that Stewpot cannot read, such as one with a lookahead, matches everything. An `if` it cannot judge counts as fitting |
| Output of `Bash` | In `stdout`, with stderr mixed in, and an `exit_code` |
| Absent fields | `mcp_server`, `background_tasks`, `effort` and other optional ones |
| Environment | `PATH`, `HOME` and the like, and `CLAUDE_PROJECT_DIR`. No variable with a token |
| Order | One after another. What a hook leaves running is ended |
| `asyncRewake` | Runs in the background and wakes nobody |
| On Windows | A hook without `args` runs in `cmd`, not Git Bash |

## Stewpot's own events

`session_start`, `session_end`, `user_prompt`, `pre_model`, `post_model`, `pre_tool`, `post_tool`, `pre_compact`, `subagent_start`, `subagent_stop` and `stop` are an older form. For something new, use the names above.

- Their matchers are globs on Stewpot's tool names, such as `core.*`.
- They answer `{"decision": "reject", "reason": "…", "add_context": "…"}`, or with exit code 2.

Two have no other name: `task_updated`, when a background task starts or ends, and `message_received`, when a message from another session or an event from outside comes in. Nothing waits for them, and their answer changes nothing. Two can run at the same time, so go by the `state` of the task.

## In your own program

A program that uses an SDK can have [its own functions asked](sdks.md#hooks-of-yours) before the calls of a session. A Rust program with the engine in it adds its own with `EngineConfig::hooks`. The same rule holds: they cannot allow.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `hook failed; rejecting: exit code 127: … No such file or directory` | The path of the command is wrong. It is looked up from the project's folder | Write the whole path |
| `This hook runs in Stewpot's sandbox, which may have refused something it needs` | It writes elsewhere or uses the network | Give it that, see [What a hook may do](#what-a-hook-may-do). A hook that hides its errors does not say so |
| `skipped: hook:…: not approved; look at it with stewpot hooks` | It is new, or it changed | Read it, then approve it |
| `not usable: … Stewpot has no such event` | The event is not supported | Use another event of the [table](#events) |
