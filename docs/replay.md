# Replay

A replay sends the requests of a recorded session to a model again, with the changes you name, and compares the two runs.

**Applies to:** the terminal, the web app and the desktop app. The terminal interface has no command for it. It has not been tried on Windows.

It answers whether another model would have done it too, whether a new instruction helps, and what a stricter mode would have refused. One replay is one try. To know which of two is better, [measure](evaluation.md).

## Replay a session

1. See what it may cost. Nothing is sent.

   ```sh
   stewpot replay last --preview
   ```

   ```text
   1 turns. The recorded run took 709 tokens, cost unknown.
   This one stops at 1000000 tokens or $1 (if the price of the model is known), apart from a call that has begun.
   ```

2. Run it, with one change.

   ```sh
   stewpot replay last --model anthropic/claude-haiku-5-5
   ```

   | Option | What it changes |
   | --- | --- |
   | `--model MODEL` | The model |
   | `--mode MODE` | The mode: `plan`, `manual` or `auto` |
   | `--instructions FILE` | Adds the text of the file to the system prompt |
   | `--request TEXT` | The first request |
   | `--current-prompt` | Takes the instructions, skills and memory of now, not the recorded ones |

3. Read the report.

   ```text
   recorded  fake/fake-model  1 turns, 2 steps, 2 calls (0 refused, 0 failed), 709 tokens, cost unknown, 0.1 s
   replayed  fake/fake-model  1 turns, 2 steps, 2 calls (0 refused, 0 failed), 1198 tokens, cost unknown, 0.1 s
   2 calls are the same in both. 2 ran, 0 were answered from the record.
   The last answer is the same.
   ```

   It also names the first call that differs. The recorded time includes the time that a person took to answer. `--json` gives all of it.

4. The report ends with the command that deletes the copy in which the replay worked. Before that, `stewpot copies diff` shows how its files differ from the project.

In the web app and the desktop app, open the session and choose **Details**, then **Run it again**.

The recorded session and your project stay as they are. The replay is a session of its own in an [own copy](copies.md) of the project. You can go on with it, and it stays confined.

## What runs again

| Part | By default | With `--record-only` |
| --- | --- | --- |
| The model, and every decision of the policy | Again | Again |
| Reading, searching and editing files, commands, and code mode | Again, in the copy, in the sandbox and **without network** | From the record |
| Everything else: MCP servers, messages, schedules, memory, subagents, skills, artifacts, tools of clients and plugins | From the record | From the record |

What comes from the record never runs, and there is no option to change that. So a replay sends no message twice, makes no second schedule and calls no server. Hooks and plugins do not run, and commands get no [credentials](credentials.md). Without a working sandbox, only `--record-only` works.

A call gets the recorded result when tool and input are the same. When the record has no answer, the model is told so, and the report names the call. A replay therefore says most about work on files, and little about work with servers.

## Where it starts

- **Files:** the copy is made of the project as it is now. Then every file that the recorded session or its subagents changed is
  put back to how it was before, from the [checkpoints](rewind.md). What cannot be put back is named. Changes that others made since,
  and commits, stay in: replay soon, or expect differences that have nothing to do with the model.
- **System prompt:** the recorded one. `--current-prompt` builds it from the instructions, skills and memory of now.
- **Requests:** all requests of the session in their order, with what was added while a turn ran. `--request` replaces
  the first. The later ones are sent as they are, even where they no longer fit the new answers.
- **Rules:** the deny rules of now hold. Clients can add more with `deny`.
- **Mode:** if you name none, the replay has the mode of the recorded session, and calls that were allowed then are allowed now. When that
  was manual or dangerous mode, the replay is in manual mode, and everything that is confined to the copy is allowed too. If you name a
  mode, its policy decides as it would for a new session. Dangerous mode is refused.
- **Nobody is asked.** A call that needs a person is refused and counted, unless a person allowed the same call in the record.
- **Untrusted content** counts [as it did](untrusted-content.md) in the recorded session, from the same place on.

## What it may cost

> **Caution:** A replay calls a model and costs money. It stops at 1 US dollar, and at a million tokens or three times the recorded tokens if that is more. A call that has begun is not cut off. If Stewpot does not know the price of the model, only the limit on tokens holds.

`--max-cost` and `--max-tokens` change the limits. What the reviewer of auto mode costs counts toward both. Ctrl-C stops the turn, and you still get the report.

## Limits

- A replay does not go on after Stewpot was restarted.
- Long outputs that the recorded session kept in its scratchpad are not in the replay's.
- Builds that need the network fail in the copy.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `no provider for model …` | The model of the record is not set up any more | Name another one with `--model` |
| `a replay does not run in dangerous mode` | `--mode dangerous` | Choose another mode |

## For programs

Use `session/replay`, with `preview` for the cost. `deny` adds deny rules. The report is the event `replay.finished`.
