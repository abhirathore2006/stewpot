# The work board

A queue of tasks, and a view of where each stands. You write down what is to be done, Stewpot starts the next task when there is room,
and the cards move as the sessions do. The requirements are WBD-1 to WBD-12, with their tests in [capabilities.md](capabilities.md#work-board).

```sh
stewpot board add "Round the total" --details "total() in src/cart.py has to round to 2 decimals." --file src/cart.py
stewpot board set --slots 2 --review 3 --day-cost 5
stewpot board on          # from now on, tasks start by themselves while the service runs
stewpot board             # what works, waits, needs you or is to review
stewpot board done t1     # accept it
```

## What it is for

- Handing over several tasks without waiting for the first to end.
- Seeing in one place what works, what needs you and what is ready to look at.
- Work that runs while you are away, within limits you set before.

For one quick task a session is simpler, and the board stays out of the way: it is off for a project until you turn it on.

## What goes wrong with such boards

| Problem | What this one does |
| --- | --- |
| Agents make more than people can review, so results pile up or are approved without a look | **Review has a limit.** When it is full, nothing new starts |
| Cards are stale, as somebody has to move them | **No one moves a card to say how it stands.** The state comes from the session |
| An agent says "done" and it is not | A card gets to Done when a person accepted the work. What checks said is on it |
| Two tasks change the same files, and each looks right alone | Each has a copy of its own. A task that would touch files of a running one waits, and overlaps are shown before anything is brought back |
| Agents give themselves more and more work | They can only suggest. Only a person puts a task in the queue |
| A setup that is broken uses up the budget in one night | A budget for a day, one new try at most, and a pause after three failures in a row |
| Text of others gets to agents as if the user wrote it | A suggestion keeps the mark of where it is from, also after it was put in the queue |
| It is one more list, beside those of the team | It is the shared task list that named agents already use |

## The columns

| Column | What is in it | Gets there by |
| --- | --- | --- |
| **Ideas** | Suggestions, and what is not ready | Anybody: you, an agent, a [plugin](hooks-and-plugins.md#a-program-that-goes-on-running), a [webhook](webhooks.md) |
| **Queue** | What may start, in your order. Also what you gave to a named agent, which takes it when it is free | You only |
| **Working** | A session works on it | Stewpot, when it starts one |
| **Needs you** | It waits for an approval or an answer, or it failed | The session |
| **Review** | The turn is over, and there are changes or an answer to look at | The session |
| **Done** | You accepted it, or put it away | You only |

A card can be moved by hand between Ideas and Queue, within the Queue, and to Done. Everything else is what happened. One that ended can go back to the
Queue: it then starts over in a new session, and the old one stays. Accepting a task whose session changed files that are not in the project asks you first,
and so does one whose copy cannot be compared at the moment.

## Picking up the next task

The service does that, about once a second. No model decides it, so waiting costs nothing. From the top of the queue it takes the first task that can start:

1. A slot is free. There are two at first.
2. Review has room. It holds three at first.
3. The budget of the day is not used up: 25 million tokens at first, and an amount of money if you set one.
4. 5 GB are free on the disk.
5. The tasks it comes after are done, which means that you accepted them.
6. No task that works, or waits for an answer in the middle of its work, is about the same files. Files that its session has changed count too. So do
   changes that wait in Review or Needs you, as a task that starts now would not see them. This is only looked at for a task that says which files it is about.
7. The provider of its model does not refuse requests at the moment.

The first four stop the whole queue, the others only that task. Each waiting card says why it waits, such as "Review is full (3 of 3)" or "after t4".

A task that asks you something gives up its slot, so that others go on. When you have answered, it goes on at once, so for a while one more than the number of
slots can work. What a subagent of its session asks counts as asked by the task, and the task works while one of them does.

**When it does not work:** after a fault such as a connection that broke, the session is told to go on, once. A wrong result, a failed check or a refusal is not tried again, as that
mostly costs the same; the card goes to Needs you with the reason. After three failures in a row the queue pauses and tells you. After a restart of the service, sessions go on where they were.

## What a task has

A title and what the agent needs to know, and if you like: the tasks it comes after, the files it is about, a model or
[external agent](external-agents.md), a stricter mode, and a budget. What is not given comes from the board of the project. A task without a budget gets
5 million tokens. What has to pass are the [checks](checks.md) of the project; how they went is on the card. With no more than a short title, the board says
that such a task often comes back wrong, and starts it all the same if you want.

## What holds it

- A task from the queue is a session like any other, with your rules and limits and those of the administrator. Its mode is the board's
  or a stricter one. Dangerous mode cannot be the mode of a board.
- It works in a [copy of its own](copies.md), and comes back only as any copy does, with a preview and conflicts. A folder without Git works too.
- Nothing is approved because it was queued. A task that asks waits in Needs you.
- Picking up is off until you turn it on for a project, stops with one button, and is off after the project's rules changed until you
  looked at them.
- Agents see the tasks of their project. They and other programs add ideas, and what a plugin or a webhook suggested no agent takes by itself.
- Text of others keeps its mark, also when you queue it: the session that gets it counts as one that read [untrusted content](untrusted-content.md).
- Whoever turns a board on needs the scopes `manage_schedules` and `send_turns`, and `change_mode` for auto mode. Without that one, what is put in the queue runs in manual mode at most.

## Where it is

Under Board in the web and desktop apps, where cards can be dragged and every move is also a button; as `/board` in the terminal; as `stewpot board` on the command line;
and in the three SDKs as `boards` and `shared_tasks`. Tasks start only while the service runs, as something has to be there when a slot gets free.

## Not in it

Points, sprints, assignees among people, and a sync with GitHub, Linear or Jira. A team that has a tracker keeps it: a webhook or a
[plugin](extensions.md) can bring its issues in as ideas.
