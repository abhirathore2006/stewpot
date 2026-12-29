# Plugin development

A plugin is a folder with a manifest that names the parts it adds to Stewpot.

**Applies to:** plugins with a `stewpot-plugin.toml`. For the shared format with a `plugin.json`, see [Agent Plugins](#agent-plugins).

## Start a plugin

1. Make a folder with parts that work. The programs are in Python; any other language does too.

   ```sh
   stewpot plugin new acme --with tool,panel
   ```

   ```text
   acme has:
     stewpot-plugin.toml
     bin/count
     bin/program
   ```

2. Try it. The command shows what the plugin wants, asks, and loads a copy for new sessions. It loads it again after each change. Ctrl-C ends that.

   ```sh
   stewpot plugin dev ./acme
   ```

   > **Warning: loss of protection.** While `dev` runs, whatever is in this folder runs with these permissions, also when an agent changed it. It asks again only when the plugin wants more or its manifest changes in more than its texts.

3. Look for mistakes.

   ```sh
   stewpot plugin check ./acme
   ```

   It ends with `It can be installed.`, or says what is wrong and fails. Before that it names what others would trip over, such as files that Git does not have.

4. [Sign it](#sign-a-plugin), if others get it, and give them the folder or the address of its repository.

`--with` knows these parts, separated by commas:

| Kind | Parts |
| --- | --- |
| Files | `command` (the default), `skill`, `subagent`, `theme`, `models` |
| A program for each call | `tool`, `hook`, `guardrail`, `check`, `language-server`, `mcp-server`, `external-agent` |
| One [program that goes on running](#a-program-that-goes-on-running) | `program`, `served-models`, `panel`, `page`, `channel`, `speech`, `memory`, `telemetry` |

A draft is gone when `dev` ends, with its settings, keys and data. It cannot take the place of an installed plugin: uninstall that first.

## What each part may use

With `api_version = 2`, a `stewpot-plugin.toml` says for each tool, hook and server what that one needs:

<!-- file: stewpot-plugin.toml -->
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

## Settings

`[settings.NAME]` asks the user for a value. Each has `about`.

| `type` | Value |
| --- | --- |
| `text`, `switch` | Words; on or off |
| `number` | With `min` and `max`, if you like |
| `choice` | One of `options` |
| `host` | A host the user chooses. One inside the user's network needs `internal = true` |
| `secret` | A key. Stewpot adds it to HTTPS requests to `hosts`, in the header `authorization` or the one named by `header`, for its `paths` and `methods`. The variable in `env` holds a word in its place |

`optional = true` lets the parts load without a value. `default` gives one, but not for a host or a secret. `${settings.NAME}` puts the value into arguments, and a host also into `network`, `hosts` and the `url` of a server. No shell reads it.

## WebAssembly

A command that ends in `.wasm` is a WebAssembly program, which Stewpot runs itself. It is the same file on every system and processor, and it can do less than
any other program:

<!-- file: stewpot-plugin.toml -->
```toml
[tools.count]
description = "Counts words"
command = ["${PLUGIN_ROOT}/count.wasm", "{path}"]
effect = "read_only"
paths = { path = "read" }
permissions = { read = ["workspace"] }
input_schema = { type = "object", properties = { path = { type = "string" } }, required = ["path"] }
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

## Themes and commands

<!-- file: stewpot-plugin.toml -->
```toml
[themes.dusk]
file = "themes/dusk.toml"

[commands.release]
file = "commands/release.md"
```

A [theme](themes.md) is called `acme.dusk`, a [command](commands.md) `/acme.release`. The install lists them, and refuses a plugin with one that cannot
be used. A theme changes nothing before you choose it.

## Guardrails, checks and language servers

<!-- file: stewpot-plugin.toml -->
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

## Models

<!-- file: stewpot-plugin.toml -->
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

## External agents of a plugin

<!-- file: stewpot-plugin.toml -->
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

## A program that goes on running

The parts above start a program for each call. A plugin can also have one that stays, in any language, and does the work of several parts:

<!-- file: stewpot-plugin.toml -->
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

### Panels

A panel is described as data, and every client draws it with its own parts:

<!-- file: stewpot-plugin.toml -->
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
[settings](plugins.md#settings-of-a-plugin) instead.

In the terminal the same panel is `/panel acme.status`, and `/panel acme.status plan version=1.4` sends the form. Outside of it,
`stewpot plugin panel acme.board` does this. Programs use `panel/list`, `panel/show` and `panel/act`.

**A result of a tool can show the same parts,** except buttons and forms:

```ts
pot.tool('steps', async () => ToolOutput.blocks('The build is done, the notes are missing.', [
  { type: 'table', columns: ['Step', 'State'], rows: [[{ text: 'build' }, { text: 'done', tone: 'good' }]] },
]));
```

The model gets only the text, so that has to say what counts. With the result, a program can also give content in a format that Stewpot does not know, such as
`a2ui`, for clients that do: `new ToolOutput(text, [{ format, payload, fallback_text }])`. Others show `fallback_text`. One call can show 5 things and 128 KiB. If
something cannot be shown, or a guardrail objects, it is left out, the session says so, and the result counts.

**A page of its own** is for what these parts cannot draw, such as a chart. Name an HTML file with all of its scripts and styles in it, up to
4 MiB:

<!-- file: stewpot-plugin.toml -->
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

### Parts that the user chooses

Channels, speech, memory and telemetry get what is yours, so installing the plugin does not turn them on:

| Part | It gets | You choose it with |
| --- | --- | --- |
| `channels` | Your [notifications](notifications.md#channels-of-plugins) | `stewpot notifications channel acme.pager on` |
| `speech` | What you say in [dictation](dictation.md#choose-who-does-it) | `plugin = "acme.scribe"` under `[dictation]` |
| `memory` | What is remembered of you and your projects | `stewpot memory store acme.graph`; `--copy` takes along what is there, `files` goes back |
| `telemetry` | Your [telemetry](telemetry.md#to-a-plugin) | `stewpot telemetry plugin acme.tap` |

### What it may ask for

`api` in the manifest lists it. All of it is about open sessions that have the plugin, and their folders. Others are not there for it.

| `api` | Allows |
| --- | --- |
| `sessions.read` | Read these sessions and their events |
| `sessions.send` | Write to them, 60 times in an hour. The words are marked as the plugin's and as [untrusted content](untrusted-content.md). Not to a session in dangerous mode |
| `sessions.start` | Start sessions, 20 in an hour and 4 open at once, and close them. A turn has 50 steps at most. They are in the mode `manual` or `plan`, have your model, your limits and none of your allow rules, and stop at 5 dollars, a million tokens or an hour at the latest |
| `files.read` | List, find and read files that the agent may read |
| `memory` | Read what is remembered of a project, and add to it, 60 times in an hour. Not what is remembered of you |
| `notify` | Send you a notification, 6 in an hour, which starts with the plugin's name. Only from the service |
| `tasks.add` | Suggest tasks for the [work board](work-board.md) of their folders, 60 in an hour. They are ideas marked as untrusted, and nothing works on one before you queue it. With an `idempotency_key` the same is added once |

It can never answer an approval or a question, change a mode or a setting, or see tokens and keys.

### How it runs

- **It has the sandbox of a plugin's part:** its own two folders, the hosts it declares, none of your files or keys.
- **If it ends, it is started again,** one second later at first, then later each time. After five times it stays off until you turn the plugin off and on.
  A part whose program does not answer fails and says so. A hook or guardrail then refuses the call.
- **Its log** is what it writes to its error output, and when and why it ended: `stewpot plugin logs acme`. Two files of about 1 MiB at most, which no agent reads
  and which go with the plugin.
- **More than one can run.** The service has one for each user, and so has each `stewpot run`, editor or command that needs a part. They share the plugin's data
  folder, so a program has to be ready for that. The spaces of memory say whose an entry is.
- **It has to read.** One that takes nothing for 10 seconds is ended. It gets one subscription for each session, with up to 20,000 events from before.
- **A plugin's memory is with the plugin.** `stewpot backup` does not have it, and uninstalling the plugin deletes it.

## Subagents of a plugin

In a `stewpot-plugin.toml`, with the fields a subagent has in your own `config.toml`:

<!-- file: stewpot-plugin.toml -->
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

## Sign a plugin

The first time, `--new-key` makes the key file:

```sh
stewpot plugin sign ./my-plugin --key ~/keys/plugins.key --new-key
```

This writes `stewpot-plugin.sig` into the plugin: your public key, and an Ed25519 signature of the name, the version and the hash of the
files. Sign again after each change, with a higher version. In a Git folder, files that Git does not know, or that can be started in only one
of the two, are named and nothing is signed, as others would get something else. Keep the key out of the plugin, and safe.

A signature that does not fit is refused. The key of the first install counts from then on: an update that is signed with another key, or
not at all, is refused until you accept it with `--new-publisher`. So is an older version with the same
key, or other files with the same version, until you accept that with `--older`, as somebody who took the repository over could bring back one with a known hole. **The first time, a signature says only that the files are what the owner of
that key signed, not who that is.** Compare the key with one that you got another way.

## Limits

- On Windows, a signature works only for plugins without programs of their own.
- A plugin cannot bring adapters. They connect Stewpot to other programs and would run inside it, past the sandbox and the rules.
- A `plugin.json` cannot have subagents and commands. A field for them is reported and not used.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `a plugin named … is installed, and its draft would take its place and its data` | The installed plugin has the same name | `stewpot plugin uninstall NAME` first |
| `a plugin cannot fill in a host or a secret for the user` | A setting of that type has a `default` | Remove the `default` |
| `placeholder {path} is not a property of input_schema` | An argument in braces is not described | Add it to `input_schema` of the tool |
| `ended 5 times` | The program stopped five times | Read `stewpot plugin logs NAME`, then turn the plugin off and on |
| `Its program has not run yet, or it has none` | Nothing used a part of the program so far | Use one, or set `start = "startup"` |

## Agent Plugins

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
