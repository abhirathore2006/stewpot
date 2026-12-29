# Webhooks

A webhook lets another service, such as GitHub, start the work of an agent with a signed event.

**Applies to:** the [service](install.md#let-the-service-start-by-itself). Events come from GitHub, or from any sender that follows [Standard Webhooks](https://github.com/standard-webhooks/standard-webhooks/blob/main/spec/standard-webhooks.md). Only you, at a terminal of the computer that runs Stewpot, can add, change and remove webhooks.

To be told by Stewpot when something happens, see [Notifications](notifications.md).

> **Warning: exposure of secrets.** Whoever can open an issue writes part of such an event, and any text can mislead a model. Give the session no more than the work needs. Do not use `dangerous`.

## Add one

1. At a terminal, add the webhook. Say who does the work, and what is to be done.

   ```sh
   stewpot webhook add issues --from github --agent builder --do "Sort this issue and tell me if it is urgent."
   ```

   It prints the path to send to, such as `/hook/9f…`, and the secret. The secret is shown only once. `--ask-secret` asks for one that the sender made.

2. Start the service with an address for events.

   ```sh
   stewpot service --webhooks
   ```

   ```text
   webhooks on http://127.0.0.1:7344/hook/
   ```

3. Let the sender reach it. Put a proxy with HTTPS in front that passes on only `/hook/`. It has to speak HTTP/1.1 and send `Content-Length`. Without a proxy, give the service a certificate:

   ```sh
   stewpot service --webhooks 0.0.0.0:7344 --tls-cert cert.pem --tls-key key.pem
   ```

4. At GitHub, enter the address, paste the secret, and choose the content type `application/json`.
5. Look at the latest events and what became of them. GitHub's first event, `ping`, starts nothing.

   ```sh
   stewpot webhook list
   ```

`stewpot webhook secret NAME` makes a new secret, and the old one works for another day. With `--end-old` it ends now. `stewpot webhook remove NAME` removes one.

## Who does the work

| Option | What an event does |
| --- | --- |
| `--agent NAME` | The [named agent](agents.md) gets events one after the other, when it has nothing else to do. While it is paused they wait |
| `--workspace FOLDER` | Each event starts a new session there, at most 4 at once. One that waits for you counts. `--mode` and `--model` choose the rest; the mode is `manual` without one |
| `--board PROJECT` | Each event becomes an idea on the [work board](work-board.md) of that project. Nothing starts before you queue it |

`auto` and `dangerous` need a working sandbox.

Your `--do` text is the request. The event is added as [untrusted content](untrusted-content.md), at most 64 KiB of it. It cannot change the mode, answer an approval, add rules, or choose the folder, the model or the tools.

A run that fails sends the notification `scheduled_run_failed`, if [notifications](notifications.md) are on.

## What is accepted

| Check | Standard Webhooks | GitHub |
| --- | --- | --- |
| Signature over the exact bytes of the body, compared in constant time | `webhook-signature`, any `v1` entry | `X-Hub-Signature-256` |
| Also signed | `webhook-id`, `webhook-timestamp` | Nothing else |
| Age | At most 5 minutes off | Not known |
| A repeat is | The same ID | The same ID or the same body |

The older SHA-1 header, `v2a` signatures and unsigned events are not accepted, nor is an ID with a dot in it. The address verification of the specification (`webhook-challenge`) is not answered.

An event is saved before the sender gets `202`. It is worked on once, also after a crash. A repeat gets `200` and starts nothing.

| What came | Answer |
| --- | --- |
| Unknown webhook, or a missing, wrong or old signature | `401 not accepted`, always the same. `stewpot webhook list` says why, except for an unknown one |
| Body over 1 MiB | `413` |
| No `Content-Length` | `411`, or `400` for a chunked body |
| Another method than `POST` | `405` |
| Too large a head, more than 10 seconds for the request, over 64 connections | Closed, without an answer or with `400` |
| More than `--per-hour` events (60 unless you set it), or 100 waiting | `429` with `retry-after` |

You can add at most 50 webhooks. `stewpot webhook list` keeps the latest 50 events of each.

## Limits

- **Old requests of GitHub.** GitHub signs neither a time nor its ID. Stewpot remembers the last 10,000 entries of each webhook, two for each event of GitHub. Somebody who recorded an older request could send it again after that. `stewpot webhook secret NAME --end-old` makes recorded requests useless.
- **GitHub's event name is not signed.** Without HTTPS, somebody in the middle could change it.
- **Two events of GitHub with the same body** count as one.
- **GitHub does not send again by itself.** An event that got `429`, or came while the service was down, is lost until you redeliver it there.
- **The hourly count** starts again with the service.
- **Backups** leave out events. Webhooks and their secrets are only in one made with `--with-secrets`.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `changing webhooks needs you at a terminal; run it there yourself` | A script or an agent ran the command | Run it at a terminal |
| `refusing to bind non-loopback address … without TLS` | Other computers could reach the address without encryption | Use a certificate. With a proxy with TLS in front, add `--webhooks-behind-proxy` |
| `another Stewpot service runs with this data, and webhooks belong to that one` | Two services | Add `--webhooks` to the one that runs |
| `401 not accepted` at the sender | Wrong secret, wrong clock, or the wrong path | `stewpot webhook list` says why |
