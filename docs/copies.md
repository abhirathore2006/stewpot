# Separate copies

A separate copy gives an agent a folder of its own that begins as your project, so that nothing reaches the project until you bring it back.

**Applies to:** the terminal, the web app and the desktop app, with and without Git. It has not been tried on Windows.

Sessions and subagents work in the project's folder itself unless you say otherwise. With copies, several agents can work on the same files at the same time. To let several do the same task, see [parallel attempts](attempts.md).

## Work in a copy

1. Start a session in its own copy.

   ```sh
   stewpot run --own-copy "Write line 2 in capitals"
   ```

   The last lines name the copy:

   ```text
   This session works in its own copy of the project. See its changes with: stewpot copies diff copy_01a2c380be53766aa5cfb1a7e9490f72
   Bring them back with: stewpot copies apply copy_01a2c380be53766aa5cfb1a7e9490f72
   ```

   In the web app, tick **Work in its own copy of the folder** when you start a session.

2. List the copies of this folder.

   ```sh
   stewpot copies
   ```

3. See what differs from the project as it is now. If the folder has one copy only, you can leave out the ID.

   ```sh
   stewpot copies diff copy_01a2c380be53766aa5cfb1a7e9490f72
   ```

   ```text
   == list.txt
   --- a/list.txt
   +++ b/list.txt
   @@ -1,3 +1,3 @@
    one
   -two
   +TWO
    three
   ```

4. Bring the changes back. Stewpot shows what would happen and asks.

   ```sh
   stewpot copies apply copy_01a2c380be53766aa5cfb1a7e9490f72
   ```

   ```text
   would be changed: list.txt
   would be created: new.txt
   ```

   After your yes, it names each file and says where the earlier files are kept, for as long as the copy exists. `--file FILE` brings back one file. `--preview` only shows.

5. Delete the copy.

   ```sh
   stewpot copies discard copy_01a2c380be53766aa5cfb1a7e9490f72
   ```

In the web app and the desktop app, use **Copies**. In the terminal interface, use `/copies`; it brings back all files of a copy at once.

### Conflicts

A file that was changed in the project too since the copy was made is a conflict. It is named and left as it is:

```text
created: new.txt
left as it is: list.txt (it was changed in the project too since the copy was made)
To replace a file that was changed in both, name it with --overwrite.
```

> **Warning: loss of data.** `--overwrite FILE` replaces the project's version of the file with that of the copy. The two are not merged.

A file that a deny rule closes for writing never comes back. **Commits do not come back**, only files. Empty folders and the copy's Git data do not either.

## Turn it on

| For | How |
| --- | --- |
| One session | `stewpot run --own-copy`; the tick in the web app; `own_copy` in `session/create` or `session/fork` |
| Every new session | `own_copy = true` at the top of `config.toml`. A program that passes `own_copy: false` still gets the project's folder |
| Subagents | `own_copy = true` below `[agents.NAME]`, or the agent asks for it with `own_copy` in `core.agent` and `core.team` |

In `core.team`, tasks of a `fan_out` get a copy each. The steps of a `pipeline` or `review` share one. The copy of a subagent whose parent works in a copy is made from that one, and goes back there.

## What is in a copy

The project's files as they are at that moment, **also changes that are not committed** and files that Git does not know.

> **Caution:** Files are read one after the other. If you save files while a copy is made, it can have some from before and some from after.

Not in it, and named in the `copy.created` event:

| Left out | Why |
| --- | --- |
| `node_modules`, `.venv`, `__pycache__` and the like, and folders with a `CACHEDIR.TAG`, such as Cargo's `target` | Tools can make them again. Name a [setup command](#setup-install-what-a-copy-lacks), and that is done before the agent starts. Without one the agent is told that they are missing |
| Files that a deny rule closes for reading | A copy must not open them |
| The Git data of submodules and other repositories inside the project | Their files are there |
| Sockets, pipes and devices | They have no content |

- A copy has at most 200,000 files. On a disk where files cannot share their space, it has at most 4 GiB. APFS on a Mac, and Btrfs and XFS on Linux, can share it, so a copy takes hardly any space there.
- A copy that would leave the disk with less than 1 GiB is refused.
- If there can be no copy, the session does not start. It never works in the project's folder instead.

**Git** works in the copy: it has a repository of its own with the same branches, commits and index. It reads old commits from the project's repository, so if you delete that, Git in the copy can stop working. Your hooks, filters and aliases do not come along. With Git LFS, files can therefore show as changed. Repositories in the `reftable` format get no Git data.

## Setup: install what a copy lacks

Without `node_modules` and the like, builds and [checks](checks.md) fail in a copy. A setup command prepares each new copy before the agent starts.

1. See what Stewpot suggests for the folder. This runs and writes nothing.

   ```sh
   stewpot checks
   ```

   ```toml
   [setup.npm]
   run = "npm ci"
   files = ["package-lock.json"]
   sandbox = { network = ["registry.npmjs.org"] }
   ```

2. Put it into your own `config.toml`.
3. Start a session in a copy. The result of each command is shown:

   ```text
   Setup of the copy: words succeeded (under 1 s)
   ```

| Setting | Meaning |
| --- | --- |
| `run` | The command, for a shell. End code 0 means that it worked |
| `files` | Runs only if the project has one of these. Paths start in the project; `*` stands for anything, also over folders |
| `timeout` | Seconds: 600 unless you set it, at most 3600. The time also counts against the time limit of the turn |
| `env` | Variables. `STEWPOT_ROOT_PATH` always has the folder of the project, which the command can read and not change |
| `sandbox` | Hosts it may reach, and folders it may read or write besides the copy: `{ network = [], read = [], write = [] }`. Only in your file or the administrator's |
| `after_untrusted` | `true` keeps its network also after untrusted content. Only in your file or the administrator's |
| `enabled` | `false` turns off the one of this name |

- **Several** run one after the other, by name. If one fails, the others still run, and **the agent starts all the same**. It gets the end of the output.
- **The network is closed** but for the hosts that you name.

> **Warning: exposure of secrets.** The scripts of packages run with the permissions of the setup command. If you open a file with a sign-in, such as `read = ["~/.npmrc"]`, they can read it and send it to the hosts that you named.

- **After [untrusted content](untrusted-content.md)** in the session or in any file of the project, a setup command gets no network, and without a sandbox it does not run. `after_untrusted = true` below its name allows it. At the level `ask` that does not count.
- **What it changes is not the agent's work**: it is not in `copies diff` and does not come back. If the agent then edits such a file, the whole file comes back with both parts. The difference and the question say so, and in every mode but `dangerous` you are asked.
- **Each command runs once** in a copy. One that was interrupted runs again before the next turn.
- **From a project**, a setup command counts once you [trust](settings.md#settings-of-a-project) the folder. Its `sandbox` and `after_untrusted` do not count. You can give it hosts in your own file, by name. This also holds when a `git pull` changes the command:

  ```toml
  [[sandbox.allow]]
  from = "/home/ada/project"
  setup = "npm"
  network = ["registry.npmjs.org"]
  ```

- An administrator can lock one with `locked = ["setup.npm"]`, or all with `"setup"`. `setup = false` below `[flags]` turns the feature off.

| Where | Does it run? |
| --- | --- |
| Sessions with an own copy, forks with one, subagents, tasks of `fan_out`, [external agents](external-agents.md) | Yes, also in plan mode: it is your command, and changes only the copy |
| Steps of a `pipeline`, forks and subagents that share a copy | Once for all of them |
| A session that is opened again | Not again. If its copy was gone and it gets a new one, yes |
| Copies from before you named a command | Only if no agent has started in them yet |
| Sessions in the project folder itself | No |
| Schedules, sessions started over ACP, A2A or AG-UI, clients that name no configuration | Only what the administrator locked, as with [checks](checks.md#where-they-run) |
| [Replays](replay.md), [`stewpot eval`](evaluation.md) | None. A replay repeats what an agent did, without network, and `eval` makes its own folders |

MCP servers and hooks at the start of a session begin before the setup, so they cannot count on what it installs.

## What is deleted, and when

- `discard` refuses a copy with work that you did not bring back. `--unmerged` deletes it all the same.
- The copy of a subagent that changed nothing goes when the subagent is done. Others without work go when their session is deleted, or after a week without use. If you resume such a session, it gets a new copy and is told so.

> **Caution:** Copies are on this computer only, and in no backup.

Copies are in `~/.local/share/stewpot/copies`, or where `[storage] copies = "/some/folder"` or `--copies-dir` says.

## What holds a copy

- The rules for the project hold in the copy too. The agent can read the project and not write to it. The sandbox enforces this for commands and hooks. Without a sandbox, a program can go around it.
- Stewpot runs nothing from a copy when it compares or brings back.

> **Warning: loss of protection.** If you run Git, a build or an editor in the folder of a copy yourself, it uses what the agent left there, also in the copy's Git configuration. `stewpot copies diff` shows the changes without that.

- Settings, trust, skills and hooks are those of the project. An agent that edits `.stewpot/config.toml` in its copy changes nothing for itself.
- An MCP server that runs outside the sandbox, or on another computer, can write wherever it could before.

## Limits

- A copy cannot be brought up to date with the project. Make a new one.
- Links with a relative path that leads out of the project lead elsewhere from the copy.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `nothing was changed; add --yes to go ahead without being asked` | There is no terminal to ask at | Run it in a terminal, or add `--yes` after you read the preview |
| `left as it is: … (it was changed in the project too since the copy was made)` | A conflict | Bring over what you want by hand, or name the file with `--overwrite` |
| `this copy holds work that was not brought back` | `discard` would lose work | Bring it back, or add `--unmerged` |
| `Setup of the copy: … failed …: it had no network` | The command needs a host | Name the host below `sandbox` |

## For programs

`copy/list` and `copy/diff` need the scope `read_events`, `copy/apply` needs `answer_approvals`, `copy/discard` needs `manage_config`. A client that is limited to some sessions can only look, at the copies of those. An agent uses the tool `core.copy` (`list`, `diff`, `take`, `discard`), for the copies of its own subagents only; what it takes is a change like any other, with rules, approvals and [rewind](rewind.md).
