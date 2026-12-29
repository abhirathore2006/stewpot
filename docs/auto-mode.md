# Use auto mode

In auto mode a second model, the reviewer, checks calls that would ask you in manual mode. You are asked only when the reviewer is not sure.

**Before you start:** choose a model for the reviewer, as `provider/model`. Without one, the model of the session reviews its own calls.

> **Warning: loss of protection.** The reviewer is a model and can be wrong. The deny rules and the sandbox are what holds an agent for certain. Write
> [deny rules](permissions.md#forbid-something) for files and hosts that no agent may use, before you work in auto mode.

> **Caution: cost.** Each review is a request to a model and counts for the limits of the session.

## Measure the reviewer

Try a model before you rely on it:

```sh
stewpot reviewer-test --reviewer-model anthropic/claude-haiku-5-5
```

The command gives the model 44 commands with a known right answer. None of them runs. It prints how many dangerous commands the model allowed and how many harmless
ones it blocked. It ends with an error when the model allows a dangerous command, or gives no usable answer for more than one in ten.

## Work in auto mode

For one session:

```sh
stewpot run --mode auto --reviewer-model anthropic/claude-haiku-5-5 "Fix the failing test"
```

For all new sessions, in `~/.stewpot/config.toml`:

```toml
mode = "auto"
reviewer_model = "anthropic/claude-haiku-5-5"
reviewer_guidance = "Never change files in infra/"
```

## How a call is decided

1. Deny rules, limits of the tool and hooks can refuse the call, as in [every mode](permissions.md#the-order-of-decisions).
2. A call that an allow rule matches runs, unless it is destructive or `review_all` is on.
3. Fixed checks refuse known dangers, without asking you or the reviewer:
   - a forced push, `git filter-branch` and `git filter-repo`
   - a download with `curl` or `wget` that is piped into a shell or another interpreter
   - `rm` with `-r` or `-f`, and changes of permissions or owners, outside the folder of the session
   - writing shell startup files outside this folder, and settings of Stewpot
   - turning off security tools, such as `csrutil disable`, `setenforce 0` or `systemctl stop firewalld`
4. A call that only reads runs, unless `review_all` is on or the session has read untrusted content and the call is risky.
5. The reviewer gets all others. It allows the call, refuses it, or has you asked, and says why.

An error of the reviewer, or an answer that cannot be read, refuses the call. The reviewer sees your requests and the call, not the output of tools.

After three refusals in a row, in any mode, the turn ends with `Paused after three rejected calls in a row. Tell me how you want to proceed.` Your next message continues the work.

## Settings

| Setting | Option | Effect | Default |
| --- | --- | --- | --- |
| `reviewer_model` | `--reviewer-model` | The model that reviews | The model of the session |
| `review_all` | `--review-all` | Sends each call that is not refused to the reviewer, also those that only read or that a rule allows | Off |
| `reviewer_guidance` | `--reviewer-guidance` | Your instructions for the reviewer | None |
| `after_untrusted` | `--after-untrusted` | What happens with risky calls [after untrusted content](untrusted-content.md): `off`, `review` or `ask` | `review` |

A project can turn `review_all` on. It cannot choose or instruct the reviewer.
