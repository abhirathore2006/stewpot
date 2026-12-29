# Webhooks

A webhook lets another service start an agent's work. Such a service is GitHub when an issue is opened, or anything that signs its events as
[Standard Webhooks](https://github.com/standard-webhooks/standard-webhooks/blob/main/spec/standard-webhooks.md) describes.
There are none until you add one, at a terminal on the computer that runs Stewpot. Agents and remote clients cannot.

```sh
stewpot webhook add issues --from github --agent builder --do "Sort this issue and tell me if it is urgent."
stewpot webhook add paid --from standard --workspace ~/books --do "Note the payment in ledger.md."
stewpot webhook list                         # addresses, and the latest events with what became of them
stewpot webhook secret issues                # a new secret; the old one works for another day
stewpot webhook remove issues
stewpot service --webhooks                   # takes events on http://127.0.0.1:7344
```

`add` prints the path to send to, such as `/hook/9f…`, and the secret, once. Use `--ask-secret` for a sender that makes its own.

To let the internet in, put a proxy with HTTPS in front and pass on only `/hook/`. It has to speak HTTP/1.1 and send
`Content-Length`. Without a proxy, use `--tls-cert` and `--tls-key` with `--webhooks 0.0.0.0:7344`. An address other computers
reach is refused without either; `--webhooks-behind-proxy` says that a proxy is there. The web app has another address, so it need not be open.

On GitHub, choose the content type `application/json` and paste the secret. Its first event, `ping`, starts nothing.

## Who does the work

- **`--agent`**: the agent gets events one after the other, when it has nothing else to do. While it is paused they wait.
- **`--workspace`**: every event starts a new session there, at most 4 at once. One that waits for your approval counts, so
  four of those hold up the rest. It loads your configuration, and that of the
  folder if you trust it. `--mode` and `--model` choose the rest. The mode is `manual` without one, so it waits for you before anything that no allow rule covers.
  `auto` and `dangerous` need a working sandbox, as schedules do; so does an agent in one of those modes.
- **`--board`**: every event becomes an idea on the [work board](work-board.md) of that project, titled after the issue or pull request if it has one. Nothing starts before you queue it.

Your `--do` text is the request. The event is added as untrusted content, marked with the webhook's name, and the model is told
that it is not from you. It cannot change the mode, answer an approval or a question, add rules, or choose the folder, the model or the tools.
It can still mislead a model, as any text can. Anyone who can open an issue writes part of such an event, so give the
session no more than the work needs, and avoid `dangerous`.

The model gets the first 64 KiB of a body. A run that fails sends the notification `scheduled_run_failed`, if [notifications](notifications.md) are on.

## What is accepted

| Check | Standard Webhooks | GitHub |
|---|---|---|
| Signature over the exact bytes of the body, compared in constant time | `webhook-signature`, any `v1` entry | `X-Hub-Signature-256` |
| Also signed | `webhook-id`, `webhook-timestamp` | Nothing else |
| Age | At most 5 minutes off | Not known |
| A repeat is | The same ID | The same ID or the same body |

The older SHA-1 header, `v2a` signatures and unsigned events are not accepted, nor is an ID with a dot in it. The spec's address
verification (`webhook-challenge`) is not answered.

An event is saved before the sender gets `202`, and worked on after a crash too, once. The ID keeps later repeats out (`200`).

| Limit | Answer |
|---|---|
| Unknown webhook, or a missing, wrong or old signature | `401 not accepted`, always the same. `stewpot webhook list` says why, except for an unknown one |
| Body over 1 MiB | `413` |
| No `Content-Length` | `411` (`400` for a chunked body) |
| Head over 16 KiB, more than 10 seconds for the request, over 64 connections | Closed, without an answer or with `400` |
| More than `--per-hour` events (60 unless you say otherwise), or 100 waiting | `429` with `retry-after` |

## What remains

- **GitHub and repeats.** GitHub signs neither a time nor its ID. Stewpot remembers the last 10,000 entries of each webhook, two for each
  event from GitHub. Someone who recorded an older request could send it again after that. `stewpot webhook secret --end-old`
  makes all recorded ones useless.
- **GitHub's event name is not signed.** Someone in the middle could change it, so the model reads it as part of the data. HTTPS prevents that.
- **Two events with the same body** count as one from GitHub.
- **GitHub does not send again by itself**, so an event refused with `429` or while the service is down is lost until you
  redeliver it there. One that was taken and then failed is not started again by a redelivery.
- **The hourly count** starts again with the service.
- **Backups** leave out events and what is remembered of them. The webhooks and their secrets are in one made with `--with-secrets`.
