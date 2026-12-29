<p align="center"><img src="assets/stewpot-mark.svg" width="96" alt="Stewpot mark"></p>

# Stewpot

**One pot for every agent.** Stewpot runs AI agents on your own computer or server, and you decide what they may do.

- **One policy.** Every call of a tool is checked by the same rules. What you deny stays denied in every mode.
- **A sandbox.** Commands of agents run in Seatbelt on macOS and in Bubblewrap on Linux.
- **A log for each session.** Resume it, review its changes, and go back to before a call.
- **Agents that work alone.** Named agents, a queue of tasks, schedules and webhooks.
- **Your choice of interface.** The terminal, a web app, a desktop app, and SDKs for TypeScript, Python and Rust.

**[Read the documentation](https://abhirathore2006.github.io/stewpot/)**

> **Pre-release.** There is no release to download, and no package is published. You build Stewpot from source. The protocol is version `0.1` and will change.
> Stewpot runs on macOS and Linux. There is no build for Windows.

## Start

You need git, a C compiler and [Rust](https://rustup.rs) 1.89 or newer. On Linux also install the package `bubblewrap`.

```sh
git clone https://github.com/abhirathore2006/stewpot && cd stewpot
cargo install --locked --path crates/stewpot-cli
stewpot login anthropic      # paste an API key; or: openai, chatgpt
stewpot doctor               # shows the sandbox and the model
cd ~/my-project
stewpot                      # opens a session in this folder
```

Stewpot begins in manual mode, and asks before each step that no rule allows. [Run your first session](docs/quick-start.md) explains each step.

## Documentation

| You want to | Read |
| --- | --- |
| Install, update or remove Stewpot | [Install](docs/install.md), [connect a model](docs/models.md) |
| Work with an agent | [Terminal](docs/terminal.md), [web app](docs/web.md), [desktop app](docs/desktop.md) |
| Check or undo its work | [Review](docs/review.md), [restore earlier files](docs/rewind.md), [separate copies](docs/copies.md) |
| Decide what it may do | [Modes and rules](docs/permissions.md), [auto mode](docs/auto-mode.md), [untrusted content](docs/untrusted-content.md) |
| Let agents work alone | [Named agents](docs/agents.md), [work board](docs/work-board.md), [schedules](docs/schedules.md) |
| Connect other programs | [MCP servers](docs/mcp.md), [external agents](docs/external-agents.md), [plugins](docs/plugins.md), [hooks](docs/hooks.md) |
| Use it from your program | [SDKs](docs/sdks.md), [SDK reference](docs/sdk-reference.md) |
| Run it on a server | [Deploy](docs/deploy.md), [back up](docs/backup.md), [rules for all users](docs/administrator.md) |

What the first version holds, and what has not been tried with real services, is in the [release notes](docs/release-notes.md).

## Security

The [threat model](docs/threat-model.md) says what Stewpot protects against, and the [known limits](docs/known-limits.md) say what it does not.
Report a vulnerability as [SECURITY.md](SECURITY.md) describes.

## Contribute

[Contribute to Stewpot](docs/contributing.md) has the checks to run and the layout of the source. [Decisions](docs/adr/README.md) are recorded with their reasons.

## Licence

[Apache License 2.0](LICENSE). Unless you say otherwise, what you contribute is under the same licence,
as its section 5 describes.
