# Release notes

## 0.1.0 (not released yet)

The first version. It is a pre-release: the protocol is `0.1` and will change, so use a program and an SDK of the same version.

### What is in it

- **Agents that work under rules.** Every call goes through one policy: plan, manual, auto and dangerous mode, rules of yours, of the
  project and of an administrator, and in auto mode a second model that looks at each risky call. Commands run in the sandbox of the
  system, on macOS and Linux. [Safety model](../README.md#safety-model)
- **Any model.** Anthropic, OpenAI, a ChatGPT plan, whatever speaks OpenAI's protocol, and other agents such as Claude Code, Codex,
  Gemini CLI, Goose and OpenCode as [external agents](external-agents.md), each with fallbacks and budgets.
- **Work with many agents.** Named agents, lead agents that decide for you within limits, subagents in [own copies](copies.md),
  [several attempts](attempts.md) at one task, and a [work board](work-board.md) whose queue starts tasks by itself when there is room.
- **Nothing is lost.** Every session is a log that can be resumed, forked, [taken back](rewind.md) and [run again](replay.md), also after
  a crash. Schedules, timers and [webhooks](webhooks.md) go on after a restart.
- **Review.** See, comment on, commit and push [what a session changed](review.md). The project's own [checks](checks.md) run before an
  agent says that it is done, and [language servers](language-servers.md) tell it about errors.
- **One design in the terminal, the [web app](web.md) and the [desktop app](desktop.md),** with [themes](themes.md), light, dark and for
  colour blindness, and dictation.
- **Your own server.** Reach it from another computer or a phone, with [storage](storage.md) in files, Postgres or S3.
- **[Extensions](extensions.md).** Plugins bring skills, tools, hooks, MCP servers, models, external agents, panels, themes, commands,
  checks, memory and more. Hooks and MCP servers you have for Claude Code, Codex or Cursor can be used once you approve them.
- **SDKs** for [TypeScript, Python and Rust](sdks.md) that do what the apps do, except for what only a person at the computer may do.
- **For organisations.** [Settings](settings.md) an administrator locks, [network limits](network.md), [masking](masking.md),
  [guardrails](guardrails.md), and [telemetry](telemetry.md) that is off until you send it somewhere.

### What is not in it

- A sandbox on Windows. Stewpot is not tested enough there to be recommended.
- Containers and small virtual machines as a sandbox, and WebAssembly plugins.
- Calling agents on other computers over A2A. They can call Stewpot.
- MCP extensions, tasks and skills from servers.
- Passkeys.
- Several people in one Stewpot, and several servers at once. These are not planned.
- A signed desktop app. It is built from source.

[What is built, and its tests](capabilities.md) has every requirement, with what is only partly built.

### What was not tried for real

Automatic tests cover these against stand-ins, but nobody has used them with the real thing yet: a ChatGPT plan, Codex and Gemini CLI as
external agents, a published A2A agent, a telemetry collector or proxy of a company, S3 and managed Postgres of a provider, a speech
service, notifications on a phone, Safari and Firefox, a screen reader, pushing and pull requests on GitHub, and an Intel Mac.

### If you used a version built from source

Plugins that have programs and were installed before 28 December 2026 do not start. Install them again.
