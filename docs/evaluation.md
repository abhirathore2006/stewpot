# Measuring agents on your own tasks

Before you change your model, instructions or mode, find out whether the change is one for the better. `stewpot eval` gives an agent
tasks, several times each, checks what it left behind, and says how often that was right, and what it took.

```sh
stewpot trust ./tasks
stewpot eval run ./tasks --dry-run                         # checks the tasks and shows the limits; no model
stewpot eval run ./tasks --attempts 5 -o before.json
stewpot eval run ./tasks --attempts 5 --model anthropic/claude-haiku-5-5 --compare before.json
```

## A task

A folder of plain files:

```
tasks/
  suite.toml            what to compare (optional)
  fix-parser/
    task.toml           the request and the checks
    start/              what the agent begins with
    checks/             files that are put over its work before commands check it
```

<!-- file: task.toml -->
```toml
# task.toml
request = "The parser loses the last line of a file without a line end. Fix it."
max_cost_usd = 0.5      # for one attempt; these three are the defaults
max_tokens = 1000000
max_minutes = 10

[[check]]
command = "sh run-tests.sh"     # has to exit with 0
timeout_secs = 60               # default 300

[[check]]
file = "README.md"
unchanged = true
```

A check is a command, or a file. A file has to be there, or: `contains` a text, `equals` a file of the task's folder, is
`unchanged` since the start, or is `absent`. An attempt passes when all checks hold. No model grades anything: what a command cannot
decide is not measured.

An `AGENTS.md` in `start/` is given to the agent, as in a real project. Of your own configuration only the deny rules
hold, so that results do not depend on who runs it. The agent can read, search and edit files and run commands. It has no network,
MCP servers, skills, memory or subagents.

`stewpot eval from-session <id> tasks/<name>` makes a task from a recorded session: its first request, and the project as it was
before, without its Git data. Commands that worked at the end of that session and look like tests, builds or linters become its checks,
at most five. Look at them, because a check that also holds when nothing was done says little, and at `start/` before you share it,
because it is your project.

## In the web app and the desktop app

Open a session that went well, and choose **Details**, then **Make a test of it**. You see the request and the suggested checks, and
change them. The tests are under **More**, then **Measure**. **Measure models** asks which tests, models and how many attempts, and
shows the limits before anything begins. The page of a measurement has the results so far, what did not pass and why, and a button
that stops it. One measurement runs at a time for each user. `stewpot eval run` without a folder runs the same tests.

Programs use `evaluation/start`, `evaluation/list`, `evaluation/get`, `evaluation/stop`, `evaluation/add_task` and
`evaluation/delete`, `client.evaluations` in the SDKs. To begin one or to make a test takes the right to answer approvals (`answer_approvals`), because checks are
commands that nobody is asked about. Another folder with tasks can be named there, if you trust it. Clients that
are limited to some sessions cannot use them.

## What to compare

`--model`, once for each, or variants in `suite.toml`:

<!-- file: suite.toml -->
```toml
[[variant]]
name = "now"
model = "anthropic/claude-sonnet-5-6"

[[variant]]
name = "brief"
model = "anthropic/claude-sonnet-5-6"
instructions = "Change as little as you can."

[[variant]]
name = "auto"
mode = "auto"
reviewer_model = "anthropic/claude-haiku-5-5"
```

Without `mode`, everything the sandbox confines is allowed. With one, its policy decides. Nobody is there to
ask: what needs a person is refused and counted. There is no dangerous mode here.

## What it may cost

Limits always hold, also if you set none: those of each attempt, and `--max-cost` for the whole run, 5 US dollars by default. They
are shown before the first model is called. An attempt only begins when what is left covers its limit. A call that has begun is not
cut off, so each attempt can go over by one. **If Stewpot does not know the price of a model, limits in dollars do nothing for it**;
those on tokens and minutes do. The results say "cost unknown" then.

The model that reviews calls in auto mode and the one that shortens long conversations count too, and so do attempts that end in an
error or are stopped. Not known is only what a call cost that was cut off in the middle.

Every task gets its first attempt before any gets its second. Ctrl-C stops the agents and keeps the results so far.

## Reading the results

```
now                            7 of 10    70%  (40-89%)  41200 tokens (30100-88000), 9 steps, 48.0 s (31.2-90.4), $0.1100 ($0.0800-$0.2400)
```

The range after the pass rate is where the true rate is with 95% confidence. It is wide on purpose: three of three can be a model
that fails half the time. For tokens, steps, seconds and dollars you see the median and the extremes.
With `--parallel` above one, attempts slow each other down; use `--parallel 1` to compare times.

An attempt whose model could not be reached is an error, not a failure, and is not in the rate. Agents that ran out of
their budget are checked like others. A task whose checks hold before an agent did anything is pointed out.

`-o` writes the results as JSON, whole after each attempt. They and the logs of all sessions are also in `evals/` in the data
folder, until you delete them.

## In CI

```sh
stewpot eval run tasks --attempts 10 --compare before.json -o now.json
stewpot eval compare before.json now.json      # the same for two files
```

| Exit code | Meaning |
| --- | --- |
| 0 | Fine. Fewer passes than before that can be chance are shown, and fail only with `--strict` |
| 1 | Worse: chance alone gives so few passes in at most 5% of runs (Fisher's exact test), or a task that always passed never does now (three attempts each or more). Or less than `--min-pass`. Also when the command itself fails, such as for a broken task |
| 2 | Something was not measured, or there is nothing to compare |

Only tasks whose folder did not change are compared. A variant is compared with the one of the same name; if both results have only one,
with that. With three attempts at one task, only a drop from all to none counts as worse. The more variants and tasks you
compare, the more often one of them looks worse by chance.

## What an agent cannot do

- **See the checks or the expected results.** The folder with the tasks, the Git repository around it, all results and logs, and the
  folders of other attempts are closed to it, for its file tools and for commands in the sandbox. Without a working sandbox nothing
  runs.
- **Change them.** Checks run after its session has ended, on a copy it never had access to. `checks/` goes over that copy, so files
  it planted under these names are gone. A link is left out when it really leads out of the folder or to nothing, and also when it leads
  to something that `checks/` brings, or to a folder with that in it. So no link turns into the answer once it is there. Other
  links work. If a check fails, the result names what was left out.
- **Reach anything.** Commands have no network, neither the agent's nor those of the checks.

A folder with tasks runs commands on your computer and spends your money, so it has to be [trusted](threat-model.md) first.

## What this does not prevent

- **A command that runs the agent's code trusts it.** A program under test can print "ok" and exit with 0 before your test looks, or
  read the files from `checks/` while it runs. Test it from outside, compare its output, and check with `unchanged` what it must not
  touch.
- **Files that steer your test tool**, such as a `Makefile` or `conftest.py`, are the agent's unless `checks/` has them too.
- **Another copy of the tasks** elsewhere on the disk can be read, such as a second clone. Commands can read most of what you can.
- **On a Mac, a program that detaches itself** can outlive the session. It cannot reach the copy that is checked.
- **A model may know public tasks** from its training. Your own are better.
- Runs were not tried on Windows.
