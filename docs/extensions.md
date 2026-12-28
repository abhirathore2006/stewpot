# Extending Stewpot: the design

This page says how plugins will be able to extend every part of Stewpot, what holds them, and in which order that is built.
**Most of it is not built yet.** What works today is in [hooks-and-plugins.md](hooks-and-plugins.md) and, for themes in your own folder,
in [themes.md](themes.md), and
[capabilities.md](capabilities.md#hooks-plugins-and-skills) says for each requirement (PLG-6 to PLG-20) whether it is there.

## The idea

There is one thing to learn: a **plugin**. It is a folder with a manifest. It can hold any number of parts, and each part is of one
of three kinds:

| Kind | What it is | Examples | What holds it |
| --- | --- | --- | --- |
| **Data** | Text that Stewpot reads. Nothing of it runs | Themes, commands, skills, subagents, guardrails, deny rules, a model provider with a common API | Checked when it is installed |
| **Program** | A process of its own that talks JSON over its input and output | Tools, hooks, MCP servers, language servers, external harnesses, a program that starts with Stewpot | The sandbox, and the permissions you approved |
| **Page** | HTML shown in a frame of its own | A panel beside the conversation, a page, the result of a tool | The browser: another address, no sign-in, no network unless declared |

Code of a plugin never runs inside Stewpot. Somebody who wants that builds their own Stewpot with the Rust SDK, whose traits are the
fourth way to extend it.

## Rules that hold for every part

1. **A plugin can make things stricter, never looser.** It cannot allow a call, answer an approval, change the mode, widen a
   sandbox or name another reviewer. Sessions that it starts get no more than the plugin itself.
2. **Installing offers, and you choose.** A model provider, an external harness, a theme or a place for memory does nothing until
   you pick it. Tools, hooks and commands work once the plugin is on.
3. **What it may do is declared, shown and enforced.** What is not declared fails. The same check runs at install and at use.
4. **An approval is for exact content.** The hash of every file is part of it. An update that wants more shows what is new and asks;
   if you say no, the old version stays.
5. **The administrator is above it.** Every lock and every list of approved things holds for what a plugin brings.
6. **Its words are not yours.** Models, people and the reviewer of commands see which plugin a text, a panel or a request comes from. What a
   plugin wrote never counts as something that you asked for.
7. **One that fails takes nothing else along.** It is stopped, you are told, and Stewpot goes on. Hooks are the exception, on purpose:
   a check that cannot run refuses.
8. **A part that is gone is never replaced silently.** A session whose model came from a plugin that is off stops with an error. Its
   text does not go to another provider, except to a fallback that you named yourself.

## The manifest

`stewpot-plugin.toml` with `api_version = 2`. Version 1 stays valid. A section or field that this Stewpot does not know refuses the plugin,
and `min_stewpot` lets the error say which version is needed.

```toml
api_version = 2
min_stewpot = "0.2"
name = "acme"
version = "1.4.0"
description = "Our models, our look, our release board"

[settings.server]                   # asked for in every client, kept outside the plugin
type = "host"                       # you fill it in and approve it, for a service with an address of its own
[settings.key]
type = "secret"                     # goes to the key store; no program of the plugin reads it
hosts = ["${settings.server}"]      # Stewpot adds it to requests for these hosts only
header = "Authorization: Bearer"    # and, if given, only with these
paths = ["/v1/"]
methods = ["GET", "POST"]

[themes.dusk]
file = "themes/dusk.toml"

[commands.release]
file = "commands/release.md"

[providers.models]                  # plugin.acme/acme-large
api = "openai"                      # or anthropic; or program = "main" for one of its own
base_url = "https://${settings.server}/v1"
key = "settings.key"
models = ["acme-large"]

[external_agents.coder]
command = "${PLUGIN_ROOT}/bin/coder-acp"
[external_agents.coder.permissions]
network = ["${settings.server}"]

[programs.main]
command = "${PLUGIN_ROOT}/bin/main"
start = "startup"                   # or "used", which is the default
runs = "once"                       # or "project": one for each, which can then have its files
serves = ["command:deploy", "channel:pager", "view:board"]
[programs.main.permissions]         # each part has its own, so none gets what only another needs
network = ["${settings.server}"]
api = ["sessions.read", "notify"]   # what it may ask of Stewpot

[panels.board]
title = "Release board"
view = "main"                       # described as data, for every client
page = "ui/board.html"              # instead of it, in the web and desktop apps
[panels.board.permissions]
network = []
```

`permissions` has `network`, `read`, `write` and, for programs, `api`. Nothing is allowed that is not there. `serves` names what a program
takes over, as `kind:name`: `command`, `channel`, `tool`, `hook`, `provider`, `speech`, `telemetry`, `memory` or `view`. The types of settings are
`text`, `number`, `switch`, `choice`, `host` and `secret`; `oauth` is reserved.

Names get the plugin in front (`acme.release`, `plugin.acme.coder`), so nothing a plugin brings can take the place of a built-in part or
one of yours.

**What a permission can hold, and what it cannot.** The sandbox holds files and hosts for as long as a process runs. A program that runs once for all
projects therefore gets the files of none: it asks Stewpot for a file, naming the session, or it runs once per project. Which programs
it starts can be told at the install but not held, as the sandbox does not limit that. They stay in the same sandbox.

**Who a plugin is.** Its name together with where it comes from: a folder, a repository, a catalogue, or a publisher's key. Another plugin of the
same name from elsewhere is a new one. It gets no grants, data, settings or secrets of the first, and you are told.

## Parts, one by one

### Themes

Colours as data: a name, `light` or `dark`, and a value for each of a small set of roles, such as text, surface, accent, danger, added and
removed. The rest follows from the built-in theme it is based on. The same file colours the web app, the desktop app, the terminal and
the frames of plugins. There is no CSS in it. A theme whose text cannot be read on its background is refused, and the
settings for contrast and colour vision stay above it. Your own go to `themes/` in your settings folder, without a plugin. Themes in the
base16 and base24 formats can be imported. All of that [works for your own](themes.md); what is missing is that a manifest names them.

### Commands

A Markdown file with a description, the arguments it takes and a prompt: `/acme.release 1.4`. It works in the terminal, the web app, the
desktop app and the SDKs. The same files work without a plugin in your settings folder and in a project you trust. A command cannot
change the mode or run anything by itself, and the agent's calls are checked as always. The prompt is marked as the words of the plugin
or project. The reviewer in auto mode is told the name of the command and what you typed after it, and not that you asked for what the
prompt says. A command of a program (below) can also answer directly.

### Model providers

Most need no code: a base address, the API it speaks, its models and the key. A provider with an API of its own is a program that gets the
request and streams the answer. Either way it reads whole conversations, so the install says so, masking comes before it, and
only you can choose it. `[approved] providers` of the administrator holds. It is named `plugin.<plugin>`, which nothing else can be.

A model that proposes a call must not be the one that allows it, if a plugin runs it. So it is never the reviewer or the judge of a guardrail
just because the session uses it. Auto mode asks you instead, until you name a reviewer model yourself.

### External harnesses

An agent that speaks ACP or A2A. A plugin MAY bring one (ADP-13), and it is
off until the user turns on that one by its name, or the administrator does. It runs in the sandbox as a plugin's program, not as one
of yours. Entries of the public ACP registry can be installed the same way: the version and the hash are kept, and `npx` or `uvx` packages
only with an exact version, with a note that their dependencies are fetched later and are not part of the hash.

### Guardrails, checks and language servers

As in `config.toml`, with the origin on each. A guardrail of a plugin can refuse, ask or hide, and is added to yours. Checks and language
servers run code, so they are programs with the plugin's permissions.

### Programs that start with Stewpot

A program in any language. It starts with the service or the app (`startup`), or when a part of it is first used. There is one per user, and it
outlives sessions. It speaks the [protocol](../schema/stewpot.schema.json) that every client speaks, over its input and output, so the
TypeScript, Python and Rust SDKs are its library:

```ts
import { extension } from '@stewpot/sdk/extension';

const pot = await extension();                         // connected, as the plugin
pot.command('release', async ({ args, session }) => `Released ${args}`);
pot.channel('pager', async (n) => page(n.message));    // a way to be notified
pot.on('turn.finished', (e) => count(e));              // needs sessions.read
pot.view('board', () => ({ table: rows }));            // a panel, in every client
```

It can register commands, notification channels, tools, hooks, model providers, speech to text, telemetry receivers, memory and views.
Each has to be in the manifest, so the install shows all of them.

**What it may ask for** is a list of its own, finer than the scopes of tokens:

| `api` | Allows |
| --- | --- |
| `sessions.read` | Read sessions and their events, masked. Only those of projects where the plugin is on |
| `sessions.start` | Start sessions of its own in projects where the plugin is on, marked as such and with a budget. Never looser than `manual`, and with the files and hosts of the program's own permissions at most |
| `sessions.send` | Write to sessions that it did not start. Its words are marked as the plugin's, and calls of that turn that are not read-only ask you |
| `files.read` | Read a file of a session it may read, where the rules let the agent read it |
| `artifacts` | Make and change its own artifacts |
| `schedules` | Propose a schedule. You confirm it |
| `memory` | Read and add memory of projects where it is on |
| `notify` | Send you a notification, a few in an hour |

**Never**, whatever is declared: answering approvals or questions, tokens, keys, settings, other plugins, and the mode of a session.

**In the manifest** there is one program for a plugin, and each part that it serves says so instead of naming a command of its own:

```toml
[program]
command = "${PLUGIN_ROOT}/bin/acme"
start = "first_use"                  # or "startup"
api = ["sessions.read", "notify"]
permissions = { network = ["${settings.server}"] }

[commands.status]
description = "Shows the state of a release"
served = true

[channels.pager]
about = "Calls whoever is on duty"
```

**How it speaks:** it is a client on its input and output, with an identity of its own: the plugin. It has none of the scopes of tokens. Each call is looked up
in one table that says which `api` it needs, and what is not in the table is refused, so a method that is added later is closed to plugins until
somebody decides otherwise. Sessions it may not read are not there for it, as those of another user are not.

Stewpot asks the program with the notification `program.asked`, which has an ID, the part and its input, and the program answers with `program/answer`. A
question goes only to the program that serves the part, counts once, and ends after a time limit. A part that is not in the manifest is never
asked, whatever the program says it can do. If the program is gone, the part fails with that reason: a hook that can refuse refuses, a
guardrail refuses, and the others say so and the turn goes on.

**While it runs:** a small environment without your keys, a folder of its own, limits on memory and processes, and a log you can read. If it ends, it
is started again, later each time, and after five times it is off until you say otherwise. Its files are compared with the approved
hash at each start.

### Panels, pages and results

There are two ways, and the first is the usual one.

- **A view is data:** headings, text, tables, lists, progress, forms and buttons. A button tells the plugin's own program, or puts one of its
  commands into the message box, where you read it and send it. Every client draws it
  with its own parts, so it works in the terminal, follows the theme and can be used with a keyboard and a screen reader.
- **A page is HTML** for what a view cannot do. It is shown in the web and desktop apps, in a sandboxed frame from another address without the
  sign-in, as [MCP Apps](https://github.com/modelcontextprotocol/ext-apps) describes. It has no network unless the manifest declares hosts. It
  talks to its own plugin and not to Stewpot. The terminal shows the view, or says where the page is.

A panel always has a frame with the plugin's name. Approvals are drawn by Stewpot alone, never in or over a panel, and a frame cannot take the
keyboard by itself. With the same parts, results of MCP servers that bring a page are shown too, which has its own switch.

### What stays closed, and why

| Part | Instead |
| --- | --- |
| The reviewer of commands | A plugin can bring a model, which you choose as the reviewer, or a hook that refuses. One that could approve would break the first rule |
| Storage | It is opened before anything else and holds everything, also the approvals of plugins. PostgreSQL and S3 are built in, and others implement the `Store` trait in Rust |
| Sandbox, policy, audit log | They are what holds plugins |

## Where plugins come from

```sh
stewpot plugin add ./folder
stewpot plugin add https://git.example/acme/plugin --at v1.4.0
stewpot plugin add acme@our-catalogue
stewpot plugin update              # shows what is new, and what it wants more
stewpot plugin list | enable | disable | remove | logs
```

- **Git:** a tag is resolved to a commit, and the commit and the hash of the content are kept. Nothing of the repository is run: no hooks,
  no submodules, no install scripts.
- **A catalogue** is a JSON file in a git repository that lists plugins, each with a repository and a full commit. A team keeps its own.
  Stewpot has none built in.
- **A project** can name plugins it wants, with commit and hash. Whoever opens it is asked, and sees the permissions. Trusting a folder
  installs nothing.
- **Signatures:** a publisher can sign the hash with an Ed25519 key. The key is kept at the first install, and an update signed by another
  key, or not at all, is refused until you accept the new one.
- **Updates** are never installed by themselves. You are told that there is one, and how old it is.
- **Off and on** for you, for a project, or for one session.
- **The administrator** can name what is allowed, by catalogue, repository, publisher's key and plugin; require plugins; forbid others; and
  turn plugins off. A program or page that is not allowed does not run, also if it was installed before.

An SDK session has the plugins its caller names, and no others (SDK-15).

## Writing one

`stewpot plugin new` makes a working one, for each kind of part. `stewpot plugin check` says what is wrong before anybody installs it.
`stewpot plugin dev ./folder` loads it from where it is, starts it again after a change, and shows its log; it is marked as a draft everywhere, and is
gone when the command ends. An example of each kind is tested with Stewpot itself, so the examples cannot go stale.

## What could go wrong

| Threat | Held by |
| --- | --- |
| A good plugin turns bad in an update | No silent updates, the commit and hash, the publisher's key, and a new question when it wants more |
| It changes its files after the approval | The hash is compared at each start and at each load. The folder is closed to agents and to the plugin |
| It reads keys or your files | The sandbox. Secrets go to declared hosts through Stewpot's proxy, not to the program |
| It sends out what it may read | Only to declared hosts. The install works out from all parts whether the plugin sees conversations (`sessions.read`, a hook, a provider, telemetry, speech, memory) and whether it can send something out (a host of a program or page, a remote server, artifacts), and says so when both hold |
| Another plugin takes its name | Who a plugin is includes where it comes from |
| It starts a session to do what it may not | Such a session has the plugin's limits, not yours |
| A text of it tells the agent what to do | It is marked as untrusted, and risky calls are checked more strictly afterwards |
| A panel imitates an approval | The frame with the name; approvals outside frames only |
| A page reaches the API with your sign-in | Another address, no cookies, no credentials, and messages only through a checked bridge |
| It floods or hangs | Limits on calls, output, notifications, processes and memory; time limits; the restarts end |
| Without a sandbox (Windows, Linux without Bubblewrap) | Programs of a plugin do not start, unless you allow that for the one plugin. Data works |

## Order of the work

Each step is complete by itself: engine, command line, terminal, web, desktop, the three SDKs, tests with a hostile plugin, and docs.

| Step | Brings |
| --- | --- |
| 1. Foundation | Version 2 of the manifest, permissions, settings and secrets, where a plugin comes from as part of who it is, replacing one all or nothing, all administrator locks for all parts, on and off for a session, plugin methods in the protocol, managing plugins in the apps and SDKs, a new question when an update wants more |
| 2. Data | Themes, commands, guardrails, checks, language servers, model providers without code, external harnesses |
| 3. Programs | Starting with Stewpot, the `api` list, commands, channels, tools, hooks, providers, speech, telemetry, memory |
| 4. Panels | Views in every client, then pages, then results of MCP servers |
| 5. Sharing | Git, catalogues, plugins a project wants, signatures, updates |
| 6. Writing | `new`, `check`, `dev`, examples, a guide |

WebAssembly comes after that, if at all: it would make small tools and hooks faster to start, and the interface would have to be
kept stable twice.
