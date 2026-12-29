# Work board

The work board is a queue of tasks from which Stewpot starts the next one when there is room.

**Applies to:** the web app and the desktop app (**Board**), the terminal interface (`/board`), `stewpot board`, and the SDKs (`boards` and `shared_tasks`). Tasks start only while the [service](install.md#let-the-service-start-by-itself) runs.

For one quick task a session is simpler. The board is off for a project until you turn it on.

## Queue tasks

1. In the folder of the project, add a task. Say what is to be done and which files it is about.

   ```sh
   stewpot board add "Round the total" --details "total() in src/cart.py has to round to 2 decimals." --file src/cart.py
   ```

   ```text
   added t1
   ```

   With no more than a short title, Stewpot says that such a task often comes back wrong. It adds the task all the same.

2. Add one that comes after it.

   ```sh
   stewpot board add "Test the total" --details "Add a test for the rounding." --after t1
   ```

3. Set the limits.

   ```sh
   stewpot board set --slots 2 --review 3 --day-cost 5
   ```

   ```text
   2 at once, 3 to review, manual mode, the usual model
   a task: 5.0M tokens; a day: 25.0M tokens or $5.00
   ```

4. Turn it on, and start the service if it does not run.

   ```sh
   stewpot board on
   stewpot service
   ```

> **Caution:** From now on, tasks start by themselves and cost money, up to the limits of the day. `stewpot board off` starts nothing more; what works goes on.

5. Look at the board.

   ```sh
   stewpot board
   ```

   ```text
   On, up to 2 at once; 1.0k of 25.0M tokens today
   Review 1       t1   Round the total  (1 file changed)
   Queue 1        t2   Test the total  (after t1)
   ```

6. See the changes with [`stewpot copies diff`](copies.md) and bring them back with `stewpot copies apply`.
7. Accept the task. Now those that come after it can start.

   ```sh
   stewpot board done t1
   ```

`board add --idea` only writes a task down. `board queue ID` puts an idea or a task that failed into the queue again; it then starts over in a new session. `board ideas ID` takes one out. `board remove ID` removes one. A task that is done stays done: add a new one.

## The columns

| Column | What is in it | Gets there by |
| --- | --- | --- |
| **Ideas** | Suggestions, and what is not ready | Anybody: you, an agent, a [plugin](write-plugins.md#a-program-that-goes-on-running), a [webhook](webhooks.md) |
| **Queue** | What may start, in your order. Also what you gave to a named agent, which takes it when it is free | You only |
| **Working** | A session works on it | Stewpot, when it starts one |
| **Needs you** | It waits for an approval or an answer, or it failed | The session |
| **Review** | The turn is over, and there are changes or an answer to look at | The session |
| **Done** | You accepted it, or put it away | You only |

In the web app, drag a card or use its buttons. You can move it between Ideas and Queue, within the Queue, and to Done. The rest shows what happened.

## When a task starts

About once a second, the service takes the first task from the top of the queue that can start. No model decides this. A task can start when

1. A slot is free. 2 unless you set it, at most 16.
2. Review has room. It holds 3 unless you set it, at most 50.
3. The budget of the day is not used up: 25 million tokens unless you set it, and an amount of money if you set one.
4. 5 GiB are free on the disk.
5. The tasks it comes after are done, which means that you accepted them.
6. No task that works, or waits for an answer in the middle of its work, is about the same files. Files that its session has changed count too. So do
   changes that wait in Review or Needs you, as a task that starts now would not see them. This is only looked at for a task that says which files it is about.
7. The provider of its model does not refuse requests at the moment.

The first four stop the whole queue, the others only that task. Each waiting card says why it waits.

- **A task that asks you something** gives up its slot. When you have answered, it goes on at once, so for a while one more than the number of slots can work.
- **After a fault,** such as a connection that broke, the session is told to go on, once. A wrong result, a failed check or a refusal is not tried again: the card goes to Needs you with the reason.
- **After three failures in a row** the queue pauses. It also pauses when the project's settings or its trust changed, until you turn it on again.
- **After a restart** of the service, sessions go on where they were.

## What a task has

| Part | Option of `board add` | If you leave it out |
| --- | --- | --- |
| Title | The first argument | It is needed |
| What the agent has to know | `--details` | Nothing |
| Files it is about, at most 50 | `--file` | It is not held back for other tasks |
| Tasks it comes after | `--after` | None |
| Model, or an [external agent](external-agents.md) as `external/NAME` | `--model` | That of the board |
| Mode, if stricter than that of the board | `--mode` | That of the board |
| Budget | `--max-cost`, `--max-tokens` | That of the board: 5 million tokens unless you set it |

The project's [checks](checks.md) run as in any session, and the card says how they went.

## What holds it

- A task is a session with your rules and limits, and those of the administrator. Its mode is the board's or a stricter one. A board cannot have dangerous mode.
- It works in a [copy of its own](copies.md). A folder without Git works too.
- Nothing is approved because it was queued. A task that asks waits in Needs you.
- Only a person puts a task in the queue. Agents, other programs, plugins and webhooks add ideas.
- Text of others keeps its mark: the session that gets it counts as one that read [untrusted content](untrusted-content.md).

## Limits

There are no points, sprints or assignees among people, and no sync with GitHub, Linear or Jira. A [webhook](webhooks.md) or a [plugin](write-plugins.md) can bring issues in as ideas.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `On, but no service runs that could start tasks` | The service is not running | `stewpot service` |
| `Picking up is off` | The board is off | `stewpot board on` |
| `t1 changed list.txt, and that is not in the project yet` | Two tasks are about the same file | Bring the changes of the first back, or discard them |
| `its session changed 1 files that are not in the project; bring them back first, or say that you do without them` | You accept a task whose work is still in its copy | `stewpot copies apply`, then `stewpot board done` |
| `t2 is done; add a new task` | A task that is done cannot start again | `stewpot board add` |

## For programs

To turn a board on needs the scopes `manage_schedules` and `send_turns`, and `change_mode` for auto mode. Without `change_mode`, what is put in the queue runs in manual mode at most.
