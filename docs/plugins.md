# Plugins

Plugins add tools, skills, commands, panels, themes and other parts to Stewpot.

**Applies to:** macOS and Linux. On Windows, plugins can be installed from folders only, and most of their programs do not run, as there is no sandbox. To write one, see [Plugin development](write-plugins.md).

> **Warning: loss of protection.** A plugin is a program of somebody else. Its hooks can see your conversations. Install only what you trust, and read what the install shows.

## Install a plugin

1. Name a folder, a repository or an entry of a [catalogue](#catalogues).

   ```sh
   stewpot plugin install ./my-plugin
   stewpot plugin install https://git.example/acme/plugin --at v1.4.0
   stewpot plugin install git@git.example:team/tools.git --folder plugins/acme --at main
   stewpot plugin install acme@team
   ```

2. Read what it brings and may do.

   ```text
   acme 0.1.0
   Say here what it is good for

   It brings:
     tool plugin.acme.count, which says that it only reads and so runs without asking you in auto mode: runs ${PLUGIN_ROOT}/bin/count {path}; reads the project
     command /acme.hello: Says what this project is for

   Only install what you trust.
   ```

3. Answer the question. `--yes` installs without asking.

   ```text
   installed acme (a88fb51ca741)
   It loads in new sessions that use user config.
   ```

4. If it has settings, set them. The install names the commands.
5. Start a new session. Its tools are called `plugin.PLUGIN.TOOL`, its commands `/PLUGIN.COMMAND`.

In the web and desktop apps, the same is under **Settings**, **Plugins and hooks**, after you typed a code from the computer (`stewpot web settings`). Agents, tokens and editors cannot install or change a plugin.

## Manage plugins

| Command | What it does |
| --- | --- |
| `stewpot plugin list` | Lists them, and says why one does not load. `--json` has all details |
| `stewpot plugin show acme` | Shows what one brings, its settings and where it came from |
| `stewpot plugin update` | Looks for newer versions of plugins from repositories, shows each and asks |
| `stewpot plugin disable acme`, `enable acme` | Turns one off and on |
| `stewpot plugin logs acme` | Shows what its program wrote |
| `stewpot plugin panel acme.board` | Shows a [panel](write-plugins.md#panels). One beside a session needs `--session ID` |
| `stewpot run --without-plugin acme "…"` | Leaves it out of one session |
| `stewpot run --no-config --plugin acme "…"` | Uses only this one, and nothing else of your configuration |

> **Warning: loss of data.** `stewpot plugin uninstall acme` removes the plugin with its settings, its keys and what its own programs stored, at once and without asking.

Installing over an installed plugin shows what is new, and keeps the old one if you say no. One of the same name from another place is refused until you remove the first.

## What holds a plugin

- **You approve its files.** Installing copies the folder and records a hash. If the copy changes, the plugin does not load.
- **It cannot loosen anything.** It cannot add allow rules, change the mode or widen the sandbox.
- **Its programs run in the sandbox**, each with what it declares. MCP servers have no network but the declared hosts, and are called `plugin_PLUGIN_SERVER`, so that no rule for a server of yours fits them.
- **Hooks of a plugin with `api_version = 1`** and of an Agent Plugins plugin see your files, as [hooks](hooks.md#what-a-hook-may-do) of yours do. With `api_version = 2` they see only what they declare.
- **An administrator** can [name the plugins](approved.md#which-plugins) that may be used, and those that every session must have.

A plugin has one of two manifests. With both, Stewpot uses its own.

| | `stewpot-plugin.toml` | `plugin.json` ([Agent Plugins](https://agent-plugins.org/specification)) |
| --- | --- | --- |
| Brings | All [parts](write-plugins.md) | `skills/`, `mcp.json`, `hooks.json` |
| What it may do | Declared, and checked against its content | Worked out from its content |
| Works in other agents | No | In those that support the specification |

## Plugins from a repository

Your own Git fetches one commit over https or ssh, with the sign-in that you use for that server. Nothing of the repository runs, and submodules are not fetched.

- You get exactly the files, place and signature that you were shown. If one changes in between, nothing is installed.
- Updates are never installed by themselves. A plugin that you installed at a whole commit ID stays there.
- A server can send up to 512 MiB. A plugin can have 64 MiB in 10,000 files.
- The administrator's [network lists](network.md) hold for the server.

> **Caution:** A commit ID can be in no branch or tag of the repository. GitHub also gives out commits that are only in somebody's fork, under the address of the original. Stewpot warns you of it.

If a plugin is signed, the key of the first install counts from then on. An update with another key or none is refused until you add `--new-publisher`, and an older version until you add `--older`. The first time, a signature does not say who the owner of the key is: compare the key with one that you got another way.

### Catalogues

A catalogue is a git repository with a list of plugins, `.agents/plugins/marketplace.json` or `.claude-plugin/marketplace.json`, as Codex and Claude Code have them. None is built in.

1. Add it: `stewpot plugin catalogue add team https://git.example/team/plugins`.
2. See what it has: `stewpot plugin catalogue show team`.
3. Install from it: `stewpot plugin install acme@team`.

Entries from npm, an archive or a command are shown and cannot be installed.

### Plugins that a project wants

A project can name plugins. Whoever opens it, once trusted, is told so. `stewpot plugin install --wanted` shows them one by one. Trusting a folder installs nothing.

```toml
# .stewpot/config.toml of the project
[[plugins.wanted]]
name = "acme"
repository = "https://git.example/acme/plugin"
commit = "0123456789abcdef0123456789abcdef01234567"
# folder = "plugins/acme"
# hash = "…"                as in: stewpot plugin list --json
```

## Settings of a plugin

1. See what it wants: `stewpot plugin show acme`.
2. Set a value.

   ```sh
   stewpot plugin set acme server tickets.example.com
   ```

3. Type a key. The command asks for it, or reads a pipe. A key in the command line is refused.

   ```sh
   stewpot plugin set acme key
   ```

`--clear` takes a value back. Changes count for new sessions. A part whose setting is missing is left out, and the session says so. An update keeps what you set, as far as it still fits.

- **A key never reaches the plugin.** It is kept with your [credentials](credentials.md). Stewpot adds it to HTTPS requests to the hosts that the install showed, and to no others.
- **You choose a host, never the plugin.** One inside your network has to be declared as that, which the install shows.
- When a key would go somewhere else, because you chose another server or an update says so, it is not used until you type it again.

## Flags of a plugin

A plugin can bring something that is not ready for everybody. This is how it does so:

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

The flag is called `plugin.acme.fast`, and works like [Stewpot's own](settings.md#turn-features-on-and-off): in `[flags]` as `"plugin.acme.fast" = true`, with `stewpot run --enable plugin.acme.fast`, or in `STEWPOT_FLAGS`.

- A project can turn one off, and turn none on.
- An administrator can lock it as `"flags.plugin.acme.fast"`.
- Tools, commands, MCP servers and language servers can have a flag. Hooks, guardrails, checks and deny rules cannot, as a project could turn them off with it.

## What was changed, and by whom

```sh
stewpot changes
```

```text
2026-12-29T20:24:34.679Z  installed plugin acme 0.1.0, by ada
    hash   a88fb51ca7414de4e2c422bb6c1caaeb95d35a3d84afe79d94bb7e6c3b3de14a
    from   /home/ada/my-plugin
    can    runs ${PLUGIN_ROOT}/bin/count, ${PLUGIN_ROOT}/bin/program; reads files in workspace; effect read only
```

It lists each install, update, setting, removal, and each approval of a hook or MCP server, the newest first. If the record cannot be written, nothing is changed. Arguments are left out, as they can hold a key.

The record is `changes.jsonl` in Stewpot's folder. Agents cannot write it; you can, so it is no proof against yourself. An organisation has it sent to its [collector](telemetry.md). It is not part of a [backup](backup.md).

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `not installed: nobody to ask; add --yes to install it` | A script started the command | Run it in a terminal, or add `--yes` |
| `does not load: its files changed since it was installed` | Somebody or something changed the copy | Install it again, after you looked at why |
| `there is no panel …` | The panel is one beside a session, or the name is wrong | Add `--session ID`, or run `stewpot plugin panel` for the names |
| `the signature of the plugin … does not fit its files` | The files changed after it was signed | Do not install it. Tell its maker |
| `… is not a host; give its name` | The setting got an address | Give the host only, such as `tickets.example.com` |
| `No installed plugin came from a repository` | `update` knows only plugins from repositories | Install a newer folder over the old one |
