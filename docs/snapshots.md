# Snapshots

A snapshot keeps all files of a folder as they are now. You can go back to it later, whoever changed the files. To take back only what one session did, together with its
conversation, [go back in the session](rewind.md).

## Take a snapshot and go back to it

1. Take one.

   ```sh
   stewpot snapshots create "before the move"
   ```

2. Later, see what going back would change. Nothing changes yet.

   ```sh
   stewpot snapshots diff "before the move"
   ```

3. Go back.

   > **Warning: loss of data.** Files that were not there then are removed. Stewpot keeps the folder as it is now as a snapshot first, and only the newest five of
   > these stay.

   ```sh
   stewpot snapshots restore "before the move"
   ```

   Stewpot lists the changes and asks. In scripts, add `--yes`. The last line names the undo:

   ```text
   removed: c.txt
   Undo this with: stewpot snapshots restore snap_01a2…
   ```

`stewpot snapshots` lists the snapshots of this folder. With `--file`, `diff` and `restore` are only about the files that you name. In the web app, choose **More**, then **Snapshots**.

## Delete a snapshot

> **Caution:** this cannot be undone. It asks first. Where nobody can answer, such as in a script, it changes nothing unless you add `--yes`.

```sh
stewpot snapshots delete "before the move"
```

## Limits

- A snapshot has what an [own copy](copies.md#what-is-in-a-copy) has, without Git data. Going back does not change commits, branches or what is staged.
- `node_modules` and other folders that tools make, and files that a deny rule closes for reading, are not in a snapshot, and going back does not touch them.
- A folder can have 100 snapshots that you took. They stay until you delete them.
- Going back is refused while a session works in the folder, above it or below it, and when a file changed since you looked at the differences.
- A snapshot that you take while a session works can have some files from before a change, and some from after.

> **Warning: exposure of secrets.** Snapshots hold what your files hold, also secrets that no deny rule closes. They are in `project-snapshots/` in the data folder. No tool can read
> them.
