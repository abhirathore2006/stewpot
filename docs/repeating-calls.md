# Safe retries

A safe retry sends a call again without doing its work twice.

**Applies to:** programs that speak Stewpot's protocol themselves. The [SDKs](sdks.md#connections) and the command line with `--remote` do all this for you. The web app repeats nothing by itself.

When a connection breaks, a client cannot know whether its last call arrived. So calls that change something can carry a key:

```json
{"jsonrpc": "2.0", "id": 7, "method": "turn/steer",
 "params": {"session_id": "…", "text": "use the other branch", "idempotency_key": "0190f3a2-…"}}
```

A key is a text of 1 to 200 bytes. Use a new random UUID for each call. `initialize` lists the methods that take one as `keyed_methods`. An older service does not, and ignores keys.

- **Same key, same call:** it happens once. A repeat gets the first answer, waits for it if the call is still running, and
  works after a restart too.
- **Same key, other content:** refused with `conflict`, and nothing happens.
- **Whose key it is.** A key counts for one owner, one method and, with a token limited to some sessions, that limit. For
  `turn/send` it counts in one session.
- **A refused call** leaves its key free, so it can be sent again with it.
- **After 24 hours** a key is unknown, and the call would run again. The record leaves the disk within 48 hours while Stewpot runs, or
  at its next start.
- **If Stewpot is killed in the middle of a call,** see the last column of the table. "Unknown" is a `conflict` that says so:
  look before you send it again with a new key.

## Call by call

| Call | Needs a key? | After a crash in the middle |
|---|---|---|
| `session/create` | Has its own, kept as long as the session. Other content is refused for 24 hours; later the old session comes back | Safe: the session is there or not |
| `turn/send` | Has its own, kept in the session's log; other content as above | Safe |
| `turn/steer`, `message/send`, `review/comment`, `review/send` | Yes: it would be said twice | Unknown |
| `session/fork`, `session/replay`, `schedule/run`, `shared_task/add`, `attempt/start`, `evaluation/start`, `evaluation/add_task`, `snapshot/create`, `task/start_team` | Yes: there would be two, and attempts would cost twice | Unknown. `attempt/list` and `evaluation/list` show whether they were started |
| `session/rewind`, `memory/undo`, `snapshot/restore` | Yes: it could go back twice, or over newer work | Unknown |
| `copy/apply`, `copy/discard` | Yes: a repeat could bring back newer work, or fail although it worked | Done again. Files that came back already are found to be the same |
| `approval/respond`, `question/respond`, `tool/result` | Yes. A request is answered only once in any case, but a repeat would say "not found" although the first one counted | Done again. A restarted service that still waits for the answer gets it |
| `memory/add` | Yes: there could be two entries | Done again |
| `schedule/create`, `agent/create` | Yes: a repeat would say that the name is taken | Done again; it may say that the name is taken |
| `schedule/update`, `schedule/pause`, `schedule/resume`, `board/set`, `board/move_task`, `board/edit_task` | Yes: a late repeat could undo a newer change | Done again |
| `schedule/delete`, `agent/delete`, `session/delete`, `artifact/delete`, `memory/erase`, `shared_task/remove`, `shared_task/release`, `snapshot/delete`, `evaluation/delete`, `timer/cancel`, `task/cancel` | Yes: a repeat would fail although it worked, or remove a new one of the same name | Done again; it may say that there is nothing |
| `untrusted/forget` | Yes: a late repeat could forget a file that was changed again since | Done again |
| `artifact/publish` | Yes: a late repeat could publish what was taken offline since | Done again, with the same link |
| `artifact/unpublish`, `session/close`, `session/resume`, `turn/interrupt` | No: the second finds it done. A repeat of `turn/interrupt` stops a turn that began in between | Safe |
| `hook/result` | No: a question is answered once, and a repeat says "not found" | Safe. A restarted service asks again |
| `hook/unregister`, `review/uncomment`, `inbox/seen` | No: the second finds it done | Safe |
| `mode/set`, `session/set_model`, `session/set_reviewer`, `session/set_limits`, `context/set`, `agent/set_lead`, `agent/set_limits`, `agent/pause`, `agent/resume`, `agent/stop`, `agent/pause_all`, `tool/register`, `hook/register` | No: they set something to a value | Safe |
| `notification/set` | No, and it is not repeated: each call makes a new signing secret, which is not kept in a second place | Look with `stewpot notifications show` |
| `agent/update` | No, and it is not repeated: each call makes a version, and a second one could undo what somebody changed in between | Look with `agent/versions` |
| `notification/test` | No, and it is not repeated: it would send a second test | — |
| `panel/act`, `mcp/page_call` | No, and they are not repeated: what they do is up to a plugin or a server | Look at what the panel or page shows |
| `session/ask` | No, and it is not repeated: it would ask, and cost, a second time | Ask again |
| `dictation/transcribe` | No, and it is not repeated: a server could charge a second time | Send the recording again |
| Everything that only reads | No | Safe |

## What is stored

Stewpot keeps a file for each call below `calls/` in its folder, by day. It has a hash of owner, method and key as its name, and in it a hash of the key and the parameters, the time and the answer. The key and what you sent are not in it in the clear. An answer can repeat some of it, such as the title of a task.

The answer to a call about a session is kept with that session instead, so it is [encrypted](storage.md#encrypted-sessions) and deleted as the session is. Backups leave the files in `calls/` out, so a restored copy does not know earlier keys.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `this idempotency key was used for something else` (`conflict`) | The key came with other content before | Use a new key |
| `an idempotency key is a text of 1 to 200 bytes` (`invalid_params`) | The key is empty or too long | Use a UUID |
| `… may or may not have happened …` (`conflict`) | Stewpot stopped in the middle of the call | Look whether it happened. Send it with a new key only if not |
