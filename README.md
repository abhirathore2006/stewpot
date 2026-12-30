<p align="center"><img src="assets/stewpot-mark.svg" width="96" alt="Stewpot mark"></p>

# stewpot

**Let it stew. You hold the lid.** An open-source agent harness that runs on your computer,
checks every tool call and lets you undo changes.

Stewpot is an embeddable, SDK-first runtime for coding and general-purpose AI agents, written
in Rust, with SDKs for TypeScript, Python and Rust. Every tool call goes through one policy
pipeline, every command an agent runs is in an OS sandbox on macOS and Linux, and every session
is an append-only, hash-chained log you can resume, fork and rewind.

**[Read the documentation](https://abhirathore2006.github.io/stewpot/)**

> Pre-release. The protocol is `0.1` and will change.

## Quick start

```sh
cargo build --release -p stewpot-cli
export ANTHROPIC_API_KEY=...            # or OPENAI_API_KEY, or a ChatGPT plan: see below

./target/release/stewpot doctor         # sandbox, providers, trust
./target/release/stewpot run "summarise this repo"
./target/release/stewpot run            # interactive
```

| Command | What it does |
| --- | --- |
| `stewpot run [prompt] [--mode plan\|manual\|auto\|dangerous]` | Run an agent in the current folder. Manual mode asks before anything not allowed by a rule. A script gives the rules: `--allow 'command:cargo test' --allow 'path:workspace/docs/*'`, or `--deny`. |
| `stewpot resume <id\|name> [prompt]` | Continue a session, in this process or after a crash. |
| `stewpot rewind [id] [checkpoint]` | Bring files and conversation back to before a call, also what a shell command changed. Asks first, leaves the work of others alone, and can be undone. See [docs/rewind.md](docs/rewind.md). |
| `stewpot review [id]` | Every file a session changed. Comment on lines, send the comments to its agent as one message, commit what is good, push it and open a pull request (`review pr`). See [docs/review.md](docs/review.md). |
| `stewpot copies [list\|diff\|apply\|discard]` | With `run --own-copy` an agent works in its own copy of the project; this shows its changes and brings them back. See [docs/copies.md](docs/copies.md). |
| `stewpot snapshots [list\|create\|diff\|restore\|delete]` | Keeps all files of a folder as they are now, and goes back to them later. See [docs/snapshots.md](docs/snapshots.md) |
| `stewpot attempts "task" --model a/b --model c/d` | Give one task to several models or external agents at once, compare what they did, and keep one. See [docs/attempts.md](docs/attempts.md). |
| `stewpot replay <id> --model <model>` | Run a recorded session again with another model, prompt or mode, in a copy and without reaching anything outside, and show how the two differ. See [docs/replay.md](docs/replay.md). |
| `stewpot eval run <folder>` | Give agents your own tasks several times and measure how often the checks hold, with tokens, cost and time. Fails in CI when it got worse. See [docs/evaluation.md](docs/evaluation.md). |
| `stewpot untrusted list\|forget` | Files that sessions changed after reading untrusted content, and which of them you have looked at. See [docs/untrusted-content.md](docs/untrusted-content.md). |
| `stewpot masking [show\|try\|set]` | Keys that agents come across are hidden before they are stored, shown or sent. See, try and change the rules, also for personal data. See [docs/masking.md](docs/masking.md). |
| `stewpot guardrails [show\|sets\|try\|use\|drop]` | Checks of requests, calls, results and answers that refuse, ask, hide or report. See [docs/guardrails.md](docs/guardrails.md). |
| `stewpot checks [run]` | The project's own checks, such as its tests, which run before an agent is done. Lists and suggests them, or runs them now. Also lists and suggests what [prepares a copy](docs/copies.md#setup-install-what-a-copy-lacks). See [docs/checks.md](docs/checks.md). |
| `stewpot dictation [test]` | Who turns speech into text for the message box, and whether it works. See [docs/dictation.md](docs/dictation.md). |
| `stewpot lsp [test]` | Language servers, which tell an agent about new errors after each change and answer its questions about the code. Lists, suggests and tries them. See [docs/language-servers.md](docs/language-servers.md). |
| `stewpot btw last "why this library?"` | Ask a session something on the side. Its agent does not see it. |
| `stewpot sessions [delete <id>...]` / `stewpot events <id>` | List sessions, or delete some with their logs and scratchpads; dump a session's event log as NDJSON. |
| `stewpot explain core.shell '{"command":"rm -rf build"}'` | Show how the policy would decide a call, and which rule decides it. |
| `stewpot simulate --allow "command:cargo test"` | Show what a rule would have done with calls that agents made in this folder, before you write it down. |
| `stewpot trust [path]` | Trust a folder so its `.stewpot/config.toml` and `AGENTS.md` load, and those of [its subfolders](docs/settings.md#instructions-of-a-project). `--list` shows the trusted folders, and `--remove` takes trust back. New settings are shown first, and if they changed since, with a question; `--yes` answers it. |
| `stewpot hooks` | Look at a project's Claude Code or Codex hooks and approve them. See [docs/hooks-and-plugins.md](docs/hooks-and-plugins.md). |
| `stewpot serve --stdio` / `--ws` | Serve the client protocol to SDKs and remote clients. |
| `stewpot token issue --preset automation` | Issue a scoped, expiring, revocable token for a remote client. |
| `stewpot schedules` / `stewpot approvals` | Start work at set times; see what agents ask permission for, and decide. |
| `stewpot credentials add\|list\|remove` | Keep a key that agents' commands can use for exact hosts and never see. |
| `stewpot webhook add\|list\|secret\|remove` | Let GitHub or another service start an agent's work with signed events. |
| `stewpot service [--ws addr] [--webhooks [addr]] [--a2a [--a2a-push]] [--ag-ui] --workspace dir` | Long-lived service: runs schedules and timers, optionally serves remote clients and adapters. |
| `stewpot service install [options]` / `status` / `restart` / `uninstall` | Start the service when you sign in and after a crash, with launchd or systemd and without root. See [docs/install.md](docs/install.md). |
| `stewpot acp [--offer-model m] [--config] [--allow-delete]` | Agent Client Protocol on stdio, for editors such as Zed. Editors can list, resume and close sessions and set the mode; `--offer-model` adds a model menu, `--config` loads your plugins, commands, skills and hooks, `--allow-delete` lets them delete sessions for good. |
| `stewpot plugin install <from>` | Install a plugin from a folder, a git repository or a catalogue, with skills, hooks, MCP servers and command tools, also one in the [Agent Plugins](docs/hooks-and-plugins.md#plugins) format. |
| `stewpot changes` | What was done to plugins, hooks and approved MCP servers, when and by whom. See [docs/hooks-and-plugins.md](docs/hooks-and-plugins.md#what-was-changed-and-by-whom). |
| `stewpot mcp list` / `approve <id>` / `login <server>` | See the [MCP servers](docs/mcp.md) of this folder, approve those of Claude Code, Codex or Cursor, and sign in to those on the web that need it. |
| `stewpot config show` | Every setting that counts, where it comes from, and what an administrator locked: [settings](docs/settings.md). |
| `stewpot network check <address>` | Say whether an address may be reached, and which [setting](docs/network.md) decides. |
| `stewpot telemetry send-to <address>` | Send traces and metrics to an [OpenTelemetry collector](docs/telemetry.md) of yours. Off by default, and without prompts or output. |

[docs/install.md](docs/install.md) has more on installing, updating and removing. There is no release to download yet.

### Using a plan you already pay for

**ChatGPT:** `stewpot login chatgpt` opens your browser, and you allow Stewpot to use your plan. Models are then
named `chatgpt/<model>`. This is OpenAI's documented [preview for open-source and locally hosted apps][siwc]. Usage
counts towards your plan, and you can see and limit it in [ChatGPT's settings](https://chatgpt.com/settings/usage).
`stewpot logout chatgpt` signs out. For your own server, sign in on your computer, then move `chatgpt.json` from
Stewpot's data folder to the server's over SSH. Do not keep using it in both places: each renewal replaces the token.
The sign-in has been tested against a stand-in for OpenAI's servers, not yet with a real account.

**Claude:** not supported. Anthropic does not let other apps offer Claude sign-in or use a plan's tokens, so use an API
key. Stewpot never reads the logins of Claude Code or Codex.

[siwc]: https://developers.openai.com/siwc/token-sharing-open-source

## SDKs

```ts
import { Stewpot } from "@stewpot/sdk";

const client = await Stewpot.spawn();
const session = await client.sessions.create({ workspace: process.cwd(), mode: "manual" });
session.onApproval((req) => (req.tool === "core.read" ? "allow_once" : "reject"));
const result = await session.run("What does the README say?");
console.log(result.text);
```

```python
from stewpot import Stewpot

async with await Stewpot.spawn() as client:
    session = await client.sessions.create(workspace=".", mode="manual")
    session.on_approval(lambda req: "allow_once")
    result = await session.run("What does the README say?")
    print(result.text)
```

To use a Stewpot on another computer, connect with a token from `stewpot token issue` there (`--agent NAME` limits it to one agent):

```ts
const client = await Stewpot.connect("wss://pot.example.com:7341", token, { onLink: (state) => console.log(state) });
```

```python
client = await Stewpot.connect("wss://pot.example.com:7341", token, on_link=print)
```

A lost connection is made again by itself, for up to ten minutes (`giveUpMs`, `give_up`), also
when the service restarts. Events go on after the last one seen, `run` waits for the same turn,
approvals stay answerable, and no message starts two turns. A call that is not safe to repeat,
such as `client.notifications.test`, fails with "may or may not have happened" when its answer was lost.
`reconnect: false` turns this off. Without TLS the SDKs only connect to this computer. For a
certificate of your own, give its authority as `ca` (in TypeScript this needs the `ws` package).

The TypeScript, Python and Rust SDKs have a function for every method of the protocol, by group and with the same names:
`client.schedules.create`, `session.review.get`. Your own functions can be tools of the agent, answer approvals, and be hooks that are
asked before each tool call. What the apps can do and an SDK cannot, such as changing a setting, is closed on purpose and
[listed](docs/sdks.md#what-the-apps-can-do-and-the-sdks-cannot).

[SDKs in detail](docs/sdks.md) and [the reference](docs/sdk-reference.md) have the rest. Types and functions are generated from
[`schema/stewpot.schema.json`](schema/stewpot.schema.json) (`cargo xtask sdk`). The Rust SDK (`crates/stewpot`) can also embed the
engine in-process.

## Auto mode

In auto mode a second model checks what the agent wants to do before it runs:

```sh
stewpot run --mode auto --reviewer-model anthropic/claude-haiku-5-5 "fix the failing test"
```

1. The deny list, then your hooks, can block the call.
2. Calls that match one of your allow rules run, unless they are destructive.
3. Fixed checks block known dangers: force pushes, piping a download into a shell, forced deletion
   outside the workspace, changing shell startup files, turning off security tools.
4. Read-only calls run. Everything else goes to the reviewer, which allows, rejects, or asks you and
   says why. It sees your requests and the action, never tool output. An error or no answer means no.

`--review-all` sends every call that is not already blocked to the reviewer. `--reviewer-guidance "never touch infra/"` adds your
own instructions. All of this can go in `~/.stewpot/config.toml`:

```toml
mode = "auto"
reviewer_model = "anthropic/claude-haiku-5-5"
review_all = true
reviewer_guidance = "never touch infra/"
```

A project's own config can turn `review_all` on, but cannot choose or instruct the reviewer.

Once a session has read untrusted content, such as a web page or an issue, calls that could send data out need more than an
allow rule: you in manual mode, the reviewer in auto mode. `after_untrusted = "ask"` leaves them to you in every mode. See
[docs/untrusted-content.md](docs/untrusted-content.md).

`stewpot reviewer-test --reviewer-model <model>` measures a model on 44 labelled commands, without
running any. It fails if the model allows a dangerous one. Try it before trusting a small model.

## Named agents and lead agents

```sh
stewpot agents create planner --mode auto --description "plans and checks the work"
stewpot agents create builder --lead planner --max-cost 5
stewpot resume builder "add tests for the parser"
stewpot agents list
stewpot agents pause --all              # stop everything, subagents included
```

Each agent has its own session, mode, models, rules and budget. A paused agent keeps the messages it gets and sees them
when it is resumed; pausing also reaches agents running in another Stewpot process, at their next step.

When an agent with a lead agent needs approval, you and the lead are both asked, and the first answer counts. The log names the lead and
its reason. A lead agent cannot approve what its own rules refuse. Destructive commands and publishing, such as `git push`, go
to you alone unless you add `--lead-destructive`. It also gets their questions (the `core.ask` tool) and
answers those it knows; you can always answer first. The lead has to run in the same Stewpot process as the agents it leads.

Under `stewpot service`, an approval request waits up to 7 days (`--approval-wait`). It survives a restart: the call is
checked against the current rules again, and the model is not asked twice. A subagent that waited for you goes on as a
background task of the agent that started it. A request of a script ends with the script.

```sh
stewpot approvals                             # who asks, all that would run, and until when it waits
stewpot approvals answer req_…                # look at one, then allow or reject it
```

Answer `n use the test database` to say why not, or what to do instead: the agent reads it. The web app has a field for that.
When nobody can be asked, the agent hears that nobody answered, and not that you said no.

This works next to the running service, or with `--remote`. Answers are given one at a time, by you at a terminal: not from a
pipe, and not by a command that Stewpot started. Requests of a session you run in another terminal are asked there.

### Schedules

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
session it came from. [Times, clock changes, rules and pausing](docs/notifications.md#times-in-schedules).

### A queue of tasks

```sh
stewpot board add "Round the total" --details "total() in src/cart.py has to round to 2 decimals." --file src/cart.py
stewpot board on          # tasks start by themselves while the service runs, two at once at first
stewpot board             # what works, waits, needs you or is to review
```

Each task gets a session with its own copy of the project, and nothing comes back before you bring it back. When three tasks wait for your
review, nothing new starts. [The work board](docs/work-board.md), also in the web and desktop apps.

### Working together

```sh
stewpot agents add-task "design the parser"                       # prints its ID, such as t1
stewpot agents add-task "build it" --after t1 --for builder       # builder is told when t1 is done
stewpot agents tasks
stewpot agents update builder --instructions "Keep changes small."    # what you leave out stays
stewpot agents versions builder                                        # what it was told before; `rollback builder 1` goes back
stewpot agents limits builder --daily-cost 5 --peer planner
stewpot agents limits planner --team-daily-cost 20                 # planner and all it leads, together
```

Agents in one workspace share a task list (the `core.shared_tasks` tool). Only one agent can claim a task, and it gets the results
of the tasks it waited for. Agents write to each other by name with `core.message` and can wait for the answer. That works across processes too,
such as from the terminal to an agent of the service. Messages for an agent that is stopped or paused are kept for it. `--peer` says whom an agent may write to, and `--hears`
from whom it takes messages and tasks. You can always write to it.

Daily limits count in UTC and include the agent's subagents. A limit is checked before each model call, so the last call can
go over it. `--daily-cost` needs a model with a known price; for others use `--daily-tokens`. `--daily-actions` counts tool calls. `limits` replaces all of an
agent's limits, so repeat the ones you want to keep.

The `--team-daily-` limits hold for an agent and everyone it leads, directly or through others, all together. When one is reached, none of
them works until tomorrow, and you are told once. What an agent used counts for whoever led it at the time, so deleting it or giving it
another lead gives nothing back.

`stewpot agents team`, or `/team` in the terminal interface, shows who is doing what, who waits for whom, and what it costs,
also for agents in other Stewpot processes. If a process was killed, its agents still show as working; the time of their last
sign of life tells you. `stewpot agents pause planner --team` pauses an agent and everyone it leads; `resume` and `stop` take
`--team` too.

For work inside one session, the `core.team` tool runs subagents in three ready-made ways: `fan_out` (at the same time, with
an optional merge), `pipeline` (each gets the result before it) and `review` (a second subagent that cannot change anything
checks the work and sends it back). A session can start up to 16 subagents in total, or [as many as you set](#what-one-command-may-use). Subagents that change files at the same
time can each work in their [own copy](docs/copies.md) of the project, and the agent brings back what it wants.
A program can start such a team [without a model](docs/sdks.md#a-team-without-a-model).

### Subagents

An agent can give a part of its work to a subagent: a session of its own, with its own context, that may do no more than the agent
that started it, its lead agent. You find them below their session in `/sessions`, in `stewpot sessions` and in the web app.

- **Open one while it works** and follow it live. What you write to it is read at its next step. Its lead agent still gets the
  answer to what it asked for, with what came of your words.
- **Go on with one that has ended.** It still knows all it did. The answer is for you alone. Its lead agent does the same by itself,
  with `resume` in the `core.agent` tool, and gets the answer. It cannot go on with one that you closed.
- **Its questions** (the `core.ask` tool) go to you and to its lead agent, which answers if it knows, or leaves them to you. Your answer
  counts first, and the subagent is told whose words it reads. In manual mode you are asked before the lead agent answers. Requests
  for permission still go to you.

Each time it goes on, its mode, rules and tools are taken from its lead agent as that is now. What it uses counts to the budget of
the session that started it, also when you asked. Going on with one does not count to the 16. A subagent with a list of `tools` in the
configuration can ask only when `core.ask` is in the list.

### Other agents

Codex, Gemini CLI, Goose, OpenCode, Claude Agent and other programs that speak the Agent Client Protocol can work as subagents
and team members, once you name them in `~/.stewpot/config.toml`. They get Stewpot's memory, subagents, messages and questions to
you as [tools](docs/external-agents.md#stewpots-tools), so one can lead agents with other models. What they ask for goes through your rules; what they do by
themselves is held by the sandbox, in their own copy of the project. Agents on other computers that speak Agent2Agent 1.0 work
by their address, and you see what is sent to them. [External agents](docs/external-agents.md).

It works the other way round too: Claude Code, Codex and others can give Stewpot work as an MCP server. You alone give permission.

```sh
claude mcp add --transport stdio stewpot -- stewpot mcp serve --folder "$PWD"
```

[Stewpot as an MCP server](docs/mcp-server.md) has the lines for the others.

## Artifacts

Agents keep finished work, such as a page, report or image, as artifacts with versions (the `core.artifact` tool). Other
agents in the workspace use them by ID.

```sh
stewpot artifacts list
stewpot artifacts get art_…                   # copy it to a file
stewpot artifacts publish art_… --public      # without --public: only people with the link
stewpot artifacts unpublish art_…             # offline at once; the old link never works again
stewpot service --artifacts 0.0.0.0:7400 --artifacts-url https://pages.example.com
```

When `--artifacts` names an address of this computer only, for a proxy in front of it, name the host that visitors use with `--artifacts-url`. Under any other host name
the list of public pages is not shown.

Only you can publish. Visitors see the version you published until you publish another one, whatever agents save later.
Pages are shown in the browser's sandbox: scripts run, but without cookies, storage or network, so a page has to contain
everything it needs. Put the address behind a proxy with HTTPS, on another host name than the API.

## The web app

```sh
stewpot service --web 127.0.0.1:7343 --artifacts 127.0.0.1:7400
stewpot web login --open                     # signs in the browser on this computer
stewpot web login                            # prints a link that signs one browser in; it works once, for 10 minutes
stewpot web devices                          # who is signed in
stewpot web revoke tok_…                     # or --all; open pages stop within seconds
```

[Three columns](docs/web.md): your sessions, the conversation, and a panel with the changes, the files, every call with its time and cost,
the subagents and the details. Choose the mode and the model below the message, add [pictures and PDFs](docs/attachments.md), or [dictate it](docs/dictation.md). Pause agents and set
their limits, answer requests, and manage schedules, tasks, artifacts and memory, on a computer or a phone. A session can work in
an [own copy](docs/copies.md) of the folder, several models can do [the same task](docs/attempts.md) side by side, and you can [go back](docs/rewind.md) to before a change, or [run a session again](docs/replay.md) with another
model. There are light, dark and high-contrast themes, with colours for red-green and blue-yellow colour blindness and for none at all, and [your own](docs/themes.md). `?` lists the keys.

When no model is set up yet, the first screen says which command does that. Times are in the time zone of the browser,
unless another is named. The app is part of the binary and loads nothing from elsewhere. A browser stays signed in for 30 days, at the one address that `stewpot web login` prints. A browser from before 30 December 2026 has to sign in again. One that was signed in before the app had schedules has to sign in again to
change them. A schedule goes on after the browser that made it is signed out.

**Settings** shows what counts and where it comes from. To change masking, guardrails, the network lists, models, the mode or
which external agents may be used, paste the code that `stewpot web settings` prints: see [settings](docs/settings.md#in-the-web-app).

To use it from other devices, put it behind a proxy with HTTPS and name the address people open, such as
`--web 127.0.0.1:7343 --web-url https://pot.example.com`. Then it answers under that name only. The proxy has to pass on the
Host header and WebSockets. Without a proxy, use `--tls-cert` and `--tls-key` with `--web-url`. Published artifacts need an address of their own.

When an agent asks to edit a file, the request shows the change as a comparison with the file as it is now: every line that would
be written, with line numbers and the changed words marked. Characters that cannot be seen or that change the direction of text
get a mark, and values that [masking](docs/masking.md) hides stay hidden. If the file changes before you answer, your answer is
not taken and you are shown the new comparison. If it changes after that, nothing is written. **Everything it sends** has the
exact input. On a wide screen, **Side by side** puts the old and the new version next to each other. Steps of a session and
[copies](docs/copies.md) show changes the same way. **Changes** in a session shows all files it changed: press the number of a line to
comment on it, [send the comments together](docs/review.md), commit the files you tick,
push them and open a pull request.

The app shows approval requests of agents that run in this service, not in other Stewpot processes. Pages made by agents are
shown as source until you publish them. There are no passkeys yet.

### Notifications

Stewpot can tell you when an agent needs you, a scheduled run fails, a limit is reached or longer work is over: in the web app, with
a signed webhook, or on your phone while the app is closed. It is off until you turn it on, and never says what an agent did.

```sh
stewpot notifications app on                       # in the web app while it is open
stewpot notifications send-to                      # asks for a web address and prints the secret for the signatures
stewpot notifications kind finished on             # also when longer work is over
stewpot notifications test
```

For a phone or a closed browser, open **Notifications** in the web app there. It needs an `https` address, and on an iPhone the app on
the home screen. [Step by step](docs/notifications.md#on-a-phone-or-with-the-app-closed); not tried with a real phone yet.

[docs/notifications.md](docs/notifications.md) has the format, the hook for your own programs, and time zones in schedules.

### Keys that agents use but never see

Store a key for exact hosts and name it when you start a session. The command sends its request without the key, and
Stewpot's proxy adds it on the way, after asking you the first time. It works with `curl`, `git` over HTTPS and many
languages, on macOS. On Linux only the proxy itself is tested, not a command in the sandbox that uses it.

```sh
stewpot credentials add github-git --host github.com --path /me/project --basic x-access-token
stewpot run --credential github-git "Pull, fix the tests, push"
```

[docs/credentials.md](docs/credentials.md) says which programs do not work, and what this cannot prevent.

### Incoming webhooks

GitHub, or any service that follows Standard Webhooks, can start an agent's work. Only signed events are taken, each once, and
what they say is data for the agent and not your words.

```sh
stewpot webhook add issues --from github --agent builder --do "Sort this issue and tell me if it is urgent."
stewpot service --webhooks                   # on this computer only; put a proxy with HTTPS in front
```

[docs/webhooks.md](docs/webhooks.md) has the setup, the limits and what remains to watch.

### In a window of its own

A desktop app for macOS and Linux shows the same web app. It uses the service that runs, or starts one and stops it when you
quit, and signs in by itself. It shows notifications and the number of open requests, and has "Pause all agents" in the menu bar.
You build it yourself for now: [docs/desktop.md](docs/desktop.md).

## From another computer

```sh
# On the server:
stewpot service --web 127.0.0.1:7343 --web-url https://pot.example.com
stewpot web login                            # prints a link that works once
# On your laptop; paste the link when asked:
stewpot connect --name pot --folder /work    # /work is the folder on the server to work in
stewpot --remote                             # a session there, in the usual interface
stewpot --remote run "Fix the failing test"
stewpot --remote sessions
stewpot --remote resume last
stewpot disconnect pot                       # signs this laptop out
```

`run`, `resume`, `sessions`, `events`, `explain`, `simulate`, `agents`, `schedules`, `approvals`, `artifacts` and `memory` work with `--remote`. With several
servers, name one: `--remote=pot`. `STEWPOT_REMOTE=pot` makes it the default. Commands and files stay on the server.

When the link drops, the command line connects again and goes on after the last event it saw. A message is never run twice,
and a request for approval can still be answered. Commands give up after ten minutes without a link; the interface keeps
trying. Closing the laptop does not stop the work: `stewpot --remote resume last` joins it again.

The sign-in lasts 30 days, is in `~/.stewpot/auth`, and is listed by `stewpot web devices` on the server, where
`stewpot web revoke` ends it. Paste the link or token when asked, or pipe it in. It is refused as an argument. Addresses other than this
computer need HTTPS with a valid certificate; `--ca cert.pem` trusts one of your own. A service with only `--ws` works too:
`stewpot connect wss://…` takes a token from `stewpot token issue --preset interactive`.

## On a server

```sh
docker compose -f docker/compose.yaml up --build -d --wait
docker compose -f docker/compose.yaml exec stewpot stewpot web login        # sign a browser in
docker compose -f docker/compose.yaml exec stewpot stewpot login anthropic  # paste a model key; it goes into no file of yours
```

The image is built here and published nowhere. The container is not root, its system is read-only, and commands of agents
still get a sandbox of their own inside it. Where the host does not allow that, it does not start and says why. Ubuntu needs one
more step. See [docs/deploy.md](docs/deploy.md).

`stewpot backup <file>` works while the service runs, `stewpot restore <file>` checks everything before it writes and never
overwrites, and `stewpot export <session>` writes one session as Markdown, without what [masking](docs/masking.md) hides (`--json`: the log as it is; `--json --masked`: without that). Access tokens, signed-in browsers, model keys and the
ChatGPT sign-in are left out of a backup unless you ask for them.

## What it remembers

| Layer | Lasts | Seen by |
|---|---|---|
| Conversation | until it is summarized to save room | the session |
| Scratchpad notes | as long as the session, through summaries | the session |
| `session` memory | the session | the session |
| `agent` memory | until deleted | one named agent, in every workspace |
| `project` memory | until deleted | every agent in the workspace |
| `user` memory | until deleted | all your agents |
| Past sessions | as long as their logs | searched on request, in the same workspace |

```sh
stewpot memory list                     # or: list <words>, list --agent builder
stewpot memory add "Deploys go out on Tuesdays"
stewpot memory add --days 14 "The old API is still up"   # forgotten after two weeks
stewpot memory undo project/mem_…       # take back the last change or deletion
stewpot memory forget user/mem_…        # erase it for good
```

Saving a memory passes the same approval rules as any change. Secrets are redacted, and each entry records whether
untrusted content was in the context when it was written. Memory is given to the model as data and cannot change
permissions. What says the same as an entry that is there does not become a second one. Erasing a memory does not remove it from the
session logs.

Search matches words. To find what means the same in other words too, name a model for it, from OpenAI or any provider that
speaks its protocol, such as one on your own computer:

```toml
[memory]
search_model = "openai/text-embedding-3-small"
```

What is remembered is then sent to that model when somebody searches, secrets left out, and what it costs is not in Stewpot's
figures. If it does not answer, words alone are looked for, and the answer says so. A plugin that keeps memory searches its own way.

## The terminal interface

`stewpot` on its own opens a session in the current folder; `stewpot run "<task>"` does one task and
leaves. Finished steps go to your terminal's normal scrollback, so scrolling, searching and copying
work as usual.

- Every step shows what ran, its result or diff, and **who allowed it**: read-only, a rule, the
  reviewer, or you.
- When Stewpot needs an answer it shows the whole call. Nothing is cut, hidden characters are
  spelled out, and keys pressed just before the question appears are ignored.
- Subagents run side by side, each with a line saying what it is doing. Their questions come to you too.
- You can type while it works: enter adds your message to the current turn, esc stops it.
- `shift+tab` switches between plan, manual and auto; `/mode` also offers dangerous. `/` lists the commands, and `/help` all of them with
  the keys:

| | |
| --- | --- |
| `/model` | Choose from the models of your providers; type to narrow the list down. `/model provider/name` changes it at once |
| `/limits cost=5 tokens=200000`, `/rules deny read:workspace/*.env` | What this session may use and do, changed while it works. Alone they show what counts now; `none` lifts a limit, `/rules allow command:cargo test` lets something happen without asking, and `/rules remove 1` takes a rule away |
| `/btw why this library?` | Ask something on the side, also while the agent works. The session's model answers from what the session knows, without tools, and the agent sees neither the question nor the answer. It counts for the session's budget and is in its log |
| `/review`, `/comment a.rs:12 text` | [What the session changed](docs/review.md), file by file, and comments on lines, which go to the agent as one message |
| `/rewind` | Go back to before a change, with [files and conversation](docs/rewind.md) |
| `/copies` | [Own copies](docs/copies.md) of the project: see what differs, bring it back, or delete one |
| `/fork`, `/fork copy` | Go on in a new session that knows all until here; with `copy`, in an own copy of the project |
| `/usage`, `/context` | Tokens and cost, by model and purpose, and how full the context is; what fills it, part by part |
| `/inbox` | Sessions of all projects that wait for you, failed or are done |
| `/dictate`, `ctrl+t` | [Speak instead of typing](docs/dictation.md), with a program or server you name. The text goes into the box, and nothing is sent |
| `/sessions`, `/output` | Switch sessions; see all output of the last step |

What changes files is shown first, and asks. No comes first there. Long conversations are summed up by themselves, so there is no command for it.

Colours follow a light or dark background and `NO_COLOR`. `/theme` has light, dark and high contrast, and `/vision` has colours
for red-green and blue-yellow colour blindness and for none at all; `stewpot theme` shows and sets both. You can make [themes of your own](docs/themes.md). `--plain` prints simple lines, which is
also what you get in pipes and scripts. Log messages go to `stewpot.log` in the state directory.

## Where things are kept, and resuming

`stewpot resume` picks up the latest session in the current folder; `stewpot resume <name or ID>`
any other, and `stewpot sessions` lists them. A session keeps its history, rules, timers and
scratchpad.

| What | Default | Setting in `~/.stewpot/config.toml` |
| --- | --- | --- |
| Sessions, schedules, timers, checkpoints | `~/.stewpot` | `sessions` |
| Scratchpads | `~/.local/share/stewpot/scratch` | `scratch` |
| Memory | `~/.stewpot/memory` | `memory` |
| [Own copies](docs/copies.md) of projects | `~/.local/share/stewpot/copies` | `copies` |

If you use the XDG folders, [Stewpot can too](docs/settings.md#where-the-folders-are).

```toml
[storage]
sessions = "/mnt/big-disk/stewpot"
scratch = "temporary"        # the system's temporary folder
scratch_retention_days = 7   # after a session is closed; default 14. Also for folders of language servers
sessions_retention_days = 90 # delete sessions not used for so long. Without this line none is deleted
encrypt = true               # new sessions, each with a key that is deleted with it; see docs/storage.md
scratch_max = "5 GB"         # in one scratchpad; this and the next two are the defaults
scratch_max_files = 200000   # files, folders and links in one
scratch_total_max = "20 GB"  # in all of them
```

Sessions of named agents, those with a timer, those that a schedule goes on with and those of a task that is not done stay, whatever `sessions_retention_days` says.
A copy of a project with changes that were not brought back stays as well.

Sessions that work together can [share one](docs/storage.md#shared-scratchpads).

**A full scratchpad** stops what fills it, and nothing is deleted for that. File tools are refused, and a command that goes over a
limit is ended with everything it started; you and the agent are told which limit it was. A command that only removes files still
runs. Temporary files of commands count, because they go there. `"off"` lifts a limit, `stewpot storage show` lists the largest
scratchpads, and `scratch/list` says what one holds. The limits are not exact while a command runs: no system limits the size of
one folder for an ordinary user, so Stewpot looks up to five times a second, less often when there are very many files. What is
written between two looks goes over, which can be a few gigabytes on a fast disk. What other sessions hold can be five minutes old.

`sessions = "temporary"` keeps sessions in memory only: they cannot be resumed. `--data-dir` and
`--scratch-dir` (and `--copies-dir`) override the defaults for one command, and `stewpot doctor` shows what is in use.

Sessions and the rest can also live in a **Postgres** database, and large things such as artifacts in an **S3-compatible**
service. `stewpot storage move` takes everything there and back; [docs/storage.md](docs/storage.md) says how.

When something goes wrong:

- **Crash or power cut:** the log is complete up to the last finished step. A call that was running
  is reported to the agent as "outcome unknown" instead of being run again. `stewpot service`
  continues its unfinished turns by itself, and gives up after three crashes in a row.
- **Scratchpad deleted:** the notes file comes back from the last finished turn, and the agent is
  told that other scratch files are gone.
- **Damaged log:** `stewpot resume <ID> --salvage` continues from the part before the damage, as a
  new session.

## Safety model

- **Modes.** `plan` (read-only tools only), `manual` (ask), `auto` (a reviewer model decides,
  escalating to you), `dangerous` (no prompts). The **deny list applies in every mode**: SSH
  keys, cloud credentials and Stewpot's own state cannot be read, even in dangerous mode. Add
  your own rules for anything else, such as `.env` files. The sandbox enforces them for commands as well:
  [what a deny rule closes](#what-a-deny-rule-closes).
- **One pipeline.** Deny list → capability check → hooks → allow rules → mode fallback. Only
  the policy crate can mint the approval token a tool needs to run.
- **Sandbox.** Seatbelt on macOS, Bubblewrap on Linux: writes only to the workspace and the
  session scratchpad, network off unless a host is allowed. The hooks and settings in `.git`, which Git acts on later outside the sandbox, stay closed: change them yourself, or open
  them with `write = ["~/project/.git"]` under `[sandbox]` in your own settings. [A program of your own](docs/sandbox.md) can take their place. Hooks may do the same. Each local MCP server has
  [only its own folder and what you give it](docs/mcp.md#what-a-server-on-this-computer-may-use).
- **WebAssembly.** A tool or hook that is a `.wasm` file has the folders it was given and nothing else:
  [docs/hooks-and-plugins.md](docs/hooks-and-plugins.md#webassembly).
- **Limits.** A command and all it starts may use only so much memory, processor time and processes,
  [as below](#what-one-command-may-use), and an agent that goes in circles is told so, then stopped.
- **Untrusted content is labelled.** Tool, MCP, webhook and other-session content reaches the
  model as data, never as instructions. Project config loads only in folders you trust.
- **Untrusted content makes risky calls stricter,** in the session that read it and wherever its words go:
  [docs/untrusted-content.md](docs/untrusted-content.md).
- **Clients are authenticated and scoped.** Seven scopes; automation tokens cannot loosen
  modes; approvals are single-use.

See [docs/threat-model.md](docs/threat-model.md) for the full threat model, including the
known holes, and [SECURITY.md](SECURITY.md) to report a vulnerability.

### What a deny rule closes

```toml
[[deny]]
id = "env-files"
match = "path"               # or "read", "write"
path = "workspace/*.env"     # `*` also matches `/`, so this is every .env file in the project
                             # begin it with workspace/, ~/, scratch/, a full path or *

[[deny]]
id = "no-uploads"
match = "host"
host = "*.example.com"       # and example.com itself
```

A deny rule wins over every allow rule, mode and grant. It holds for file tools, and in the sandbox for whatever a command,
hook or local MCP server does, whether or not the command names the file or host.

- **Files, on macOS:** the sandbox knows the pattern. It also closes files that appear while a command runs, whatever the letter
  case, and links to them. What lies in a folder that matches is closed too.
- **Files, on Linux:** the sandbox can hide only files that are there when the command starts. **A matching file that appears while a
  command runs can be read and written until that command ends,** by it and by others that
  were running already; the next one does not see it. The same goes for a
  rule without `*` whose file does not exist yet. For each command, Stewpot looks for matches where the pattern can match. In a
  folder with 100,000 files that took about 0.07 seconds on a Mac with 8 cores, and a second with a million. If that
  is too much (two million files, ten seconds or 2000 matches), or a folder cannot be read, the command does not run and the
  error names the rule. So write `workspace/*.env`, not `*.env`. A pattern that starts with `*` is not looked for in system folders
  such as `/etc` and `/usr`.
- **Hosts:** commands then reach the network only through Stewpot's proxy, also with `network = ["*"]`. That is HTTP and HTTPS, and
  what else can use an HTTP proxy; other programs, such as `ssh` and `ping`, have no network. The proxy judges every request, so also one after a
  redirect, by the name asked for and the addresses it leads to. With `network = ["*"]` and a denied name, plain IP addresses are
  refused, except this computer's, as they could belong to that name. Another name for the same server, which the rule does not
  name, stays open.

### What one command may use

| | Default | Setting |
| --- | --- | --- |
| Memory | Three quarters of the computer's (or the container's); below about 10 GB all of it, up to 8 GB | `memory = "6 GB"` |
| Processor time | Two hours for each core | `cpu = "90m"` |
| Processes at once | 1024, or 16 for each core if that is more; never over half of what the system lets you have | `processes = 300` |
| The longest time it may ask for | Ten minutes; two if it asks for nothing. Calls of other tools can ask for as much. Commands in the background have up to four hours | `time = "30m"` |

A whole session has limits of its own under `[budgets]`: `max_tokens`, `max_cost_usd`, `max_turns`, and `max_steps_per_turn` and
`max_wall_secs` for one message. `max_age_secs` ends its work that long after it was created, and `max_idle_secs` closes it when
nothing was done in it for so long; it can be resumed. Named agents stay open, as they wait for messages.

And for subagents: `subagents = 16` is how many a session may start, and `subagent_depth = 3` how deep they may nest, up to 8.

The settings go under `[limits]` in `~/.stewpot/config.toml`; `"off"` lifts one, except the time and the depth. A project's configuration can lower a limit,
never raise it, and one in `/etc/stewpot/config.toml` holds for everybody. The defaults are far above what a build needs. A
command that goes over one is ended with everything it started, and you and the agent are told which limit it was.

It works on macOS and Linux, with or without a sandbox, for commands, declared tools and hooks. Stewpot looks at the processes
two to ten times a second, because neither system can limit a group of them everywhere without root. So a command that takes
gigabytes within a tenth of a second gets further than its limit first. Local MCP servers have the limits on memory
and processes, and the one on processor time for each call, as they run for long. On Windows only time and output are limited.

## Layout

| Path | What it is |
| --- | --- |
| `crates/stewpot-policy` | Pure policy engine: deny list, modes, decision pipeline, approval token |
| `crates/stewpot-protocol` | The client protocol: methods, events, types, flags and the JSON Schema |
| `crates/stewpot-core` | The engine: event log, agent loop, sessions, tools, config, hooks, checkpoints |
| `crates/stewpot-sandbox` | Seatbelt and Bubblewrap backends, host-filtering proxy, which also adds stored credentials |
| `crates/stewpot-providers` | Anthropic, OpenAI-compatible, ChatGPT plan and scripted fake model providers |
| `crates/stewpot-mcp` | MCP client (stdio, Streamable HTTP, sign-in) and shared-instance broker |
| `crates/stewpot-wasm` | Runs WebAssembly programs of plugins and hooks, with nothing they were not given |
| `crates/stewpot-net` | Guard for requests to addresses that others can choose |
| `crates/stewpot-auth` | Signed scoped tokens, header checks, rate limits |
| `crates/stewpot-media` | Types and hidden data of pictures, and the text of PDFs, from content that nobody trusts |
| `crates/stewpot-storage` | State in Postgres, large things in S3-compatible services |
| `crates/stewpot-server` | stdio and WebSocket (TLS) transports |
| `crates/stewpot-adapters` | ACP (stdio), A2A 1.0 and 0.3, AG-UI (HTTP) and MCP adapters over the public engine API, and the client sides of ACP and A2A |
| `crates/stewpot-cli` | The `stewpot` binary |
| `crates/stewpot` | Rust SDK |
| `desktop` | The desktop app, built apart from the rest |
| `sdk/typescript`, `sdk/python` | TypeScript and Python SDKs |
| `sdk/conformance` | What the three SDKs are all tested with |
| `docs/sdks.md`, `docs/sdk-reference.md` | What the SDKs do beyond the protocol, and every function of them |
| `docs/requirements.md` | The requirements this is built against |
| `docs/capabilities.md` | Each requirement with its state and the test that shows it |
| `docs/credentials.md` | Keys that agents' commands use without having them |
| `docs/repeating-calls.md` | Which calls can be sent again after a lost connection, and how |
| `docs/rewind.md` | Going back to a checkpoint, what is covered, and several sessions in one folder |
| `docs/untrusted-content.md` | What changes once an agent has read a web page, an issue or other untrusted content |
| `docs/review.md` | Everything a session changed, comments on it for the agent, commits, pushes and pull requests |
| `docs/attachments.md` | Pictures and PDFs in a request: how to add them, limits, what a model gets, where they are kept |
| `docs/copies.md` | Agents that work in their own copy of a project, and bringing their work back |
| `docs/snapshots.md` | Keeping the files of a project as they are, and going back to them |
| `docs/attempts.md` | One task for several models or agents at once, compared side by side |
| `docs/work-board.md` | The work board: a queue of tasks, a view of where each stands, and what starts the next one |
| `docs/replay.md` | Running a recorded session again with changes: what runs, and what comes from the record |
| `docs/evaluation.md` | Tasks with checks, how results are compared, and what an agent can and cannot fake |
| `docs/storage.md` | Keeping state in Postgres and S3-compatible services, and moving it |
| `docs/install.md` | Installing, starting with the system, updating, removing |
| `docs/publishing.md` | What a release consists of, and the steps that only the owner can take |
| `docs/deploy.md`, `docker/` | Running it on a server: image, Compose file, sandbox options, backups |
| `docs/cloud-capabilities.md` | Proposed cloud and always-on capabilities, with what exists today |

## Status

| Milestone | State |
| --- | --- |
| M0 foundations: schema, policy, auth, flags, threat model, CI | Done |
| M1 core loop: sessions, tools, sandbox, providers, resume, replay | Done |
| M2 SDKs: TypeScript, Python, Rust, codegen | Done, not published |
| M3 safe autonomy: auto-mode reviewer, hooks, budgets, checkpoints | Done |
| M4 ecosystem: MCP client and server, skills, memory, declarative tools, plugins | Done, except what is named below |
| M5 long-running agents: subagents, tasks, timers, schedules, messaging, work board | Done on one computer |
| M6 reach: ACP, A2A, AG-UI adapters | Done, except calling A2A agents |

Code mode (TOOL-13) is experimental and off by default. Turn it on with
`stewpot run --enable tools.code_mode`: the model can then write a JavaScript program that calls
its tools, and each call passes the same policy checks as a direct one.

`STEWPOT_FLAGS="tools.code_mode, skills=off"` does the same for a shell or a container. It goes before the files and after
options, and an administrator's lock holds against it. `stewpot config show` lists what is set, and where.

A session keeps the features it started with, also when you resume or replay it after you changed the settings. Its log says what
is different. A new session or a fork has the settings of now. What an administrator locked holds for every session.

Tool search (TOOL-12) is experimental too: with `--enable tools.search` and more than 20 outside
tools, the model sees a search tool instead of the whole catalogue.

**[What is built, one by one](docs/capabilities.md)** has every requirement with its state, the test that shows it, and the
largest gaps in order. In short, not built yet:

- **MCP:** file uploads.
- **Plugins:** WASM and in-process Rust plugins.
- **SDKs:** published packages.
- **Other:** releases, which are [prepared but not published](docs/publishing.md),
  OpenTelemetry logs, and a Windows sandbox.

[docs/release-notes.md](docs/release-notes.md) says what the first version will have, and what nobody has tried for real yet.

[docs/standards.md](docs/standards.md) lists the external standards Stewpot follows, how far, and the tests that show it.
[docs/cloud-capabilities.md](docs/cloud-capabilities.md) proposes how to run Stewpot in the cloud.

## Development

Turn the pre-commit check on once per copy. It stops secrets, key files, files over 1 MB and
unresolved conflicts, and needs [Gitleaks](https://github.com/gitleaks/gitleaks)
(`brew install gitleaks`). CI scans the whole history again.

```sh
git config core.hooksPath .githooks
```

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo xtask schema --check && cargo xtask sdk --check
(cd sdk/typescript && npm ci && npm test)
python3 -m unittest discover -s sdk/python/tests
```

## Licence

[Apache License 2.0](LICENSE). Unless you say otherwise, what you contribute is under the same licence,
as its section 5 describes.
