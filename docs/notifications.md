# Notifications

Notifications tell you when an agent needs you, a scheduled run fails or a limit is reached.

**Applies to:** the web app, browsers and phones, and any web address that takes signed webhooks. `stewpot service` sends them. Work in another process, such as `stewpot run` in a terminal, sends none. The desktop app has [its own](desktop.md).

They are off until you turn them on. All but the setup of a phone is done on the computer that runs Stewpot.

## Turn them on

1. Choose where they go: to the web app while it is open, to a web address, or to [a phone or a closed browser](#on-a-phone-or-with-the-app-closed).

   ```sh
   stewpot notifications app on
   stewpot notifications send-to
   ```

   `send-to` asks for the address, so that it does not stay in the history of your shell. It then prints the secret to check signatures with. The secret is shown only once.

2. Send one now.

   ```sh
   stewpot notifications test
   ```

   ```text
   The test notification was taken.
   ```

3. See where they go, what they are about, and the latest ones.

   ```sh
   stewpot notifications show
   ```

`stewpot notifications off` ends all of it and forgets the address and the browsers.

## What there is

| Happens when | Kind | Name in webhooks and hooks |
| --- | --- | --- |
| An approval request has waited 6 seconds, or 2 minutes when another agent was asked to decide first | `permission` | `permission_prompt` |
| A question of an [MCP server](mcp.md#questions-from-servers) or an [external agent](external-agents.md#stewpots-tools) has waited 6 seconds, or one of a [subagent](subagents.md) that its lead agent was asked too, two minutes | `question` | `agent_needs_input` |
| A run of a schedule or an [incoming webhook](webhooks.md) could not start, or ended in any way but well | `failed-run` | `scheduled_run_failed` |
| A budget or daily limit stopped an agent | `limit` | `budget_exceeded` |
| Work you asked for is over, done or not, and took more than a minute. Only if you turn it on | `finished` | `agent_completed` |
| The program of a [plugin](write-plugins.md#a-program-that-goes-on-running) has something to tell you | `plugin` | `plugin_message` |
| A task of the [work board](work-board.md) needs you, or its queue paused | `board` | `board_stopped` |
| You ran `stewpot notifications test` | Always sent | `test` |

`stewpot notifications kind KIND on` or `off` chooses for the web app and the web address. All kinds but `finished` are on. Browsers with Web Push have their own choice.

- A session has one open notification of each of the first two kinds at a time. It does not say what the question is.
- The same schedule or agent sends the same kind at most once an hour, and a plugin at most 6 in an hour.

### Finished work

`finished` is left out when

- **you look at the session** in the web app or the desktop app, on the screen and in front. Terminals do not report this;
- **it took less than a minute** since your last message;
- **it is not over**: the session has started another turn, or a subagent still works;
- **you stopped it**, a budget did, or it is a run of a subagent, a schedule or a webhook.

What ends within 30 seconds is one notification, such as `2 of 3 sessions finished, 1 stopped before`. When the service stops within those 30 seconds, it is lost.

## To a web address

A request follows [Standard Webhooks](https://github.com/standard-webhooks/standard-webhooks/blob/main/spec/standard-webhooks.md):

```text
POST /your/path
content-type: application/json
webhook-id: msg_01a2b26937797708
webhook-timestamp: 1798289579
webhook-signature: v1,K5oZfzN95Z9UVu1EsfQmfVNQhnkZ2pj9o9NDN/H/pI4=

{"type": "notification.permission_prompt", "timestamp": "2026-12-26T12:52:59.610Z",
 "data": {"notification_type": "permission_prompt", "message": "builder needs your permission",
          "agent": "builder", "url": "http://127.0.0.1:7343/#/session/…"}}
```

- **Content.** The name of the agent or schedule, the kind, and a link when the web app runs. Never what an agent did, said or asked. `agent` is left out for a session without a name.
- **Signature.** HMAC-SHA256 of `id.timestamp.body` with the secret. Setting the address again makes a new secret.
- **After a failure.** Any answer but 2xx, or none within 20 seconds, is a failure. There are 6 more tries, after about 5 s, 5 min, 30 min, 2 h, 5 h and 10 h, with the same `webhook-id`, also after a restart. `retry-after` can make a wait longer, up to a day. `410 Gone` stops all sending until you set the address again.
- **Where they can go.** `https` addresses on the internet. `--allow-internal` allows an address on this computer or your network, and only there `http`. Redirects are not followed.

Slack, Discord and ntfy expect other bodies in their own webhooks. Those need a small program in between.

## Channels of plugins

A [plugin](write-plugins.md#a-program-that-goes-on-running) can bring a way to be told, such as a pager. It is off until you turn it on:

```sh
stewpot notifications channel acme.pager on
```

`stewpot notifications show` lists the channels. A channel gets each notification, with the names of sessions and agents.

## In the web app

The app shows a short message, and lists the latest under **Notifications**. A button there also shows them outside the page, while the app is open in a tab. That needs HTTPS or this computer. In a hidden tab, a notification can be late. Chrome on Android shows them only inside the page, unless Web Push is on.

## On a phone, or with the app closed

This is Web Push. The browser needs an address with `https://` ([how to get one](deploy.md#install)), or `http://127.0.0.1` on the computer that runs Stewpot. The service has to run, and has to reach the internet.

> **Note:** Not tried yet: a real phone, and the real push services. The encryption was checked against the examples in the specifications, and sending against a push service made for the tests.

**iPhone or iPad**, iOS 16.4 or newer:

1. Open Stewpot's address in Safari.
2. Tap **Share**, then **Add to Home Screen**. Safari alone cannot do this; only the app on the home screen can.
3. Open Stewpot from the home screen. If it is not signed in, run `stewpot web login` on the computer and paste the link there.
4. Go to **More**, **Notifications**, **Get notifications on this device**. Choose what you want to hear of, and allow notifications.

**Android:** sign in with Chrome, Edge or Firefox, and do step 4. You can also add Stewpot to the home screen from the browser's menu.

**Mac, Windows or Linux:** sign in with Chrome, Edge, Firefox or Safari, and do step 4. The browser itself has to run, without a
tab of Stewpot; on a Mac, Safari need not. The desktop app has [its own notifications](desktop.md) instead.

A first notification comes at once: "Notifications reach this device". If it cannot be sent, nothing is turned on and the page says why. If it was sent and does not appear, look at the notification settings of the system.

**Turn off** on the same page ends it. So does signing the device out, the end of its sign-in after 30 days, and `stewpot notifications forget ID`; `stewpot notifications browsers` lists the IDs. After signing in again, turn it on again.

### What others learn

- **The company that makes the browser** (Google, Apple, Mozilla or Microsoft) passes each message on. It cannot read it: it is
  encrypted for your browser. It does learn when there is one, its rough size, whether it is urgent, the address of your service on the
  internet, that it is a Stewpot, and which browser it is for. If that is too much, leave this off.
- **Whoever sees the phone** reads the kind of the notification, such as "A session needs your permission". Agents and schedules are
  only named if you choose that. What an agent did, said or asked is never in it.
- **A tap** opens the session in the web app, which asks for the sign-in as always. There is nothing in a notification to approve or
  answer with.

### For a firewall

- Messages follow RFC 8030, encrypted as in RFC 8291 and RFC 8188, padded to steps of 256 bytes, and signed as in RFC 8292 with a
  key made on your computer. As contact, the signature names Stewpot's project page, not you.
- They go straight from the service to `https` addresses the browsers gave it: hosts under `googleapis.com`, `push.apple.com`,
  `push.services.mozilla.com` or `notify.windows.com`. Only the usual port, never an address in your network, no redirect, no proxy.
- After a failure there are 3 more tries, after about 5 s, 5 min and 30 min. The push service keeps a message 12 hours for a
  phone that is off. When it answers 404 or 410, the browser is forgotten.
- The key and the subscriptions are in `auth/push.json`, which tools cannot read and plain backups leave out.

## Hooks

A `Notification` hook runs a program of yours for each kind but the test, also when notifications are off or the kind is turned off. It has the name and
input of [Claude Code's hook](https://code.claude.com/docs/en/hooks.md): `session_id`, `cwd`, `hook_event_name`, `message` and
`notification_type`, and the other fields [all shared hooks get](hooks.md#input-and-output). It cannot stop or change a notification.

```toml
[[hooks]]
event = "Notification"
matcher = "permission_prompt"      # optional
command = "afplay /System/Library/Sounds/Glass.aiff"
```

A hook belongs to a session, so a scheduled run that could not start has none. Codex's
[`notify`](https://developers.openai.com/codex/config-advanced.md) setting reports every finished turn; to get only those that
matter here, use the matcher `agent_completed`.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `no webhook address is set, no channel of a plugin is on, and no browser gets notifications while the web app is closed` | A test has nowhere to go. The web app alone does not count | Set an address, or turn on a browser |
| `the address must start with https://` | It is `http`, or an address of your network | Use `https`. For your own network, add `--allow-internal` |
