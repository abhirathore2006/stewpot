# Developer experience: what to build next

What developers ask of coding agents, and where Stewpot stands. Read on 27 December 2026 from the most wanted open issues of
other agents' repositories, a study of 203 developers, the Stack Overflow survey of 2026 and threads on Hacker News, and from the docs of
[Orca](https://orca.dev), a workbench for several agents. Numbers are
votes (👍) on that day. Votes show what users of one tool want, not what all developers do. Reddit could not be read, and posts
on X only as search results.

## What to build, in this order

| | What | Why | Stewpot today |
| --- | --- | --- | --- |
| 1 | A change can be reviewed before it is approved: a real diff, open, on every screen | [239 votes](https://github.com/anthropics/claude-code/issues/33932) and [247](https://github.com/openai/codex/issues/2998) | Built, in the terminal and in the web app |
| 2 | The project's own checks (tests, types, lint) run before an agent says it is done, and the answer shows what ran | In the survey 48 % trust AI when they can easily validate the answers | [Built](checks.md). The terminal, the web app and SDKs show what ran. Schedules and editors run none yet |
| 3 | Language servers: errors after an edit, definitions, uses | [519 votes](https://github.com/openai/codex/issues/8745), the most wanted in Codex | [Built](language-servers.md): new errors after a change, and a tool to ask. You name the server; Stewpot suggests one and installs none |
| 4 | A command that prepares a new copy, such as installing packages, before the agent starts | Without them the checks of a copy fail for the wrong reason. [Orca has it](https://orca.dev/docs/model/orca-yaml) | [Built](copies.md#setup-install-what-a-copy-lacks): `[setup.NAME]`, with suggestions from lock files. Schedules and editors run none yet |
| 5 | Review of all changes of a session: by file, comments on lines that go back to the agent as one message, then commit or open a pull request, and give failing checks of it back to an agent | The two issues above; [comments sent together](https://orca.dev/docs/review/annotate-ai-diff), as single ones make an agent swing back and forth; [commits by line, 168](https://github.com/zed-industries/zed/issues/45295) | [Built](review.md), in the web app and with `stewpot review`: all changes by file, comments on lines that go back as one message, a commit of the files you pick, a push, a pull request at GitHub, its checks, and failed ones back to the agent. Not built: pull requests at other servers; commits of single lines; commits on Windows, signed ones, and hooks |
| 6 | Established names: notifications, untrusted content, tasks, subagent, lead agent | Words that people know from other tools need no explaining | Built. Old settings are refused with the new name, and what earlier versions stored is still read |
| 7 | Subagents one can open, follow, ask and go on with; a lead agent answers their questions | [Orca's orchestration](https://orca.dev/docs/cli/orchestration) | [Built](../README.md#subagents). They are below their session in the terminal, in `stewpot sessions` and in the web app; you and the agent that started one can write to it and go on with it; that agent may answer its questions, and your answer counts first. Not for members of `core.team`: they answer once, and ask you alone |
| 8 | Several attempts at one task, by different models or agents, side by side with their changes and checks | [Orca's recipe](https://orca.dev/docs/recipes/parallel-agents), done by hand there | [Built](attempts.md), in the web and desktop app and with `stewpot attempts`: two to six at once, each in its own copy, with time, cost, checks, files and answer side by side, and any two compared. You choose; no model advises. Not in the terminal interface |
| 9 | Pictures and PDFs in a request, by paste or drop | [199 votes](https://github.com/openai/codex/issues/1797) for PDFs | [Built](attachments.md), in the terminal, the web and desktop app, on the command line and in the SDKs. Not built: a picture from the clipboard on Windows |
| 10 | What was used: by day, project, agent and model, with what fills the context | [698](https://github.com/anthropics/claude-code/issues/16157) and [477 votes](https://github.com/anthropics/claude-code/issues/38335) about limits that ran out for no visible reason | [Built](usage.md): in the web and desktop app, and with `stewpot usage`, `context` and `inbox` |
| 11 | Commands in the terminal for all that the program can do: change the model, go back, copies, use | [236 votes](https://github.com/openai/codex/issues/11626) for going back in the terminal | [Built](../README.md#the-terminal-interface): `/model` with a list, `/rewind`, `/copies`, `/review` with comments, `/usage`, `/fork`. No `/compact`: the engine sums up by itself only |
| 12 | Instructions in subfolders, and a choice of folders by the system's convention (XDG) | [131](https://github.com/openai/codex/issues/12115) and [467 votes](https://github.com/anthropics/claude-code/issues/1455) | [Built](settings.md#instructions-of-a-project), and [the folders](settings.md#where-the-folders-are) |
| 13 | A side question that does not become part of the work | Wished for on X | Built: `/btw` in the terminal and the web app, `stewpot btw`, and `session/ask` for clients |
| 14 | Speaking instead of typing | [248 votes](https://github.com/openai/codex/issues/3000) | [Built](dictation.md), in the terminal, the web and desktop app and the SDKs: a program or server that you name turns it into text. Stewpot installs none. Not tried with a real microphone |
| 15 | A queue of tasks: the next starts when there is room, and a board shows what works, what needs you and what is ready | Asked for by the maintainer. People who run many agents report that [more than a few at once is too much to follow](https://dev.to/battyterm/how-to-supervise-ai-coding-agents-without-losing-your-mind-53m4/comments) | [Designed](work-board.md), with a limit on what waits for review. Built after the [plugin system](extensions.md) and before the first release |

## What Stewpot has to keep

| What others are asked for | In Stewpot |
| --- | --- |
| Going back, files and conversation, also what a command changed ([518](https://github.com/openai/codex/issues/9203)) | [Built](rewind.md) |
| No personal data in requests ([821](https://github.com/anthropics/claude-code/issues/107757)) | Page requests say `Stewpot`, and nothing about the user |
| `AGENTS.md` ([553](https://github.com/anthropics/claude-code/issues/31005)) | Read in trusted folders, also those of subfolders when the agent comes there |
| Rules that understand commands joined with `&&` ([210](https://github.com/anthropics/claude-code/issues/28240)) | Each part is judged |
| "Allow once" as the first choice ([31](https://github.com/anomalyco/opencode/issues/72109)) | It is |
| A model that checks commands in auto mode ([74](https://github.com/anomalyco/opencode/issues/37564)) | Built |
| No service in the background unless wanted ([199](https://github.com/openai/codex/issues/48195)) | Off until you install it |

In [the study](https://arxiv.org/abs/2611.10058), 61 % of those who review generated code carefully still often approve some kind of
action without a close look. So fewer and clearer questions protect more than many: a sandbox that holds, rules for what is
harmless, and a diff where one is asked.
