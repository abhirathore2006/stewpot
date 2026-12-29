# Usage and context

Usage shows how many tokens and how much money each session took, and what fills its context.

## See what was used

```sh
stewpot usage                      # the last 30 days, by day
stewpot usage --days 7 --by model
stewpot usage --by session --json
```

```text
                   calls        in    cached       out  cost
fake/fake-model       68     22.4k         0       549  not known
```

`--by` takes `day`, `project`, `agent`, `model`, `purpose` or `session`. The same is in the web app under **Usage**.

- The numbers come from the logs of sessions. What a deleted session used is gone with its log.
- Each call counts once. A subagent has a line of its own.
- `purpose` is the kind of work: the work itself, summaries, reviews in auto mode, guardrails and side questions.

> **Note:** the cost is no bill. It is known for models with a list price in Stewpot, and where the provider reports it. Otherwise it is `not known`.

To limit use, see [Limits for a session](limits.md#limits-for-a-session). [Named agents](agents.md) can have a limit for each day.

## See what fills the context

The context is what the model gets with each request. It is summed up when it reaches [`compact_at`](settings-reference.md), 150,000 tokens unless you change that.

1. See the parts by size. Sizes are estimates of four characters for each token.

   ```sh
   stewpot context SESSION
   ```

2. List the parts with their numbers, or show one.

   ```sh
   stewpot context SESSION --parts
   stewpot context SESSION --part 8
   ```

3. Choose what stays. It counts from the next request on.

   | Option | Effect |
   | --- | --- |
   | `--pin 12,15` | These parts stay word for word when the conversation is summed up. Together they can fill a quarter of `compact_at` |
   | `--leave-out 14` | The model gets a note that something was left out. A summary that exists can still mention it |
   | `--restore 14` | Takes either of these back |

You can choose messages, answers and results, not Stewpot's own words or descriptions of tools. The log keeps everything. In the web app this is under **Details**.
An [external agent](external-agents.md) keeps a context of its own, which Stewpot does not see.

`--parts --at EVENT` shows the context as it was at an earlier event. `stewpot events SESSION` prints the numbers of events.

## See what waits for you

```sh
stewpot inbox
```

1. Requests that need an answer. They stay until they have one.
2. Sessions that ended with an error, a limit or a refusal.
3. Sessions that are finished.

The last two are listed when the service did the work and nobody was looking. Opening the session takes it off the list. So does `stewpot inbox --seen SESSION`, or `--all-seen`. With nothing in it,
the command says `nothing waits for you`.

[Notifications](notifications.md) can tell you on a phone or elsewhere.
