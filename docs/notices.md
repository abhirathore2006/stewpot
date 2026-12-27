# Notices and schedules

## Notices

Stewpot can tell you when an agent needs you, a scheduled run fails or a limit is reached. This is off until you turn it on,
on the computer that runs Stewpot:

```sh
stewpot notices app on                       # in the web app while it is open
stewpot notices send-to                      # asks for a web address, and prints the secret to check signatures with
stewpot notices test                         # sends one now, and says how it went
stewpot notices show                         # where notices go, and the latest ones
stewpot notices off                          # forget the address too
```

`stewpot service` sends the notices. Work in another Stewpot process, such as `stewpot run` in a terminal, sends none.

### What there is

| Happens when | `notification_type` | Webhook `type` | Name from |
|---|---|---|---|
| An approval request has waited 6 seconds, or 2 minutes when another agent was asked to decide first | `permission_prompt` | `notification.permission_prompt` | Claude Code |
| A question of an [MCP server](mcp.md#questions-from-servers) has waited 6 seconds | `agent_needs_input` | `notification.agent_needs_input` | Claude Code |
| A run of a schedule or an [incoming webhook](webhooks.md) could not start, or ended in any way but well | `scheduled_run_failed` | `notification.scheduled_run_failed` | Stewpot |
| A budget or daily limit stopped an agent | `budget_exceeded` | `notification.budget_exceeded` | Stewpot |
| You ran `stewpot notices test` | `test` | `notification.test` | Stewpot |

Claude Code and Codex have no name for a failed scheduled run or a reached limit, so those two are Stewpot's own.
`idle_prompt` and `agent_completed` are not sent.

A session has one open `permission_prompt` and one open `agent_needs_input` notice at a time. A notice does not say what the
question is, nor which server asks. The same schedule or agent sends the same kind at most once an hour,
and a daily limit counts once a day.

### Webhooks

They follow [Standard Webhooks](https://github.com/standard-webhooks/standard-webhooks/blob/main/spec/standard-webhooks.md), so
its libraries can check them:

```
POST /your/path
content-type: application/json
webhook-id: msg_01a2b26937797708
webhook-timestamp: 1798289579
webhook-signature: v1,K5oZfzN95Z9UVu1EsfQmfVNQhnkZ2pj9o9NDN/H/pI4=

{"type": "notification.permission_prompt", "timestamp": "2026-12-26T12:52:59.610Z",
 "data": {"notification_type": "permission_prompt", "message": "builder needs your permission",
          "agent": "builder", "url": "http://127.0.0.1:7343/#/session/…"}}
```

- **Content.** The agent's or schedule's name, the kind, and a link when the web app runs. Never what an agent did, said or asked.
  `agent` is left out for a session without a name.
- **Signature.** HMAC-SHA256 of `id.timestamp.body` with the `whsec_` secret. Setting the address again makes a new secret.
- **Again after a failure.** Any answer but 2xx, or none within 20 seconds, is a failure. There are 6 more tries, after about
  5 s, 5 min, 30 min, 2 h, 5 h and 10 h, with the same `webhook-id`, also after a restart. `retry-after` can make a wait longer, up to a
  day. The spec suggests three later tries; Stewpot leaves them out. `410 Gone` stops all sending until you set the address again.
  A request you answered meanwhile is not tried again.
- **Where they can go.** `https` addresses on the internet. `--allow-internal` allows an address on this computer or your
  network, and only there `http`. Redirects are not followed, no proxy is used, and link-local addresses are always refused.
  A certificate must come from a public authority.

The body is not what Slack, Discord or ntfy expect in their own webhooks. Those need a small program in between.

### In the web app

The app shows a short message, and lists the latest notices under **Notices**. A button there also shows them outside the page,
with the browser's [Notifications API](https://notifications.spec.whatwg.org/). That works while the app is open in a tab, and needs
HTTPS or this computer. A browser may slow a hidden tab down, so a notice can be a minute late. Chrome on Android shows them only
inside the page. Nothing arrives when the app is closed; that would need Web Push.

### Hooks

A `Notification` hook runs a program of yours for each of the first three kinds, also when notices are off. It has the name and
input of [Claude Code's hook](https://code.claude.com/docs/en/hooks.md): `session_id`, `cwd`, `hook_event_name`, `message` and
`notification_type`, and the other fields [all shared hooks get](hooks-and-plugins.md#input-and-output). It cannot stop or change a notice.

```toml
[[hooks]]
event = "Notification"
matcher = "permission_prompt"      # optional
command = "afplay /System/Library/Sounds/Glass.aiff"
```

A hook belongs to a session, so a scheduled run that could not start has none. Codex's
[`notify`](https://developers.openai.com/codex/config-advanced.md) setting only reports finished turns, which Stewpot sends no
notice for.

## Times in schedules

`stewpot schedules add` makes a schedule. Its `--cron`, `--every` and `--at` are the three kinds of time in the protocol: `cron:`,
`every:` and `once:`.

`cron:` takes the usual five fields: minute, hour, day of month, month, day of week. `time_zone` is an
[IANA name](https://www.iana.org/time-zones) such as `Europe/Berlin`, `UTC`, or an offset such as `+05:30`. Without one it is UTC;
the command line and the web app fill in the zone of the computer you use them on.

When clocks change, schedules do what Vixie cron does:

| Schedule | An hour is skipped | An hour comes twice |
|---|---|---|
| For certain hours, such as `30 2 * * *` | Runs once, as much later as the clock jumped: 03:30 | Runs once, the first time |
| Hour field starts with `*`, such as `*/30 * * * *` | Nothing for the skipped times | Runs in both |

Names and rules come from the system's time zone data, or from a copy in the binary where there is none.

### Pausing one

`stewpot schedules pause NAME`, or **Pause** in the web app, stops a schedule from running at its times until you resume it.

- A run that is going on goes on. One that waits for it to end is left out.
- `stewpot schedules run` and **Run now** still work: you asked for that run.
- It stays paused after a restart, after a change to it, and in a restored backup. Pausing twice changes nothing.
- Times that pass meanwhile are missed times, treated on resuming like those without the service, by the schedule's `--missed`:

| `--missed` | When you resume it |
|---|---|
| `once` (default) | Runs once at once, if any time passed |
| `all` | Runs at once for each time that passed, at most 10 |
| `skip` | Waits for its next time |

To resume without a run, first `stewpot schedules change NAME --missed skip`. Any change to a schedule also forgets the times
that passed before it. A one-time schedule whose time passed runs on resuming, or with `skip` never.

It needs what changing a schedule needs: the scopes `manage_schedules` and `send_turns`, a token that is not limited to some
sessions, and to resume one in auto or dangerous mode also `change_mode`. In the protocol these are `schedule/pause` and
`schedule/resume`; `paused_at` says since when, and `next_fire` is missing meanwhile.

## Rules of schedules

A schedule keeps the mode, tools and rules it was made with, and every run starts with those:

| Setting | In the protocol | What it does |
| --- | --- | --- |
| `--mode` | `mode` | `change_mode` is needed for auto and dangerous |
| `--tools core.read,core.edit` | `tools` | Runs have no other tools |
| `--allow RULE` | `allow` | Runs do this without asking. It answers approvals in advance, so it needs `answer_approvals` |
| `--deny RULE` | `deny` | Runs never do this |
| `--after-untrusted` | `after_untrusted` | How strict runs are after [text from outside](outside-text.md): `review` or `ask`. `off` and `review` need `change_mode`. A change can only make it stricter |
| | `review_all` | In auto mode, the reviewer sees every call |

A rule is `tool:NAME`, `command:PROGRAM ARG…`, `read:PATH`, `write:PATH`, `path:PATH` or `host:NAME`. Whoever changes or resumes a
schedule needs the scopes for what it holds. What you and the administrator deny is read again for each run and wins. A schedule
that goes on in a session that exists already uses that session's rules; it is refused if it has limits which that session lacks.

An agent proposes a schedule with `core.schedule`. No mode, rule, hook, reviewer or leading agent can approve it, only you or a
client with `answer_approvals`, each time. The question shows the times, the instructions, the mode and what the runs may do
without asking. The schedule gets the tools, rules and model of the session, in manual mode unless the agent asks for another one
that is no looser. The session's budgets are not carried over. Subagents cannot propose one. When the session had read
[text from outside](outside-text.md), the question says so, and every run counts as having read it too.
