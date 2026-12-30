# Settings

Your settings are in one file, `~/.stewpot/config.toml`. An administrator can have another one that holds for everybody on the
computer. A project you trust can have one too.

```sh
stewpot config show                  # every setting that counts here, where it comes from, and whether you can change it
stewpot config check                 # looks for mistakes in the files that are in use
stewpot config check new.toml        # looks at an administrator's file before you put it in place
stewpot config features              # what can be turned on and off, whether it is on here, and who decided that
stewpot config show --with new.toml  # what would count with it; nothing uses it
```

`config show` prints the names of rules, hooks and servers, not their commands, and never the value of a key.

## Your file

`stewpot telemetry`, `stewpot notifications` and `stewpot storage move` write to it as well. They keep your comments and the order.
A mistake in it stops new sessions, with the line it is on: without the file, your own deny rules would be missing.

The same goes for settings and tools that had another name in earlier versions: `[notices]` is `[notifications]`, `[outside_agents]` is
`[external_agents]`, and the tool `core.board` is `core.shared_tasks`. A file with an old name, also one that locks it, is refused with a
message that says the new one. `stewpot config migrate` writes the new names, and `--dry-run` only shows them; it keeps comments and
order, and the earlier file as `config.toml.before`. An administrator names the file: `stewpot config migrate /etc/stewpot/config.toml`. A file may
say `version = 2`, the current one; Stewpot refuses one with a higher number instead of passing over what it does not know. What Stewpot stored by itself, such as sessions, is read with the names it had.

Keys are never in it. It names them where that is needed, and they are kept in the `auth` folder, which no tool can read:

| In `config.toml` | In the `auth` folder, or a file of your own |
| --- | --- |
| `[telemetry]`: address, names of headers, whether content is sent | The values of the headers |
| `[notifications]`: `web` and `kinds` | The address for notifications, which is often a key itself, its signing secret, and whose notifications they are |
| `[dictation]`: the program or the server | The key of the server |
| `[memory]`: `search_model`, a model that [searches by meaning](https://github.com/abhirathore2006/stewpot#what-it-remembers) | Its key, as for other models |
| `[memory]`, `[telemetry]`, `[dictation]`: `plugin`, and `channels` of `[notifications]` | The [settings of the plugin](hooks-and-plugins.md#settings-of-a-plugin) that are secret |
| `[storage.postgres]`, `[storage.s3]` | The password and the keys: the file you name, or the environment |

`[dictation]` is only in your file or the administrator's, never in that of a project. It says [who turns speech into text](dictation.md).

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
| `themes/` | [Themes of your own](themes.md), one file for each |
| `terminal.json` | The [theme](web.md#themes) of the terminal. The web app keeps its own in each browser |
| `plugins/` | What is installed, with its version and checksum |
| `working/` | Work in progress outside the sandbox, such as a commit or a plugin that you look at. Agents cannot open it. Leftovers go after an hour |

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
| `compact_at` | At how many tokens, by estimate, a conversation is summarized. Usually 150,000. Set it below the room of a small model, such as a local one. If a model says that a request is too long, Stewpot summarizes and goes on, and keeps below that for the rest of the session |
| `compaction_model` | The model that writes these summaries, as `provider/model`. Usually that of the session, which also does it when this one fails |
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
  `sandbox.allow` it covers what a server, hook, setup command or part of a plugin says about itself too. A new session that asks for something else is refused
  with the reason; flags and budgets it asks for do not count instead.
  `sandbox.program` or `sandbox.container` that is locked without a value leaves only [the sandbox of the system](sandbox.md); locking one covers both.
  `dictation` that is locked without a value [forbids it](dictation.md#choose-who-does-it).
- **`limited`** lets users be stricter and never looser: `mode`, `budgets`, `storage.scratch_max`, `storage.scratch_max_files`
  and `storage.scratch_total_max`.
- **Always limits,** without being named: `deny`, `limits`, [`masking`](masking.md), [`guardrails`](guardrails.md),
  [`attachments`](attachments.md#forbid-them), `after_untrusted`, `review_all`, `own_copy`, [`no_push`](review.md#turn-it-off), `skills.disabled` and `plugins.disabled`, `[network]` and `[approved]`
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

## Where the folders are

Stewpot keeps everything of yours in `~/.stewpot`, apart from scratchpads and own copies. You can have it in the folders of the
[XDG convention](https://specifications.freedesktop.org/basedir-spec/latest/) instead. The first of these that fits counts:

1. `--data-dir` or `STEWPOT_DATA_DIR`: everything is in that folder.
2. `~/.stewpot`, if it is there. So nothing changes for somebody who has it.
3. The XDG folders, if `XDG_CONFIG_HOME` or `XDG_STATE_HOME` is set, or if there is a `stewpot` folder in one of them.
4. `~/.stewpot`, which is made then.

| XDG folder | Without the variable | Holds |
| --- | --- | --- |
| `$XDG_CONFIG_HOME/stewpot` | `~/.config/stewpot` | `config.toml` and `skills` |
| `$XDG_STATE_HOME/stewpot` | `~/.local/state/stewpot` | All else: sessions, memory, keys and sign-ins (`auth`), trusted folders, plugins, logs, and the sockets of a running Stewpot |
| `$XDG_DATA_HOME/stewpot` | `~/.local/share/stewpot` | Scratchpads and own copies. On a Mac the variable counts only together with the other two |

The SDKs pass these three variables on to the Stewpot they start, so that it finds the same folders and closes them to agents. A program of your own that
starts `stewpot` with a small environment has to do that too.

Nothing is a cache that could be deleted at any time, so `$XDG_CACHE_HOME` stays empty. Only you can read the state folder, and no tool of an agent
can read any of these folders, also not the ones that do not count. `stewpot doctor` says which are in use. The administrator's file stays where it is.

When there are settings in two of these places, Stewpot does not start and says which two: it cannot know whose deny rules you meant.

The desktop app does not see the variables of your shell. If they name other folders than the table, set them for your whole session.

To move, stop Stewpot first:

```sh
mkdir -p ~/.config/stewpot ~/.local/state
mv ~/.stewpot ~/.local/state/stewpot
mv ~/.local/state/stewpot/config.toml ~/.local/state/stewpot/skills ~/.config/stewpot/   # what there is of them
stewpot service install                                                                  # if you use the service
```

## Instructions of a project

In a folder you trust, `AGENTS.md` and `.stewpot/instructions.md` at the top are given to every agent from the start. A subfolder can have an `AGENTS.md` of
its own. An agent gets it when it first reads or changes a file in that folder or below, with those of the folders above, and the session shows
`Follows web/AGENTS.md`. If its first call there is a change, the instructions come right after it.

- **Each is given once.** After a long conversation was summed up, it is given again when the agent comes back to the folder. If you change it, the
  new text is given the next time the agent reads or changes something there.
- **What an agent may have written is no instruction.** An `AGENTS.md` that this session changed is not given to it, nor one that its lead agent
  or another subagent of that changed, nor any while a command of theirs runs in the background. The same goes for one on the list of
  [files with untrusted content](untrusted-content.md). With `checkpoints` turned off, nobody knows what commands changed, so nothing is given after the
  first command that is not read-only.
- **Your rules hold.** Deny rules, masking and trust are the same as for the file at the top. A link may lead to another file in the project, and
  not out of it.
- **Folders of others are left out:** other Git repositories inside the project, such as submodules, and what tools install or
  a project keeps of others: `node_modules`, `vendor`, `third_party`, `site-packages`, `Carthage` and the like.
- **At most 64 KiB of each** and 256 KiB of all are given between two summaries.

The files at the top keep to these rules too: a deny rule closes them, a link leads to a file in the project or is left out, and one of more than
1 MiB is not read. The same holds for the project's settings and skills; a skill may also be a link to one of your own. A rule that only forbids
writing leaves them all readable. All that are given from the start have 256 KiB together. What is left out is said when `stewpot run` starts.

External agents read such files by their own rules.

### Rules of Claude Code and Cursor

`stewpot run --import claude` and `--import cursor` also read the rules files of these harnesses, `.claude/rules/**/*.md` and `.cursor/rules/**/*.mdc`
or `.md`. A file that names the files it is for is given when the agent first reads or changes one of them, and all said above
counts for it too. The others are given from the start.

```markdown
---
paths:
  - "src/api/**/*.{ts,tsx}"
---
Every endpoint checks its input.
```

- **Each is read as its own harness reads it.** Claude Code's `paths: "*.md"` is for such files in every folder, Cursor's `globs: *.md` only for those
  at the top.
- **A Cursor rule with only a description** is given from the start. One with neither files nor a description is left out, as Cursor gives it
  only when somebody names it.
- **What is left out and why** is printed when `stewpot run` starts. The protocol's `config/explain` also names the files each rule is for.
- Rules files in subfolders, such as `web/.claude/rules`, and those in your home folder are not read.

### Turn all imports off

```toml
[flags]
"import.cross_harness" = false
```

Then nothing of another harness is used, also with `--import`: no instructions, rules, deny rules, skills, hooks or MCP servers. What would have been
read is listed as left out, with this reason. `AGENTS.md` at the top of the project is Stewpot's own format too, and stays. A project
cannot set this one, because deny rules go with it. An administrator can lock the feature in the file for the computer. [Plugins](hooks-and-plugins.md) are not imports.

## Projects

`.stewpot/config.toml` in a project counts once you trust the folder, as it was then. Its deny rules are added to yours, and of limits, budgets,
the mode and what happens after untrusted content, it can only choose stricter ones. It cannot choose the model, the reviewer,
the storage, telemetry or notifications, nor widen the sandbox or add [external agents](external-agents.md). `stewpot config show` lists what was left out.

It can add allow rules, hooks, MCP servers, tools and subagents of its own, which is why nothing counts before you trust the
folder. An administrator who does not want that locks `allow`, `hooks` and `mcp_servers`.

**When the file changes**, whoever changed it, only what makes things stricter counts, such as deny rules and lower limits. The rest waits for you:

1. Look at the change, for example with `git diff .stewpot/config.toml`.
2. Run `stewpot trust` in the folder. It shows the settings as they are now and asks `Trust them? [y/N]`. Answer `y`. It lists what the settings bring. From the next session on they count again. Without a terminal, add `--yes`.

A folder below a trusted one gives its instructions to agents. Its settings count only once you trust that folder itself. An MCP server or a tool of a project that has
the name of one of yours is left out.
