# Threat model

The threat model says what Stewpot protects, against whom, and how. It is for people who judge or test the security of Stewpot, or decide whether to use it.

**Applies to:** macOS and Linux with a working [sandbox](sandbox.md). On Windows, and wherever `stewpot doctor` finds no sandbox, all rows that name the sandbox are void: programs that agents start then run with all your rights.

- What Stewpot does not stop is in [Known limitations](known-limits.md). Read both.
- Report a vulnerability as [SECURITY.md](../SECURITY.md) describes.

> **Note:** Nobody outside the project has audited Stewpot yet. The protections here rest on automatic tests of the project, which try the attacks on macOS and Linux, and on reading the code. Rows marked **(read)** rest on reading alone.

## What is protected

| What | Why |
| --- | --- |
| Your files outside the project | A program that an agent starts could read or destroy what you can |
| Keys and sign-ins: SSH keys, cloud tokens, `.env` files, the keys of Stewpot | What was sent away cannot be taken back |
| The place of the computer in the network | An agent could reach inner services that you can reach |
| Records of sessions | They hold what was said, files and output. Whoever changes them hides what an agent did |
| The right to approve calls and to loosen modes | Who has it decides what runs while nobody watches |

## Who is trusted

| Who | Trust |
| --- | --- |
| You at the terminal | Full. You own the sessions and answer requests |
| A program that started Stewpot itself, over its input and output | Full, for that connection |
| A browser or computer that you signed in | Reads, writes to agents, approves, changes modes and schedules. It never gets the scope `administer`. For 15 minutes after a code from `stewpot web settings`, it can also change a fixed list of settings |
| A program with a token | What the scopes of the token say, for one owner, and only its sessions or agent if the token names some |
| The administrator of the computer | Sets limits that hold for all users |
| The project folder | Nothing until you trust it. Then its instructions, skills, checks and deny rules count. Its hooks and servers wait for your approval, each one |
| The model | None. It proposes calls and never allows them |
| Files, output of tools, web pages, events, answers of servers | None. They are data, and are labelled as such for the model |
| MCP servers, plugins, external and remote agents, programs that use Stewpot over MCP | None, apart from what you gave each of them |

## Where it is checked

```text
 browser, SDK, editor ──▶ who is it? which scope? ──▶ engine
                                                        │
 model ──▶ proposes a call ──▶ deny rules ─▶ hooks ─▶ allow rules ─▶ mode ─▶ you, or the reviewer
                                                        │
                                                        ▼
                              sandbox: files and hosts of this call ──▶ system
```

1. **At the door.** A request is at most 16 MiB and 64 levels deep. It is checked for its token and for the scope of its method. A session of somebody else gives the same answer as one that does not exist.
2. **Before a call.** Every call of a model goes through the [rules](permissions.md). A tool can only run with a decision made there, for exactly the call that was judged.
3. **At the system.** A command runs in the sandbox with the folders and hosts of its call. It has no network unless something opened it, and gets a cleaned environment.

## Attacks from the network

| Attack | What stops it |
| --- | --- |
| Connecting without a sign-in | Every connection for clients asks for a token or a sign-in. These do not: the health port, the page to sign in, published artifacts, the public card for A2A if you turn it on, and the address for webhooks, which asks for a signature. An address other than this computer's needs TLS, or the statement that a proxy does it |
| A website in your browser talks to Stewpot | Requests must name a host of Stewpot, and those that change something must come from its own page. The cookie is `HttpOnly` and `SameSite=Strict` |
| Another program on this computer gets the cookie of the web app, which browsers send to every port of a host | The cookie alone opens nothing. When you sign in, the page makes a key that the browser gives to nobody. Whatever tells or changes something needs the signature of that key, not older than 10 minutes and for this address |
| Using a sign-in link that somebody saw | It works once and for 10 minutes. Only its hash is stored |
| Using a lost phone | It has a token of its own, for 30 days at most. `stewpot web revoke` ends it, also its open connection. **Look through your schedules after that:** one that was made there goes on |
| Listening on the way | `stewpot connect` refuses an address without TLS unless it is on this computer, checks the certificate, and follows no redirect |
| Using a stolen token | Tokens end after a time you set, and can be revoked at once, with open connections. A token for automation cannot loosen a mode. A token for one agent reaches that agent and its subagents only |
| A connection stays open after its sign-in ended, or many are opened | It has 10 seconds to sign in, and ends within about a second after its token was revoked or expired. It also ends when it takes no message for 60 seconds, or when more than 200,000 wait for it. It has at most 1,000 subscriptions |
| Getting a looser mode through a copy of a session | A copy starts in manual mode, unless the client may change modes. It starts in `dangerous` only if the first session is also open in it. Going back never loosens a mode |
| Guessing or repeating an approval | An answer counts once, for a request that is open, from a client with the scope `answer_approvals` |
| A lost connection makes something happen twice | Calls that change something take a [key](repeating-calls.md) and run once with it |
| Too many or too large requests | Limits for size, depth and rate: 200 requests at once, then 100 a second for each connection |
| Text of a model runs as code in the web app | The page shows text as text, allows no script but its own, and cannot be framed. What agents publish is served from another address |
| An event for a [webhook](webhooks.md) is forged or repeated | Its signature is checked first. Each event is taken once, also after a restart. A wrong signature and an unknown webhook get the same answer |
| Text of an event takes over | It is untrusted data. Folder, mode, model and instruction come from you alone |
| [Notifications](notifications.md) or [telemetry](telemetry.md) are led to an inner service | Addresses inside the network need `--allow-internal`. The rule is applied to the address that the connection uses. Redirects are not followed |
| Settings are changed from outside | No protocol method changes a setting. The page of the web app does, after a code from the computer, for settings that start no program and name no file |

## Attacks through what an agent reads

| Attack | What stops it |
| --- | --- |
| Text makes the model read your keys | Deny rules for the usual places hold in every mode, `dangerous` too, for files and for commands |
| Text makes the model destroy something | In `manual` you are asked. In `auto` a [reviewer](auto-mode.md) decides, who sees your requests and the call but not the text; an answer that it cannot read counts as no. In `plan` nothing is changed |
| Text makes the model send data away | [After untrusted content](untrusted-content.md), your allow rules no longer cover calls that can send data. They are asked about again |
| The mark of untrusted content is washed off, through a subagent, file, message, memory, schedule or restart | The mark goes along with all of these. No tool and no method takes it off |
| Text pretends to be you | What is not from you or Stewpot stands in a block that names its source and that the text cannot close |
| A changed file speaks in your name when you comment on it | In a [review](review.md), your words and quoted lines go to the agent apart |
| A key is in a file or in output | [Masking](masking.md) hides what it recognises, and all keys that Stewpot holds, before a model or a log gets it |
| An agent repeats itself without end | It is told, and then stopped. After 3 refusals in a row, the turn pauses. [Limits](limits.md) end the rest |
| An attached PDF or picture attacks the program that reads it | Pictures are not unpacked. PDFs are read by a parser in safe Rust with limits, which is fuzzed. A PDF counts as untrusted |

## Attacks by programs that an agent starts

| Attack | What stops it |
| --- | --- |
| A command reads a closed file in a way that the rules do not see | The sandbox closes it as well. Tests try links, renamed folders, `tar`, `find` and more |
| A command writes outside the project | Only the folders of the call can be written. These cannot be moved or replaced by a link |
| A command sends data out | There is no network unless opened. Named hosts are reached through a proxy; going around it reaches nothing |
| A command reaches a denied host by another way | The proxy judges the name, the address behind it, and each redirect |
| A program of the project has the name of a harmless one | Only programs of the system count as reading. One that is found in the project does not |
| `git status` starts a program that the repository names | Git counts as reading only if its settings are known to be harmless |
| A command leaves something that Git starts later, outside the sandbox | The hooks and settings in `.git` are closed for writing, also those of its working trees and submodules, and `.git` itself where it is a file. So is `commondir`, which could name others; a new one ends the command and is removed. Hooks, checks and servers are held in the same way. Only `write` under `[sandbox]` opens a place in `.git` |
| A command learns a [credential](credentials.md) that it uses | It never gets it. A proxy adds it, for the hosts, methods and paths that you gave |
| Environment variables give a key away | Commands, hooks and servers get a short list of variables. On Linux, those that load code into programs, such as `LD_PRELOAD`, take effect only inside the sandbox |
| A command uses up memory, processes or disk | [Limits](limits.md) end it with all it started. Scratchpads are limited too |
| Nobody notices that the sandbox does not work | Stewpot tries it before use. `auto` and `dangerous` then need your confirmation. The container image does not start |
| Two agents write one file | A write to a file that changed since the session saw it is stopped |
| Work is destroyed | What a call changes is kept, and [Rewind](rewind.md) brings it back. Files that somebody changed since are left alone |
| The record of a session is changed | Each entry holds a hash of the one before. A careless change is noticed. Somebody who can write the files can also make new hashes |

## Attacks by a repository

| Attack | What stops it |
| --- | --- |
| Settings of the project loosen something | Nothing counts before you trust the folder. After that, a project can add allow rules, hooks and servers of its own. It cannot remove your deny rules, choose a looser mode, open the sandbox or name external agents |
| Settings change after you trusted the project | They count as they were then. Of a changed file, only what makes things stricter counts, until you run `stewpot trust` again, which shows the file and asks |
| Its hooks and servers run | Each waits for your approval, which holds for its command and the files it names. When one changes, it waits again |
| It runs something when you [commit](review.md) | Git works in a private folder with plain settings. Hooks, filters and signing programs of the repository do not run |
| It decides where a push goes | Only your own settings of Git count. You see address, branch and commits first, and exactly these are pushed, never by force |
| A key goes along with a push | Every new commit is looked through, not only the last state. A key needs a clear yes |
| It runs something when a [copy](copies.md) is made | No program runs. Hooks, filters and aliases stay behind. Files that are closed are not copied |
| Its [language server](language-servers.md) does harm | It runs in the sandbox, only in folders you trust, without network unless you opened it |

## Attacks by servers, plugins and other agents

| Attack | What stops it |
| --- | --- |
| An [MCP server](mcp.md) on this computer looks around | It runs in the sandbox with a home of its own. It reads what you gave it by name, and reaches the hosts you gave it |
| A server asks you for a password, or leads you to a bad page | Forms that ask for secrets in English are refused. Only `https` pages are offered, with the whole address, and nothing opens by itself |
| A sign-in to a server is stolen | It is kept for one address, and is sent only there. The answer of a sign-in must come from the service that was named before |
| A [plugin](plugins.md) takes more than it said | Its parts run with what the manifest declares, which you saw before you installed it. A plugin cannot allow calls, change the mode or open the sandbox |
| A plugin changes later | Its files are fixed by a hash; a changed plugin does not load. Updates are shown, and installed only when you say so |
| The repository of a plugin attacks | It is never checked out, so nothing of it runs. Links and paths that lead out are refused |
| A WebAssembly part breaks out | It gets the folders that were named, and no network. It runs in a process of its own inside the sandbox |
| A [hook](hooks.md) allows something | A hook can refuse, ask or add text. It cannot allow. One that fails refuses the call |
| A [skill](instructions.md) brings rights along | It is text. A skill that changed since the session began is refused |
| An [external agent](external-agents.md) does something by itself | Stewpot cannot check that beforehand. The sandbox holds it, with a home and a copy of the project of its own. Without a sandbox it does not start, unless you turned that off for this one **(read)** |
| An external agent uses the tools of Stewpot to get around rules | Its calls go through the same rules, limits and masking. It can approve nothing |
| A [remote agent](external-agents.md#remote-agents) gets the task or key of another | They go to the address that you named. Redirects are not followed |
| A program that uses [Stewpot over MCP](mcp-server.md) allows its own work | It has no tool for that, and its client lacks the right. It stays in the folders that you named, and its words count as untrusted |
| A program that speaks A2A goes on with a session of yours | It can only name one that a program began, or one that its token is limited to, and never one in `dangerous` mode |
| Agents or programs start each other without end | At most 3 deep, also across programs. Messages between sessions end after 4 steps |
| A [subagent](subagents.md) does more than its parent | It has the deny rules of the parent, a mode at least as strict, and no other tools |
| An agent that leads others lets something through | It cannot approve what its own rules refuse, nor destructive or publishing calls unless you gave it that, nor risky calls after untrusted content |
| An agent makes a [schedule](schedules.md) | It can only propose one. You are asked in every mode |
| A run at night does more than you allowed | A schedule keeps its rules. Your deny rules of the day of the run count too. `auto` and `dangerous` need a sandbox |
| A [replay](replay.md) does again what the session did outside | It works in a copy without network. Other tools answer from the record |
| An agent sees how an [evaluation](evaluation.md) judges it | Tasks and expected results are closed to it, by rules and by the sandbox |

## Attacks by people

| Attack | What stops it |
| --- | --- |
| A user gets around the [administrator's settings](administrator.md) | They hold for every session, however it is started. If their file is damaged, or others can write it, no session starts |
| Something in Stewpot reaches a host that the administrator closed | One rule is asked for commands and for the connections of Stewpot itself. Without a sandbox, no command starts while there is such a list |
| Telemetry of the administrator is turned off, or watches in secret | Users cannot change it, and each session says that it is on |
| Another user of the service looks into your sessions | Each session has one owner, and others do not learn that it exists |
| Somebody reads files of Stewpot | Files with keys are for your user only. Stewpot refuses a signing key that others can read |
| Somebody between Stewpot and its [storage](storage.md) listens | TLS with a checked certificate is required, except on this computer. A wrong certificate gets no password |
| Speech goes to a place that you did not choose | Only your settings name the program or server for [dictation](dictation.md). You agree to a server first, by name, and its answer goes only into the message box |

## What is proved

The decision whether a call may run is one small function in the policy crate. [Kani](https://model-checking.github.io/kani/) proves the following for every combination of rules, modes and answers, in the
automatic checks and with `cargo kani -p stewpot-policy`:

- A deny rule that matches refuses in every mode, also after somebody said yes.
- A call runs only when the deny rules, the check of what the tool declares, and every hook let it through. One that waited for an answer runs only after a clear yes.
- A hook, and the care after untrusted content, only make a decision stricter.
- A subagent can do nothing that the sessions above it cannot.
- Only you or a client of yours can switch to a less strict mode.

**Not proved:** whether a rule matches a path, or what a command starts. For these there are tests with random input and fuzzing. The sandbox, the rest of Stewpot, and what a model does are not proved either.

## Not tried

- An audit by people outside the project.
- Attacks on real services: tests use servers on the same computer and scripted models. How often a real model gives in to injected text was not measured.
- Whether push services, collectors and sign-in services of others keep to their standards.
- Windows, apart from the parts that need no sandbox.
