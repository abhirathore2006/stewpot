# Evaluation

An evaluation measures how often agents get your own tasks right, so that you can compare models, instructions and modes.

**Applies to:** the terminal, the web app and the desktop app, on macOS and Linux with a working [sandbox](sandbox.md). It has not been tried on Windows.

## Before you start

- Set up a [model](models.md).
- Read the tasks if others wrote them.

> **Warning: loss of protection.** A folder with tasks runs commands on your computer and spends your money. Trust it only after you read it.

> **Caution:** Each attempt calls a model. A run stops at 5 US dollars unless you set `--max-cost`. **If Stewpot does not know the price of a model, limits in dollars do nothing for it.** Those on tokens and minutes hold.

## Run one

1. Write a task: see [A task](#a-task). Or make one from a session that went well:

   ```sh
   stewpot eval from-session last tasks/fix-parser
   ```

   Then look at the checks and at `start/`, which is your project as it was before.

2. Trust the folder with the tasks.

   ```sh
   stewpot trust tasks
   ```

3. Check the tasks and see the limits. No model is called.

   ```sh
   stewpot eval run tasks --dry-run
   ```

   ```text
   1 tasks x 1 variants x 3 attempts = 3 runs of an agent.
   They stop at $1.50 in all where the price of a model is known, and at 3000000 tokens in any case, apart from calls that have begun.
   fix: ready
   ```

4. Run them, and keep the results.

   ```sh
   stewpot eval run tasks --attempts 5 -o before.json
   ```

5. Run them again with a change, and compare.

   ```sh
   stewpot eval run tasks --attempts 5 --model anthropic/claude-haiku-5-5 --compare before.json
   ```

In the web app and the desktop app, open a session and choose **Details**, then **Make a test of it**. The tests are under **More**, **Measure**; **Measure models** runs them. One measurement runs at a time for each user. `stewpot eval run` without a folder runs the same tests.

## Read the results

```text
default                        1 of 2     50%  (9-91%)  468 tokens (263-672), 2 steps, 0.1 s (0.0-0.1), cost unknown
default fix #2: $ grep -q TWO list.txt: [exit 1]; list.txt has the text: the text is not in it (end_turn)
```

- The range after the pass rate is where the true rate is with 95% confidence. Three of three can be a model that fails half the time.
- For tokens, steps, seconds and dollars you see the median, the least and the most.
- An attempt whose model could not be reached is an error, not a failure, and is not in the rate.
- A task whose checks hold before an agent did anything is pointed out.
- With `--parallel` above 1 (the default is 2), attempts slow each other down. Use `--parallel 1` to compare times.

Results and the logs of all sessions stay in `evals/` in Stewpot's folder until you delete them.

## A task

A folder of plain files:

```text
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

An attempt passes when all checks hold. A check is a command, or a file. A file has to be there, or: `contains` a text, `equals` a file of the task's folder, is `unchanged` since the start, or is `absent`. No model grades anything: what a command cannot decide is not measured.

The agent can read, search and edit files and run commands. It has no network, MCP servers, skills, memory or subagents. It gets an `AGENTS.md` in `start/`. Of your own configuration only the deny rules hold.

A task from a session has its first request, and the project as it was before, without its Git data. Commands that worked at the end and look like tests, builds or linters become its checks, at most five.

## What to compare

Name `--model` once for each model, or write variants into `suite.toml`:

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

Without `mode`, everything that the sandbox confines is allowed. With one, its policy decides. What needs a person is refused and counted. Dangerous mode is not possible.

An attempt only begins when what is left covers its limit. Every task gets its first attempt before any gets its second. Ctrl-C stops the agents and keeps the results so far.

## In CI

```sh
stewpot eval run tasks --attempts 10 --compare before.json -o now.json
stewpot eval compare before.json now.json
```

| Exit code | Meaning |
| --- | --- |
| 0 | Fine. Fewer passes than before that can be chance are shown, and fail only with `--strict` |
| 1 | Worse: chance alone gives so few passes in at most 5% of runs (Fisher's exact test), or a task that always passed never does now (three attempts each or more). Or less than `--min-pass`. Also when the command itself fails, such as for a broken task |
| 2 | Something was not measured, or there is nothing to compare |

Only tasks whose folder did not change are compared. The more variants and tasks you compare, the more often one of them looks worse by chance.

## What an agent cannot do

- **See the checks or the expected results.** The folder with the tasks, the Git repository around it, all results and logs, and the
  folders of other attempts are closed to it, for its file tools and for commands in the sandbox. Without a working sandbox nothing
  runs.
- **Change them.** Checks run after its session has ended, on a copy it never had access to. `checks/` goes over that copy, so files
  it planted under these names are gone. A link is left out when it really leads out of the folder or to nothing, and also when it leads
  to something that `checks/` brings, or to a folder with that in it. So no link turns into the answer once it is there. Other
  links work. If a check fails, the result names what was left out.
- **Reach anything.** Commands have no network, neither the agent's nor those of the checks.

## What this does not prevent

- **A command that runs the agent's code trusts it.** A program under test can print "ok" and exit with 0 before your test looks, or
  read the files from `checks/` while it runs. Test it from outside, compare its output, and check with `unchanged` what it must not
  touch.
- **Files that steer your test tool**, such as a `Makefile` or `conftest.py`, are the agent's unless `checks/` has them too.
- **Another copy of the tasks** elsewhere on the disk can be read, such as a second clone. Commands can read most of what you can.
- **On a Mac, a program that detaches itself** can outlive the session. It cannot reach the copy that is checked.
- **A model may know public tasks** from its training. Your own are better.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `… is not trusted. Look at its tasks, and then run: stewpot trust …` | The folder is not trusted | Read the tasks, then trust it |
| `no model is configured` | There is no model, which `--dry-run` needs too | `stewpot login`, or `--model` |
| `agents would work in …, which is inside …, where the tasks are` | The working folder is inside the repository with the tasks | Choose another `--scratch-dir` |
| `… passed 0%, which is less than asked for` | `--min-pass` is not reached | Read the lines above it |

## For programs

Use `evaluation/start`, `evaluation/list`, `evaluation/get`, `evaluation/stop`, `evaluation/add_task` and `evaluation/delete`, or `client.evaluations` in the SDKs. To begin one or to make a test needs the scope `answer_approvals`, because checks are commands that nobody is asked about. Clients that are limited to some sessions cannot use them.
