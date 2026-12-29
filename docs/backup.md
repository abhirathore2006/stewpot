# Back up, restore and export

```sh
dc() { docker compose -f docker/compose.yaml "$@"; }

dc exec -T stewpot stewpot backup - > stewpot-$(date +%F).tar     # while it runs

# Into empty volumes, on this server or another:
dc run --rm -T stewpot restore - < stewpot-2026-12-26.tar && dc up -d --wait

dc exec -T stewpot stewpot export my-session > my-session.md       # --json for the full event log
```

Without a container: `stewpot backup <file>`, `stewpot restore <file>`, `stewpot export <session>`.

| In a backup | Not in it |
| --- | --- |
| Sessions with their logs, checkpoints and timers | Your project folders (`/work`), [own copies](copies.md) of them that agents work in, and scratchpads, except their notes file |
| Agents, tasks, messages, schedules, spending | Access tokens, signed-in browsers and webhooks |
| Artifacts and the links to published ones | Model keys and the ChatGPT sign-in |
| Memory, skills, plugins, `config.toml`, trusted folders | The [own folders of MCP servers](mcp.md#what-a-server-on-this-computer-may-use), and files that are links; it lists what it left out |

- **Secrets are left out** unless you pass `--with-secrets`, which adds the access tokens, signed-in browsers, model keys and
  ChatGPT sign-in. Whoever has such a file can act as you. Every backup holds what was said in your sessions, and any password
  you wrote into `config.toml`. Backups are not encrypted; keep them where you would keep the originals.
- **A restore checks everything first**: that no file is missing or changed, and the hash chain of every session. Then it
  writes. This finds damage, not forgery. Restore only your own backups: settings and plugins can run programs.
- **It never overwrites.** If there is state already, it refuses. With `--replace` it moves that state to a `replaced-…` folder in
  the data folder. The service must be stopped.
- **Paused agents stay paused.** Active agents, unfinished turns and schedules go on when the service starts, so do not run
  the old and the new one at once: both would act.
- Sessions belong to a user name. If the backup comes from a computer where you are `ann`, set `STEWPOT_USER=ann`; the
  restore tells you.
- A session can only be resumed when its project folder exists at the same path.

`stewpot backup <file>` works while the service runs, `stewpot restore <file>` checks everything before it writes and never
overwrites, and `stewpot export <session>` writes one session as Markdown, without what [masking](masking.md) hides (`--json`: the log as it is; `--json --masked`: without that). Access tokens, signed-in browsers, model keys and the
ChatGPT sign-in are left out of a backup unless you ask for them.
