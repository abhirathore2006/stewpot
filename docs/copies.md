# Own copies of a project

Sessions and subagents work in the project folder itself unless you say otherwise. With an own copy, an agent works in a
separate folder that starts out like yours, and nothing it does reaches the project until somebody brings it back:

```sh
stewpot run --own-copy "try the new parser"
stewpot copies                       # the copies of this folder, and what is in them
stewpot copies diff <id>             # what is different from the project as it is now
stewpot copies apply <id>            # shows what would happen, asks, and brings it back
stewpot copies discard <id>
```

So several agents can work on the same files at the same time, or try the same task in different ways, and you keep what you
like.

In the [web app](../README.md#the-web-app) and the desktop app, tick **Work in its own copy of the folder** when you start a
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
| `node_modules`, `.venv`, `__pycache__` and the like, and folders with a `CACHEDIR.TAG`, such as Cargo's `target` | Tools can make them again, and the agent is told so. It costs time: dependencies have to be installed and built again |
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
- The terminal interface shows no differences yet; use `stewpot copies`, or the web app.
- Links that lead out of the project with a relative path lead elsewhere from the copy.
- Not tried on Windows.
