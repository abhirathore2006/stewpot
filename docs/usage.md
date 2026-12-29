# Usage, context and inbox

## What was used

**Usage** in the web and desktop app, and `stewpot usage`, show tokens, calls and cost of the last days: by day, project, agent,
model, kind of work or session.

```sh
stewpot usage                      # the last 30 days, by day
stewpot usage --days 7 --by model
stewpot usage --by session --json
```

- **From the logs.** Nothing is counted on the side, so sessions from before this was built are there too. What a deleted session
  used is gone with its log.
- **Every call once.** A subagent's use is in its own line, not again with the session that started it. A fork does not count what
  its parent used before.
- **Kind of work:** the work itself, summaries of long conversations, reviews of commands in auto mode, questions of
  guardrails, and side questions. Logs from before this was recorded say "not recorded".
- **Cost** is known for Claude models by their list price, for models through OpenRouter as it reports them, and for external
  agents that say it. It is no bill. A sum in which a price is missing says for how many calls. With a price for every call the
  chart shows dollars, else tokens.
- **Days** begin at midnight where you are, by the clock's present distance from UTC.

A limit on use is set for a session with [budgets](settings.md), or for a named agent for each day.

## What fills the context

A session's **Details** in the web app, and `stewpot context SESSION`, show the parts of the next request to the model by size:
Stewpot's own words with skills and memory, each file of instructions, descriptions of tools by server, messages, answers, and
calls and results by tool. Sizes are estimates of four characters a token, next to what the provider counted at the last call.
An external agent keeps its own context and does not tell.

**Look inside** in the web app, and `stewpot context SESSION --parts`, show the parts themselves in the order they are sent, each
with its number, its size and the beginning of its text. `--part NUMBER` shows all of one. You choose about messages, answers and
results:

- **Pin** (`--pin 12,15`): when the conversation is summarised, the part stays word for word. All that is pinned can fill a
  quarter of the room there is before a summary, so that there is no summary after every step.
- **Leave out** (`--leave-out 14`): the model gets a note that something was left out instead. A summary that was already
  written can still mention it. Calls stay, because their results refer to them.
- **Take back** (`--restore 14`).

It counts from the next request to the model on. The log keeps everything, and says who chose what. The descriptions of tools and
Stewpot's own words cannot be chosen here.

`--parts --at EVENT` shows the context as it was at an earlier event of the session, whose numbers `stewpot events` prints.

## Inbox

One list of what is there for you:

1. **Needs you:** permissions and questions that wait. They stay until they have an answer.
2. **Did not end well:** a session whose last turn ended with an error, a limit or a refusal.
3. **Finished:** a session whose work is over.

The last two are there when the background service did the work and nobody was looking, also when a schedule or another agent
started it. Opening the session takes it off the list, on all devices. Subagents are not in it: whoever started one has its
answer. In the terminal: `stewpot inbox`, with `--seen SESSION` or `--all-seen`.

The inbox needs no setting. [Notifications](notifications.md) tell you on a phone or elsewhere, when you choose that.

## For programs

`usage/get`, `context/get`, `context/read` and `inbox/list` need the scope to read events, and show only sessions of the same owner that the
client may see. `inbox/seen` and `context/set` need the scope to send turns.
