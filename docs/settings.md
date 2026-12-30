# Configuration files

Stewpot reads its settings from TOML files named `config.toml`. This page says where they are, which one counts, and how to change them.
[Settings](settings-reference.md) lists every key.

## Which file counts

| File | Whose | What it can do |
| --- | --- | --- |
| `/etc/stewpot/config.toml` | The administrator | Gives defaults, and [holds settings](administrator.md) that nobody can loosen |
| `~/.stewpot/config.toml` | You | Everything that the administrator leaves to you |
| `.stewpot/config.toml` in a project | The project | Counts after you [trust](quick-start.md#trust-the-project) the folder. It can mostly make things stricter; see [Settings of a project](#settings-of-a-project) |

An option of a command, such as `--mode`, counts for one session and goes before your file. What the administrator locked holds against it.

## Change your settings

1. Open `~/.stewpot/config.toml` in an editor, or create it. For example:

   ```toml
   mode = "auto"

   [budgets]
   max_cost_usd = 5

   [[deny]]
   id = "env-files"
   match = "path"
   path = "workspace/*.env"
   ```

2. Look for mistakes.

   ```sh
   stewpot config check
   ```

   It says `has no mistakes`, or names the file, the line and the mistake, and ends with exit code 1.

3. See what counts in the current folder, and which file each value comes from.

   ```sh
   stewpot config show
   ```

New sessions use the new settings. An open session keeps those it started with.

`config show` prints the names of rules, hooks and servers, not their commands, and no keys. Under `Left out` it lists what does not count, with the reason.

**Note:** with a mistake in your file no session starts. Without the file your deny rules would be missing, so Stewpot does not go on without it.

## Turn features on and off

Some parts of Stewpot are features that you can turn on and off. [Settings](settings-reference.md#features) lists them with their defaults. `stewpot config
features` lists them as they are in this folder: on or off, and who decided that.

| Where | How | Counts for |
| --- | --- | --- |
| Your file | `"tools.code_mode" = true` below `[flags]` | New sessions |
| Environment | `STEWPOT_FLAGS="tools.code_mode, skills=off"` | Sessions started with this variable. It goes before the files |
| Option | `stewpot run --enable tools.code_mode`, `--disable skills` | One session. It goes before the variable |

- A name that does not exist in `STEWPOT_FLAGS` is an error: `there is no feature "nonsense"`.
- A project can turn features off, never on.
- A session keeps the features that it started with, also when you resume it. A new session has the settings of now.
- What the administrator locked holds against all of these.

Two features that are off unless you turn them on:

- `tools.code_mode`: the model can write a JavaScript program that calls its tools. Each call is checked like a direct one.
- `tools.search`: with more than 20 tools from outside, such as those of MCP servers, the model gets a search tool in place of the whole list.

## Settings of a project

A project's file counts only after `stewpot trust`.

| It can | It cannot |
| --- | --- |
| Add deny rules | Remove yours |
| Lower limits and budgets, choose `plan` or `manual` | Raise limits, choose `auto` or `dangerous`, or loosen your mode |
| Add allow rules, hooks, MCP servers, tools, checks and subagents | Choose the model or the reviewer, or instruct the reviewer |
| Turn features off | Turn features on |
| | Widen the sandbox, say that an MCP server is trusted, or add [external agents](external-agents.md) |

> **Warning: loss of protection.** A project's allow rules, hooks and MCP servers count once you trust the folder. Read `.stewpot/config.toml` before you do.

An administrator who does not want that locks `allow`, `hooks` and `mcp_servers`.

An MCP server or a tool of a project that has the name of one of yours is left out. A folder below a trusted one gives its instructions to agents; its settings count only once you trust that folder itself.

### When the file changes

Whoever changed it, only what makes things stricter counts from then on, such as deny rules and lower limits. To take the rest:

1. Look at the change, for example with `git diff .stewpot/config.toml`.
2. Run `stewpot trust` in the folder. It shows the settings and asks `Trust them? [y/N]`.
3. Answer `y`. It prints `trusted` with the folder, and lists what the settings bring. They count in new sessions.

Where nobody can answer, such as in a script, it changes nothing unless you add `--yes`.

## In the web app

**Settings** in the [web app](web.md#settings) and the desktop app shows what counts, and which file it comes from. To change something there:

1. On the computer that runs Stewpot, print a code. It works once, for ten minutes.

   ```sh
   stewpot web settings
   ```

2. Paste the code into the page. This one browser can now change your settings for 15 minutes.

Being signed in is not enough for a change, so a lost phone cannot make one. These can be changed there:

- `model`, `reviewer_model`, and `mode` (`plan`, `manual` or `auto`)
- `[masking.kinds]`: what happens to each kind of sensitive information
- `[guardrails]` `use`: the sets that come with Stewpot
- `[network]` `only` and `block`, with up to 500 hosts each
- `enabled` of an [external agent](external-agents.md)

For everything else, change the file. When a change protects less, the page says what will no longer hold, and writes nothing until you agree. What the
administrator holds is refused.

## Where the folders are

Without another choice, everything is in `~/.stewpot`, apart from scratchpads and own copies. The first of these that fits counts:

1. `--data-dir`, or the variable `STEWPOT_DATA_DIR`: all is in that folder.
2. `~/.stewpot`, if it exists.
3. The folders of the [XDG convention](https://specifications.freedesktop.org/basedir-spec/latest/), if `XDG_CONFIG_HOME` or `XDG_STATE_HOME` is set to an absolute path, or a
   `stewpot` folder exists in one of them.
4. `~/.stewpot`, which Stewpot then creates.

| XDG folder | Without the variable | Holds |
| --- | --- | --- |
| `$XDG_CONFIG_HOME/stewpot` | `~/.config/stewpot` | `config.toml` and `skills` |
| `$XDG_STATE_HOME/stewpot` | `~/.local/state/stewpot` | Sessions, memory, keys, trusted folders, plugins and logs |
| `$XDG_DATA_HOME/stewpot` | `~/.local/share/stewpot` | Scratchpads and own copies. On macOS this variable counts only when the XDG folders are in use |

`stewpot doctor` shows the folders in use. The agent's tools cannot read any of them, also not those that do not count.

Keys are never in `config.toml`. They are in the `auth` folder of the data folder.

### Move to the XDG folders

> **Caution:** stop Stewpot first: close its sessions, and run `stewpot service uninstall` if you use the service.

```sh
mkdir -p ~/.config/stewpot ~/.local/state
mv ~/.stewpot ~/.local/state/stewpot
mv ~/.local/state/stewpot/config.toml ~/.config/stewpot/
mv ~/.local/state/stewpot/skills ~/.config/stewpot/        # if there is one
stewpot doctor                                             # shows the new folders
stewpot service install                                    # if you use the service
```

## If something goes wrong

| Message | Cause | Action |
| --- | --- | --- |
| ``unknown field `modell`, expected one of …`` | A key that does not exist | Correct the name in the line that the message names |
| `[notices] is now called [notifications]; …` | A name from an earlier version | `stewpot config migrate`. `--dry-run` only shows what would change. The earlier file stays as `config.toml.before` |
| `config version 9 is newer than this build supports (2)` | A newer Stewpot wrote the file | Update Stewpot |
| `Stewpot's settings are in … and in …, and only one can count` | `config.toml` or `trusted.json` is in two of the folders above | Move one away, or name the folder with `--data-dir` |
| `project is not trusted` below `Left out` | You did not trust the folder | Read its settings, then `stewpot trust` |
