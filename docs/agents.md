# Named agents

A named agent has a job, a session that goes on, and a mode, model, rules and limits of its own. Agents can share tasks, write to each other, and be led by another agent.

## Before you start

- Set a [default model](models.md), or give `--model`. Without one, `agents create` says `no model given and no default model configured`.
- To let agents work while no terminal is open, [run the service](install.md#let-the-service-start-by-itself).

## Create an agent and give it work

1. Create it in the folder where it works.

   ```sh
   stewpot agents create builder --description "writes the code"
   ```

2. Give it work. The same command gives it more later: it remembers its session.

   ```sh
   stewpot resume builder "add tests for the parser"
   ```

3. See all agents and what they used.

   ```sh
   stewpot agents list
   ```

   ```text
   builder          ready    1084 tokens  writes the code
   ```

| Command | What it does |
| --- | --- |
| `stewpot agents update builder --instructions "Keep changes small."` | Changes what you name, and keeps the rest |
| `stewpot agents versions builder`, `stewpot agents rollback builder 1` | Shows what it was told before, and goes back to it. Going back makes a new version |
| `stewpot agents pause builder`, `stewpot agents resume builder` | Stops its work, and lets it go on. Messages are kept. With `--all`, `pause` stops every agent |
| `stewpot agents stop builder` | Pauses it and closes its session |
| `stewpot agents delete builder` | Asks, then removes it. `--yes` answers for you. The history of its session stays |
| `stewpot agents team`, or `/team` | Shows who does what, who waits for whom, and what it costs |

Pausing reaches agents in other Stewpot programs too, at their next step. A paused agent answers `this agent is paused; resume it first`.

## Limit an agent

```sh
stewpot agents limits builder --daily-tokens 500000 --peer planner
```

> **Caution:** `limits` replaces all limits of the agent. Repeat those that you want to keep.

| Option | Limit |
| --- | --- |
| `--daily-cost`, `--daily-tokens`, `--daily-actions` | US dollars, tokens and tool calls for each day, with its subagents |
| `--team-daily-cost`, `--team-daily-tokens`, `--team-daily-actions` | The same for this agent and all that it leads, together |
| `--peer NAME` | Whom it may write to |
| `--hears NAME` | From whom it takes messages and tasks. You can always write to it |

- A day begins at midnight UTC.
- A limit is checked before each request to a model. The last request can go over it.
- A cost limit holds only for models with a known price. For others Stewpot says `… has no known price, so the cost limit cannot hold for it. A token limit does.`

## Put one agent in charge

```sh
stewpot agents create planner --mode auto --description "plans and checks the work"
stewpot agents lead builder planner
```

When `builder` needs approval or asks a question, you and `planner` are both asked. The first answer to a request for approval counts, and your answer to a question always comes first.

- A lead cannot approve what its own rules refuse.
- Calls that destroy or publish something, such as `git push`, go to you alone, unless you add `--destructive` to `agents lead`.
- The log names the lead and its reason.
- The lead has to run in the same Stewpot program as the agents that it leads.
- `--team` with `pause`, `resume` or `stop` counts for the lead and all that it leads.

## Share tasks

```sh
stewpot agents add-task "design the parser"                   # prints its ID, such as t1
stewpot agents add-task "build it" --after t1 --for builder
stewpot agents tasks
```

Agents in one folder see the same list. One agent at a time can take a task, and it gets the results of the tasks before it. To let Stewpot start tasks by itself, use the
[work board](work-board.md).

Agents write to each other with the tool `core.message`, also between programs, such as from a terminal to an agent of the service.

## Answer requests of agents in the service

```sh
stewpot approvals                             # who asks, what would run, and until when it waits
stewpot approvals answer req_…                # shows one, then asks you: y, s, n, or n and why
```

A request waits 7 days, or as long as `stewpot service --approval-wait` says. Then it counts as rejected. It survives a restart, and the call is then checked against the rules of
that moment.

You answer one at a time, at a terminal. Input from a pipe is refused, and so is a command that Stewpot started.
