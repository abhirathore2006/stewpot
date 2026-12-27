# Rewind, and several sessions in one folder

Before the agent changes files, Stewpot keeps them as they were. You can go back to before any call that changed something,
also when a command changed it:

```sh
stewpot rewind                       # the calls of the latest session here that changed files
stewpot rewind last cp_01a2…         # shows what would happen, then asks
stewpot rewind last cp_01a2… --preview
```

The files go back in place, and the conversation goes on in a new session from that moment. The old session stays, and the
answer names a checkpoint that undoes the rewind. Clients use `session/rewind`, with `preview` and `overwrite`.

In the terminal interface, `/rewind` lists the same points, shows what would happen and asks.

In the web app and the desktop app, open the session and choose **Details**, then **Go back**. Before anything changes, you see which files
get their earlier content back, come back or are removed, and tick those that someone else changed if you want them put back too.
The list then has a line to undo it.

## Work of others stays

A rewind only touches a file that is still exactly as the agent left it. If you, your editor or another session changed it
afterwards, or in between, it is a conflict: it is named and left as it is. To restore it all the same, name it with
`--overwrite <file>`. Its present content is then kept for the undo.

A file is also a conflict when nobody can tell who changed it: another session ran a command at the same time, or Stewpot was
killed while a command ran. Something **outside** Stewpot that writes a file while a command of the agent runs looks like that
command, and is not noticed. Its version is what the undo brings back.

Git's own data is never read or written: not the index, branches, stash, hooks or config. A commit the agent made stays.
Rewind works without Git.

## What is covered

Changes by the edit tool, shell commands (also in the background), hooks, command tools, MCP servers, tools of the client and
subagents: contents, new and deleted files and folders, renames, links, and permissions.

What is **not** covered is named when it changes, in the preview and in the result:

| Not covered | Why |
| --- | --- |
| Anything outside the project folder | A rewind never writes there. Scratchpads are the agent's own |
| `.git` | See above |
| `node_modules`, `.venv`, `__pycache__` and the like, and every folder with a `CACHEDIR.TAG`, such as Cargo's `target` | Tools can make them again. Changes deep inside are not noticed at all |
| Files over 4 MB that a command changes (32 MB for the edit tool) | Each command would have to copy them first |
| More than 20,000 files, or 256 MB, or what 5 seconds of looking do not reach | The same. Files nearer the top come first |
| Files a deny rule closes | They are not even read. See below |
| Owners, access lists, extended attributes, times and hard links | Only the content and the permission bits come back |

One session keeps 512 MB for rewinding; then the oldest contents go. With less than 1 GB free on the disk, commands are not
covered. If no checkpoint can be made at all, the call still runs, and you are told.

## What it costs

Around a command, Stewpot looks at the size and times of every file and reads only what changed. Measured on a MacBook with an
Apple chip and a release build:

| Project | First command ever | Each command after that |
| --- | --- | --- |
| This repository, 388 files | about 0.1 s more | 12 ms more |
| 25,000 small files (20,000 covered) | about 2 s more | 130 ms more |

`checkpoints = false` under `[flags]` turns all of this off.

## Where the copies are

- What a rewind needs, the earlier contents of files a call changed, is part of the session: it is in the
  [storage](storage.md) you chose, in backups, and goes when the session is deleted.
- To know those contents, a copy of the covered files is kept in `snapshots/` in the data folder. It stays on this computer
  whatever the storage, is in no backup, can be read by you only and by no tool, and is shared by the sessions of that folder. It
  goes a week after the last use, sooner above 2 GB; content that no file has any more goes after a day. With
  `sessions = "temporary"` it goes when Stewpot stops.

**Keys and `.env` files:** a file that a deny rule closes is never copied. A file the agent may read, `.env` included, is copied like
any other, because losing it is as bad, and the agent can read it anyway. If a command changes it, its old content becomes part
of the session, also in Postgres or S3. If you do not want that, close it:

```toml
[[deny]]
id = "env"
match = "path"
path = "*/.env*"
```

## Several sessions in one folder

Stewpot notices when two sessions, or two subagents, change the same file:

- **Before a change:** a session remembers each file as it last read or left it. If it is about to write one that someone else
  changed since, the call is stopped, nothing is written, and the agent is told who it was and to read the file again.
- **After a change:** what a command will write is not always known beforehand. If it replaced someone else's version, the agent
  and you are told, and that version is in the checkpoint.

Both are `workspace.conflict` events in the log. It works between processes on one computer that use the same data folder; other
programs are noticed by the content of the file. Every lock ends with the process that holds it, so a session that dies blocks
nobody.

Limits: an edit of a file the session never read is not stopped, because the text it replaces has to match exactly.

To keep agents out of each other's way altogether, give each its [own copy](copies.md). Everything on this page works in a copy
too, for the files of the copy.
