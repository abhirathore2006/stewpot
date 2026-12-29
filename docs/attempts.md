# Parallel attempts

Parallel attempts give one task to several models or agents at the same time, so that you can compare them and keep one.

**Applies to:** the terminal, the web app and the desktop app. Agents and [schedules](schedules.md) cannot start attempts.

> **Caution:** Each attempt costs what a session of its own does. `--max-cost` and `--max-tokens` hold for each attempt, not for all together.

## Start and compare

1. Start two to six attempts. Repeat `--model` for each: a model, or an [external agent](external-agents.md) as `external/NAME`. The same one can be there more than once.

   ```sh
   stewpot attempts "Change line 2" --model anthropic/claude-opus-5-6 --model openai/gpt-5.6
   ```

   The command shows what each does, and at the end all next to each other. The next output is from a run with two test models:

   ```text
   1  fake/a  is done
      0.1 s, 1.0k tokens, cost unknown, 1 calls
      Not checked: no check is set up for this project
      1 files changed, +1 -1
        changed list.txt +1 -1
      Done.
   ```

   `stewpot attempts show last` shows this again later, and `stewpot attempts` lists the tasks of this folder.

2. See what an attempt changed, or how the first differs from the second.

   ```sh
   stewpot attempts diff last 1
   stewpot attempts diff last 1 2
   ```

3. Keep one. Stewpot shows what would come back into the project, and asks.

   ```sh
   stewpot attempts keep last 1
   ```

4. Delete the copies of the others. Stewpot shows what is lost, and asks. The sessions stay, with time, cost and answer.

   ```sh
   stewpot attempts discard last --but 1
   ```

   ```text
   2  fake/b  1 changed files not brought back
        list.txt
   This work is then gone. The sessions stay.
   ```

In the web app and the desktop app, tick **Several attempts** below **New session** and choose who makes each. Later, choose **More**, **Attempts**.

To stop attempts, use `stewpot attempts stop`. What they did so far stays. To go on with one, open its session: `stewpot resume SESSION`.

Without `--remote`, the attempts work in the command that you started. It stays until all are done, and Ctrl-C stops them. With [`--remote`](remote.md) they work there, and `--detach` returns at once.

## How they work

- **Same start.** Each attempt is a session in its [own copy](copies.md). All begin with the same files: those of the project at that moment, also what is not committed.
- **All or none.** If a copy cannot be made, or a model may not be used here, nothing is started and nothing is spent. After that, one can fail alone, and the others go on.
- **Six at a time.** At most six attempts work at the same time for one user in one Stewpot process, over all tasks. One more task is refused, not queued.
- **Setup and checks.** [Setup commands](copies.md#setup-install-what-a-copy-lacks) run in each copy, and the project's [checks](checks.md) when an attempt is done.

## What is compared

| Shown | From |
| --- | --- |
| State, and how the last turn ended | The session |
| Time, tokens, cost, calls, answer | The log of the session, over all its turns. If the price of a call is not known, that is said |
| Checks | How they ended the last time, and whether the attempt changed what decides about them |
| Files with + and − | Its copy, compared with how it began. What the setup made is not counted |

- Stewpot names no winner and does not sort the attempts.
- It keeps only the hash of each file from the start. If a file has changed everywhere since, its text at the start is gone, and the comparison says so. Two attempts can still be compared.
- A deleted session is gone from the comparison. A copy without work goes after a week.

## Limits

- The terminal interface has no view for attempts.
- Two attempts are not merged. Bring back files of both one after the other; a file changed in both is a conflict.
- A fork or a [rewind](rewind.md) of an attempt is a new session, which is not in the comparison.
- An attempt cannot be added to a task that has begun.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `give a task and at least two models` | One `--model` only | Name two to six |
| `… attempts are at work already, and at most 6 may be at the same time` | Too many at once | Wait, or stop some |
| `attempt 2: no provider …` | The name of the second model is wrong, or its provider is not set up | See [Models](models.md) |
| `nothing was changed; add --yes to go ahead without being asked` | There is no terminal to ask at | Run it in a terminal, or add `--yes` after you read the list |

## For programs

| Method | Scope | What it does |
| --- | --- | --- |
| `attempt/start` | `send_turns` | `session` as for `session/create`, `text`, `attachments`, and `attempts` with `model` and `budgets`. Gives nothing that `session/create` would refuse |
| `attempt/list` | `read_events` | Tasks, newest first, without looking at any files |
| `attempt/get` | `read_events` | The attempts at one task, with what each did |
| `attempt/diff` | `read_events` | Files that differ from the start or from another attempt. With `files`, their differences |

Everything else is done with the methods for sessions and copies: `turn/interrupt`, `copy/apply`, `copy/discard`, `session/delete`. A
client that is limited to some sessions sees only those attempts, and can start none. `SessionInfo` has `attempt` with the ID, which one it is and how
many there are.
