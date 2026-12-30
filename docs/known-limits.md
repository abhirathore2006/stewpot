# Known limitations

Known limitations are attacks and mistakes that Stewpot does not stop, or has not been tried against. Read them before you give an agent something you cannot replace.

**Applies to:** all systems, unless an entry names one. The [threat model](threat-model.md) says what is protected and how.

> **Warning: loss of protection.** On Windows there is no sandbox. Commands of agents run with all your rights, and nothing limits their memory, time or processes.

## Sandbox

- **Windows has no sandbox.** `auto` and `dangerous` start only after you confirm that. Use [a program of your own](sandbox.md#a-program-of-your-own), or run Stewpot in a container.
- **Linux: a file that appears during a command is open to it.** Bubblewrap covers the files that match a deny pattern when a command starts. A file that matches and is made later can be read by that command, not by the next one. If the search
  for such files cannot be finished, the command does not run. macOS does not have this gap.
- **A second name of a denied file is not recognised.** A hard link that existed before the command shows the same content under its other name. Commands cannot make a hard link to a denied file.
- **Any host includes local sockets.** On macOS and Linux, a session that may reach any host can also connect to socket files, such as the one of Docker. With no network, or with a list of hosts, it cannot.
- **Not everything that starts a program later is closed to commands.** Editors and shells run what is in a project too, such as `.vscode/tasks.json`, `.envrc`, a `Makefile` or `package.json`. Look at changes before you use the project outside the sandbox.
  Of Git, the hooks and settings of the folders that a command may write to are closed, not those of a repository further down, or of one that the agent makes. On Linux, a file that was not there, such as `config.worktree`, can be made.
- **macOS: the environment of your other programs.** The system shows it to every process of the same user. The sandbox closes it with rules that Apple does not document; they were tried on macOS 26.2. A command without the
  sandbox can read it. Store model keys with `stewpot login`, not in the environment of the service.
- **[A container for each command](sandbox.md#a-container-for-each-command) is as good as what runs it.** A usual container shares the kernel; gVisor and Kata Containers do not. A command can use sockets that lie in its own folders. [Credentials](credentials.md) are not added there.
- **[A sandbox program of your own](sandbox.md#a-program-of-your-own) is as good as it is.** Stewpot tries it at its start and cannot see a mistake that shows only in other cases. The program itself runs without a sandbox.
- **Stewpot in a container is looser than Docker's default.** To build a sandbox for each command, it may use user namespaces and mounts, and hides no paths in `/proc`. It is not root, has no capabilities and cannot gain any.
  Podman, rootless Docker and SELinux were not tried for this.
- **[Code mode](settings-reference.md#features) runs inside Stewpot.** Scripts have no files, network or programs, and limited memory and time. The engine, QuickJS, is written in C. A memory error in it would open Stewpot itself. The feature is experimental and off.

## Rules and commands

- **Few places are denied from the start:** `.ssh`, `.aws`, `.gnupg`, `.kube`, `.docker` and `.config/gcloud` in your home folder, the folder of Stewpot, and those of its desktop app. `.env` files, keychains, the profiles of your browsers and other tokens need [a deny rule](permissions.md#forbid-something) of yours.
- **The parser of commands does not understand everything.** What it cannot see through, such as `$(…)`, unknown variables, here-documents, scripts and `xargs`, never counts as reading only, and no allow rule for a single program covers it.
  In `dangerous` mode such a command can get around a deny rule for a *command*. Deny rules for paths and hosts still hold there, by the sandbox.
- **`cd` is not followed by rules.** `cd /x && cat y` is judged as `y` in the project. The sandbox goes by the real path.
- **Denied hosts are told by name and address.** A server that also answers to other names can be reached by those. A new name for the address of a denied one is not recognised, unless a rule has the address.
- **[Lists of hosts](network.md) hold Stewpot, not the computer.** Behind an HTTP proxy, only names are judged. An allowed host that passes requests on, or stores what it gets, is a way out. The window of the desktop app and programs that use an SDK are not covered.
- **The [administrator's settings](administrator.md) bind people who use the installed program.** Somebody who may run a program of their own is held only by the management of the computer. Sessions that are open keep the settings they started with,
  except for hosts and approved models.

## Limits

- **Memory, processor time and processes are watched, not held by the kernel.** Stewpot looks 2 to 10 times a second, and every 2 seconds at a local MCP server that is far from its limits. A command that takes memory quickly gets further before it is ended.
  In a container, set limits there too.
- **macOS: a process can leave.** One that leaves both its group and its parent no longer counts, except for its own processor time. It can go on after the command or server, still inside the sandbox. On Linux it ends with the command.
- **Scratchpads are watched too,** up to 5 times a second. What is written between two looks goes over. Nothing limits the project folder.

## Models that decide

- **The [reviewer](auto-mode.md) is a model.** It can be wrong, and it can be talked into something. It sees your requests and the call. `stewpot reviewer-test` tries one with 44 cases; a clean result is no proof.
- **An agent that leads others is a model.** An agent below it can talk it into approving. Code holds its limits: its own deny rules, plan mode, and no destructive or publishing calls unless you gave it that. Publishing is recognised by the words of the command, so a script that publishes is not.
- **[Guardrails](guardrails.md) read text.** They miss what is worded another way, encoded or split.
- **[Untrusted content](untrusted-content.md#limits) is followed by name.** A script that opens a marked file without naming it does not mark the session. A repository that you cloned does not count as untrusted.
- **What agents write to each other can mislead.** Messages, shared tasks and [old sessions](sessions.md) come as untrusted text. `peers` limits to whom an agent can write; every agent of the project can read the list of tasks.
- **[A model, memory or reviewer of a connected program](sdks.md#models-memory-and-a-reviewer-of-yours) is as good as that program.** A model sees the whole conversation, a reviewer each call. It needs the scope `administer`. Another program with such a token of yours can take its place under the same name. Deny rules hold whatever its reviewer says.

## Secrets

- **[Masking](masking.md) finds forms.** It misses short passwords, those without a name beside them, and what is encoded or split. Only values that Stewpot holds are always hidden: credentials, tokens of MCP servers and the ChatGPT sign-in from 6 characters, model keys from 16.
- **Commands work with the real values.** Masking changes what is read and shown. A command can still send a file with a password to a host that it may reach.
- **A stand-in can be tested.** The same value has the same stand-in in every session on a computer. An agent that guesses a value can compare. Use `hide` for what can be guessed.
- **[Credentials](credentials.md) reach as far as the service allows.** On its hosts, methods and paths, a command can do everything with one. A service can send the value back in a form that is not recognised.
- **Sign-ins are files.** Model keys, credentials, the ChatGPT sign-in and those of MCP servers are files that only you can read, not entries of the system's keychain. Agents in the sandbox cannot read them. Your other programs can, and also servers and hooks with `off = true`.
- **[Telemetry](telemetry.md) with content** sends the collector what masking missed.

## Servers, hooks and plugins

- **An approved [hook](hooks.md) can change through what it loads.** The files that its command names are pinned. What those import is not, nor programs outside the project and the home folder. Programs found by name, such as `node` or `npx`, are not pinned for plugins and servers either.
- **Settings of a project name files that are not pinned.** `stewpot trust` keeps what the settings say, not the script that a hook, check or server in them starts. An agent can change it. It runs in the sandbox, and without the hosts of the session if an agent wrote it after reading untrusted content.
- **Tasks of an [evaluation](evaluation.md) are not pinned.** What changes in a trusted folder of tasks runs with the next evaluation.
- **A hook can read most of what you can,** and change files in the project. With network, it can send them away. With `off = true`, or without a sandbox, a hook or server can do everything you can.
- **`[[sandbox.allow]]` with `from` goes by name.** After a pull, a changed server, hook or setup command of that name keeps what you granted. Keep such grants narrow, or grant a hook by its ID, which covers its command and files.
- **Refused files are guessed.** Stewpot sees which hosts a server was refused. Which files, it reads from what the server prints.
- **[Setup commands](copies.md#setup-install-what-a-copy-lacks) run the scripts of packages,** with what you opened for them. Changes that they make in the copy are not shown as work of the agent, and packages do not mark a session as untrusted.
- **The first look at a sign-in service trusts the MCP server,** which names it. Compare the two addresses that Stewpot shows before the browser opens.
- **Forms are judged by English words.** A server that asks for a password in another language gets its form shown. What you fill in can come back in the server's answer, and is then in the log.
- **A [panel or page](artifacts.md) can look like anything in its frame,** also like a part of Stewpot. The name of its plugin or server is above it. Do not type a password into one. Its page can leak a little by names that a browser looks up ahead.
- **Published pages can be written by an agent.** They run apart from the web app, without its cookies. They can still mislead. Look at a page before you publish it. Whoever has the link can pass it on.

## Service and storage

- **Whoever runs [the database or the bucket](storage.md) is trusted.** They can read all records, and all sessions that are not [encrypted](storage.md#encrypted-sessions). They can also plant a schedule that then runs with your rights.
- **[Backups](backup.md) are neither encrypted nor signed.** Restore only your own: settings and plugins in one can run programs.
- **The health port asks for no sign-in.** It says only whether the service is up, stopping, or cannot reach its store.
- **One computer can keep the ports for health and webhooks busy.** They take 32 and 64 connections at a time, with no limit for each sender. Whoever reaches the port can hold up events, which senders repeat, but not forge or lose one.
- **A program that takes the port of a stopped web app can show a page there,** and a browser cannot tell it from Stewpot. If an address that you know looks different, close it and run `stewpot service status`.
- **Who can run `stewpot` as you can change its settings,** also those for notifications and telemetry. Without a sandbox, that includes agents. For 15 minutes after you entered a code for settings in a browser, a script in that page could do it as well.
- **An installed service starts what is at its path.** Whoever can write there runs as you at the next start. Agents in the sandbox cannot.
- **The approvals of a subagent are events of its own session.** A program that follows only the first session does not hear of them. Without an answer, a request ends as a no after 5 minutes. `stewpot inbox` and `approval/list` show them.
- **The [desktop app](desktop.md) is as safe as the web view of the system.** Its sign-in is a cookie and a key in the folder of that view. Agents cannot read them, your other programs can.

## Not tried

- ACP and AG-UI have not been checked with a conformance kit. For A2A, file parts, gRPC and REST are missing. As a client of ACP and A2A, Stewpot was tried in its tests with made-up agents only. [Supported standards](standards.md#conformance-kits) has the details.
- The parsers for commands, the protocol, model streams, the proxy, MCP, paths, skills and media files are fuzzed for one minute each in the automatic checks, without memory sanitizers.
- There is no release yet, and builds are not signed by Apple or Microsoft. `install.sh` finds a damaged archive, not a forged one.
