# Named agents and lead agents

```sh
stewpot agents create planner --mode auto --description "plans and checks the work"
stewpot agents create builder --lead planner --max-cost 5
stewpot resume builder "add tests for the parser"
stewpot agents list
stewpot agents pause --all              # stop everything, subagents included
```

Each agent has its own session, mode, models, rules and budget. A paused agent keeps the messages it gets and sees them
when it is resumed; pausing also reaches agents running in another Stewpot process, at their next step.

When an agent with a lead agent needs approval, you and the lead are both asked, and the first answer counts. The log names the lead and
its reason. A lead agent cannot approve what its own rules refuse. Destructive commands and publishing, such as `git push`, go
to you alone unless you add `--lead-destructive`. It also gets their questions (the `core.ask` tool) and
answers those it knows; you can always answer first. The lead has to run in the same Stewpot process as the agents it leads.

Under `stewpot service`, an approval request waits up to 7 days (`--approval-wait`). It survives a restart: the call is
checked against the current rules again, and the model is not asked twice. A subagent that waited for you goes on as a
background task of the agent that started it. A request of a script ends with the script.

```sh
stewpot approvals                             # who asks, all that would run, and until when it waits
stewpot approvals answer req_…                # look at one, then allow or reject it
```

This works next to the running service, or with `--remote`. Answers are given one at a time, by you at a terminal: not from a
pipe, and not by a command that Stewpot started. Requests of a session you run in another terminal are asked there.

## Working together

```sh
stewpot agents add-task "design the parser"                       # prints its ID, such as t1
stewpot agents add-task "build it" --after t1 --for builder       # builder is told when t1 is done
stewpot agents tasks
stewpot agents update builder --instructions "Keep changes small."    # what you leave out stays
stewpot agents versions builder                                        # what it was told before; `rollback builder 1` goes back
stewpot agents limits builder --daily-cost 5 --peer planner
stewpot agents limits planner --team-daily-cost 20                 # planner and all it leads, together
```

Agents in one workspace share a task list (the `core.shared_tasks` tool). Only one agent can claim a task, and it gets the results
of the tasks it waited for. Agents write to each other by name with `core.message` and can wait for the answer. That works across processes too,
such as from the terminal to an agent of the service. Messages for an agent that is stopped or paused are kept for it. `--peer` says whom an agent may write to, and `--hears`
from whom it takes messages and tasks. You can always write to it.

Daily limits count in UTC and include the agent's subagents. A limit is checked before each model call, so the last call can
go over it. `--daily-cost` needs a model with a known price; for others use `--daily-tokens`. `--daily-actions` counts tool calls. `limits` replaces all of an
agent's limits, so repeat the ones you want to keep.

The `--team-daily-` limits hold for an agent and everyone it leads, directly or through others, all together. When one is reached, none of
them works until tomorrow, and you are told once. What an agent used counts for whoever led it at the time, so deleting it or giving it
another lead gives nothing back.

`stewpot agents team`, or `/team` in the terminal interface, shows who is doing what, who waits for whom, and what it costs,
also for agents in other Stewpot processes. If a process was killed, its agents still show as working; the time of their last
sign of life tells you. `stewpot agents pause planner --team` pauses an agent and everyone it leads; `resume` and `stop` take
`--team` too.

For work inside one session, the `core.team` tool runs subagents in three ready-made ways: `fan_out` (at the same time, with
an optional merge), `pipeline` (each gets the result before it) and `review` (a second subagent that cannot change anything
checks the work and sends it back). A session can start up to 16 subagents in total, or [as many as you set](limits.md). Subagents that change files at the same
time can each work in their [own copy](copies.md) of the project, and the agent brings back what it wants.
A program can start such a team [without a model](sdks.md#a-team-without-a-model).
