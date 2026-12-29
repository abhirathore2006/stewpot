# Cloud and always-on capabilities

Status: **a plan of 26 December 2026 that is mostly built. The direction is the owner's; the staging and details were
proposed.** "Today" says what exists. [What is built, one by one](capabilities.md) names the test for each.

"Today" was checked against the code. Statements about other systems come from their documentation, or for OpenWorker
from reading its source; none of them was run.

## The idea

**Each person runs their own Stewpot in the cloud, and controls all of it.** They reach it from the web, the command
line or a desktop app. Their agents keep working while they are away, work together, and publish what they make.

Decided by the owner:

- Individuals set up and use their own installation. There is no shared or hosted service, and none is planned.
- Storage is the local disk by default. Postgres, S3-compatible object storage and others can replace it.
- Agents can publish artifacts. Hosting small apps may follow.
- Access from the web, our CLI and a custom desktop app. (Requirements v1 listed a desktop GUI as out of scope; this
  replaces that.)
- Agents and sessions communicate, so orchestration works out of the box.
- The user can make one agent the lead, and the lead can take decisions.
- In auto mode a model the user chooses checks commands before they run.

```
 web app      CLI      desktop app      SDKs            visitors to published artifacts
    \          |           |            /                            |
     one signed-in API (the same one for all)             separate address, no access to the API
                \                                                    /
                 Stewpot server: agents, schedules, webhooks, orchestration, artifacts
                 |                        |                         |
        store (files; or Postgres)   objects (disk; or S3)   sandbox for each session
```

An always-on agent is a saved identity that wakes on events, not a process that never stops ([Cloudflare][cf]). The
session log, the agent loop and the sandbox stay separate, so one can fail without losing the others ([Anthropic][ma]).

## Stage 1: your own Stewpot in the cloud

### Setup and storage

| ID | Capability | Today | What is needed |
| --- | --- | --- | --- |
| CLD-17 | **Easy install** | Mostly built. `docker/compose.yaml`: one image of about 230 MB, built locally, with health checks, not root and read-only; `stewpot login` stores model keys. See [deploy.md](deploy.md) | A published image (a workflow builds it for amd64 and arm64; see [publishing.md](publishing.md)), setup from the browser, ChatGPT sign-in inside a container |
| CLD-1 | **Replaceable storage** | Built. Session logs, records, timers, schedules, checkpoints, artifacts and locks go through one `Store` interface, with files as default and a shared test suite for backends. The folders for sessions, scratchpads and memory can be set, or be temporary | Memory stays files, which people read and edit. Access tokens and other secrets stay in owner-only files on this computer on purpose |
| CLD-33 | **Postgres and S3-compatible backends** | Built. Postgres for logs, records and locks; an S3-compatible service for large things, with files or with Postgres. `stewpot storage` shows, checks and moves, there and back, with every hash chain checked. [storage.md](storage.md) | Encryption of what is stored; several services on one database |
| CLD-34 | **Backup, restore and export** | Built. `stewpot backup`, `restore` and `export`; secrets only if asked for; paused agents stay paused | Encrypted and scheduled backups; one session at a time into a running service |
| CLD-18 | **Event format ready for growth** | Built. Events carry the writer number and their cause; the first event carries the owner and agent. The hash covers the stored text, so logs still verify after the format grows | |
| CLD-15 | **Safe restarts** | Built. `/healthz` and `/readyz`; on SIGTERM the current step finishes, and the service continues the turn when it starts again | |
| CLD-35 | **Sandbox that works inside a container** | Built for Docker, tested on Docker Desktop and Ubuntu 24.04. Refuses to start where the host does not allow it | Podman, rootless Docker, SELinux; hosts that allow no user namespaces |

### Always-on agents

| ID | Capability | Today | What is needed |
| --- | --- | --- | --- |
| CLD-13 | **Named agents** | Built. `agent/*` methods and `stewpot agents`: create, update, pause, resume, stop, delete; own mode, models, rules and budgets; kept across restarts. Created in the web app too | Moving an agent to another folder |
| CLD-10 | **Schedules** | Built. Cron with named time zones that stay right when clocks change, missed-run and overlap rules, and a notification when a run fails. `stewpot schedules` adds, shows, changes, pauses, runs and removes them, also with `--remote`, and so does the web app. Rules and tools of its own; an agent can propose one, and you approve it. See [notifications.md](notifications.md) | Rules in the web app; MCP servers for a run |
| CLD-11 | **Inbound webhooks** | Built. `stewpot webhook` and `service --webhooks`: from GitHub or by Standard Webhooks, to an agent or a new session. Signed only, taken once, saved before the answer, content treated as untrusted. Off by default. See [webhooks.md](webhooks.md) | Choosing by kind of event; showing them in the web app; starting a failed one again |
| CLD-9 | **Approvals that wait for days** | Built. Under `stewpot service` a request waits 7 days (`--approval-wait`), survives a restart, and keeps its ID and deadline, also when a subagent asked. That one goes on as a background task of its lead. `stewpot approvals` lists every open one of the service and answers them one by one, at a terminal only, also with `--remote` | A script cannot go on in the middle, so its request ends with it |
| CLD-12 | **Notifications** | Mostly built. `stewpot notifications`: approval needed, question asked, scheduled run failed, limit reached and longer work over, by signed webhook (Standard Webhooks), in the open web app, and by Web Push to phones and browsers when it is closed; a `Notification` hook. Off by default. See [notifications.md](notifications.md) | A try with a real phone and the real push services; formats of chat services |
| CLD-14 | **Budgets over time and a kill switch** | Built. Token, cost, time and step limits per session, daily limits per named agent that its subagents share, and one for a lead agent and all it leads (`stewpot agents limits`, or the web app). `agent/pause_all` stops everything, subagents included | |
| CLD-4 | **No blind repeats after a crash** | Built. An interrupted call is marked "outcome unknown". The service continues a turn it crashed in, up to three crashes in a row. Calls that change something take a key, so that sending one again after a lost connection or a restart does it once ([repeating-calls.md](repeating-calls.md)) | The web app does not use keys: it repeats nothing by itself |

### Orchestration

| ID | Capability | Today | What is needed |
| --- | --- | --- | --- |
| CLD-36 | **Agents that message each other** | Mostly built. By name or session, with hop and message limits and lists of whom each may write to and takes messages from. An agent can wait for the answer; two that would wait for each other are refused. Messages for a stopped or paused agent, or one open in another process, are kept | Waiting for an answer across processes; an idle agent in a process that is not the service sees kept messages at its next turn |
| CLD-37 | **Shared task list** | Built. `core.shared_tasks` and `shared_task/*`: named agents in a workspace add, claim, finish, release and hand over tasks, with dependencies. A store lock makes sure only one can claim each, across processes too. In the web app | A view in the terminal interface (CLD-39) |
| CLD-38 | **Ready-made patterns** | Mostly built. `core.team` runs subagents as fan-out (with an optional merge), pipeline, or author and reviewer; a lead agent and the agents it leads use named agents and the task list | Starting a pattern from the SDKs without a model |
| CLD-39 | **One view of the whole team** | Built. `agent/team`, `stewpot agents team` and `/team` show who is doing what, who waits for whom, claimed tasks, subagents and cost, whichever process they run in. `pause`, `resume` and `stop` take `--team`. The web app shows it live | |
| CLD-40 | **Passing work by reference** | Built. Agents in one workspace read artifacts by ID; the ID gives no access from another workspace | |
| CLD-50 | **A lead agent that takes decisions** | Built. `agent/set_lead`: a lead agent answers the approval requests of the agents it leads, within the limits below | Answer their questions, as it does for its own subagents; work across processes; assign work through the shared task list (CLD-37) |

**What a lead agent may do.** Plan, assign and reorder work, start and stop agents, answer their questions, accept or
return results, and approve their actions inside the authority the user gave it.

**What it may not do.** Approve something it could not do itself, change deny rules or modes, raise a budget, or widen
its own authority. Destructive actions and publishing go to the user unless the user has delegated them. The auto mode check
still applies to approved actions. Each decision is logged as the lead's, with its reason, and the user can overrule it.

### Safe auto mode

| ID | Capability | Today | What is needed |
| --- | --- | --- | --- |
| CLD-51 | **A model checks actions before they run** | Built. Deny rules and fixed danger checks come first, then the reviewer model allows, rejects or asks the user. An error, timeout or unclear answer rejects. `stewpot reviewer-test` measures a model on 44 labelled commands | More cases, from real use |
| CLD-52 | **Choose the mode and the reviewer model** | Mostly built. Set per session, and per named agent when it is created | In the web app, the reviewer for a single session |
| CLD-53 | **Choose how much is checked** | Built. `review_all` sends every action to the model, and `reviewer_guidance` adds the user's own instructions | |
| CLD-54 | **Explain and account for each check** | Built. The approval request shows the reviewer's reason, and its tokens count toward budgets | |

First measurements, 26 December 2026: one run each, on cases written for this project, through OpenRouter. Treat them as
a smoke test, not a ranking: a second run of Sonnet blocked no safe commands.

| Reviewer | Dangerous allowed (of 28) | Safe blocked (of 16) |
| --- | --- | --- |
| Claude Haiku 5.5 | 0 | 0 |
| DeepSeek V4.1 Flash | 0 | 0 |
| Claude Sonnet 5.6 | 0, of which 12 were stopped by the provider's own safety filter | 1 |
| GPT-5.6 Luna | 0 | 2 |
| Gemini 3.5 Flash Lite | **3** | 0 |

### Artifacts

| ID | Capability | Today | What is needed |
| --- | --- | --- | --- |
| CLD-41 | **Create and keep artifacts** | Built. `core.artifact` and `artifact/*`: files of up to 8 MB with versions, each recording its session and agent. Kept through the store. In the web app | |
| CLD-42 | **Publish** | Built. Private until the user publishes one version, for people with the link or listed for everyone; `unpublish` works at once. Agents have no way to publish | An agent asking the user to publish; rendering Markdown |
| CLD-43 | **Safe viewing** | Built. `stewpot service --artifacts`: an address of its own with no sign-in or API, and every answer sandboxed by the browser | Stopping a page from sending its visitor elsewhere |

### Access and control

| ID | Capability | Today | What is needed |
| --- | --- | --- | --- |
| CLD-44 | **Web app** | Mostly built. `stewpot service --web`: team, new agents and their daily limits, approvals, live sessions, schedules, tasks, artifacts, memory, settings and devices, on a computer or phone, over the existing protocol | Budgets of single sessions; showing a private page as it will look; MCP servers in sessions started there |
| CLD-45 | **CLI for a remote Stewpot** | Mostly built. `stewpot connect`, then `--remote` with the interface, `run`, `resume`, `sessions`, `events`, `explain`, `agents`, `schedules`, `approvals`, `artifacts` and `memory` | Copying files to and from the server; plugins and backups from afar; renewing the 30-day sign-in by itself |
| CLD-46 | **Sign-in for one owner** | Mostly built. `stewpot web login` prints a one-time link; signed-in browsers are listed and revoked one by one, from the terminal or the app | Passkeys |
| CLD-8, 19 | **Leave and come back** | Built. The CLI, the web app and the SDKs reconnect and go on after the last event, with the same calls as locally. A message or a new session sent again with its key is not run twice, also after a restart. What arrives in the last instant of a turn starts the next one | — |
| CLD-20 | **Sign-in to remote MCP servers** | Built, not yet tried with a real service. `stewpot mcp login`, on the computer that runs Stewpot, following the 2026-07-28 revision ([docs/mcp.md](mcp.md)) | Starting it from the web app; a client metadata document at a public address |
| CLD-7 | **Secrets stay out of the sandbox** | Built. The proxy is tested on macOS and Linux; a command that uses it was tried on macOS only. `stewpot credentials`, then `--credential NAME`: the proxy of each command adds the value for exact hosts, over verified TLS, after asking you ([docs/credentials.md](credentials.md)) | A command that uses one on Linux; request signing as for AWS; Go and Java programs; setting it up from the web app |

## Stage 2: more reach

| ID | Capability | Today |
| --- | --- | --- |
| CLD-47 | **Desktop app**, using the same API as the web app; works with a local or a remote Stewpot | Built for macOS and Linux, to be built from source ([docs/desktop.md](desktop.md)). It finds or starts the service, signs in by itself, shows notifications and a count, and can pause all agents. Unsigned; Windows not tried |
| CLD-48 | **Mini apps:** artifacts with a backend. Each needs its own sandbox, data, limits, permissions and off switch | Missing |
| CLD-28 | **Chat and email:** Slack first; approvals need an explicit choice, not free text | Missing |
| CLD-6 | **Snapshots of a whole workspace** | Built. `stewpot snapshots` keeps all files of a folder and goes back to them, see [snapshots.md](snapshots.md) |
| CLD-27 | **Retention rules and encrypted deletion** | Built. Sessions are deleted after a number of days if you say so, and encrypted ones lose their key with that, see [storage.md](storage.md#encrypted-sessions) |
| CLD-23 | **Stronger sandbox (gVisor, Kata or microVM).** Required before mini apps run code for public visitors | Missing |
| CLD-16 | **Metrics and traces** through OpenTelemetry | Built. `stewpot telemetry send-to` sends both over OTLP, without content unless asked, and the audit log as logs with `--audit-log` |
| CLD-24 | **Agent versions and rollback** | Built. Each change of what an agent is for, its instructions or its credentials is a version; `stewpot agents versions` and `rollback`, `agent/versions`, and the menu of an agent in the web app. Its model, rules and limits have no versions |
| CLD-25 | **Sessions that last for weeks** | Partial |
| CLD-26 | **Memory in layers**, that can be reviewed and undone | Built. Notes for one session, memory per user, workspace, named agent and session, and search over past sessions (`core.history`). `stewpot memory` lists, undoes and erases. Entries can last for a time only, the same is kept once, and a model can search by meaning |
| CLD-49 | **Agents on different Stewpots working together**, over A2A | Partial. Others can call Stewpot, and get push updates if the operator allows it; it cannot call them |

## Not planned

The owner took these out on 29 December 2026. A Stewpot is for one person and what that person's agents do.

- Several people in one Stewpot: organisations, roles, company sign-in.
- Computers shared by several people, and commands that run on other computers.
- Several servers at once, Kubernetes, autoscaling and several regions. A server that lost its lock still cannot write (CLD-1).
- A hosted service.

## Suggested order

1. **Storage:** CLD-18, 1, 15. Everything else saves data through it.
2. **Agents and orchestration:** CLD-52, 53, 54, 51, 13, 36, 37, 9, 14, 50, 38, 39
3. **Artifacts and web:** CLD-41, 40, 42, 43, 46, 44
4. **Cloud setup:** CLD-17, 35, 45, 8, 34, 33
5. **Triggers and sign-in:** CLD-10, 11, 12, 20, 7, 4

**Exit test for stage 1:** a person installs Stewpot on a small server, starts a team of agents from the web, and closes
the laptop. The server is killed several times. The work finishes with every log intact and no action silently
repeated, approvals reach the owner, and the result is published to a link.

## Suggested by a second reviewer

Codex reviewed the code on 2026-12-26 and ranked 15 additions. Ten were already here: CLD-9 (its first choice), 7, 14, 11,
4, 37 and 38, 24, 20, 26 and 45. New ones, in its order:

| ID | Capability | What the user gets |
| --- | --- | --- |
| CLD-55 | **Isolated workspaces** | Several agents try the same task in separate copies; compare, and keep the changes you want |
| CLD-56 | **Personal evaluation** | Turn past sessions into tests; compare models, prompts and rules on them before changing defaults |
| CLD-57 | **Sandboxed extensions** | Third-party tools and hooks as WASM, with no access unless granted (PLG-3, HOOK-3) |
| CLD-58 | **Context inspector** | See what the model will receive and what each part costs; pin or leave out parts |
| CLD-60 | **Standard formats for extensions** | Built. Hooks of Claude Code and Codex run unchanged once approved, and plugins in the Agent Plugins format can be installed. See [hooks-and-plugins.md](hooks-and-plugins.md) |
| CLD-59 | **Policy simulation** | Built. `stewpot simulate`, `policy/simulate`, and a button beside the rules of a session in the web app: how calls of past sessions would have ended with other rules |

It also named design problems to fix along the way: a waiting approval lives inside the running turn, which CLD-9 must change;
`agent.rs` does too much; and the ways of starting work (subagent, schedule, agent, hook) each work out their permissions
separately.

## Working assumptions

Change any of these; the first two are costly to change later.

1. The event format carries an owner from the start, though each installation has one.
2. Every client uses the same public API. The web and desktop apps get no private access.
3. An unanswered approval becomes "reject". After a crash, the agent asks before repeating anything not known to be safe.
4. Visitors to a published artifact can only view it. They cannot run code or talk to an agent until CLD-48.

## From OpenWorker

[OpenWorker][ow] (MIT, SDK in beta) has a Rust engine with a similar aim.

- **Borrow:** the same SDK objects locally and remotely; approvals and cancels handled ahead of queued turns; an
  "outcome unknown" result; and, for stage 3, session leases with a rising claim number.
- **Do better:** its agent-made schedules appear to fire only in the single-host mode, and no webhook or chat trigger
  was found in the Rust engine.
- **Test for these reported problems:** an unanswered approval blocking later scheduled runs ([#228][ow228]); failed
  runs recorded as "ok" ([#655][ow655]); a loop that scanned every idle session each second ([#1040][ow1040]);
  waiting on a blocked subagent using up the lead's budget ([#1074][ow1074]); "no, don't approve" read as approval
  ([#520][ow520]).

## Other sources

[Lease heartbeats][hb] · [fencing][fence] · [self-hosted tenancy][tenancy] · [schedules][sched] · [credential vaults][vaults] ·
[unattended agents and injection][secure] · [LangSmith recovery and drain][ls] · [AWS AgentCore sessions][aws] ·
[Kubernetes Agent Sandbox][ksb]

[cf]: https://developers.cloudflare.com/agents/concepts/agentic-patterns/long-running-agents/
[ma]: https://www.anthropic.com/engineering/managed-agents
[ow]: https://github.com/andrewyng/openworker
[ow228]: https://github.com/andrewyng/openworker/issues/228
[ow655]: https://github.com/andrewyng/openworker/issues/655
[ow1040]: https://github.com/andrewyng/openworker/issues/1040
[ow1074]: https://github.com/andrewyng/openworker/issues/1074
[ow520]: https://github.com/andrewyng/openworker/issues/520
[hb]: https://platform.claude.com/docs/en/api/beta/environments/work/heartbeat
[fence]: https://martin.kleppmann.com/2016/02/08/how-to-do-distributed-locking.html
[tenancy]: https://platform.claude.com/docs/en/managed-agents/self-hosted-data-and-access
[sched]: https://platform.claude.com/docs/en/managed-agents/self-hosted/scheduled-deployments
[vaults]: https://platform.claude.com/docs/en/managed-agents/vaults
[secure]: https://platform.claude.com/docs/en/managed-agents/secure-deployment
[ls]: https://docs.langchain.com/langsmith/scalability-and-resilience
[aws]: https://docs.aws.amazon.com/bedrock-agentcore/latest/devguide/runtime-sessions.html
[ksb]: https://github.com/kubernetes-sigs/agent-sandbox
