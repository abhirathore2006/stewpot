# Back up, restore and export

A backup is one file with your sessions, agents, tasks, schedules, artifacts, memory, plugins and settings.

## Make a backup

The service can go on running.

```sh
stewpot backup stewpot.tar
```

```text
backed up 60 sessions, 182 files in all
Left out: access tokens, signed-in browsers, model keys, credentials and the ChatGPT sign-in (--with-secrets adds them).
Your project folders are not in it. What was said in sessions, and what you wrote into config.toml, is.
```

`-` in place of a name writes to the standard output. An existing file is not replaced.

> **Warning: exposure of secrets.** A backup is not encrypted. It holds what was said in your sessions. With `--with-secrets`, whoever has the file can act as you.

## Restore a backup

> **Warning:** restore only your own backups. Settings and plugins in one can run programs.

1. Stop the service. If you installed it, use `stewpot service uninstall`. That keeps sessions and settings.
2. Restore.

   ```sh
   stewpot restore stewpot.tar
   ```

   Stewpot first checks that no file is missing or changed, and the hash chain of each session. That finds damage, not forgery. Then it writes.

3. Sign in again, because sign-ins are not in the backup.

   ```sh
   stewpot login anthropic
   stewpot web login
   ```

4. Start the service again.

> **Caution:** agents, unfinished turns and schedules go on when the service starts. Do not run the old and the new Stewpot at the same time: both would act. Paused agents stay
> paused.

When there is state already, `restore` changes nothing and says `already holds …`. With `--replace` it moves that state to a folder beside it and does not delete it.

## What is in a backup

| In it | Not in it |
| --- | --- |
| Sessions with logs, checkpoints and timers | Your project folders, [own copies](copies.md) of them, and scratchpads, except their notes file |
| Agents, tasks, messages, schedules and use | Access tokens, signed-in browsers, webhooks, credentials for commands |
| Artifacts and the links to published ones | Model keys and the ChatGPT sign-in |
| Memory, skills, commands, themes, plugins, `config.toml`, trusted folders | Folders of [MCP servers](mcp.md), and files that are links |

A session can be resumed only when its project folder exists at the same path. Sessions belong to a user name. If you had another one on the old computer, set `STEWPOT_USER` to it; `restore` tells you.

## With Docker Compose

```sh
docker compose -f docker/compose.yaml exec -T stewpot stewpot backup - > stewpot.tar

# Into empty volumes, on this server or another:
docker compose -f docker/compose.yaml run --rm -T stewpot restore - < stewpot.tar
docker compose -f docker/compose.yaml up -d --wait
```

## Save one session

See [Save a session to a file](sessions.md#save-a-session-to-a-file).
