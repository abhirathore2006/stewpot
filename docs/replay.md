# Running a session again with changes

Would another model have done it too? Does a new instruction help, and what would a stricter mode have refused? A replay sends
the requests of a recorded session to a model once more, with the changes you name, and shows how the two runs differ:

```sh
stewpot replay last --model anthropic/claude-haiku-5-5
stewpot replay <id> --instructions shorter.md     # adds to the system prompt
stewpot replay <id> --mode auto                   # tries the policy of that mode
stewpot replay <id> --request "Do it without new dependencies"
stewpot replay <id> --preview                     # only says what it may cost
```

The recorded session and your project stay as they are. The replay is a session of its own, in an own copy of the project. One
replay is one try: the same model can do something else the next time. To know which of two is better, [measure](evaluation.md).

In the web app and the desktop app, open the session and choose **Details**, then **Run it again**. You see what the first run took and where the
new one stops before anything is sent. At the end of the new session both runs stand next to each other.

## What runs again, and what comes from the record

| | By default | With `--record-only` |
| --- | --- | --- |
| The model, and every decision of the policy | Again | Again |
| Reading, searching and editing files, commands, and code mode | Again, in the copy, in the sandbox and **without network** | From the record |
| Everything else: MCP servers, messages, schedules, memory, subagents, skills, artifacts, tools of clients and plugins | From the record | From the record |

What comes from the record never runs. There is no option to change that, so a replay sends no message twice, makes no second
schedule and calls no server. Hooks do not run, nor does anything of a plugin, and commands get no [credentials](credentials.md). If the sandbox does not work on
the computer, only `--record-only` does.

A call gets the recorded result when tool and input are the same. Equal calls get their results in the recorded order. When they
run out, a call that only reads gets the last one again. For any other call the model is told that the record has no answer, and
the report names it. The further the new run gets from the old one, the more often that happens. A replay says most about
work on files, and little about work with servers.

## Where it starts

- **Files:** the copy is made of the project as it is now. Then every file that the recorded session or its subagents changed is
  put back to how it was before, from the [checkpoints](rewind.md). What cannot be put back is named. Changes that others made since,
  and commits, stay in: replay soon, or expect differences that have nothing to do with the model.
- **System prompt:** the recorded one. `--current-prompt` builds it from the instructions, skills and memory of now.
- **Requests:** all requests of the session in their order, with what was added while a turn ran. `--request` replaces
  the first. The later ones are sent as they are, even where they no longer fit the new answers.
- **Rules:** the deny rules of now hold. Clients can add more with `deny`.
- **Mode:** if you name none, calls that were allowed then are allowed now. When the session was in manual or dangerous mode, so is
  everything that is confined to the copy. If you
  name one, its policy decides as it would for a new session. Dangerous mode is refused, and a session that was in it is replayed in
  manual mode.
- **Nobody is asked.** A call that needs a person is refused and counted, unless a person allowed the same call in the record.
- **Untrusted content** counts [as it did](untrusted-content.md) in the recorded session, from the same place on.

## What it may cost

Before anything is sent, `stewpot replay` says what the recorded run took and where this one stops: at one US dollar and at a million
tokens, or at three times the recorded tokens if that is more. `--max-cost` and `--max-tokens` change that. A call to a model that
has begun is not cut off, so one call can go over. If Stewpot does not know the price of the model, only the limit on tokens holds.
What the reviewer of auto mode costs counts toward both.

Ctrl-C stops the turn, and you still get the report on what was done.

## The report

It has turns, steps, calls, refusals, tokens, cost and time of both runs, how many calls are the same, the first call that differs, and
both last answers. `--json` gives all of it. The recorded time includes the time a person took to answer.

`stewpot copies diff <id>` shows how the replay's files differ from the project as it is now, which has what the recorded
session did if you kept it. The copy stays until you discard it. You can bring its files back like those of
[any copy](copies.md), and you can go on with the replay's session. It stays confined: the same things run and the same do not.

Clients use `session/replay`, with `preview` for the cost. The report is the event `replay.finished`, the last of the replay.

## Limits

- A replay does not go on by itself after Stewpot was restarted.
- Long outputs that the recorded session kept in its scratchpad are not in the replay's.
- Builds that need the network fail in the copy, because dependencies are not copied.
- The web app has no field for more deny rules. The terminal interface has no command for a replay; use `stewpot replay`.
- Not tried on Windows.
