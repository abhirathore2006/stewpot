# Notifications and schedules

## Notifications

Stewpot can tell you when an agent needs you, a scheduled run fails, a limit is reached or longer work is over. This is off until
you turn it on. A phone or browser that should also get notifications [while the web app is closed](#on-a-phone-or-with-the-app-closed)
is set up in that browser. The rest is set on the computer that runs Stewpot:

```sh
stewpot notifications app on                       # in the web app while it is open
stewpot notifications send-to                      # asks for a web address, and prints the secret to check signatures with
stewpot notifications test                         # sends one now, and says how it went
stewpot notifications show                         # where notifications go, and the latest ones
stewpot notifications kind finished on             # also when work is over; off otherwise
stewpot notifications browsers                     # who gets notifications while the web app is closed
stewpot notifications forget ID                    # no more to that browser
stewpot notifications off                          # forget the address and the browsers too
```

`stewpot service` sends the notifications. Work in another Stewpot process, such as `stewpot run` in a terminal, sends none.

### What there is

| Happens when | `notification_type` | Webhook `type` | Name from |
|---|---|---|---|
| An approval request has waited 6 seconds, or 2 minutes when another agent was asked to decide first | `permission_prompt` | `notification.permission_prompt` | Claude Code |
| A question of an [MCP server](mcp.md#questions-from-servers) or an [external agent](external-agents.md#stewpots-tools) has waited 6 seconds, or one of a [subagent](../README.md#subagents) that its lead agent was asked too, two minutes | `agent_needs_input` | `notification.agent_needs_input` | Claude Code |
| A run of a schedule or an [incoming webhook](webhooks.md) could not start, or ended in any way but well | `scheduled_run_failed` | `notification.scheduled_run_failed` | Stewpot |
| A budget or daily limit stopped an agent | `budget_exceeded` | `notification.budget_exceeded` | Stewpot |
| Work you asked for is over, done or not, and took more than a minute. Only if you turn it on | `agent_completed` | `notification.agent_completed` | Claude Code |
| The program of a [plugin](hooks-and-plugins.md#a-program-that-goes-on-running) has something to tell you | `plugin_message` | `notification.plugin_message` | Stewpot |
| A task of the [work board](work-board.md) needs you, or its queue paused | `board_stopped` | `notification.board_stopped` | Stewpot |
| You ran `stewpot notifications test` | `test` | `notification.test` | Stewpot |

Claude Code and Codex have no name for a failed scheduled run or a reached limit, so those two are Stewpot's own, as is that of a plugin.
`idle_prompt` is not sent; `agent_completed` says the same once.

`stewpot notifications kind` turns each kind on or off for the web app and the webhook: `permission`, `question`, `failed-run`, `limit`,
`plugin` and `finished`. All but `finished` are on. Browsers with Web Push have their own choice.

A session has one open `permission_prompt` and one open `agent_needs_input` notification at a time. A notification does not say what the
question is, nor which server asks. The same schedule or agent sends the same kind at most once an hour,
and a daily limit counts once a day.

### Finished work

`agent_completed` says "builder finished", or "builder stopped before it was done" when the turn ended with an error, in circles
or after calls nobody approved. To be worth reading, it is left out when:

- **You know already.** The session is open in the web app or the desktop app, on the screen and in the front. Terminals do not
  report this, so following a session there with `--remote` does not count.
- **It was quick.** Less than a minute since your last message in that session.
- **It is not over.** The session has started another turn, or a subagent still works. A background command does not count.
- **It has its own notification, or none is due.** You stopped or paused it, or a budget did; subagents; runs of schedules and webhooks,
  which only report failures.

What ends within 30 seconds is one notification, such as "2 of 3 sessions finished, 1 stopped before". Each of your messages is told
at most once: when an agent goes on by itself later, such as after a timer or a message from another agent, and its first turn was
told, the later ones are not. When the service stops within those 30 seconds, the notification is lost.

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

### Channels of plugins

A [plugin](hooks-and-plugins.md#a-program-that-goes-on-running) can bring a way to be told, such as a pager. It is off until you turn it on:

```sh
stewpot notifications show                       # lists the channels
stewpot notifications channel acme.pager on      # or off
stewpot notifications test
```

It then gets each notification, with the names of sessions and agents. What it cannot take is tried again, as with a webhook.

A plugin can also have something to say itself (`plugin_message`), 6 times in an hour at most.

### In the web app

The app shows a short message, and lists the latest notifications under **Notifications**. A button there also shows them outside the page,
with the browser's [Notifications API](https://notifications.spec.whatwg.org/). That works while the app is open in a tab, and needs
HTTPS or this computer. A browser may slow a hidden tab down, so a notification can be a minute late. Chrome on Android shows them only
inside the page, unless Web Push is on.

### On a phone, or with the app closed

This is Web Push. The browser needs an address with `https://` ([how to get one](deploy.md#first-run)), or
`http://127.0.0.1` on the computer that runs Stewpot. The service has to run, and has to reach the internet.

**iPhone or iPad**, iOS 16.4 or newer:

1. Open Stewpot's address in Safari.
2. Tap **Share**, then **Add to Home Screen**. Safari alone cannot do this; only the app on the home screen can.
3. Open Stewpot from the home screen. If it is not signed in, run `stewpot web login` on the computer and paste the link there.
4. Go to **More**, **Notifications**, **Get notifications on this device**. Choose what you want to hear of, and allow notifications.

**Android:** sign in with Chrome, Edge or Firefox, and do step 4. You can also add Stewpot to the home screen from the browser's menu.

**Mac, Windows or Linux:** sign in with Chrome, Edge, Firefox or Safari, and do step 4. The browser itself has to run, without a
tab of Stewpot; on a Mac, Safari need not. The desktop app has [its own notifications](desktop.md) instead.

A first notification comes at once: "Notifications reach this device". If it cannot be sent, nothing is turned on and the page says why. If it was
sent and does not appear, look at the notification settings of the system, and at Focus or battery saving.

**Turn off** on the same page ends it. So does signing the device out, there or with `stewpot web revoke`, the end of its sign-in
after 30 days, and `stewpot notifications forget`. After signing in again, turn it on again.

What others learn:

- **The company that makes the browser** (Google, Apple, Mozilla or Microsoft) passes each message on. It cannot read it: it is
  encrypted for your browser. It does learn when there is one, its rough size, whether it is urgent, the address of your service on the
  internet, that it is a Stewpot, and which browser it is for. If that is too much, leave this off.
- **Whoever sees the phone** reads the kind of the notification, such as "A session needs your permission". Agents and schedules are
  only named if you choose that. What an agent did, said or asked is never in it.
- **A tap** opens the session in the web app, which asks for the sign-in as always. There is nothing in a notification to approve or
  answer with.

How it works, for those who run a firewall or check it:

- Messages follow RFC 8030, encrypted as in RFC 8291 and RFC 8188, padded to steps of 256 bytes, and signed as in RFC 8292 with a
  key made on your computer. As contact, the signature names Stewpot's project page, not you.
- They go straight from the service to `https` addresses the browsers gave it: hosts under `googleapis.com`, `push.apple.com`,
  `push.services.mozilla.com` or `notify.windows.com`. Only the usual port, never an address in your network, no redirect, no proxy.
- After a failure there are 3 more tries, after about 5 s, 5 min and 30 min. The push service keeps a message 12 hours for a
  phone that is off. When it answers 404 or 410, the browser is forgotten.
- The key and the subscriptions are in `auth/push.json`, which tools cannot read and plain backups leave out.

**Not tried yet:** a real phone, and the real push services. The encryption is checked against the examples in the RFCs, sending
against a push service made for the tests, and the pages in Chrome on a Mac with messages handed to the browser by its
developer tools.

### Hooks

A `Notification` hook runs a program of yours for each kind but the test, also when notifications are off or the kind is turned off. It has the name and
input of [Claude Code's hook](https://code.claude.com/docs/en/hooks.md): `session_id`, `cwd`, `hook_event_name`, `message` and
`notification_type`, and the other fields [all shared hooks get](hooks-and-plugins.md#input-and-output). It cannot stop or change a notification.

```toml
[[hooks]]
event = "Notification"
matcher = "permission_prompt"      # optional
command = "afplay /System/Library/Sounds/Glass.aiff"
```

A hook belongs to a session, so a scheduled run that could not start has none. Codex's
[`notify`](https://developers.openai.com/codex/config-advanced.md) setting reports every finished turn; to get only those that
matter here, use the matcher `agent_completed`.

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

`schedules = false` under `[flags]` in your settings turns all of them off. None runs, and none can be made or changed. Times that pass
meanwhile are skipped and not made up for. You can still list, pause and delete them.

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
| `--after-untrusted` | `after_untrusted` | How strict runs are after [untrusted content](untrusted-content.md): `review` or `ask`. `off` and `review` need `change_mode`. A change can only make it stricter |
| `--max-cost`, `--max-tokens` | `budgets` | The most that one run may use. It takes the place of your own [budgets](settings.md), and an administrator's lower limits hold. `none` lifts it. With `--resume` it is refused, as the use of a session adds up over all runs: give the agent daily limits |
| | `review_all` | In auto mode, the reviewer sees every call |

A rule is `tool:NAME`, `command:PROGRAM ARG…`, `read:PATH`, `write:PATH`, `path:PATH` or `host:NAME`. Whoever changes or resumes a
schedule needs the scopes for what it holds. What you and the administrator deny is read again for each run and wins. A schedule
that goes on in a session that exists already uses that session's rules; it is refused if it has limits which that session lacks.

An agent proposes a schedule with `core.schedule`. No mode, rule, hook, reviewer or lead agent can approve it, only you or a
client with `answer_approvals`, each time. The question shows the times, the instructions, the mode and what the runs may do
without asking. The schedule gets the tools, rules and model of the session, in manual mode unless the agent asks for another one
that is no looser. A run gets the session's budgets too. Subagents cannot propose one. When the session had read
[untrusted content](untrusted-content.md), the question says so, and every run counts as having read it too.
