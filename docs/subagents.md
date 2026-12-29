# Work with subagents

An agent can give a part of its work to a subagent: a session of its own with a context of its own. You do not start subagents. Ask the agent for it, for example:
"Let two subagents look at the parser and the tests."

A subagent may never do more than the agent that started it. It has the same deny rules, a mode that is at most as free, and no other tools.

## Follow one

| Where | How |
| --- | --- |
| Terminal interface | `/sessions` lists them below their session |
| Command line | `stewpot sessions` |
| Web and desktop app | Below their session on the left, and under **Agents** |

- **While it works,** you can write to it. It reads that at its next step. The agent that started it still gets its answer.
- **When it has ended,** you can go on with it. The answer is for you alone.
- **Its requests for permission** go to you.
- **Its questions** go to you and to the agent that started it. Your answer counts first.

## Define your own

Give a kind of subagent a name in `config.toml`. The agent sees the description and can choose it.

```toml
[agents.checker]
description = "Looks for mistakes in a change"
prompt = "Read the change. Name each mistake with its file and line. Change nothing."
tools = ["core.read", "core.search"]
mode = "plan"
```

[All settings](settings-reference.md#agentsname) lists the other keys. Without `tools`, it has the read-only tools of the agent that starts it. It can ask you questions only when
`core.ask` is among its tools.

## Limits

- A session can start 16 subagents, and they can nest 3 deep. [Limits for commands](limits.md) says how to change this.
- What a subagent uses counts for the limits of the session that started it.
- Subagents that change files at the same time can each work in an [own copy](copies.md) of the project.
