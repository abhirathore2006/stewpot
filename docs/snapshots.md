# Snapshots of a project

A snapshot keeps all files of a folder as they are at one moment. You can go back to it later, whoever changed the files: an agent,
a command or you.

```sh
stewpot snapshots create "before the move"
stewpot snapshots                              # the snapshots of this folder
stewpot snapshots diff "before the move"       # what going back would change
stewpot snapshots restore "before the move"    # shows it, asks, and goes back
stewpot snapshots delete "before the move"
```

`--file` names single files for `diff` and `restore`. In the [web app](../README.md#the-web-app) and the desktop app, **Snapshots** is
under **More**. Open one to see every file that would change, and take the tick from those that are to stay. For clients there are
`snapshot/create`, `snapshot/list`, `snapshot/diff`, `snapshot/restore` and `snapshot/delete`.

To take back only what one session did, together with its conversation, [go back in the session](rewind.md) instead.

## Going back

- Files get their earlier content, those that are gone come back, and **those that were not there then are removed**.
- The folder as it is now is kept as a snapshot first. Going back to that one undoes it. The newest five of these stay for each
  folder; snapshots that you take stay until you delete them, at most 100 for a folder.
- It is refused while a session works in the folder, above it or below it, and if a file changed since you looked at the
  differences. Of sessions in another Stewpot process, those count that run a call at that moment.
- A file that somebody changes at that very moment is left as it is, and named.
- A file that had [untrusted content](untrusted-content.md) in it when the snapshot was taken is marked again when it comes back.

## What is in a snapshot

The same as in an [own copy](copies.md#what-is-in-a-copy), with the same limits, but no Git data at all. Commits, branches and what is
staged stay as they are when you go back. What is not in a snapshot is not touched either: `node_modules` and other folders that
tools make, sockets, and files that a deny rule closes for reading. A deny rule for writing keeps a file as it is.

Files are read one after the other. If a session is at work while you take a snapshot, it can have some files from before a change
and some from after.

Snapshots are in `project-snapshots/` in Stewpot's data folder, which no tool can read. **They hold whatever your files hold**, also
secrets that no deny rule closes, until you delete them. Agents cannot take or use snapshots.
