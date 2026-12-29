# Language servers

An editor underlines a mistake as you make it, because a language server reads the project along with you. Stewpot can use the same
servers. After a step in which an agent changed files, the errors that are new go to the agent with the result, without it asking:

```
$ stewpot run "rename the option and fix its callers"
  …
  Language server rust: 2 new errors: src/main.rs:41 no field `colour` on type `Options`, and more
  …
```

That line comes from Stewpot, not from the model. It is also shown in the terminal interface and the web app. The agent can ask the
server too: where a name is defined and used, what it is, what a file defines, and what is wrong in it.

## Start

```bash
stewpot lsp                        # those that count in this folder, and why one does not
stewpot lsp test rust              # start it now, and see whether it answers
stewpot lsp test rust src/main.rs  # and what it finds in a file
```

Stewpot installs no server, and starts none that nobody configured. `stewpot lsp` looks at `Cargo.toml`, `tsconfig.json`,
`package.json`, `pyproject.toml`, `go.mod`, `compile_commands.json` and the like, and prints a piece of configuration that fits, for
rust-analyzer, typescript-language-server, pyright, gopls or clangd. It says when the program is not on your `PATH`. Put what you
want to keep into your `~/.stewpot/config.toml`, for all your projects, or into `.stewpot/config.toml` of one project:

```toml
[lsp_servers.rust]
command = "rust-analyzer"
extensions = [".rs"]

[lsp_servers.typescript]
command = "typescript-language-server"
args = ["--stdio"]
extensions = [".ts", ".tsx", ".js", ".jsx"]
```

| Key | |
| --- | --- |
| `command`, `args` | The program, by name or whole path, and its arguments. It has to speak the Language Server Protocol on its input and output |
| `extensions` | The files it is for |
| `language` | The language it is told for them. Without it, Stewpot goes by the extension |
| `initialization_options` | What the server is told when it starts. Its own manual says what there is |
| `settings` | Settings that the server can ask for |
| `env` | Variables of its environment. It gets none of yours but a few, such as `PATH` and `LANG` |
| `sandbox` | What it may use besides the project, see [below](#what-holds-them) |
| `diagnostics_timeout` | How many seconds a step may wait for errors: 3 when you say nothing, at most 60. With 0 nobody looks after a change, and the agent can still ask |
| `enabled` | `false` turns it off |

`[lsp_servers] idle_timeout = 900` says after how many seconds without use a server ends. It starts again when it is needed.

A server starts when an agent first reads or changes a file it is for. One that has to read a large project first is not ready then.
Steps do not wait for that longer than the timeout, and after one that waited in vain only half a second until the server is
faster. That nothing is known yet is said once, to you and the agent. Errors that come later are told after a later step.
rust-analyzer says itself when it is ready, and nothing it says before that counts. The first time it builds a lot, which can take
minutes.

## What the agent gets

- **Errors, not warnings,** in files that the session changed, whoever changed them: a tool, a command or a subagent. At most 10 at a
  time with 300 characters each, and how many more there are.
- **Only new ones.** Stewpot shows the server a file as it was before the change, and compares. An error that moved with its line is
  not new. Where that was not possible, as for a file that a command changed and nobody had opened, all are told, with the words
  that some may have been there before. The same is said when a server does not name the version of the file that it means, as its
  errors can then be about the text before the change.
- **What is missing.** A server that says that something does not work, as rust-analyzer does when `cargo check` fails, finds less than
  there is. You and the agent are told that once, with its words. It happens after a new dependency, until a build has brought
  `Cargo.lock` up to date: the server cannot write that file.
- **Each once.** rust-analyzer and the compiler behind it often report the same mistake in other words. Two errors on one line with the
  same code count as one when one comes from each. Two from the same source both stay.
- **One tool,** `core.lsp`, with the operations `definition`, `references`, `hover`, `document_symbol`, `workspace_symbol` and
  `diagnostics`. One and not six, because the description of each tool is sent with every request. It is there only when a server counts
  in the folder. It changes nothing, so it works in plan mode too.

Errors that the server reports after the final answer are not sent: they would start work that nobody asked for. To be sure that
everything is right in the end, use [checks](checks.md).

With `--json`, or from an SDK, the event `lsp.diagnostics` has the server, and the path, line, column, code and message of each error.

## What holds them

A language server is not a reader that does nothing: it runs build scripts, macros and plugins of the project as soon as it looks at it.

- **Trust.** None starts in a folder that you have not [trusted](settings.md#settings-of-a-project), also not one from your own configuration. A
  project can add servers. It cannot replace yours, turn on one that you turned off, or open the sandbox for its own.
- **The sandbox.** A server reads the project, the system and its own program, and the compilers and packages of Rust. It cannot change
  the project. It writes into a folder of its own for each project, below `servers` in Stewpot's folder; for Rust what it builds is there
  too, with the `Cargo.lock` of a project that has none, as cargo would check nothing without. It can take gigabytes. The folder goes when nobody used it for as long as
  [`scratch_retention_days`](settings.md) says, 14 days without a setting, or a day after the project is gone. It cannot read Stewpot's keys and records, or what a deny rule
  closes. What a project's own configuration names in `args` or `env` opens nothing; if its server needs more, name it in
  yours. A deny rule for its command keeps it from starting. The limits on memory and processes hold; one that needs more is ended, and
  `[limits]` has the setting.
- **The network** is closed. Only you can open it, with hosts by name, or more folders, in your own configuration:

  ```toml
  [lsp_servers.go]
  command = "gopls"
  extensions = [".go"]
  env = { GOMODCACHE = "/home/you/go/pkg/mod", GOPROXY = "off" }
  sandbox = { read = ["~/go/pkg/mod"], network = [] }
  ```

  `write` and `off = true` are there too, as for [MCP servers](mcp.md).
- **After untrusted content** came into the session, into another open session in the same folder, or into a file of the project, no
  server there has network: one that runs with it is ended at once and starts again without. A command counts as soon as it reaches a host, not when it
  ends, and with open network (`"*"`) before it starts. A call of an MCP server counts before it is made. So where commands may use the
  network, expect servers to lose theirs with the first `git pull` or download. `stewpot lsp test` follows the same rule, and says so.
  `after_untrusted = "off"` in your configuration turns the rule off.
- **Without a sandbox**, on Windows or with `off = true`, nobody sees where a server gets its words from. So the first thing that it
  says marks the session, and from then on none runs there without a sandbox. To keep using one, you have to set `after_untrusted = "off"`.
- **What this does not see:** what the [setup of a copy](copies.md), your hooks and programs that you run yourself fetch, and what an MCP
  server writes before a session calls it. Another Stewpot process, such as `stewpot run` beside the service, notices untrusted content
  only when it next starts or uses its server.
- **What it says can be untrusted content.** Once a server reached a host, or any file of the project holds [such
  text](untrusted-content.md), its errors, descriptions and messages mark the session, because an error in one file can quote another and does not
  say so. Only places, for `definition` and `references`, count by the files that they name: Stewpot reads those lines itself.
- **What it says** is data for the agent, [masked](masking.md) and limited in size, number and nesting. Addresses of files are read strictly. A place
  in a file that a deny rule closes is not shown. Of a place outside the project only the path is shown, not what is there.
- **What it wants** is refused: to change files, to run a command, to open a page. It gets its own settings, and no others.
- **One that is broken** does not hurt the session. If it hangs, floods, talks nonsense or crashes, it is ended. After three times it is not
  started again in that session, and you are told why. The agent gets that as data, as the reason can be in the server's words.

It ends with the session, with Stewpot, and with everything that it started.

An administrator can lock one with `locked = ["lsp_servers.rust"]`, or all with `"lsp_servers"`; then only the
administrator's count. `lsp = false` under `[flags]` turns the others off.

## Where they run

| | |
| --- | --- |
| [Own copies](copies.md) | Each has its own server, whose folder goes when the session ends, and the subagents that work in the same copy |
| Subagents | Each has its own, with its own limits, also in the same folder. They are not shared, because sessions differ in what they may read and in the text that is in them. A large project is so read more than once |
| [External agents](external-agents.md) | None. They change files by themselves, and mostly have their own |
| [Going back](rewind.md) | The server is told what the files are like now, before it is asked anything |
| [Replays](replay.md) | None. The answers come from the record |
| Schedules, [`stewpot eval`](evaluation.md), sessions started over ACP, A2A or AG-UI, clients that name no configuration | Only what the administrator locked. These sessions get none of your settings but the limits |

## What it does not do

- It does not rename or repair anything. The agent changes files with its own tools.
- Without a sandbox, as on Windows, nothing holds a server to what is said above but the rules about trust and untrusted content.
- On errors that a server reports by itself and slowly, as rust-analyzer does with those of the compiler, a step waits no longer
  than the timeout. In a large project most of them come after a later step.
