# Modes and permissions

Each time an agent wants to use a tool, Stewpot decides: the call runs, you are asked, or it is refused. The **mode** of the session and your **rules** decide this.

## Choose a mode

```sh
stewpot run --mode plan "Explain how the parser works"
```

| Mode | Calls that only read | Calls that change something |
| --- | --- | --- |
| `plan` | Run | Are refused |
| `manual` (the default) | Run if an allow rule matches. If not, Stewpot asks you | The same |
| `auto` | Run | Run if an allow rule matches and the call is not destructive. If not, a [second model](auto-mode.md) decides, or asks you |
| `dangerous` | Run | Run |

Deny rules hold in every mode. Hooks can refuse a call or have you asked in every mode. After an agent has read
[untrusted content](untrusted-content.md), risky calls are checked more strictly.

> **Warning: loss of data and exposure of secrets.** In dangerous mode nobody checks what an agent does inside the sandbox. It can delete all files of the
> project and read each file that no deny rule closes. Use it only with [a copy](copies.md) or in a computer that you can replace.

Set the mode of a session with `--mode`, with `shift+tab` or `/mode` in the terminal interface, or below the message box in the web app. `shift+tab` never
chooses dangerous mode. To change the default for new sessions, write it into `~/.stewpot/config.toml`:

```toml
mode = "plan"
```

## Allow what you always allow

1. Look at the calls that agents already made in this folder, and at what a rule would change. Nothing runs and no rule is stored.

   ```sh
   stewpot simulate --allow "command:cp"
   ```

   ```text
   15 calls from 11 sessions of this folder
   now             7 run       5 ask you       0 ask the reviewer       3 refused
   changed        12 run       0 ask you       0 ask the reviewer       3 refused
   ```

2. Write the rule into `~/.stewpot/config.toml`. Each rule needs an `id` of your choice.

   ```toml
   [[allow]]
   id = "read-files"
   match = "tool"
   tool = "core.read"

   [[allow]]
   id = "tests"
   match = "command"
   program = "cargo"
   args = ["test"]
   ```

3. Ask Stewpot how it decides a call. Nothing runs.

   ```sh
   stewpot explain core.shell '{"command":"cargo test"}'
   ```

   `decision  approved` and `source    allow_rule` show that the rule matches. `rule` has its `id`.

A rule counts for sessions that start after the change. For the open session, use `/rules allow command:cargo test` in the terminal interface.

> **Caution:** a command rule matches when each pattern in `args` matches **some** argument. The rule above also allows `cargo test --workspace` and other
> arguments beside `test`.

## Forbid something

```toml
[[deny]]
id = "env-files"
match = "path"
path = "workspace/*.env"

[[deny]]
id = "no-uploads"
match = "host"
host = "*.example.com"
```

A deny rule wins over every allow rule, every mode and every answer. Check it:

```sh
stewpot explain core.read '{"path":".env"}'
```

```text
decision  rejected
source    deny_rule
rule      env-files
effect    read_only
reason    blocked by deny rule env-files
```

## What a rule can match

| `match` | Other keys | Matches | Short form |
| --- | --- | --- | --- |
| `tool` | `tool` | The name of a tool, such as `core.shell` | `tool:core.shell` |
| `command` | `program`, `args` | A command that a shell call runs, by its program and arguments | `command:cargo test` |
| `path` | `path` | A file or folder that is read or written | `path:~/notes/*` |
| `read` | `path` | A file or folder that is read | `read:workspace/*.env` |
| `write` | `path` | A file or folder that is written | `write:workspace/docs/*` |
| `host` | `host` | A host that is contacted | `host:example.com` |
| `mcp` | `server`, `tool` | A tool of an MCP server. `tool` may be left out | None |

- The short form is for `/rules`, `stewpot run`, `stewpot simulate` and `stewpot schedules change`.
- To edit a file, an agent reads and writes it. `path` allows both, `write` alone does not.
- `*` stands for any characters, also `/`. `?` stands for one character.
- A path starts with `/`, `~/`, `scratch/`, `shared:`, `*` or `workspace/`, which is the folder of the session. Stewpot refuses a rule with
  another path, such as `docs/*`, because it could never match: `… does not say which folder it is in`. In a settings file it is a mistake.
- `*.example.com` matches `example.com` and all hosts below it.
- An allow rule for a command with several parts, such as `a && b`, has to allow each part.
- `after_untrusted = true` lets an allow rule also count for risky calls [after untrusted content](untrusted-content.md#allow-rules-that-count-anyway).

## What is always closed

Stewpot denies these folders to agents and their commands in every mode: `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.kube`, `~/.docker`, `~/.config/gcloud`, and the folders of Stewpot
itself. An allow rule does not open them. Other files with secrets, such as `.env`, need a rule of yours.

A command can write only in the folder of the session and in its scratchpad. Stewpot refuses other places without asking. Commands have no network. `[sandbox]` opens more:

```toml
[sandbox]
network = ["registry.npmjs.org"]
write = ["~/shared-output"]
```

| Key | Effect | Default |
| --- | --- | --- |
| `network` | Hosts that commands may reach. `"*"` stands for every host | None |
| `write` | Folders outside the project that commands and [checks](checks.md) may change, such as the cache of a build tool. Folders only: a pattern is left out, and `stewpot config show` says so | None |

A project cannot widen the sandbox. `write` does not count for tools made of a command (`[tools.NAME]`): these name their folders themselves.

A command that writes in a folder of `write`, such as `cp a ~/shared-output/`, is then checked like one that writes in the project: in manual mode it asks. For any other place outside
the project, Stewpot refuses the call with `write outside declared scope`.

## Where rules come from

| Place | Who writes it | What it can do |
| --- | --- | --- |
| `/etc/stewpot/config.toml` | The administrator | Deny, allow, and [lock settings](administrator.md) for all users |
| `~/.stewpot/config.toml` | You | Deny and allow |
| `.stewpot/config.toml` in a project | The project | Counts only after you [trust the folder](quick-start.md#trust-the-project). Its deny rules are added to yours, and its allow rules count too |
| `/rules`, or the client | You, for one session | Deny and allow |

## What a deny rule closes

A deny rule holds for the file tools and, in the sandbox, for all that a command, hook or local MCP server does, whether or not the command names the file or
host.

- **Files on macOS:** the sandbox knows the pattern. It also closes files that appear while a command runs, whatever the letter case, and links to them. What
  lies in a folder that matches is closed too.
- **Files on Linux:** the sandbox can hide only files that are there when the command starts. **A matching file that appears while a command runs can be read
  and written until that command ends,** by it and by others that were running already. The next command does not see it. The same goes for a rule without `*` whose
  file does not exist yet.
- **Searching for matches on Linux:** Stewpot looks for matches before each command. When it has looked at two million files, or for ten seconds, or finds
  more than 2000 matches, or cannot read a folder, the command does not run, and the error names the rule. So write `workspace/*.env` and not `*.env`. A
  pattern that starts with `*` is not looked for in system folders such as `/etc` and `/usr`.
- **Hosts:** commands reach the network only through the proxy of Stewpot, also with `network = ["*"]`. That is HTTP, HTTPS and what else can use an HTTP proxy.
  Other programs, such as `ssh` and `ping`, have no network. The proxy checks each request, also after a redirect, by the name asked for and the addresses it leads to. With
  `network = ["*"]` and a denied name, plain IP addresses are refused, except those of this computer. Another name for the same server, which the rule does not name, stays
  open.

## The order of decisions

1. A deny rule refuses the call.
2. A path that is not resolved, or that the tool may not use, refuses the call.
3. A hook refuses the call.
4. The mode decides, with the allow rules, as in the table at the top.
5. If the call was not refused and a hook wants you asked, you are asked.

Before a call runs after your answer or that of the reviewer, Stewpot checks the deny rules again.
