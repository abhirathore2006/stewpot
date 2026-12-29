# Safe retries

A safe retry sends a call again without doing its work twice. When a connection breaks, a client cannot know whether its last call arrived. Sent again blindly, a message could be given
twice, or a schedule run twice. So calls that change something can carry a key:

```json
{"jsonrpc": "2.0", "id": 7, "method": "turn/steer",
 "params": {"session_id": "…", "text": "use the other branch", "idempotency_key": "0190f3a2-…"}}
```

- **Same key, same call:** it happens once. A repeat gets the first answer, waits for it if the call is still running, and
  works after a restart too.
- **Same key, other content:** refused with `conflict`, and nothing happens.
- **Whose key it is.** A key counts for one owner, one method and, with a token limited to some sessions, that limit. For
  `turn/send` it counts in one session.
- **A refused call** leaves its key free, so it can be sent again with it.
- **24 hours.** After that a key is unknown, and the call would run again. The record is removed from the disk within 48 hours
  while Stewpot runs, or at its next start.
- **If Stewpot is killed in the middle of a call,** see the last column of the table. "Unknown" is a `conflict` that says so:
  look before you send it again with a new key.

A key is a text of 1 to 200 bytes, best a new random UUID. `initialize` lists the methods that take one as `keyed_methods`. An
older service does not, and ignores keys.

The command line with `--remote`, and the SDKs with `reconnect`, add keys by themselves and send a call
again after a lost connection. Calls that neither take a key nor are safe to repeat end in an error that says the outcome is
unknown. The web app does not repeat anything by itself: it says that the connection was lost, so look before you press again.

## Call by call

| Call | Needs a key? | After a crash in the middle |
|---|---|---|
| `session/create` | Has its own, kept as long as the session. Other content is refused for 24 hours; later the old session comes back | Safe: the session is there or not |
| `turn/send` | Has its own, kept in the session's log; other content as above | Safe |
| `turn/steer`, `message/send`, `review/comment`, `review/send` | Yes: it would be said twice | Unknown |
| `session/fork`, `session/replay`, `schedule/run`, `shared_task/add`, `attempt/start`, `evaluation/start`, `evaluation/add_task`, `task/start_team` | Yes: there would be two, and attempts would cost twice | Unknown. `attempt/list` and `evaluation/list` show whether they were started |
| `session/rewind`, `memory/undo` | Yes: it could go back twice | Unknown |
| `copy/apply`, `copy/discard` | Yes: a repeat could bring back newer work, or fail although it worked | Done again. Files that came back already are found to be the same |
| `approval/respond`, `question/respond`, `tool/result` | Yes. A request is answered only once in any case, but a repeat would say "not found" although the first one counted | Done again. A restarted service that still waits for the answer gets it |
| `schedule/create`, `agent/create` | Yes: a repeat would say that the name is taken | Done again; it may say that the name is taken |
| `schedule/update`, `schedule/pause`, `schedule/resume` | Yes: a late repeat could undo a newer change | Done again |
| `schedule/delete`, `agent/delete`, `session/delete`, `artifact/delete`, `memory/erase`, `shared_task/remove`, `shared_task/release`, `timer/cancel`, `task/cancel` | Yes: a repeat would fail although it worked, or remove a new one of the same name | Done again; it may say that there is nothing |
| `untrusted/forget` | Yes: a late repeat could forget a file that was changed again since | Done again |
| `artifact/publish` | Yes: a late repeat could publish what was taken offline since | Done again, with the same link |
| `artifact/unpublish`, `session/close`, `session/resume`, `turn/interrupt` | No: the second finds it done. A repeat of `turn/interrupt` stops a turn that began in between | Safe |
| `hook/result` | No: a question is answered once, and a repeat says "not found" | Safe. A restarted service asks again |
| `hook/unregister`, `review/uncomment`, `inbox/seen` | No: the second finds it done | Safe |
| `mode/set`, `session/set_model`, `session/set_limits`, `agent/set_lead`, `agent/set_limits`, `agent/pause`, `agent/resume`, `agent/stop`, `agent/pause_all`, `tool/register`, `hook/register` | No: they set something to a value | Safe |
| `notification/set` | No, and it is not repeated: each call makes a new signing secret, which is not kept in a second place | Look with `stewpot notifications show` |
| `notification/test` | No, and it is not repeated: it would send a second test | — |
| `session/ask` | No, and it is not repeated: it would ask, and cost, a second time | Ask again |
| `dictation/transcribe` | No, and it is not repeated: a server could charge a second time | Send the recording again |
| Everything that only reads | No | Safe |

## What is stored

A file for each call below `calls/` in the state folder, by day: a hash of owner, method and key as its name, a hash of the key
and the parameters, the time, and the answer. No message, prompt or key is in it in the clear, but an answer can name a session,
a folder or the link of a published page. Backups leave these files out, so a restored copy does not know earlier keys.
