# Plugins

Plugins add tools, skills, commands, panels, themes and other parts to Stewpot.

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
place is another plugin and is refused until you remove the first. An administrator can [name the plugins](approved.md#which-plugins)
that may be used, and those that every session must have.

The web and desktop apps do the same under **Settings**, **Plugins and hooks**, once you typed a code from the computer
(`stewpot web settings`). Programs get the list with `plugin/list`. No method installs or changes one, so that no agent, token or
editor can.

A plugin is a folder with one of two manifests. With both, Stewpot uses its own.

| | `stewpot-plugin.toml` | `plugin.json` ([Agent Plugins](https://agent-plugins.org/specification)) |
| --- | --- | --- |
| Brings | Skills, command tools, hooks, MCP servers, [subagents](write-plugins.md#subagents-of-a-plugin), deny rules | `skills/`, `mcp.json`, `hooks.json` |
| What it may do | Declared, and checked against its content | Worked out from its content |
| Works in other agents | No | In those that support the specification |

For both, installing copies the folder and records a hash of it. If the copy changes, or no longer does what you approved,
the plugin is not loaded. A plugin cannot add allow rules, change the mode or widen the sandbox. Its MCP servers are untrusted,
whatever it says, so their calls go through the usual checks. They are called `plugin_<plugin>_<server>`, so that no rule for a server
of yours fits them. Its [hooks](hooks.md#what-a-hook-may-do) and
[MCP servers](mcp.md#what-a-server-on-this-computer-may-use) run in the sandbox, with the plugin's own two folders added. A
server has no network, except the hosts that a `stewpot-plugin.toml` declares, and does not see your files. **A hook does see them**, and a
program the plugin names, such as `npx`, can download others. Only install what you trust.

## From a repository or a catalogue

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

## Settings of a plugin

`type` is `text`, `number`, `switch`, `choice` (with `options`), `host` or `secret`. Each has `about`, and can have a `default`, `optional = true`, and for
numbers `min` and `max`. `${settings.NAME}` puts the value into arguments, and a host also into `network`, `hosts` and the `url` of a server. It is
never read by a shell. A part whose setting is missing is left out, and the session says so. An update keeps what you set, as far as it still fits.

- **A host** is chosen by you, never by the plugin: it can have no default. Addresses inside your network need `internal = true`, which the install shows.
- **A secret never reaches the plugin.** You type it at the computer: `stewpot plugin set acme key` asks for it, or reads a pipe. It is
  kept with your [credentials](credentials.md). Stewpot adds it to HTTPS requests to its `hosts`, and only to those the part may contact, in the header
  `authorization` or the one named by `header`, for its `paths` and `methods`. The variable in `env` holds a word in its place.
- When a secret would go somewhere else, because you chose another server or an update says so, it is not used until you type it again.
- `stewpot plugin set acme server --clear` takes a value back. Removing the plugin removes its settings and keys.

## Flags of a plugin

A plugin can bring something that is not ready for everybody, and let you turn it on:

<!-- file: stewpot-plugin.toml -->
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

Its name is `plugin.acme.fast`, and it works like [Stewpot's own](settings.md#turn-features-on-and-off): in your settings under `[flags]` as `"plugin.acme.fast" = true`, with
`stewpot run --enable plugin.acme.fast`, in `STEWPOT_FLAGS`, or in `flags` of `session/create`. A project can turn one off, also one that you turned on, and none on that is off.
Your administrator can lock it as `"flags.plugin.acme.fast"`. For a plugin they require, only they set its flags.

- **Tools, commands, MCP servers and language servers can have a `flag`.** What keeps an agent from something cannot, such as hooks, guardrails,
  checks and deny rules: a project could turn it off with the flag.
- **The program is told** which are on, with each question: those of the session, or else those of your settings. See
  [the SDKs](sdks.md#the-program-of-a-plugin).
- The install shows each flag, and `flags/list` has them with the others.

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
