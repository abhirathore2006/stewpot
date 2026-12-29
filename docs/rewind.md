# Go back to earlier files

Before the agent changes files, Stewpot keeps them as they were. You can go back to before any call that changed something, together with the conversation.

**Applies to:** files in the project folder of a session. It works without Git, and never changes Git's own data.

## Go back

1. List the calls that changed files. Without a name, this is the latest session in this folder.

   ```sh
   stewpot rewind
   ```

   Each line has a checkpoint, the time, and the files.

2. See what would happen. Nothing changes.

   ```sh
   stewpot rewind last cp_01a2… --preview
   ```

   ```text
   would be removed: a.txt
   would be restored: b.txt
   would be brought back: gone.txt
   ```

3. Go back. Stewpot shows the same list and asks. In scripts, add `--yes`: without a terminal nothing changes.

   ```sh
   stewpot rewind last cp_01a2…
   ```

   The last lines name the new session, and the command that undoes this:

   ```text
   The conversation goes on in a new session: stewpot resume 01a2…
   Undo this with: stewpot rewind 01a2… cp_01a2…
   ```

The old session stays. In the terminal interface, type `/rewind`. In the web app, open the session, then **Details**, then **Go back**.

## Files that somebody else changed

A file that you, your editor or another session changed after the agent is left as it is, and named:

```text
left as it is: a.txt (someone else changed it after the agent did)
To restore such a file all the same, name it with --overwrite.
```

`--overwrite a.txt` restores it too. The undo then has its present content.

A file is also left when nobody can tell who changed it: another session ran a command at the same time, or Stewpot was killed while a command ran.

> **Caution:** a program outside Stewpot that writes a file while a command of the agent runs looks like that command. Stewpot does not notice the difference. Its version is
> what the undo brings back.

## What comes back

Contents, new and deleted files and folders, renames, links and permission bits. It does not matter whether the edit tool, a command, a hook, an MCP server or a subagent made the
change.

| Does not come back | Reason |
| --- | --- |
| Anything outside the project folder | Stewpot never writes there |
| `.git`: commits, branches, index, stash | Stewpot does not touch it |
| `node_modules`, `.venv`, `__pycache__` and folders like them, and each folder with a `CACHEDIR.TAG`, such as Cargo's `target` | Tools make them again. Changes deep inside are not noticed |
| Files of more than 4 MiB that a command changes; for the edit tool, 32 MiB | Size |
| What is beyond 20,000 files, 256 MiB, or 5 seconds of looking | Files nearer the top come first |
| Files that a deny rule closes | Stewpot does not read them |
| Owners, access lists, extended attributes, times and hard links | Only the content and permission bits are kept |

What was not covered is named in the preview and in the result.

A session keeps 512 MiB for this. Then the oldest contents go. With less than 1 GiB free on the disk, commands are not covered. If Stewpot can keep nothing, the call still
runs, and you are told.

## Where the earlier contents are

> **Warning: exposure of secrets.** A file that the agent may read, also `.env`, is kept like any other. If a command changes it, its old content becomes part of the session,
> also in Postgres or S3. To prevent that, [close the file with a deny rule](permissions.md#forbid-something).

- What a call changed is part of the session. It goes when you delete the session.
- To notice changes, Stewpot keeps a copy of the covered files in `snapshots/` in the data folder. It stays on this computer, no tool can read it, and it goes a week after the last use, sooner
  above 2 GiB.

To turn all of this off, set `"checkpoints" = false` below `[flags]`. You cannot go back then.

## Several sessions in one folder

When a session is about to write a file that somebody else changed since it last read it, the call is stopped. Nothing is written, and the agent is told to read the file again. When a command
replaced such a file, you and the agent are told, and the other version is in the checkpoint.

This works between Stewpot programs on one computer that use the same data folder. To keep agents apart, give each an [own copy](copies.md).
