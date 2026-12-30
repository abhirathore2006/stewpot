# MCP servers

MCP servers give agents more tools, such as a search in your tickets, over the [Model Context Protocol](https://modelcontextprotocol.io).

**Applies to:** the terminal, the web app, the desktop app, `stewpot run` and the SDKs. Runs of a [schedule](schedules.md) have no MCP servers. Without a [sandbox](sandbox.md), a server on this computer runs with all your rights.

> **Warning: exposure of secrets.** An MCP server is a program of somebody else. Give it only the hosts, files and keys that its work needs.

## Add a server

1. Name it in `~/.stewpot/config.toml`. A server is a program on this computer (`command`) or an address (`url`).

   ```toml
   [mcp_servers.notes]
   command = "notes-server"
   args = ["--readonly"]

   [mcp_servers.docs]
   url = "https://mcp.example.com/mcp"
   ```

   A project can name servers in its own `.stewpot/config.toml`. They count once you [trust the folder](quick-start.md#trust-the-project).

2. Look at what is there.

   ```sh
   stewpot mcp list
   ```

   ```text
   notes                runs notes-server --readonly
                        In the sandbox. It may contact no host, and change files in its own folder /home/ada/.stewpot/servers/notes-de712e355d5b.
   docs                 https://mcp.example.com/mcp
   ```

3. Start a new session and give an agent a task for it. The tools are called `mcp.SERVER.TOOL`. Each call asks you, as any other:

   ```text
   ? mcp.notes.find
     word: leek
     no allow rule matches this call
     allow? [y] once  [s] for this session  [n] no, and why if you like ›
   ```

4. To be asked less often, add a rule.

   ```toml
   [[allow]]
   id = "notes"
   match = "mcp"
   server = "notes"
   tool = "find"              # "*" for all of its tools
   after_untrusted = true     # see below
   ```

> **Note:** What a server answers is [untrusted content](untrusted-content.md). After its first answer, further calls to a server ask again, although a rule allows them, because a call could send data out. `after_untrusted = true` in the rule stops that.

A server that says that a tool changes nothing is believed only with `trust = "trusted"` in its part of your file or the administrator's. Such tools then run without a question.
[Settings](settings-reference.md) has the other keys: `enabled_tools`, `env`, `instance`.

Sessions with the same settings share one process of a server. If it keeps something between calls, one session can see what another left. With `instance = "per_session"`, each session has its own.

A tool whose definition has more than 256 KiB is left out, and so is what goes over 4 MiB for all tools of a server.

## Servers of other tools

Stewpot finds servers that you set up for Claude Code (`.mcp.json`), Codex (`.codex/config.toml`) and Cursor (`.cursor/mcp.json`), in the project and in your home folder. None starts before you approve it.

1. Trust the project, if you did not yet: `stewpot trust`.
2. List them.

   ```sh
   stewpot mcp list
   ```

   ```text
   Of Claude Code, Codex and Cursor. None starts before you approve it with `stewpot mcp approve <id>`:

   1574bd0f9e8e  tickets  (not approved)
       runs   ./tickets.py
       file   /home/ada/shop/tickets.py
       from   /home/ada/shop/.mcp.json (use with --import claude)
   not usable: hub: it takes a value from your environment; add the server to config.toml with that value
   ```

3. Approve one by its ID. `--all` approves all that are listed.

   ```sh
   stewpot mcp approve 1574bd0f9e8e
   ```

4. Start a session with them: `stewpot run --import claude "…"`, or `--import codex`, `--import cursor`.

An approval is for this entry and the content of the files that its command names. If one of them changes, the server is left out until you approve it again. Files that its program loads by itself are not looked at.
An approved server is never trusted, and has no network until you [give it some](#what-a-server-may-use). `stewpot mcp revoke ID` takes an approval back, and `stewpot changes` lists all of them.

## What a server may use

A server on this computer runs in the sandbox. It gets this much, and what you add in `[mcp_servers.NAME.sandbox]`:

| | Without a setting | Key |
| --- | --- | --- |
| Hosts | None | `network = ["api.example.com", "*.example.org"]` |
| Files to read | Those of the system, the folders in `PATH`, the folder it is installed in | `read = ["~/notes"]` |
| Files to change | Its own folder, which is also its home folder | `write = ["~/notes"]` |
| Variables | `PATH`, the language and the like | `env = { NAME = "…" }`, beside `command` |
| All that you can do | No | `off = true` |

1. When the sandbox refused something, the answer of the call says what, and which lines allow it:

   ```text
   [Stewpot: This server runs in Stewpot's sandbox, which refused: api.example.com. …
   To allow more, if you trust it with that, write in config.toml in Stewpot's folder, and start a new session:

   [mcp_servers.notes.sandbox]
   network = ["api.example.com"]
   ```

2. Add the lines, if you want that.
3. Start a new session. The call works.

For `npx` and `uvx`, which download the server at its start, also allow the host that they download from, such as `registry.npmjs.org`.

| | |
| --- | --- |
| Your own servers | Files and folders named in `command`, `args`, `cwd` and `PATH` can be read too |
| Servers of a project or plugin | What they name themselves opens nothing. A project's `sandbox` part is left out, and a plugin with one does not load |
| Folder of the project | `${workspace}` in `args`, `env`, `cwd`, `read` and `write` stands for it. Each session then has a process of its own |
| Keys in your home folder | Folders such as `~/.ssh` open only when you name them. What your `deny` rules close stays closed |
| Memory and processes | As for [one command](limits.md). Processor time counts for each request. When a server ends, all it started is ended |
| Time for a call | 60 seconds, not counting the time in which you answer a question |

To give more to a server of a project or plugin, write in your own `config.toml`:

```toml
[[sandbox.allow]]
from = "plugin:acme.kit"       # or the folder of the project, or "client"
server = "docs"
network = ["docs.example.com"]
```

> **Warning: loss of protection.** This goes by the name of the server, not by its content. After a `git pull` or an update, another command under that name has the same rights. Give single hosts and folders, and no `off = true`.

These do not work without more: servers that use Docker, open a browser or read the keychain of macOS need `off = true`. Programs that ignore the proxy variables reach no host, even an allowed one; they need `network = ["*"]`, which also opens this computer's own services.

## Sign in

1. In a terminal on the computer that runs Stewpot, start the sign-in.

   ```sh
   stewpot mcp login docs
   ```

2. Compare the address of the server and of the sign-in service that it shows. The server names the service, and Stewpot cannot know whether it is the right one.
3. Finish the sign-in in the browser. New sessions use it, and Stewpot renews it.

`stewpot mcp logout docs` signs out. When a call fails because a permission is missing, sign in again: it asks for the old and the new ones.

| Option of `stewpot mcp login` | Use |
| --- | --- |
| `--paste` | The browser is on another computer. At the end it shows an address that it cannot open; paste that in the terminal |
| `--client-id ID`, `--client-secret` | You registered Stewpot at the service yourself. The secret is asked for |
| `--client-document URL` | You host a [document about the client][cimd] for Stewpot |
| `--port N` | Your registration names a port |
| `--scope S` | Ask for one more permission |
| `--allow-internal` | The server or the service is inside your network |

The sign-in is a file in `auth/mcp/` in Stewpot's folder that only you can read. Agents cannot, and a [backup](backup.md) leaves it out. A token goes only to the address you signed in to. A server that has an `Authorization` header in the settings uses that; you cannot sign in to it.

[cimd]: https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization/client-registration

## Questions from servers

A server can ask you something during a call: to fill in a form, or to open a page. You see the question in the terminal and in the web app under **Requests**.

> **Warning: exposure of secrets.** Do not type a password, key or code into a form. Stewpot refuses forms that ask for one in English, and does not recognise other wordings.

- Only you can answer: no model, rule, mode or script.
- You see all of it before it is sent, and can decline. What you filled in is not in the log, but the server can repeat it in its answer.
- A page shows its whole address and opens only when you say so.
- Nobody there means no answer: the question is closed, and the server hears that.

Only servers of the protocol revision 2026-07-28 can ask.

## Long work

A server can turn a call into a [task][tasks]. The agent then goes on, and gets the result later. The task is listed with the other background tasks, where you can stop it.

- After a restart of Stewpot, a task at a server elsewhere is taken up again when you open the session. One at a server on this computer is lost, as the server ended too.
- Closing the session stops its tasks. A fork does not have them.
- A server that does not answer for one hour loses its tasks.

[tasks]: https://modelcontextprotocol.io/extensions/tasks/overview

## Skills of a server

Some servers bring [skills](https://modelcontextprotocol.io/extensions/skills/overview). To use them, set `skills = true` in the part of the server in your own `config.toml`.

- The agent sees them as `SERVER:NAME`, such as `docs:release`.
- You are asked before the first use of each, in every mode. Your answer is for exactly these files. If one changes, you are asked again.
- A skill is untrusted content, and allows nothing. Its scripts run like any other command.
- To leave one out, name it in `skills.disabled`.

## Pages for results

Some servers bring a page for a result, such as a chart ([MCP Apps](https://github.com/modelcontextprotocol/ext-apps)). The web and desktop apps show it at the call, with the name of the server. The terminal and the agent get the text.

- The page has no network, no storage and none of your sign-in. One that loads parts from elsewhere stays empty.
- It can call tools of its own server, under the same rules as the agent. The request then says that a page asks.
- After you pressed something in it, it can put a text into the empty message box. **Read the text before you send it.** The agent takes it as your words.

To turn pages off:

```toml
[flags]
"mcp.pages" = false
```

## When a server ends

Each session that uses a server is told when it ends and when it is back. The session goes on; calls to the server fail until then.

| What happens | When |
| --- | --- |
| A server on this computer without work is asked whether it answers | Every 60 seconds |
| It is ended and started again | After 30 seconds without an answer; after a call that nobody waits for any more, after 3 minutes |
| It is started again after a crash | 5 times, each time later. After that, when an agent uses it |
| It ends for lack of use | After 10 minutes |
| A server elsewhere is looked at | Only after a call that failed |

## If something goes wrong

| Message or sign | Cause | Do this |
| --- | --- | --- |
| `This server runs in Stewpot's sandbox, which refused: …` | The server wants a host or file that it was not given | See [What a server may use](#what-a-server-may-use) |
| `it takes a value from your environment; add the server to config.toml with that value` | An entry of another tool uses a variable such as `${GITHUB_TOKEN}` | Write the server into your `config.toml`, with the value in `env` |
| `signing in needs you at a terminal; run it there yourself` | `mcp login` was started by a script or an agent | Run it in a terminal |
| An approved server is `(not approved)` again | Its entry or a file that it names changed | Look at the change, then approve it again |
| Calls ask although a rule allows them | The session read untrusted content | Add `after_untrusted = true` to the rule, if you trust the server with it |

## Limits

- On Windows nothing confines a server, and nothing limits its memory.
- With `network = ["*"]`, a server also reaches services on this computer and socket files, such as the one of Docker.
- Which files were refused is guessed from what the server prints. Some refusals go unsaid.
- Sign-in was tested with a sign-in service of the tests, not with those of companies.
