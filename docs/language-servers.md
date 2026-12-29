# Language servers

A language server tells the agent about new errors right after it changes a file, as an editor does for you.

**Applies to:** the terminal, the web app and the desktop app. On Windows there is no sandbox, so other rules hold: see [without a sandbox](#what-holds-them).

After a step in which an agent changed files, the errors that are new go to the agent with the result, without it asking. The agent can also ask where a name is defined and used.

## Before you start

- Install the server program, such as rust-analyzer, typescript-language-server, pyright, gopls or clangd. Stewpot installs none.
- [Trust](settings.md#settings-of-a-project) the folder: `stewpot trust`.

> **Caution:** A language server runs build scripts, macros and plugins of the project as soon as it looks at it. It runs in the sandbox.

## Set one up

1. See what fits the folder. Nothing is started, installed or changed.

   ```sh
   stewpot lsp
   ```

   ```text
   What is in this folder suggests these. Nothing was started, installed or changed:

   [lsp_servers.clangd]
   command = "clangd"
   extensions = [".c", ".h", ".cc", ".cpp", ".cxx", ".hh", ".hpp", ".hxx"]
   ```

2. Put it into `~/.stewpot/config.toml` for all your projects, or into `.stewpot/config.toml` of one project.

3. Start it once, with a file that has an error.

   ```sh
   stewpot lsp test clangd a.c
   ```

   ```text
   It offers definition, references, hover, document_symbol, workspace_symbol, diagnostics, and counts columns in utf-16.
   In the file it finds:
       1:25: error[undeclared_var_use]: Use of undeclared identifier 'x'
   ```

   The first time can take minutes. The test ends after 3 minutes.

4. Let an agent change such a file. A new error shows after the step:

   ```text
   ✓ core.edit (6 lines)
     Language server clangd: 1 new error: a.c:1 Use of undeclared identifier 'y'
   ```

## Settings

A server is a table `[lsp_servers.NAME]`:

| Key | Meaning |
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

`[lsp_servers] idle_timeout = 900` ends a server after that many seconds without use. It starts again when it is needed.

A deny rule for the command of a server keeps it from starting. An administrator can lock one with `locked = ["lsp_servers.rust"]`, or all with `"lsp_servers"`. `lsp = false` below `[flags]` turns off all but the locked ones.

## What the agent gets

- **Errors, not warnings,** in files that the session changed. At most 10 at a time with 300 characters each, and how many more there are.
- **Only new ones,** compared with the file before the change. Where that is not possible, all are told, with the words that some may have been there before.
- **Late errors later.** A step waits 3 seconds for errors, or `diagnostics_timeout`. Errors that come later are told after a later step. Errors after the final answer are not sent. To be sure at the end, use [checks](checks.md).
- **What is missing.** If a server says that something does not work, you and the agent are told that once.
- **The tool `core.lsp`,** with `definition`, `references`, `hover`, `document_symbol`, `workspace_symbol` and `diagnostics`. It is there only when a server counts in the folder. It changes nothing, so it works in plan mode too.

With `--json`, or from an SDK, the event `lsp.diagnostics` has the server, and path, line, column, code and message of each error.

## What holds them

- **Trust.** None starts in a folder that you have not trusted. A project can add servers. It cannot replace yours, turn on one that you turned off, or open the sandbox for its own.
- **Files.** A server reads the project, the system and its own program, and the compilers and packages of Rust. It cannot change the project, and cannot read Stewpot's folder or what a deny rule closes. It writes into a folder of its own below `servers` in Stewpot's folder.
- **Network.** It is closed. Only your own configuration can open it, with hosts by name, as it can open folders:

  ```toml
  [lsp_servers.go]
  command = "gopls"
  extensions = [".go"]
  env = { GOMODCACHE = "/home/ada/go/pkg/mod", GOPROXY = "off" }
  sandbox = { read = ["~/go/pkg/mod"], network = [] }
  ```

- **After [untrusted content](untrusted-content.md)** came into the session, into another open session in the same folder or into a file of the project, no server there has network. One that has it is ended and starts again without. `after_untrusted = "off"` turns this rule off.
- **What it says** is data for the agent, [masked](masking.md) and limited. Once a server reached a host, or a file of the project holds untrusted content, what it says marks the session.
- **What it wants** is refused: to change files, to run a command, to open a page.
- **One that is broken** is ended. After three times it is not started again in that session, and you are told why.

> **Warning: loss of protection.** Without a sandbox, on Windows or with `sandbox = { off = true }`, nothing holds a server to the limits on files and network above. The first thing that it says marks the session, and from then on none runs there without a sandbox, unless `after_untrusted = "off"` is set.

Not seen by this rule: what a [setup command](copies.md#setup-install-what-a-copy-lacks), your hooks and your own programs load, and what an MCP server writes before a session calls it. Another Stewpot process, such as `stewpot run` beside the service, notices untrusted content only when it next starts or uses its server.

## Where they run

| Where | Servers |
| --- | --- |
| [Own copies](copies.md) | Each has its own server, whose folder goes when the session ends, and the subagents that work in the same copy |
| Subagents | Each has its own, with its own limits, also in the same folder. They are not shared, because sessions differ in what they may read and in the text that is in them. A large project is so read more than once |
| [External agents](external-agents.md) | None. They change files by themselves, and mostly have their own |
| [Going back](rewind.md) | The server is told what the files are like now, before it is asked anything |
| [Replays](replay.md) | None. The answers come from the record |
| Schedules, [`stewpot eval`](evaluation.md), sessions started over ACP, A2A or AG-UI, clients that name no configuration | Only what the administrator locked. These sessions get none of your settings but the limits |

## Limits

- It renames and repairs nothing. The agent changes files with its own tools.
- A server's own folder can take gigabytes. It goes after 14 days without use, or as `scratch_retention_days` says, and a day after the project is gone.
- Only clangd on a Mac has been tried for this page. The tests use a small server of their own.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `No language servers are set up for …` | None is configured | Follow [Set one up](#set-one-up) |
| `this folder is not trusted, and a language server runs code of the project` | You did not trust the folder | `stewpot trust`, without a path, in it |
| `… there is no language server … here` | The name after `lsp test` is not configured | See `stewpot lsp` for the names |
| `… not started again in this session` | The server ended three times | `stewpot lsp test NAME` shows why. Raise `[limits]` if it needs more memory |
