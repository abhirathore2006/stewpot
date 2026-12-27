# Developer experience: what to build next

What developers ask of coding agents, and where Stewpot stands. Read on 27 December 2026 from the most wanted open issues of
other agents' repositories, a study of 203 developers, the Stack Overflow survey of 2026 and threads on Hacker News. Numbers are
votes (👍) on that day. Votes show what users of one tool want, not what all developers do. Reddit could not be read, and posts
on X only as search results.

## What to build, in this order

| | What | Why | Stewpot today |
| --- | --- | --- | --- |
| 1 | A change can be reviewed before it is approved: a real diff, open, on every screen | [239 votes](https://github.com/anthropics/claude-code/issues/33932) and [247](https://github.com/openai/codex/issues/2998) | In the terminal. In the web app only for copies; others are JSON |
| 2 | The project's own checks (tests, types, lint) run before an agent says it is done, and the answer shows what ran | In the survey 48 % trust AI when they can easily validate the answers | [Built](checks.md). The terminal, the web app and SDKs show what ran. Schedules and editors run none yet |
| 3 | Language servers: errors after an edit, definitions, uses | [519 votes](https://github.com/openai/codex/issues/8745), the most wanted in Codex | [Built](language-servers.md): new errors after a change, and a tool to ask. You name the server; Stewpot suggests one and installs none |
| 4 | Review of all changes of a session: by file, comments on lines that go back to the agent, then commit or open a pull request | The two issues above; [commits by line, 168](https://github.com/zed-industries/zed/issues/45295) | Files can be picked from a copy. No comments, commit or pull request |
| 5 | Pictures and PDFs in a request, by paste or drop | [199 votes](https://github.com/openai/codex/issues/1797) for PDFs | Models can take pictures, but no screen lets you add one |
| 6 | What was used: by day, project, agent and model, with what fills the context | [698](https://github.com/anthropics/claude-code/issues/16157) and [477 votes](https://github.com/anthropics/claude-code/issues/38335) about limits that ran out for no visible reason | Per session and agent. No overview |
| 7 | Commands in the terminal for all that the program can do: change the model, go back, copies, use | [236 votes](https://github.com/openai/codex/issues/11626) for going back in the terminal | `/mode`, `/model`, `/sessions`, `/status`, `/tasks`, `/team`, `/output`; the rest are commands of their own |
| 8 | Instructions in subfolders, and a choice of folders by the system's convention (XDG) | [131](https://github.com/openai/codex/issues/12115) and [467 votes](https://github.com/anthropics/claude-code/issues/1455) | Instructions from the project's top folder; folders can be set one by one |
| 9 | A side question that does not become part of the work | Wished for on X | None |
| 10 | Speaking instead of typing | [248 votes](https://github.com/openai/codex/issues/3000) | None |

## What Stewpot has to keep

| What others are asked for | In Stewpot |
| --- | --- |
| Going back, files and conversation, also what a command changed ([518](https://github.com/openai/codex/issues/9203)) | [Built](rewind.md) |
| No personal data in requests ([821](https://github.com/anthropics/claude-code/issues/107757)) | Page requests say `Stewpot`, and nothing about the user |
| `AGENTS.md` ([553](https://github.com/anthropics/claude-code/issues/31005)) | Read in trusted folders |
| Rules that understand commands joined with `&&` ([210](https://github.com/anthropics/claude-code/issues/28240)) | Each part is judged |
| "Allow once" as the first choice ([31](https://github.com/anomalyco/opencode/issues/72109)) | It is |
| A model that checks commands in auto mode ([74](https://github.com/anomalyco/opencode/issues/37564)) | Built |
| No service in the background unless wanted ([199](https://github.com/openai/codex/issues/48195)) | Off until you install it |

In [the study](https://arxiv.org/abs/2611.10058), 61 % of those who review generated code carefully still often approve some kind of
action without a close look. So fewer and clearer questions protect more than many: a sandbox that holds, rules for what is
harmless, and a diff where one is asked.
