# Separate copies

With a separate copy, an agent works in a folder of its own that starts out like your project. Sessions and subagents work in the
project folder itself unless you say otherwise. In an own copy, nothing it does reaches the project until somebody brings it back:

```sh
stewpot run --own-copy "try the new parser"
stewpot copies                       # the copies of this folder, and what is in them
stewpot copies diff <id>             # what is different from the project as it is now
stewpot copies apply <id>            # shows what would happen, asks, and brings it back
stewpot copies discard <id>
```

So several agents can work on the same files at the same time. To let several try the same task and compare what they did, see
[several attempts](attempts.md).

In the terminal interface, `/copies` lists them. Choose one to see what differs, to bring it back or to delete it.

In the [web app](web.md) and the desktop app, tick **Work in its own copy of the folder** when you start a
session. **Copies** lists them. Open one to see every changed file, tick those you want, and bring them back or discard the
copy. A file with a conflict is not ticked, and replacing it has to be confirmed again, as has throwing away work.

## Turning it on

| For | How |
| --- | --- |
| One session | `stewpot run --own-copy`; a tick in the web app; for clients, `own_copy` in `session/create` or `session/fork` |
| Every new session | `own_copy = true` in `config.toml`, at the top. A client that passes `own_copy: false` still gets the project folder |
| Subagents | `own_copy = true` under `[agents.NAME]`, or the agent asks for it with `own_copy` in `core.agent` and `core.team` |

In `core.team`, tasks that run at the same time (`fan_out`) get a copy each. The steps of a `pipeline` or `review` share one,
because each goes on with the files of the one before. A subagent without an own copy works where its parent does. The copy of a
subagent whose parent works in a copy is made from that one, and goes back there.

## What is in a copy

The project's files as they are at that moment, **also changes that are not committed** and files Git does not know. It works
with and without Git. Stewpot reads the files one after the other, so if you save files while a copy is being made, it can have
some from before and some from after.

Not in it, and named in the `copy.created` event:

| Left out | Why |
| --- | --- |
| `node_modules`, `.venv`, `__pycache__` and the like, and folders with a `CACHEDIR.TAG`, such as Cargo's `target` | Tools can make them again. Name a [setup command](#setup-install-what-a-copy-lacks), and that is done before the agent starts. Without one the agent is told that they are missing |
| Files that a deny rule closes for reading | A copy must not open them |
| The Git data of submodules and other repositories inside the project | Their files are there |
| Sockets, pipes and devices | They have no content |

On disks where files can share their space (APFS on a Mac, Btrfs and XFS on Linux), a copy takes hardly any until something
changes. On others it takes as much as the files, and is refused above 4 GB. More than 200,000 files are refused everywhere. So
is a copy that would leave the disk with less than 1 GB, and a project that contains the folder where copies go. Nothing falls
back to the shared folder: if there can be no copy, the session or subagent does not start.

Measured on a MacBook with an Apple chip and a release build: this repository, about 400 files with its Git data, takes 0.2 s;
25,000 small files take 3 s.

**Git:** the copy gets a repository of its own with the same branches, commits and index, so `git status`, `git log` and
`git commit` work. It is not a worktree of yours, because agents would then need to write into your repository's folder. It
only reads old commits from there. If you delete or thoroughly clean up the original repository, Git in old copies can stop
working; the files are not affected. No Git program is run to make a copy, and your configuration, hooks, filters and aliases do not come
along. Only your name and address for commits, and a few settings about line ends and file names, do. With filters such as Git
LFS, files can therefore show as changed in the copy. Repositories in the `reftable` format get no Git data.

## Setup: install what a copy lacks

Without `node_modules` and the like, builds and the project's [checks](checks.md) fail in a copy for the wrong reason. Name a command
that prepares each new copy. It is over before the agent starts:

```toml
[setup.npm]
run = "npm ci"
files = ["package-lock.json"]                      # only for projects that have it
sandbox = { network = ["registry.npmjs.org"] }     # it reaches nothing else
```

In your own `config.toml` this holds for all your projects; `files` says which. `stewpot checks` suggests one that fits the lock files of
the folder, and runs and writes nothing. Other tools that make copies or worktrees call this a setup script; the name is the same here.

| Setting | |
| --- | --- |
| `run` | The command, for a shell. 0 means that it worked |
| `files` | Runs only if the project has one of these. Paths start in the project; `*` stands for anything, also over folders |
| `timeout` | Seconds, 600 by default and at most 3600. The time also counts against the time limit of the turn |
| `env` | Variables. `STEWPOT_ROOT_PATH` always has the folder of the project itself, which the command can read and not change |
| `sandbox` | Hosts it may reach, and folders it may read or write besides the copy: `{ network = [], read = [], write = [] }`. Only in your file or the administrator's |
| `after_untrusted` | `true` keeps its network also after untrusted content, see below. Only in your file or the administrator's |
| `enabled` | `false` turns off one of this name |

Several run one after the other, by name. If one fails, the others run all the same.

**Network.** It is closed, as for every command. A package manager needs its registry, so name that, and no more. For a private one that needs a
sign-in, also open the file with the sign-in: `read = ["~/.npmrc"]`. The scripts of the packages it installs run with the same
permissions and could send that file to the hosts you named. What a package manager loads is kept beside the copy
and deleted with it, because it cannot write to the cache in your home. So every copy loads its packages again and keeps them on disk.

**What you see.** `Setup of the copy: npm succeeded (12 s)` in the terminal, the web app and `stewpot run`; for SDKs the events `setup.started` and `setup.finished`
with name, command, outcome, time, end code and output of each. If one fails, you see the end of its output.

**If it fails, the agent starts all the same.** Many tasks need nothing installed, and an agent can often go on. It gets the end of the output as data and is told to say what
it could not check. Whoever started a subagent hears it with the answer. A command that failed or took longer than its `timeout` is not tried again in that copy. One that was
interrupted, by you or by a crash, runs again before the next turn. So does one that the time limit of the turn cut short or never let start; when that limit
cuts it short a second time, it counts as failed. Commands that are over do not run again.

**What it changes is not the agent's work.** Installed files, a changed lock file or new files that Git does not ignore are not in
`stewpot copies diff`, do not come back with `apply`, and call for no checks. Changes and commits from before the setup, by hand or by a hook, still count. What you change by hand while it runs does not.
After a crash of Stewpot nobody can tell the two apart, so everything that is different by then counts as work and shows in the diff.

**If the agent then edits such a file, the whole file comes back**, with what the setup did to it, which can be the work of a script in some package. So
the line about the setup names the files of the project that it changed. `stewpot copies diff` and the web app compare with the file in the project, so they show both parts, and say so at the
file. So does the list that `stewpot copies apply` shows before it asks, and the question when an agent wants to take it. That question goes to you
also in auto mode and when a rule allows the call; only `dangerous` mode asks nobody. The agent can still take the other files.
The mark stays when such a file is moved, copied or brought back once. A file that was moved and then edited is not recognised. After a setup that was cut
short by a crash, you are asked about every file of that copy.

**What holds it**

- One in a project's `.stewpot/config.toml` counts once you [trust](settings.md#settings-of-a-project) the folder, as its hooks and checks do. It cannot replace yours, and `sandbox` and
  `after_untrusted` do not count there. You can give it what it needs in your own file. This goes by the name, so it also holds when a `git pull` changes the command:

  ```toml
  [[sandbox.allow]]
  from = "/home/ann/project"
  setup = "npm"
  network = ["registry.npmjs.org"]
  ```
- It runs in the sandbox, with your deny rules, the network rules and the limits, and what it prints is [masked](masking.md).
- After [untrusted content](untrusted-content.md) it gets no network, and without a sandbox it does not run. This is so when the session has read such text, and when any
  file of the project may hold some, because a session that had read some wrote it. An install can run every file of a project, so none is left out. The line then says which file. Look at it, and
  `stewpot untrusted forget` it. Most sessions
  have read nothing before their first turn, but a subagent counts as having read what its parent had. With `after_untrusted = true` under its name you say beforehand that it may; at the level `ask` that does not count either.
- An administrator can lock one with `locked = ["setup.npm"]`, or all with `"setup"`. Those run in every new copy.
- `setup = false` under `[flags]` turns it off, also for one session.

**When it runs:** once in each copy, before the first turn of whoever starts first in it. Others that share the copy wait.

| | |
| --- | --- |
| Sessions with an own copy, forks with one, subagents, tasks of `fan_out`, [external agents](external-agents.md) | Yes, also in plan mode: it is your command, and changes only the copy |
| Steps of a `pipeline`, forks and subagents that share a copy | Once for all of them |
| A session that is opened again | Not again. If its copy was gone and it gets a new one, yes |
| Copies from before you named a command | Only if no agent has started in them yet |
| Sessions in the project folder itself | No |
| Schedules, sessions started over ACP, A2A or AG-UI, clients that name no configuration | Only what the administrator locked, as with [checks](checks.md#where-they-run) |
| [Replays](replay.md), [`stewpot eval`](evaluation.md) | None. A replay repeats what an agent did, without network, and `eval` makes its own folders |

Servers of the project ([MCP](mcp.md)) and hooks at the start of a session begin before the setup, so they cannot count on what it installs. There is no suggestion for
Cargo and Go, which keep packages in your home folder. The command can read them there.

## Bringing work back

Stewpot knows how every file was when the copy was made. When you bring work back:

- A file that is still like that in the project is replaced, created or removed.
- A file that **was changed in the project too** is a conflict. It is named and left as it is. To take the copy's version all the same,
  name it: `--overwrite <file>`. There is no merging of two versions of one file; if you want both, do that by hand or ask an
  agent.
- A file that a deny rule closes for writing never comes back, whether you name it or not.
- `--file <file>` brings back only that one. What stays can be brought back later.

What was in the project before is kept in the data folder as long as the copy exists, and `apply` says where. More work in the
copy after that is new work, without a conflict.

**Commits do not come back**, only files. They stay in the copy, and `stewpot copies` says so. Empty folders and the Git data of the
copy do not come back either, so no hook the agent planted there does.

An agent does the same with the tool `core.copy` (`list`, `diff`, `take`, `discard`), for the copies of its own subagents only.
Taking is a change to the files it names: rules, approvals, checkpoints and conflicts with other sessions apply as for any other, and a
[rewind](rewind.md) undoes it.

Clients use `copy/list`, `copy/diff`, `copy/apply` (needs the scope to answer approvals) and `copy/discard` (needs the scope to
manage configuration). A client that is limited to some sessions can only look, and only at the copies of those.

## Nothing is thrown away by accident

- A copy with changes, commits, or parts that Stewpot cannot look into is deleted only when you say `discard --unmerged`.
- The copy of a subagent that changed nothing goes when the subagent is done. Others without work in them go when their session is
  deleted, or at a start of Stewpot after a week without use. If you resume such a session, it gets a new copy and is told so.
- After a crash, copies are found again. One that was not finished, in which no agent has worked yet, is removed.
- If the disk with the copies is not there, a session that needs one says so instead of starting over.
- Copies are on this computer only, and in no backup.

They are in `~/.local/share/stewpot/copies`, or where `[storage] copies = "/some/folder"` or `--copies-dir` says. What is
known about them is in `copies/` in the data folder, which no tool can read.

## Safety

The rules for the project hold in the copy too, wherever they name the project's folder: what is closed there is closed here,
and what is allowed there is allowed here instead. The agent can read the project itself but not write to it. That is a deny rule, so no
mode and no approval gets past it, and the sandbox enforces it for commands and hooks even if you opened a folder around the project.
Without a sandbox, a program can go around it, as it can around any other rule.

Stewpot runs nothing from a copy when it compares or brings back. If **you** run Git, a build or an editor in the folder of a copy, it
uses what the agent left there, also in the copy's Git configuration. `stewpot copies diff` shows the changes without that.

Configuration, trust, skills and hooks are those of the project, not of the copy: an agent that edits `.stewpot/config.toml` in its
copy changes nothing for itself. A hook runs in the copy. An MCP server that the project brings is still started in the project
folder; `${workspace}` in its settings means the copy. A server in the sandbox cannot write to the project, even if you gave it that
folder. One that you run outside the sandbox, or on another computer, can write wherever it could before.

## Limits

- No merging inside a file, and a copy cannot be brought up to date with the project. Make a new one.
- The terminal interface brings back all files of a copy at once. To pick some, use `stewpot copies apply --file` or the web app.
- Links that lead out of the project with a relative path lead elsewhere from the copy.
- Not tried on Windows.
