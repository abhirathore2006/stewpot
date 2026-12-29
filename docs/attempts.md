# Parallel attempts

Parallel attempts give one task to several models or agents at the same time, so that you can compare them and keep one. For example:

```sh
stewpot attempts "fix the total in the cart" --model anthropic/claude-opus-5-6 --model openai/gpt-5.6 --model external/codex
stewpot attempts                       # tasks of this folder with several attempts
stewpot attempts show last             # side by side: state, time, tokens, cost, checks, files, answer
stewpot attempts diff last 1           # what attempt 1 changed since the start
stewpot attempts diff last 1 2         # how attempt 1 differs from attempt 2
stewpot attempts keep last 1           # shows what would come back into the project, and asks
stewpot attempts discard last --but 1  # shows what is lost, and asks
```

Two to six attempts, each with a model or an [external agent](external-agents.md) as `external/NAME`. The
same one can be there more than once. Each is a session of its own, in its [own copy](copies.md) of the project, and **costs
what a session of its own does**.

In the web app and the desktop app, tick **Several attempts** under **New session** and choose who makes each. The page that
opens shows them next to each other. It is also under **More**, **Attempts**, and at the top of each session that is an attempt.

## How they start

All begin with the same files: those of the project at that moment, also what is not committed. If somebody saves a file while the copies are
being made, all get the version of the first copy. It works with and without Git. [Setup commands](copies.md#setup-install-what-a-copy-lacks)
run in each copy, and the project's [checks](checks.md) when an attempt is done.

All or none: if a copy cannot be made, or a model or agent may not be used here, nothing is started and nothing is spent. Later
one can still fail alone, for example because its model takes no pictures. Then the others go on, and it says why it did not begin.

**Limits.** `--max-cost` and `--max-tokens` hold for each attempt, not for all together; in the web app each has a limit of its
own. At most six attempts work at the same time for one user in one Stewpot process, over all tasks. What the
[administrator](settings.md) limits holds for each.

## Comparing

| Shown | From |
| --- | --- |
| State, and how the last turn ended | The session |
| Time, tokens, cost, calls, answer | The log of the session, over all its turns. If the price of a call is not known, that is said |
| Checks | How they ended the last time it was done, with the end of what they printed, and whether the attempt changed what decides about them |
| Files with + and − | Its copy, compared with how it began. What the setup made is not counted |

The difference of a file is loaded when you open it. When two attempts are compared, what both did alike does not show.

Stewpot keeps no second version of the project from the start, only the hash of each file. The old text is looked for in the
project, in the copies of the attempts, and in what was replaced when one was brought back. If a file has
changed in all of them, the comparison says that its text at the start is not kept any more. Two attempts can still be compared.

## Going on, stopping, keeping

- **Open** an attempt like any other session, and go on talking to it. Its requests wait in the
  [inbox](usage.md#see-what-waits-for-you), and the command line says which attempt asks.
- **Stop** one or all. What they did so far stays.
- **Keep** one: its changes come back like those of [any copy](copies.md), with a preview, conflicts and the same rights. You can also take
  only some files, or files of several attempts.
- **Throw the others away** when you have seen what is lost with each. If one changed since you looked, it stays. The sessions stay as well,
  with time, cost and answer.

**Nothing is chosen for you.** Stewpot shows no winner and does not sort them.

Attempts are still there after a restart. A turn that was cut short goes on or not like that of any session.
A deleted session is gone from the comparison, which says how many there were. If all are deleted, nothing is left of it. A copy
without work goes after a week, as always.

On the command line without `--remote`, the attempts work in the program you started, so it stays until all are done; Ctrl-C stops them. With
[`--remote`](remote.md) they work there, and `--detach` leaves at once.

## For clients

| Method | Scope | |
| --- | --- | --- |
| `attempt/start` | Send turns | `session` as for `session/create`, `text`, `attachments`, and `attempts` with `model` and `budgets`. Gives nothing that `session/create` would refuse |
| `attempt/list` | Read events | Tasks, newest first, without looking at any files |
| `attempt/get` | Read events | The attempts at one task, with what each did |
| `attempt/diff` | Read events | Files that differ from the start or from another attempt. With `files`, their differences |

Everything else is done with the methods for sessions and copies: `turn/interrupt`, `copy/apply`, `copy/discard`, `session/delete`. A
client that is limited to some sessions sees only those attempts, and can start none. `SessionInfo` has `attempt` with the ID, which one it is and how
many there are.

## What is not there

- No model that compares them and advises. It would cost more, and could be led by what it reads.
- Not in the terminal interface: use `stewpot attempts`, and `/copies` for the copy of an open session.
- No merging of two attempts. Bring back files of both one after the other; what was changed in both is a conflict.
- A fork or a [rewind](rewind.md) of an attempt goes on in a new session, which is not in the comparison.
- No attempt can be added later to a task that has begun.
- Agents cannot start attempts, and schedules neither.
