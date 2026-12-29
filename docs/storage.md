# Storage: files, Postgres, S3

Stewpot keeps its state in files on this computer. That needs no setup, and for most people it is the right choice. You
can keep it elsewhere instead:

| | Files (default) | Postgres | S3-compatible service |
| --- | --- | --- | --- |
| Session logs, agents, tasks, schedules, timers, locks | yes | yes | no: it has no locks that end with their holder |
| Artifacts, files of checkpoints, webhook bodies | yes | yes | yes, from 64 kB on |

An S3-compatible service works together with files or with Postgres, and holds only large things. Smaller ones stay with
the rest.

**Always files on this computer:** memory, which you can read and edit; `config.toml`, skills and plugins; scratchpads; and
the copies of project files that checkpoints compare with ([rewind.md](rewind.md)); own copies of projects that agents work in ([copies.md](copies.md)); and
everything that lets someone in or act as you: access tokens, signed-in browsers, model keys, sign-ins, credentials and
webhook secrets.

## Setting it up

1. Describe the place in `~/.stewpot/config.toml`. Describing it changes nothing yet.

   ```toml
   [storage.postgres]
   host = "db.example.org"
   database = "stewpot"
   user = "stewpot"
   password_file = "~/.stewpot/auth/postgres-password"

   [storage.s3]
   url = "https://s3.eu-central-1.amazonaws.com"
   bucket = "my-stewpot"
   region = "eu-central-1"
   keys_file = "~/.stewpot/auth/s3-keys"
   ```

2. Put the password in its file, and the two S3 keys in theirs: the key ID on the first line, the secret key on the
   second. Only you may be able to read them (`chmod 600`); otherwise Stewpot refuses them.
3. Stop the service, move, and start it again:

   ```sh
   stewpot storage move --state postgres --large s3
   ```

To start with a new, empty database instead of moving, write `state = "postgres"` and, if you like, `large = "s3"` under
`[storage]` yourself.

| Setting | Meaning |
| --- | --- |
| `storage.state` | `files` (default) or `postgres` |
| `storage.large` | `state` (default: with everything else) or `s3` |
| `storage.sessions` | Folder for files; `~/.stewpot` by default |
| `storage.encrypt` | `true` [encrypts new sessions](#encrypted-sessions); off by default |
| `storage.keys` | Folder for the keys of encrypted sessions; `~/.stewpot/session-keys` by default |
| `storage.postgres` | `host`, `database`, `user`; optional `port` (5432), `schema` (`stewpot`), `password_file`, `ca_file` |
| `storage.s3` | `url`, `bucket`; optional `region` (`us-east-1`), `prefix` (`stewpot`), `keys_file`, `ca_file` |

Without a file, the password comes from `STEWPOT_POSTGRES_PASSWORD`, and the keys from `STEWPOT_S3_ACCESS_KEY_ID` and
`STEWPOT_S3_SECRET_ACCESS_KEY`. There is no setting for the values themselves, and `stewpot` never shows them.

**Encryption is required**, with a valid certificate, unless the host is `localhost`, a loopback address or a Unix socket.
There is no setting to turn it off. `ca_file` names the authority of a private certificate, in PEM form. For Postgres it
replaces the public ones, and also turns encryption on for this computer.

**What Postgres needs:** version 14 or later, a UTF-8 database, and a user who may create a schema or owns the one you
name. Stewpot makes its tables itself. Connect to the database directly or through a pool in *session* mode. PgBouncer in
transaction mode shares connections, and with them the locks, so it must not be used.

**What S3 needs:** a bucket that exists, and keys that may read, write, delete and list in it. Addresses have the form
`host/bucket/key`. Do not turn on rules that delete old objects.

## Encrypted sessions

```toml
[storage]
encrypt = true
```

Each new session is then encrypted with a key of its own (AES-256-GCM) before it goes to the disk, the database or the bucket. **When
you delete the session, its key is deleted too.** Whatever is left of it elsewhere can then no longer be read: in a backup of the
database, in an old version of an object, or in a part of the disk that was not written over. The same happens to sessions that
[are deleted by age](../README.md#where-things-are-kept-and-resuming).

The keys are small files in `~/.stewpot/session-keys`, and never go to the database or the bucket.

- **Without its key a session is lost.** If you copy `~/.stewpot` by hand, take the keys along, and if you change `keys`, move the
  files there first. A session without its key is not in the list; `stewpot storage check` names it, and a backup leaves it out. `stewpot backup` does not need
  them: it writes the sessions as they are, readable, and restoring encrypts them again if the setting is on.
- **A copy of the keys undoes the deletion.** If a backup program saves the folder with the keys, a deleted session can be read with
  that backup. Name another folder with `keys`, one that is not backed up, or take the folder out of the backup. Exports and
  `stewpot backup` files that you made keep what they have.
- **It does not protect from somebody who can read your files,** because the keys are on the same computer. The encryption of the
  whole disk (FileVault, LUKS, BitLocker) does.
- **Encrypted are** the log of a session, its description, its checkpoints and its attachments. **Not encrypted are** scratchpads, memory,
  artifacts, tasks, messages between agents, notifications, and the copies of project files that Stewpot compares with to see what a
  command changed.
- If Stewpot is stopped in the middle of a deletion, it finishes that the next time it uses the same storage. If you change the
  address of the storage before that, the key stays.
- Sessions from before stay as they are, and can be used side by side. `stewpot storage move` to another place encrypts them on the
  way, with new keys; the old copy keeps its own, also when you delete a session in the new place, until you remove both. If you turn the setting off, encrypted sessions go on being encrypted.

## Shared scratchpads

Each session has a scratchpad of its own. If several work on one thing, give them another one with a name:

```sh
stewpot run --shared-scratch plans "Compare the three designs and write down what you find"
```

or `shared_scratch: ["plans"]` in `session/create`. Its files are `shared:plans/...` for the agent, and in commands it uses the
folder. The first session makes it.

- **Only sessions you name it for have it.** An agent cannot join one. A subagent gets those that its lead has and names for it, a fork
  none unless you say so. Through a service it takes the `answer_approvals` scope. External agents cannot use one.
- **All in it read and write the same files.** If one of them has read [untrusted content](untrusted-content.md), so has each that
  reads there afterwards.
- **It has the limits of any scratchpad,** and counts in the total. It goes when no open session has it and nothing in it changed for
  `scratch_retention_days`, or when you delete the last session that had it. If Stewpot cannot read one of your sessions then, it
  stays, as that one may have it. A command that fills it over a limit is ended, and so may be another one that uses it at the time.
- **A command gets it only if the full name of the folder is in it,** which the agent is told. To all others it is closed. So it is for
  your checks and tools; a tool can also name it in `fs_read` or `fs_write`, as `shared:plans`.
- **Other sessions have no such name for it,** and their commands cannot write there. Like any file of yours that no rule closes, an
  agent can read it if it finds the folder.

## Commands

| Command | What it does |
| --- | --- |
| `stewpot storage show` | Where everything is, and whether it answers |
| `stewpot storage check` | Reads everything and checks the hash chain of every session, also while the service runs. `--clean` removes uploads that belong to nothing any more |
| `stewpot storage move --state files\|postgres --large state\|s3` | Moves everything and switches |

A move copies everything, reads it back and compares, checks every hash chain, and only then changes `config.toml`. The
rest of that file stays as it is.

- **Nothing is deleted.** The old copy stays until you remove it: the folders `sessions`, `artifacts`, `webhooks`, `calls`
  and the `.json` files beside them; `DROP SCHEMA stewpot CASCADE`; or the prefix in the bucket. It is marked, so Stewpot
  does not use it by accident.
- **It can be interrupted.** Run the same command again and it goes on. Until it has switched, the old place stays in use.
- **It refuses while Stewpot is running** with that data, or when a session is open in a terminal.
- **It needs an empty place.** To move back to files while the first copy is still there, name another folder with
  `--folder`. For the same database, name another schema with `--schema`.
- **A damaged log stops it.** `--keep-damaged` copies such a session as it is.

## When it is away

- An event counts as saved once the database has it on disk. If the connection breaks before the answer comes, Stewpot
  connects again and looks, so an event is neither lost nor written twice.
- After about 10 seconds without a connection the step fails, the turn stops, and commands say that the storage does not
  answer. A connection that is open but silent takes longer, up to five minutes for a long log. When the storage is back, the next message goes on
  in the same session. The health check reports `store unavailable` meanwhile.
- If another Stewpot took a session over in the meantime, the first one can no longer write to it. If another service took
  over, the first one refuses all changes, and its health check fails until you restart it.
- If the database comes back as an older copy, for example after a failover that lost the last seconds, writing to a
  session that is open stops with an error instead of continuing over the gap.

## Limits

- Every event is a round trip to the database, so keep it close. With 1 ms you will not notice; with 100 ms you will.
- One service at a time works with a database schema. A second one does not start its scheduler.
- Postgres takes a record of up to about 1 GB, and it goes over the wire whole. Use `large = "s3"` for big artifacts.
- Without `encrypt`, whoever runs the database or the bucket can read what is stored. With it they can still read what
  [is not encrypted](#encrypted-sessions). See the [threat model](threat-model.md).
- `stewpot backup` works with every kind of storage and holds the large things as well. `stewpot restore` writes to the
  storage that the restored `config.toml` names, which must be empty; `--replace` can move only files aside.

## For developers

A backend implements `Store` in `crates/stewpot-core/src/store`, and passes `conformance::check` there. Something that only
keeps bytes implements `Objects`, and `SplitStore` puts it beside a store. `crates/stewpot-storage` has Postgres and S3.
Its `tests/real.rs` runs against real servers in CI, also while they are killed and over bad lines. On your own computer
these tests skip themselves, unless you set the variables listed at the top of that file.
