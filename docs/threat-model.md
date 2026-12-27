# Stewpot threat model

Status: living document (CSEC-1). Update it with every protocol change and every new
transport, tool kind or trust source. Last reviewed for protocol `0.1`.

## What we protect

| Asset | Why it matters |
|---|---|
| The user's files outside the workspace | An agent with shell access can read or destroy anything the user can. |
| Credentials: SSH keys, cloud tokens, `.env` files, the Stewpot token key | Exfiltration is irreversible. |
| The machine's network position | An agent can reach internal services the user can reach. |
| Session logs (`~/.stewpot/sessions`) | They hold prompts, file contents and tool output. Tampering hides what an agent did. |
| Authority to approve and to loosen modes | Whoever holds it controls what runs unattended. |

## Actors and trust levels

| Actor | Trust | Notes |
|---|---|---|
| The user at the terminal | Full | Owns the session and answers approvals. |
| A client process that spawned the core over stdio | Full for that process only | CSEC-2: stdio trust does not extend to anyone else. |
| A browser signed in to the web app | Reads, turns, approvals, modes, configuration and schedules; never administration | Signed in with a one-time link from the terminal. Listed and revocable one by one. |
| Another computer signed in with `stewpot connect` | The same as a browser signed in to the web app | Uses the same one-time link, and is listed and revoked in the same place. |
| A remote client holding a token | Its token's scopes, owner and sessions only | Tokens are signed, expiring and revocable. |
| The model | **Untrusted** | It proposes tool calls; it never authorises them. |
| Tool output, files, web pages | **Untrusted data** | May contain prompt injection. |
| MCP servers | **Untrusted** by default | `trust = "untrusted"` unless the user marks them trusted. |
| Client-side tool results, hook output | **Untrusted data** (CSEC-13) | Labelled before the model sees them. |
| Project config (`.stewpot/`, `AGENTS.md`) | Only in folders the user trusted | A cloned repo must not configure the agent that reads it. |
| Imported config from other harnesses | Instructions and deny rules; hooks once approved | Their allow rules and MCP servers are reported, never applied. Each hook waits for the user's approval. |
| Other sessions (messages) | **Untrusted data** | Deduplicated, hop-limited, labelled. |

## Trust boundaries

```
 remote client ──token──▶ [ WebSocket / TLS ]──┐
 SDK / CLI ────stdio────▶ [ stdio framing ]────┤
                                                ▼
                                   ┌──────── Engine ────────┐
                                   │ scope check per method │
                                   │ session visibility     │
                                   │                        │
   model ◀──context── agent loop ──┤ policy pipeline:       │
   (untrusted) ──tool calls──▶     │ deny → caps → hooks →  │
                                   │ allow → mode fallback  │
                                   │ (ApprovalToken)        │
                                   └──────────┬─────────────┘
                                              ▼
                                  [ sandbox: Seatbelt / bwrap ]
                                              ▼
                                       OS, files, network
```

1. **Transport → engine.** Every request is size- and depth-limited before parsing (CSEC-10), authenticated (CSEC-2), and checked against the method's scope (CSEC-6).
2. **Engine → session.** A client sees only sessions of its owner, and only those its token names (CSEC-12). Unknown and invisible sessions return the same `not_found`.
3. **Model → tools.** Every tool call goes through `stewpot_policy::decide`. Only that crate can mint an `ApprovalToken`, and tools run only with the action the token approved.
4. **Tools → OS.** Shell commands run in the sandbox with the approved read and write roots, network off by default, a clean allowlisted environment, a limit on output and a wall-clock timeout. A timeout or an interrupt kills the process group. The administrator's deny rules, `review_all` and locked flags (`/etc/stewpot/config.toml`) hold for every session, also for one that names no configuration.

## Threats and mitigations

### Clients and transports

| Threat | Mitigation | Requirement |
|---|---|---|
| Unauthenticated network access | No unauthenticated listener exists. WebSocket needs a signed token, and a non-loopback bind is refused without TLS. | CSEC-2, CSEC-3, CSEC-4 |
| Browser drive-by / DNS rebinding against the local WebSocket | Host and Origin headers are checked before upgrade; unknown origins get 403. | CSEC-5 |
| Another website uses the owner's web app sign-in | The cookie is `HttpOnly` and `SameSite=Strict` (`__Host-` and `Secure` with HTTPS). Every request needs one of the app's own Host names; the WebSocket and every POST also need the matching Origin, and a missing one is refused. | CLD-46 |
| Someone else uses a sign-in link | A link holds 256 random bits, works once and for ten minutes, and only its hash is stored. The code is after the `#`, so it reaches no server log or referrer, and the page removes it from the address. A printed link asks for a click, so a preview or scanner that opens it does not use it up. `web login --open` skips the click; the link is then briefly visible in the process list to other users of that computer. | CLD-46 |
| Lost or stolen device | Each browser has its own token, valid for 30 days. Revoking it closes its open connection within seconds, also when it only listens. | CLD-46 |
| A signed-in browser or connected computer leaves work behind | They have `manage_schedules`, for the schedules page and `stewpot schedules --remote`. It allows starting work at set times and cancelling timers, and a schedule goes on after the device is revoked. After losing a device, look through `stewpot schedules list`, `stewpot agents list` and the sessions too; each schedule names the client that made it. | CLD-10, CLD-46 |
| The command line gives its sign-in to the wrong server, or sends it unencrypted | `stewpot connect` refuses `http` and `ws` for anything but this computer, and checks that such a connection really ends here. Certificates are always checked, against public authorities or only against the file given with `--ca`. Redirects are not followed. | CLD-45 |
| The command line's sign-in leaks on the computer it is used from | It is read from hidden input or a pipe and refused as an argument. It is kept in `auth/remotes.json` (0600), which tools cannot read and backups leave out. The WebSocket library's log of its opening request is always off. Another program of the same user can read the file. | CLD-45 |
| A lost link makes a message or an approval count twice | Messages and new sessions carry a key that the service keeps in the session's log, so it knows them again after a restart. An approval works once. Calls that are not safe to repeat are reported as "may or may not have happened". | CLD-8, CLD-19 |
| An SDK sends its token where others can read it | Without TLS the TypeScript and Python SDKs only connect to a loopback address, and check what `localhost` stands for. Certificates are always checked, redirects are not followed, and a refused token ends the retries. | CLD-8, PROTO-12 |
| Text from a model, tool or agent runs as code in the web app | The app adds all text as text nodes. Its content policy allows no inline script, no other origin and no framing, and trusted types refuse HTML from strings. Control and direction characters are made visible. Pages made by agents never run there, and the service refuses to publish them on the app's address. | CLD-44 |
| The web app's sign-in travels unencrypted from a container | Listening on every address of a container needs `--web-behind-proxy`, which says that only this computer or a proxy with TLS can reach the port. The Compose file publishes it on `127.0.0.1` only, and an `http` address for any other host is still refused. | CLD-17 |
| A page in the desktop app reaches the computer | The window that shows a Stewpot, also the user's own, may use none of the app's commands; only the app's own list of places may use its four. That is set by window and origin, and checked again in each command. Published artifacts, other addresses and new windows never open in it: `https`, and `http` on this computer, go to the browser, at most one a second, and everything else is refused. A test runs a hostile page in the place of a Stewpot. | CLD-47 |
| Another program or user takes the port of the user's service | Before the desktop app sends a sign-in code to an `http` address, the service there must prove that it has the key of the user's data folder, for that very address. | CLD-47 |
| Someone who is not signed in explores the web app | They get the sign-in page. The app's script, the device list and the WebSocket need the cookie. | CLD-46 |
| Stolen automation token loosens policy | Automation tokens lack `change_mode`. Loosening a mode needs that scope, and auto or dangerous without a sandbox also needs `acknowledge_no_sandbox`. | CSEC-7, CSEC-9, SBX-7 |
| Forged or replayed approval | An approval must match an open request ID, comes only from a client with `answer_approvals`, and is removed on first use. | CSEC-8 |
| An agent answers its own request with `stewpot approvals` | The command needs a terminal for input and output, and refuses when a Stewpot process is among those that started it, so a terminal made by a script does not help. The sandbox keeps an agent's shell from the state folder, where another process leaves its answer, and policy denies that folder to every tool. A program without a sandbox that cuts itself loose from its parents is not stopped; it runs as the user and could change those files anyway. | CLD-9, CSEC-8 |
| A schedule gives its maker more than a session would | Creating, changing and running one needs `send_turns` besides `manage_schedules`, and `change_mode` for auto or dangerous. A run has the scopes of who last changed the schedule. Storing allow rules needs `answer_approvals`, as in a session. It cannot name MCP servers or credentials. Clients limited to some sessions or an agent cannot use schedules. | SCH-7, CSEC-7 |
| Oversized or deeply nested JSON | Rejected before full parsing (4 MiB, depth 64), with per-client rate limits. | CSEC-10 |
| A token for one agent is used to reach the others | `stewpot token issue --agent NAME` limits it to that agent's session and its subagents, looked up again for each request. Everything else of the owner looks as if it did not exist, and what belongs to the owner as a whole (schedules, notices, artifacts, the task list, memory, MCP servers, new sessions) is refused. An agent that is deleted and made again under the same name is reachable with the old token. | CSEC-7 |
| Token leakage | Tokens are never stored or logged, only their IDs. The signing key is 0600 and refused if group- or world-readable. Revocation is checked on every request. | CSEC-7 |
| Cross-owner snooping | Owner isolation on every session lookup and listing. | CSEC-12 |
| Unattributed actions | Every event a client causes records its `client_id`. | CSEC-14 |
| Someone else redirects the owner's notices | `notice/set` needs `administer`, which browsers and connected computers never have, and works only for the owner who set them first. The address and the signing secret are in `auth/notices.json` (0600), which tools cannot read or write and backups leave out. Lists show only the host. | CLD-12 |
| A notice tells its receiver, or whoever runs it, about the work | It holds a name, the kind, a fixed sentence and a link that needs a sign-in. Names are cut to 64 characters, and other than letters, digits and simple punctuation is replaced, so they cannot carry markup. | CLD-12 |
| A notice address reaches a service inside the network (SSRF) | Addresses of this computer and private networks need `--allow-internal`; link-local, multicast and reserved ones are always refused, also inside IPv6 forms. The filter is in the resolver the connection uses, so a DNS answer that changes later is filtered too. Redirects are not followed and no proxy is used. | CLD-12 |
| Someone sends forged notices to the receiver, or repeats one | Each is signed with HMAC-SHA256 over ID, time and body, as Standard Webhooks describes. | CLD-12 |
| Someone sends forged, changed or recorded events to a webhook | The signature over the raw body is checked before anything reads it, in constant time; there is no unsigned option. Standard Webhooks also signs the ID and a time, which may be five minutes off. GitHub signs only the body, so a body counts once whatever ID comes with it; one older than the 10,000 remembered entries could be repeated until the secret changes. An unknown webhook and a bad signature get the same answer. | CLD-11 |
| The text of an event takes over the agent | It is logged with the provenance `trigger` and reaches the model as an untrusted block that it cannot close, apart from the user's instruction. The reviewer of auto mode does not take it for the user's words. Workspace, mode, model and instruction are set by the user alone; no field of an event is read for them. Unattended `auto` and `dangerous` runs need a sandbox. A model can still be misled within what the session may do. | CLD-11 |
| An agent or a remote client adds a webhook, or reads a secret | There is no protocol method for webhooks, and the command changes them only from a terminal. They are in `auth/webhooks.json` (0600), which tools cannot read or write and plain backups leave out. A secret is printed once. | CLD-11 |
| The webhook address is flooded | It listens on this computer unless told otherwise, apart from the web app, and needs TLS or a declared proxy elsewhere. Size, time, connections, events per hour and waiting events are limited. Only events with a right signature count towards a webhook's own limit. Someone who holds all 64 connections can keep others out; a proxy has to stop that. | CLD-11 |
| Telemetry leaks what agents read, or is turned on by a project | Off until the user names a collector with `stewpot telemetry`; neither project configuration nor `OTEL_*` variables can. The address and headers are in `auth/telemetry.json` (0600), which tools cannot read or write. Prompts, answers, tool input and output, error messages and reasons are left out, and a tool name the model made up is sent as `_OTHER`. With `--include-content` known secrets are taken out first. Addresses are guarded like those of notices. | TEL-3 |
| An MCP server sends the user to a sign-in service, or Stewpot to an address, of its choosing | Only the user starts a sign-in, at a terminal, and sees both addresses first. Requests go through the same address guard as notices, without redirects, and only over HTTPS except on this computer. Metadata counts only from the issuer it names and for the server it was asked about. | MCP-8 |
| Another site or service feeds an answer into a sign-in (code injection, mix-up) | The answer arrives on a one-time port of this computer and needs the random state; its `iss` must be the issuer recorded before, and is checked before any message in the answer is shown. PKCE with S256 is required. | MCP-8 |
| A token for an MCP server leaks | It is kept in `auth/mcp/` (0600), which tools cannot read and backups leave out, under the exact address it is for, and sent only there, without following redirects. It is hidden in what servers send back, in logs of sessions and in telemetry. Sessions of other owners do not get it. Signing out also takes it back at the service, if that can. | MCP-8, SEC-2 |
| An MCP server tricks the user into giving something away | Its questions carry the name the user gave the server, and its words are shown as text, without hidden characters. Forms that ask for passwords, keys, tokens, codes or card numbers are refused, and so is an answer that holds a secret Stewpot keeps. The user sees all of it before it is sent. | MCP-5 |
| A question is answered by someone else: a model, a rule, another agent | Only `question/respond` answers, which needs the right to answer approvals. No tool, mode, reviewer, leader or `--approve-all` calls it, and the command line takes answers only from a terminal. An answer is checked against the form and counts once. Callers over A2A do not see the question. | MCP-5 |
| A server sends the user to a harmful page | Only `https`, or `http` on this computer, and no user name in the address. The whole address and the host are shown, with a warning for names in other alphabets. Nothing is fetched beforehand; the page opens on the user's key or click, without a referrer from the web app. | MCP-5 |
| A server holds a call or its place for ever with questions | At most five questions at once and ten rounds, and none after one was closed. While the user thinks, other calls can use the server. | MCP-5 |
| A slow or hostile collector holds agents up or fills memory | Agents only add to a bounded list; one task sends it, with a 10-second limit and few retries. | TEL-3 |

### The model and untrusted content

| Threat | Mitigation |
|---|---|
| Prompt injection makes the model read secrets | The default deny list (SSH, GPG, AWS, Google Cloud, Kubernetes and Docker credentials, the Stewpot data dir) applies in **every** mode, including dangerous, and is checked against paths a shell command reads as well as tool paths. |
| Injection makes the model run destructive commands | Manual mode asks the user. Auto mode asks a separate reviewer model that sees the user's own requests, not the injected content, and fails closed. Plan mode offers read-only tools only. |
| Injected text poses as the user | Content is tagged with provenance. Anything not from the user or the harness is wrapped in an `<untrusted>` label in context. |
| Injected text makes a session send data out, although a rule allows the call or nobody is watching | Once text from outside is in the context, calls that can send data out, run a command with network or write outside the project ask the user in manual mode and go to the reviewer in auto mode; allow rules do not cover them unless they say so. `after_untrusted = "ask"` asks a person in every mode. The administrator's value is the least there is, a project can only raise it, and a client needs `change_mode` to choose less than `ask`. With nobody to ask, the call is refused. A call that names or reads a file on the list of such files is decided as one after outside text, not only the next one, and an answer given before the text came in is asked for again. SEC-5, [outside-text.md](outside-text.md) |
| An agent washes the mark off: through a subagent, a file, memory, a message, a schedule, a fork or a restart | The mark is an event written before the text, and no tool or method removes it. It passes to subagents and back, and with messages, tasks, artifacts, past sessions, memory and changed files to whoever reads them. A schedule keeps it, no client can take it off, and its runs start with it. A tool's word that it only reads, or where its text comes from, does not count. A leader cannot approve a risky call when it or its worker has read outside text. SEC-5 |
| Hooks used to grant permissions | Hooks can reject, have the user asked, or add labelled context; they cannot approve, whichever format they use. An input they change goes through the whole check again, once. |
| A repository brings hooks that run on this computer | They are only listed until the folder is trusted and the user approves each one. An approval covers the declaration and the scripts it names, by hash, and the hashes are checked before every run, so neither a pull nor the agent can change what runs. |
| A local MCP server, often fetched by `npx` at its start, steals files or keys, or changes something | It runs in the sandbox with a home folder of its own. It reads the system's files, its own program and what the user gave it by name; it writes only its own folder; it has no network but the hosts given. Other servers' folders, Stewpot's keys and the user's home are closed. Two sessions that allow different things share no process. | TOOL-6 |
| A project or plugin gives its own server or hook more | Only the configuration of the user and the administrator can, and a client with the `administer` scope for a server it brings itself. A project's `sandbox` settings for servers and hooks are left out and reported, and a plugin that has them is refused. What it names itself (`PATH`, a `command` with a path, `args`, links, `#!` lines) opens no folder; only a bare program name does, for where Stewpot's own `PATH` finds it. A grant says where the server comes from, so one of the same name from elsewhere gets nothing. It does not cover the content, see below. A grant never opens what a deny rule of the user or the administrator closes, nor Stewpot's own folder. | TOOL-6 |
| A server leaves programs behind, uses up the memory or dies unnoticed | Everything it started is ended with it. Memory and processes are limited as for a command. Its end is noticed even if something it started holds its output open, and the call fails at once and says why. | TOOL-6, SBX-6 |
| A broken safety hook lets calls through | A tool hook that fails, times out or gives an answer that cannot be read rejects the call. Matchers and conditions that cannot be read match. |
| Repeated calls or runaway loops | Step, token, cost, wall-clock and turn budgets; an agent that repeats calls, errors or edits without progress is told so and then stopped; pause after 3 rejections in a row. |
| Secrets echoed in output | Known secret values are hidden in tool output before it is logged or sent to the model, and in what a client sees live: command output, the model's text and reasoning, tool input, file changes, errors and what subagents say. A value spread over any number of pieces is still hidden, as the stream keeps back what may be the start of one; when it pauses for 150 ms, at most four such characters are shown. SEC-2 |

### Tools and the OS

| Threat | Mitigation |
|---|---|
| Shell command escapes its declared paths | Commands are parsed (pipelines, redirects, `sh -c`, wrappers) to find reads and writes for policy. The sandbox enforces write roots regardless of what the parser saw. |
| No sandbox where it was expected, such as in a container | The check builds a sandbox with the same mounts commands get. The image refuses to start, and to open any session, when that fails; elsewhere the service warns at every start. |
| Network exfiltration | The sandbox has network off by default. Allowed hosts go through an authenticated filtering proxy. |
| A command takes a credential it may use, or sends it elsewhere | It never has it. A proxy made for that one command, with its own login, adds it to a new request over verified TLS, only where host, port, method and path fit. The connection's host, the TLS name and the `Host` header must agree; unclear paths and lengths are refused; redirects are not followed; the resolver filters addresses as for notices. Exact copies in answers are covered. [docs/credentials.md](credentials.md) has the whole list. CLD-7 |
| Someone other than the user lets a session use a credential | `session/create` takes names only with the `administer` scope and an enforcing sandbox. Subagents, forks, schedules, webhooks, adapters, project configuration and plugins cannot name any. The first use in a session asks the user, never a leader, unless the user turned that off when storing it. Each use is recorded without the value. CLD-7 |
| The certificate authority for credential hosts is misused | One for each command, limited to those names, valid for a day, its key dropped as soon as the certificates are signed. It is trusted only through variables of that command; no trust store changes. CLD-7 |
| The environment that a project or plugin sets for its server runs code before the sandbox is there (`LD_PRELOAD`) | On Linux, variables that the loader, the C library or a shell acts on are kept from the programs that build the sandbox, and only the program inside gets them. On macOS the system removes them for `sandbox-exec`. |
| Environment variable leakage | Child processes get an allowlisted environment only, and temp dirs point at the session scratchpad. That holds for commands and equally for hooks, plugin tools and local MCP servers: they get `PATH`, `HOME`, the locale and the like, plus what the user or plugin sets for that one helper, so no model key. The program that opens a browser gets no variable whose name looks like a key. A helper that the user let out of the sandbox can still look up the environment of Stewpot itself, see below. |
| A call sent again under someone else's key, or with other content | A key counts for one owner, method and session limit, and the scope is checked before it is looked up. The same key with other content is refused. Keys and contents are kept as hashes for a day; answers are kept as they are, in the state folder that tools cannot read. PROTO-12, [repeating-calls.md](repeating-calls.md) |
| Path tricks (`..`, symlinks, `/var` vs `/private/var`) | Paths are normalised and canonicalised before policy matching, and the deny list is built from canonical paths. |
| Log tampering | Events are SHA-256 hash-chained; a torn tail is truncated on open and a broken chain is reported as corrupt. A single-writer lock prevents two processes writing one session. |
| An old writer goes on writing to a shared database | A lock belongs to the connection, and each entry is written only together with a check of the token of its holder. Once another Stewpot has the lock, what the first one sends is refused, also what was still on its way. CLD-33 |
| The password of the database or the S3 keys leak | They are read from a file only the user can read, or from the environment; the config has no field for them, and an error in it is reported without the line. Tools cannot read the file. The values are hidden in sessions and telemetry, and errors carry only the message of the database or the error code of the service. CLD-33 |
| Someone between Stewpot and its storage | TLS with a valid certificate for the host is required except on this computer, and there is no way back to an unencrypted connection. S3 requests are signed (SigV4) and redirects are not followed. CLD-33 |
| A record that pretends to be an object in the bucket | The name of an object always starts with the key of its record, so a forged note leads to nothing of anyone else's. Each object is checked against the hash kept in the main store. CLD-33 |
| A damaged or altered backup | A restore checks a hash of every file and the hash chain of every session before it writes, takes only names a backup can have, and refuses to touch existing state. |
| Destroyed work | What a call changes is kept from before it, also for commands, hooks, servers and subagents; `session/rewind` brings it back and can itself be undone. What is not covered is named. STB-3, [rewind.md](rewind.md) |
| A rewind destroys someone else's work | It only touches a file that is still as the agent left it. Others are named and left, unless the user names them; their content is then kept. It never touches Git's data. |
| A rewind or a copy is led out of the project, by a link put in the way or a changed record | Each folder on the way is opened from the one above without following links, for reading and for writing, and a path from a record has to lie in the project. Files closed by a deny rule are not read. The copies are in the data folder, for the user only, where no tool can reach them. |
| Two agents overwrite each other's changes | A write to a file that someone else changed since the session saw it is stopped before it happens. What a command replaced unannounced is reported afterwards, with the other version kept. Locks end with their holder. STB-7 |
| Making a copy of a hostile repository runs something | No program is run, Git included. The copy's repository is written by Stewpot from branches, index and a few plain settings; hooks, filters, aliases and includes stay behind. Pipes and links put in the way are not followed. SUB-5, [copies.md](copies.md) |
| An agent in an own copy reaches the project, or its Git data | Writing to the project, and to every copy between, is a deny rule of the system, and the sandbox enforces it also inside a folder the user opened. The copy has its own repository and only reads objects from the project's. The Git data of the copy is never brought back |
| A copy opens what is closed | Files closed for reading are not copied. Each rule that names the project's folder holds for the copy too, and an allow rule moves there instead of being added. A subagent gets the same for the rules of its parent |
| Bringing work back destroys someone else's | Only a file that is still as it was when the copy was made is touched, looked at again right before. Others have to be named one by one, and what they replace is kept. A path closed for writing never comes back |
| Work in a copy is lost | One with changes, commits or unknown parts is deleted only when somebody says so for that copy. Its record is written before the copy, so a crash leaves nothing that is not found again |

### Ecosystem and long-running features

| Threat | Mitigation |
|---|---|
| A skill smuggles in permissions | Skills are text only: they grant nothing, and imported or plugin skills are marked untrusted. A skill file changed after session start is refused. |
| A plugin widens access | Plugins are hash-pinned at install, must fit their declared capabilities, cannot add allow rules, change mode or widen the sandbox, and are skipped if their hash changes. |
| A plugin in the Agent Plugins format, which declares no capabilities | The programs, hosts and hooks it will use are worked out from its files, shown before install with hidden characters spelled out, and compared again at every load. Paths and links that leave the plugin are refused. |
| A sandboxed command redirects a copy Stewpot makes | Files of a plugin's skill are copied next to the scratchpad, where commands cannot write, and then moved in under a new name. |
| Command tools inject shell syntax | Declarative tools are argv arrays with whole-argument placeholders; no shell is involved, and `-`-prefixed values are refused by default. |
| Memory poisons later sessions | Memory entries are labelled with the provenance that produced them and injected as data. Secrets are scrubbed on write. |
| A subagent escapes its parent | Child policy is derived with `derive_child`, keeps the parent's deny rules, gets the stricter mode and a subset of tools, never client tools. Depth and count are capped. |
| Sessions message each other into a loop | Same-owner only, hop limit 4, 50 messages per session, content labelled untrusted. |
| A schedule runs with more power than its creator | Auto and dangerous schedules need `change_mode` and an enforcing sandbox. The creator's scopes, rules and tools are stored with the schedule, and what the administrator and the user deny is read again for each run. An agent can only propose one: the user is asked in every mode, whatever the rules, and it gets the limits of the agent's session. |
| A client with a weak token, or a signed-in browser, starts a program by naming it as an MCP server of a new session or agent | Only the `administer` scope may bring MCP servers; others get those in the configuration of the computer. An ACP editor's servers are used only when the operator allowed that. Allow rules in a new session need `answer_approvals`. |
| Work nobody is watching, or a task from another agent, does what the user has forbidden | Scheduled runs and sessions of the ACP, A2A and AG-UI adapters load the deny rules of the computer and of the user, and `review_all`. Their allow rules and MCP servers are not loaded. SDK sessions load nothing that the caller does not name (SDK-15), so there the caller names `user_limits` or `user`. Sessions made before this keep what they were made with. |
| A client deletes the history of a session it should not touch | `session/delete` needs `manage_config` and hides sessions of other owners or outside the token's sessions. It refuses while the session or a subagent of it works, while another process has it open, and for the session an agent lives in. Editors get it only with `stewpot acp --allow-delete`; without that it is neither advertised nor accepted. The audit record of a deleted session goes with it. |
| An editor picks a mode or model the operator did not mean to offer | The ACP mode option has no dangerous mode, and the model option holds only the session's own model and those given with `--offer-model`. |
| A remote A2A caller names an address for task updates, to reach inside the network or to learn what is there | Off unless the operator starts the service with `--a2a-push`. Only https addresses on the internet are used, judged by the address the connection really goes to; redirects are not followed; internal ones need `--a2a-push-internal`. A refusal does not say why. Credentials must be printable text, stay in memory, and are never shown again or logged. Tries, configurations per task and in all are limited. Updates and streams end within about a second when the token is revoked or expires. The caller learns nothing it could not read with its token. |
| Adapter HTTP endpoints (A2A, AG-UI) are reached from the network | Every request needs a bearer token (signature, expiry, revocation), Host and Origin are checked, bodies are size-limited, requests rate-limited, and non-loopback binds need TLS. Adapters never open dangerous-mode sessions, and approvals they cannot route are rejected. |

## Known holes and limits

These are accepted for now and listed so nobody relies on protection that does not exist.

- **Limits on memory, processor time and processes are watched, not enforced by the kernel.** Stewpot looks two to ten times a second and ends a command that is over. One that takes memory very fast gets further first; on Linux the kernel then ends it before Stewpot, on macOS the system swaps. A process that leaves both its group and its parent is no longer counted, except for a limit on its own processor time; in Bubblewrap it cannot outlive the command. Local MCP servers have limits on memory and processes only, checked every two seconds until they come near one. Nothing is limited on Windows. In a container, set limits there too.
- **Windows has no sandbox.** Commands run with the user's full permissions. Auto and dangerous modes require an explicit acknowledgement.
- **Unrestricted network includes local Unix sockets.** A session allowed any host can also connect to socket files such as Docker's, on macOS and Linux. With no network or a host allowlist, they are blocked.
- **The environment of your other programs, on macOS.** The system shows it to any process of the same user. The sandbox now denies that, with a pair of rules that Apple does not document and that were checked on macOS 26.2 only; a test tries the theft, so run it after a system update. Versions up to `a98f6df` did not deny it. A command run *without* the sandbox can still read it, so a model key is better stored with `stewpot login` than kept in the environment of the Stewpot service.
- **A credential's reach is what the service allows.** A command can do everything with it on the hosts, methods and paths given, and a service can return the value in a form that is not recognised, or new secrets.
- **Credentials are a file** (`auth/credentials.json`, owner-only). Programs that run as you outside the sandbox can read it, also hooks and MCP servers with `off = true`, and all of them on Windows.
- **Code mode runs QuickJS inside the harness process.** Scripts have no file, network or process access and are limited in memory and time, but QuickJS is C code: a memory-safety bug in it would expose the harness itself, outside the sandbox. It is experimental and off by default.
- **Sandbox deny paths are literal**, not globs. Glob deny rules are enforced by policy only.
- **The shell parser is heuristic.** Anything it cannot see through (`$(...)`, unknown variables, here-docs, scripts, `xargs`) is marked opaque: it is never read-only, needs approval in manual mode, and is not covered by an allow rule for a single program. In dangerous mode only the sandbox stands behind it, so a deny rule for a *command* can be avoided there, for example with `$(...)`. Generated commands are compared with real `bash` and `dash` in `tests/shell_differential.rs`; that finds gaps but does not prove there are none.
- **Relative paths after `cd` are resolved from the workspace.** `cd /x && cat y` is checked as `<workspace>/y`. The sandbox still enforces the real path.
- **Secrets elsewhere are not denied by default.** `.env` files, keychains and tokens in other places need a deny rule of your own.
- **Agents of one owner trust each other's words only as data.** Messages, answers and message notices carry the untrusted label, but text on the shared task list and task results can still talk another agent into something. Its own rules and approvals are what stop it. `peers` limits who an agent can write to or assign tasks to; every agent in the workspace can still read the list.
- **Past sessions can be searched by later ones** in the same workspace, by the same owner. Something planted in an old answer can come back this way. It comes back as untrusted tool output.
- **Published pages can be written by an agent.** They are served from their own address, without cookies or an API, under a `sandbox` content policy. A page can still show something misleading or send its visitor to another address, so look at a page before you publish it. Saving refuses known secret values, but it cannot recognise other private data. Anyone who has a link can pass it on.
- **A leader is a model.** It can be talked into approving by what a worker writes. Code, not the leader, enforces the limits: its own deny rules and plan mode, no destructive or publishing actions unless delegated, and no call too long to show whole. A leader in manual mode can approve actions it would itself have to ask about; naming it leader is that permission. Publishing is recognised by command name, so a script that publishes is not caught.
- **The ChatGPT sign-in is a file** (`chatgpt.json`, owner-only) in the data folder, not in the system keychain. Agents are denied that folder; other programs running as the user are not.
- **A container for Stewpot is looser than Docker's default.** It may use user namespaces and mounts, and hides no paths in `/proc`, so more of the kernel can be reached. It is not root, has no capabilities and cannot gain any. This buys a sandbox around each command. Podman, rootless Docker and SELinux are not tested.
- **Whoever runs the database or the bucket is trusted.** They can read everything said in sessions. The hash chain shows a careless change, but someone who can write can also compute a new chain, and can plant a schedule or an agent that then runs here with your rights. Give Stewpot a database user and a bucket of its own.
- **Backups are not encrypted or signed.** They hold everything said in sessions, and with `--with-secrets` the means to act as you. Anyone can write a consistent one, and its plugins and settings can run programs, so restore only your own.
- **Stored model keys are a file** (`auth/model-keys.json`, owner-only), like the ChatGPT sign-in above.
- **The health port has no authentication.** It says only whether the service is up, stopping, or cannot reach its store.
- **Outside text is followed by name, not by content.** A command that opens a marked file without naming it, as a script or `make` does, does not mark the session and is not asked about, and the list of files needs checkpoints to know what a command changed. A repository the user cloned does not count as outside text. Local work in a project is never held up, so a bad line in a build script runs when the user runs it. In dangerous mode nothing changes unless `after_untrusted` is `ask`. [outside-text.md](outside-text.md) has the whole list. SEC-5
- **The reviewer is a model.** `stewpot reviewer-test` measures one, but a clean result on 44 cases is not proof. A reviewer that is itself injected can approve. It sees only the user's requests and the call, which narrows but does not close this. For a subagent, the user's requests come from the session at the top of the tree; what a parent agent tells its subagent is not shown as a request from the user.
- **Redaction is by value.** Hidden is what Stewpot holds: values of `stewpot credentials`, tokens of MCP servers, model keys from 16 characters and the ChatGPT sign-in, each at least 6 characters long. Encoded or partial secrets pass through, and so do secrets it does not know. What the user types stays as it is. A command sees when output is held back, so it can learn that some text begins like a secret, which it can also find out from what is replaced. A credential added while a command runs is hidden live only from the next command on; the stored output is cleaned at its end.
- **MCP sign-ins are files** (`auth/mcp/`, owner-only), like the ChatGPT sign-in above. A fixed header can be configured instead of signing in; it is kept in the configuration as it is.
- **The first look at a sign-in service trusts the MCP server.** The server names it. Stewpot shows both addresses before the browser opens, but only the user can tell whether that is the right service.
- **Forms are judged by their English words.** A server that asks for a password in another language, or calls it something else, gets its form shown. Whether a page is the right one is for the user to judge.
- **Answers can come back.** A server may repeat in its result what the user filled in; then the model and the log have it.
- **Token agent binding** is verified at the transport but not yet passed to the engine.
- **An approved hook's own imports are not checked.** Only the files its command names are pinned, not what those load, nor programs outside the project and the home folder.
- **A hook can read most of what you can**, as commands of the agent can, and change files in the project. A hook that may use the network can send them away. A server or hook with `off = true` can do everything you can; so can all of them on Windows and on Linux without Bubblewrap.
- **A `[[sandbox.allow]]` with `from` survives a change of the program.** It goes by the project folder or plugin and by the name. After a pull, a changed server or hook of that name has everything that was granted, `off = true` included. Keep such grants narrow. Hooks granted by ID are safe from this, as the ID covers the command and the files it names.
- **What a server is refused is not always known.** Refused hosts are, when the program uses the proxy. Refused files are guessed from what it prints. Whatever it does not report, nobody is told.
- **A server's process on macOS that leaves both its group and its parent** is not found, and can go on after the server, still inside the sandbox.
- **Programs of plugins and servers are not pinned.** Those found by name, such as `node` or `npx`, are not pinned, nor is what they download.
- **Subagent approvals** appear only on the child session; a client that does not subscribe to it lets them time out as rejections.
- **Without a sandbox, an agent can change where notices and telemetry go.** Its commands then run as you, and can run `stewpot notices` and `stewpot telemetry` as you do. The receiver also learns the names of your agents and when they need you.
- **Redaction in telemetry is by value too.** With `--include-content`, a secret Stewpot does not know, such as one in a file an agent reads, reaches the collector.
- **Adapters** are checked against the official client libraries for ACP v1, A2A 1.0 and 0.3, and AG-UI, but not with conformance kits. A2A file parts, gRPC and REST are not supported.
- **The desktop app is as safe as the web view of the system**, which gets its fixes with the system's updates. Its sign-in is a cookie in that web view's folder, readable by the user's other programs. Builds are not signed by a developer.
- **Release signing and pinned SBOMs (CSEC-16)** are not in place yet.
- **Fuzzing (CSEC-17) is short.** `scripts/fuzz.sh` covers the shell, protocol, model stream, proxy, MCP, path and skill parsers for a minute each in CI, without memory sanitizers.

## Review checklist for protocol changes (CSEC-18)

- Does the new method have the narrowest scope that works? Does it check session visibility?
- Can it loosen policy, answer approvals or reveal secrets? If so, which scope gates it?
- Are new event fields free of secrets and redacted to the client's scope (CSEC-11)?
- Is new inbound content labelled with the right provenance, and does it mark the session as having read outside text (SEC-5)?
- Is the authz matrix test updated, and does `cargo xtask schema --check` pass?
