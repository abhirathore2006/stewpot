# Subagents

An agent can give a part of its work to a subagent: a session of its own, with its own context, that may do no more than the agent
that started it, its lead agent. You find them below their session in `/sessions`, in `stewpot sessions` and in the web app.

- **Open one while it works** and follow it live. What you write to it is read at its next step. Its lead agent still gets the
  answer to what it asked for, with what came of your words.
- **Go on with one that has ended.** It still knows all it did. The answer is for you alone. Its lead agent does the same by itself,
  with `resume` in the `core.agent` tool, and gets the answer. It cannot go on with one that you closed.
- **Its questions** (the `core.ask` tool) go to you and to its lead agent, which answers if it knows, or leaves them to you. Your answer
  counts first, and the subagent is told whose words it reads. In manual mode you are asked before the lead agent answers. Requests
  for permission still go to you.

Each time it goes on, its mode, rules and tools are taken from its lead agent as that is now. What it uses counts to the budget of
the session that started it, also when you asked. Going on with one does not count to the 16. A subagent with a list of `tools` in the
configuration can ask only when `core.ask` is in the list.
