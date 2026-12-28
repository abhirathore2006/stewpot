# The work board: the design

A queue of tasks, and a view of where each stands. You write down what is to be done, Stewpot starts the next task when there is room,
and the cards move as the sessions do. **It is not built yet.** [capabilities.md](capabilities.md#work-board) says so for each
requirement (WBD-1 to WBD-12).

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
| **Ideas** | Suggestions, and what is not ready | Anybody: you, an agent, a plugin, a webhook |
| **Queue** | What may start, in your order | You only |
| **Working** | A session works on it | Stewpot, when it starts one |
| **Needs you** | It waits for an approval or an answer, or it failed | The session |
| **Review** | The turn is over, and there are changes or an answer to look at | The session |
| **Done** | You accepted it, or put it away | You only |

A card can be moved by hand between Ideas and Queue, within the Queue, and to Done. Everything else is what happened.

## Picking up the next task

Stewpot does that itself, when something changes: a task ended, an answer came, a limit was raised, a day began. No model decides it, so
waiting costs nothing. From the top of the queue it takes the first task that can start:

1. A slot is free. There are two at first.
2. Review has room. It holds three at first.
3. The tasks it comes after are done.
4. No running task names the same files, where the tasks say which they are about. Files that a running session has changed count too.
5. The budget of the day is not used up.
6. The provider of its model does not refuse requests at the moment.
7. There is room on the disk for another copy.

The first, second, fifth and seventh stop the whole queue, the others only that task. Each waiting card says why it waits, such as
"Review is full (3 of 3)" or "after t4".

A task that needs you gives up its slot, so that others go on. When you answered, it is first in line for the next one.

**When it does not work:** a connection that broke or a restart is tried once more. A wrong result, a failed check or a refusal is not, as that
mostly costs the same again; the card goes to Needs you with the reason. After three failures in a row the queue pauses and tells you.

## What a task has

A title and what the agent needs to know, and if you like: the tasks it comes after, the files it is about, the agent, model or external
harness that does it, a mode, a budget, and what has to pass. What is not given comes from the board of the project. With no more than a
title, the board says that a task so short often comes back wrong, and starts it all the same if you want.

## What holds it

- A task from the queue is a session like any other, with your rules and limits and those of the administrator. Its mode is the board's
  or a stricter one. Dangerous mode cannot be the mode of a board.
- It works in a [copy of its own](copies.md), and comes back only as any copy does, with a preview and conflicts. A folder without Git works too.
- Nothing is approved because it was queued. A task that asks waits in Needs you.
- Picking up is off until you turn it on for a project, stops with one button, and is off after the project's rules changed until you
  looked at them.
- Agents and plugins see the board of their project. They add ideas and nothing else.

## Where it is

In the web and desktop apps as columns with a narrow form for phones, in the terminal as a list by column, as `stewpot board` on the command line,
and in the three SDKs. It needs the service, as something has to be there when a slot gets free.

## Not in it

Points, sprints, assignees among people, and a sync with GitHub, Linear or Jira. A team that has a tracker keeps it: a webhook or a
[plugin](extensions.md) can bring its issues in as ideas.
