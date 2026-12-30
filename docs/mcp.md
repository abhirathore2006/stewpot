# MCP servers

A session can use tools from [Model Context Protocol](https://modelcontextprotocol.io) servers. Name them in
`~/.stewpot/config.toml`, or in `.stewpot/config.toml` of a folder you trust:

```toml
[mcp_servers.files]           # a program on this computer
command = "my-files-server"
args = ["--readonly"]

[mcp_servers.docs]            # a server on the web
url = "https://mcp.example.com/mcp"
```

Their tools are called `mcp.<server>.<tool>`, and every call goes through the same rules and approvals as any other.
Only `trust = "trusted"` makes Stewpot believe a server that says a tool changes nothing. It counts in your own file and the
administrator's. A project or a plugin cannot say it.

## Servers you have in Claude Code, Codex or Cursor

```sh
stewpot trust                      # once per project
stewpot mcp list                   # yours, and below them what the others have here
stewpot mcp approve 651a4c54e7a8   # or --all
stewpot run --import claude "…"    # or --import codex, --import cursor
```

Stewpot reads `.mcp.json`, and `.codex/config.toml` and `.cursor/mcp.json` in the project and in your home folder. No server in them
starts before you approve it. An approval is for the server as you saw it, with the content of the files in the project or your
home folder that its command names: change either, and new sessions leave it out until you approve it again. The files are also compared each time the server starts. Files
that a script loads itself, or that lie in a folder it is given, are not checked. `stewpot mcp revoke` takes an approval back, and `stewpot changes` lists them.

An approved server runs like one in Stewpot's own file at the same place: in the sandbox, without a network until you
[allow it one](#what-a-server-on-this-computer-may-use), and never trusted. One that takes a value from your environment, such as
`${GITHUB_TOKEN}`, or has a setting that Stewpot does not know, is listed with the reason and cannot be approved; name it in your own
`config.toml`.

## What a server on this computer may use

A server you name with `command` is a program, and often `npx` or `uvx` downloads it at the start. On macOS and Linux it runs in
a sandbox, so it gets only what it needs and what you give it:

| | Without a setting | Setting |
| --- | --- | --- |
| Network | None | `network = ["api.github.com", "*.example.com"]`, or `["*"]` for everything |
| Files to read | The system's, the folders in `PATH`, the folder the program is installed in, and its own folder | `read = ["~/notes"]` |
| Files to change | Its own folder, `servers/<name>-…` in Stewpot's data folder, which is also its `HOME` and has its temporary files | `write = ["~/notes"]` |
| Environment | `PATH`, the locale and the like | `env = { … }` |
| Everything you can do | No | `off = true` |

```toml
[mcp_servers.github]
command = "npx"
args = ["-y", "@example/github-server"]
env = { GITHUB_TOKEN = "…" }
[mcp_servers.github.sandbox]
network = ["registry.npmjs.org", "api.github.com"]     # the first one to download it
```

A tool whose definition has more than 256 KiB is left out, and so is what goes over 4 MiB for all tools of a server.

`stewpot mcp list` shows what each may use. When the sandbox refuses something, the error says what was refused, as far as that
can be known, and which lines to write to allow it. They work from the next session on.

- For a server in your own configuration, the program, the files and the folders you name in `command`, `args`, `cwd` and `PATH` are
  readable too. For a script, that includes the project it is part of. Links that lie in the session's folder, or in one that the
  server can write, are not followed out of it.
- `${workspace}` in `args`, `env`, `cwd`, `read` and `write` stands for the session's folder. Each session then has a server of its
  own.
- A server works in its own folder, one of a project in the project's, unless `cwd` says otherwise.
- A host that your `deny` rules name stays closed, also with `network = ["*"]`. That then means HTTP and HTTPS through the proxy.
- Folders with keys, such as `~/.ssh` and `~/.aws`, open only when you name them or something in them. What your own `deny` rules
  close, and Stewpot's own folder, stay closed.
- A server may use as much memory and as many processes as [one command](../README.md#what-one-command-may-use). It can run for days,
  so its processor time counts for each request: from the start of the oldest one that it works on, or else of the last one, it may use
  what one command may. Its start counts too. Each call also has its own time limit. When it ends, for whatever reason, everything it
  started is ended as well.

**Servers from elsewhere.** A project or a plugin cannot give its server more: a project's setting is left out, and the session says
so; a plugin with one is not loaded. (A plugin with a `stewpot-plugin.toml` gets the hosts it declares, which you approved when
installing it.) Only you can, in your own `config.toml`, or an administrator in `/etc/stewpot/config.toml`:

```toml
[[sandbox.allow]]
from = "plugin:acme.kit"       # or the folder of the project, or "client"
server = "docs"
network = ["docs.example.com"]
```

A client needs the `administer` scope to bring a server at all, and can then also say what it may use, in `sandbox`. An editor
connected over ACP cannot.

What such a server names itself opens nothing: not its `PATH`, not a `command` with a path, not its `args`, nor links and `#!` lines
in its files. A program called by its bare name, such as `npx`, is looked up in Stewpot's own `PATH`, and the folders it is installed
in are readable. If a server needs something else to start, the error names it. That holds for a client too: it has to list
in `sandbox.read` what lies elsewhere.

**A grant goes by where the server is from and by its name, not by its content.** After a `git pull` or an update of the plugin, a server
of the same name with another command has the same grant, also `off = true`. So give single hosts and folders, avoid `off = true` and
`["*"]` for a server you do not control, or copy its entry into your own `config.toml`.

**What does not work, or not fully**

- **Before this version, servers ran outside the sandbox.** One that needs the network, your files or a sign-in kept in your home
  folder now needs a setting. A server that kept files in your home folder starts with an empty one.
- Programs that ignore the proxy settings in their environment reach no host, even one you allowed. Node does so before
  version 22.21 for its own `fetch`. They need `network = ["*"]`.
- Servers that use Docker, open a browser, control other programs or read the macOS keychain need `off = true`.
- With `network = ["*"]` a server also reaches services on this computer, and socket files such as Docker's.
- On Windows, and on Linux without Bubblewrap, there is no sandbox: servers run as you, as before. On Windows nothing limits their
  memory either.

## Signing in

```sh
stewpot mcp list              # the servers of this folder, and whether you are signed in
stewpot mcp login docs        # opens your browser
stewpot mcp logout docs
```

Sign-in follows the [authorization part of the 2026-07-28 revision][spec]. Only you can start it, in a terminal on the
computer that runs Stewpot; commands that agents run have no terminal. Before the browser opens, you see the server's
address, the sign-in service and the permissions it asks for. New sessions then use the sign-in, and Stewpot renews it.

When a server wants a permission you have not given, the call fails and says so. Run `stewpot mcp login docs` again:
it asks for the old and the new permissions together.

| Option | Use |
| --- | --- |
| `--paste` | Your browser is on another computer, for example when Stewpot runs on a server you reach over SSH. At the end the browser shows an address it cannot open; paste it in the terminal. |
| `--client-id ID`, `--client-secret` | You registered Stewpot at the sign-in service yourself. The secret is asked for. The ID is only used with that service. |
| `--client-document URL` | You host a [client metadata document][cimd] for Stewpot. Used when the service reads those. |
| `--port N` | Your registration names a port. |
| `--scope S` | Ask for one more permission. |
| `--allow-internal` | The server or its sign-in service is inside your network. |

Without `--client-id` or `--client-document`, Stewpot registers itself where the service allows it, and otherwise asks
you for an ID. Stewpot publishes no metadata document of its own yet.

The sign-in is a file for each server in `auth/mcp/` in Stewpot's data folder. Only you can read it, agents cannot, and
`stewpot backup` leaves it out unless you add `--with-secrets`. A token goes to the one address you signed in to, never
over unencrypted `http` except on this computer, and is taken out of what the server sends back. If the configuration
gives a server an `Authorization` header, that is used and signing in is refused.

## Questions from servers

A server can ask you something in the middle of a call: to fill in a short form, to say yes or no, or to open a web page.
The question names the server and shows up where you follow the session: in the terminal interface, in the plain one, and
in the web app under Requests. With [notifications](notifications.md) on, you hear of it when it has waited 6 seconds.

- **Only you answer.** No model, no lead agent, no mode and no rule does, nor `--approve-all`, nor a script on standard input.
- You see everything before it is sent, and can change it, decline, or close the question. An answer counts once.
- What you fill in goes to the server. The session's log only says whether you answered. A server can repeat your answer in
  its result, which the model then reads.
- A page shows its whole address first, and opens only when you say so, on the device you are using.
- **Never type a password, key or code in a form.** Stewpot refuses forms that ask for one, but it can only go by their words.
  Servers have to use a web page for that.
- If nobody answers, or nobody is at the terminal, the question is closed and the server is told so. The time you take does
  not count against the call. A restart of Stewpot closes open questions too.

Only servers that speak the 2026-07-28 revision can ask. Sessions and agents started in the web app use the servers
in your `config.toml`, like `stewpot run`, but cannot bring others. Runs of a schedule have none.

[spec]: https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization
[cimd]: https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization/client-registration

## Work that takes long

A server can turn a call into a [task][tasks]: it answers at once, and goes on with the work. The agent goes on too, and gets the result when it is there.

- It is listed with the other [background tasks](../README.md), with what the server says it is doing, and you can stop it there. Stewpot then asks the
  server to stop. What was done by then stays done.
- **It outlives Stewpot.** The log has the server's ID of the task, so Stewpot looks after it again when the session is opened again. A server
  on your computer ends with Stewpot, and its tasks with it. Those count as lost.
- If the server needs to know something, it asks you, [as above](#questions-from-servers). The task waits for that.
- A task belongs to the session that started it. One that goes on from an earlier moment of that session (a fork) does not have it.
- Closing the session stops its tasks, and so does the end of its time (`max_age_secs`). If the server cannot be told, the task says so.
- A server that does not answer for an hour loses its tasks. If it is not connected when the session is opened again, they count as
  lost until it is.
- A subagent does not report back before the tasks it started are done.
- The call of a [page](#pages-for-results) waits for the result, for as long as any call may take.

With some servers, whoever has the ID of a task can read its result. The ID is in the event `task.updated`, as `at_server.handle`.

[tasks]: https://modelcontextprotocol.io/extensions/tasks/overview

## Skills of a server

Some servers bring [skills][skills]: instructions for a kind of task, with files that belong to them. Stewpot uses them only if you
say so for that server, in your own `config.toml`:

```toml
[mcp_servers.docs]
url = "https://mcp.example.com/mcp"
skills = true
```

- The agent then sees their names and descriptions. A skill is called `SERVER:NAME`, such as `docs:release`, so it cannot pass for one of yours.
- **You are asked before one is first used**, in every mode. No model, rule or lead agent can answer. What you allow is that skill
  with exactly those files. If one of them changes, you are asked again and told so.
- Stewpot compares every file with what the server announced, and refuses one that differs. A server that does not say what files a skill
  has cannot offer it.
- Only the instructions are loaded at first. Other files come into the session's scratchpad when the agent wants them. Its scripts run like any
  other command, with the same rules.
- What a skill says counts as [untrusted content](untrusted-content.md), and it grants nothing.
- A project or a plugin cannot turn this on. To leave one out, name it in `skills.disabled`.

[skills]: https://modelcontextprotocol.io/extensions/skills/overview

## Pages for results

Some servers bring a page for the result of a tool, such as a chart or a form ([MCP Apps][apps]). The web and desktop apps show it at the call,
with the server's name. The agent and the terminal get the text of the result, as before.

- The page is in a frame with an origin of its own. It has **no network**, no storage and none of your sign-in. Hosts and permissions that a server
  asks for its page are not given, so a page that loads its scripts from elsewhere stays empty. Most have everything in one file. A browser that is too old to
  hold a page off the network (Safari before 26, or an older Firefox) shows no pages.
- It can call tools of its own server, and no others. These calls go through the same rules, hooks and guardrails as those of the agent. If you are
  asked, the request says that a page asks. As the result was read from a server, a rule needs `after_untrusted = true` to allow
  such calls [without asking](untrusted-content.md). They are in the log, and the agent does not hear of them. While the agent works, they have to wait.
- Tools that a server has for its pages alone are never offered to the agent.
- It can put a text into the empty message box, right after you pressed something in it. **Read it before you send it**: the agent takes what you send as
  your own words.
- It can ask to open an address with `https://`. You see the address first.

To turn this off, write what follows in `config.toml`. Servers are then still told that pages can be shown, but none is.

```toml
[flags]
"mcp.pages" = false
```

Programs find `page: true` in the event `tool.finished`, and use `mcp/page` and `mcp/page_call`. Show such a page only in a frame as strict as this one.

[apps]: https://github.com/modelcontextprotocol/ext-apps

## When a server ends

Every session that uses the server gets an event at once: its name, a short reason, and whether it is started again. The session
goes on. The agent is told at its next step that the server ended, in Stewpot's own words, without what the server printed. Until
the server runs again, calls to its tools fail. Another event says when it is back.

- **On this computer**, Stewpot notices when the program ends. It also asks a server that has nothing to do once a minute
  whether it still answers, and after a call that took too long. One that says nothing for 30 seconds is ended and started again.
  After a call that nobody waits for any more it has 3 minutes, as it can still be at work on that. While it works on a call that
  somebody waits for it is not asked, and one that never answers this question is let alone.
- **Elsewhere**, Stewpot asks only after a call that failed or took too long. A server that goes away between two calls is
  noticed by the next one.
- Stewpot tries to start it five times, waiting longer each time. After that it stays off until an agent uses it.
- If a server ends again and again, the session hears of the first times only. It counts as back once it has run for a minute, then
  two, then four, up to an hour.

The event is `config.loaded` with `server`.
