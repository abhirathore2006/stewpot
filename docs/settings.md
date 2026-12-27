# Settings

Your settings are in one file, `~/.stewpot/config.toml`. An administrator can have another one that holds for everybody on the
computer. A project you trust can have one too.

```sh
stewpot config show                  # every setting that counts here, where it comes from, and whether you can change it
stewpot config check                 # looks for mistakes in the files that are in use
stewpot config check new.toml        # looks at an administrator's file before you put it in place
stewpot config show --with new.toml  # what would count with it; nothing uses it
```

`config show` prints the names of rules, hooks and servers, not their commands, and never the value of a key.

## Your file

`stewpot telemetry`, `stewpot notifications` and `stewpot storage move` write to it as well. They keep your comments and the order.
A mistake in it stops new sessions, with the line it is on: without the file, your own deny rules would be missing.

The same goes for settings and tools that had another name in earlier versions: `[notices]` is `[notifications]`, `[outside_agents]` is
`[external_agents]`, and the tool `core.board` is `core.shared_tasks`. A file with an old name, also one that locks it, is refused with a
message that says the new one. What Stewpot stored by itself, such as sessions, is read with the names it had.

Keys are never in it. It names them where that is needed, and they are kept in the `auth` folder, which no tool can read:

| In `config.toml` | In the `auth` folder, or a file of your own |
| --- | --- |
| `[telemetry]`: address, names of headers, whether content is sent | The values of the headers |
| `[notifications]`: `web` and `kinds` | The address for notifications, which is often a key itself, its signing secret, and whose notifications they are |
| `[storage.postgres]`, `[storage.s3]` | The password and the keys: the file you name, or the environment |

`[notifications]` counts once you have set up notifications with `stewpot notifications`, which records whose they are.

What earlier versions kept in `auth/telemetry.json` and `auth/notices.json` is moved once. If that is not possible, it stays in
use where it is and the log says why. That happens with an address for telemetry that has a part after `?`, which may be a key.

Other files are not settings but records or sign-ins, with commands of their own. They stay where they are:

| | Why it is not in `config.toml` |
| --- | --- |
| `trusted.json`, `approved-hooks.json` | What you decided about one folder, or one version of a hook. A line copied to another computer must not decide it there |
| `auth/webhooks.json`, `auth/credentials.json`, `auth/model-keys.json`, `auth/remotes.json`, `auth/mcp/` | Each entry is a key with what belongs to it |
| `auth/push.json`, `auth/web-devices.json`, `auth/tokens.json` | Browsers and programs that are signed in |
| Agents, schedules and tasks | Made and changed while Stewpot runs, also from other computers. They are in the [storage](storage.md) you chose |
| `terminal.json` | The [theme](web.md#themes) of the terminal. The web app keeps its own in each browser |
| `plugins/` | What is installed, with its version and checksum |

## In the web app

**Settings** in the [web app](web.md#settings) and the desktop app shows what counts, which file it comes from and what the administrator locked. It
shows rules by their names: words to mask, commands and keys never reach the page. Projects have settings of their own, which
`stewpot config show` lists in their folder.

To change something there, run this on the computer that runs Stewpot and paste the code into the page:

```sh
stewpot web settings
```

The code works once, for ten minutes, and lets that one browser change your settings for 15 minutes. Being signed in is not
enough, so a lost phone or an agent cannot do it. Only your own file is changed, and only these settings:

| Setting | Counts |
| --- | --- |
| `model`, `mode` (`plan`, `manual` or `auto`) | For new sessions |
| `reviewer_model` | For sessions that start or are opened again |
| `[masking.kinds]`: what happens to each kind | For sessions that start or are opened again |
| `[guardrails]` `use`: the sets that come with Stewpot | For sessions that start or are opened again |
| `[network]` `only` and `block` | At once in the service. Other Stewpot programs that run follow when they next read the files, such as for a new session |
| `[external_agents.<name>]` `enabled` | For sessions that start or are opened again |

Everything else is changed in the file, and the page shows the line for it to copy: hooks, servers, tools, plugins, what programs run and with which arguments, files and
folders, the sandbox, storage, telemetry, your own masking patterns and rules, and dangerous mode.

- When a change protects less, the page says what will no longer hold, and nothing is written without a yes to that.
- What the administrator locked or limited is refused by the service, whatever a page sends.
- Your comments, the order and the mode of the file stay. A file that is a link, has a mistake or was changed since the page
  showed it is not written.
- The service's log has a line for each change: the setting's name and the browser, not the value.

## The administrator's file

`/etc/stewpot/config.toml`, or `stewpot\config.toml` in the ProgramData folder on Windows. It has the same settings. Each is a
default, unless `[admin]` says more:

```toml
model = "anthropic/claude-sonnet-5-6"
mode = "auto"

[storage]
scratch_max = "2 GB"

[[deny]]
id = "no-production"
match = "host"
host = "*.prod.example.com"

[admin]
locked = ["model", "mcp_servers"]
limited = ["mode", "storage.scratch_max"]
```

- **A default** counts until a user, an option or a client chooses otherwise.
- **`locked`** gives everybody the value of this file, or the built-in one if the file has none. For `allow`, `hooks`, `checks`, `setup`, `lsp_servers`, `tools`,
  `agents`, `external_agents` and `mcp_servers` it means that only those in this file count, also when a plugin or a client brings others. For
  `sandbox.allow` it covers what a server, hook or setup command says about itself too. A new session that asks for something else is refused
  with the reason; flags and budgets it asks for do not count instead.
- **`limited`** lets users be stricter and never looser: `mode`, `budgets`, `storage.scratch_max`, `storage.scratch_max_files`
  and `storage.scratch_total_max`.
- **Always limits,** without being named: `deny`, `limits`, [`masking`](masking.md), [`guardrails`](guardrails.md),
  [`attachments`](attachments.md#forbid-them), `after_untrusted`, `review_all`, `own_copy`, `skills.disabled` and `plugins.disabled`, `[network]` and `[approved]`
  ([network control](network.md)), and in `[telemetry]` `forbid`, `only` and `forbid_content`. Users can still add their own
  masking rules and guardrails, unless you lock them; what one session asks for can then only be stricter. An address for
  [telemetry](telemetry.md#for-everybody-on-a-computer) is used besides the user's. With `own_copy = true` every new session
  works in an own copy; one that began before stays where it is.

- **[Checks](checks.md)** of this file run besides those of users, who may replace or turn off one of the same name unless you
  lock it. A locked one runs in every session. The same holds for the commands that [prepare a copy](copies.md#setup-install-what-a-copy-lacks). The same goes for [language servers](language-servers.md).

There is no built-in budget. So if you lock `budgets` without setting one, users' files cannot set any either, and what one session
asks for still counts, because it can only stop that session earlier. A locked mode is the same for every new session; a subagent
may still be stricter.

A name can be a whole group, such as `"storage"` or `"budgets"`, or one entry, such as `"flags.tools.search"`. A name that is no
setting is a mistake, so that a typing error does not leave something open. `locked_flags` still works.

What is locked or limited holds for every session: from the command line, the web app, an SDK, a schedule or an editor, and also
when an earlier session goes on. A session that names no configuration gets the limits, and no defaults, hooks or servers. A
locked `model` is also used by subagents.

### Who can change it

The file counts only if nobody but the administrator can change it. The file, its folder, every folder above and every link on
the way must belong to root and not be writable by a group or by others; a Mac's access lists count too. On Windows they must
belong to the administrators or the system, and nobody else may change them; links are not followed there.

```sh
sudo mkdir -p /etc/stewpot && sudo cp new.toml /etc/stewpot/config.toml
sudo chown -R root /etc/stewpot && sudo chmod 755 /etc/stewpot && sudo chmod 644 /etc/stewpot/config.toml
stewpot config check
```

**If the file is there but is not protected, cannot be read or has a mistake, Stewpot starts no session and says exactly why.** It
never goes on without the limits. A running service reads the file again for every new session. Sessions that are open keep what
they started with.

No option, environment variable, data folder or setting names another place for it.

### What it does not do

It binds people who use the program you installed. Somebody who can run a program they built themselves can build one without
these checks. Only the management of the device, which decides what may run, and the network itself hold that.

## Projects

`.stewpot/config.toml` in a project counts once you trust the folder. Its deny rules are added to yours, and of limits, budgets,
the mode and what happens after untrusted content, it can only choose stricter ones. It cannot choose the model, the reviewer,
the storage, telemetry or notifications, nor widen the sandbox or add [external agents](external-agents.md). `stewpot config show` lists what was left out.

It can add allow rules, hooks, MCP servers, tools and subagents of its own, which is why nothing counts before you trust the
folder. An administrator who does not want that locks `allow`, `hooks` and `mcp_servers`.
