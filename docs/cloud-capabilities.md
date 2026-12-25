# Cloud and always-on capabilities

Status: **proposal, 26 December 2026. Nothing here is approved or built unless "Today" says so.**

"Today" was checked against the code. Statements about other systems come from their documentation, or
for OpenWorker from reading its source; none of them was run. Priorities are a recommendation.

## The idea

An always-on agent is a durable identity that wakes on events, not a process that never stops
([Cloudflare][cf]). The systems studied converge on three parts that can each fail and be replaced alone
([Anthropic][ma]):

```
clients, webhooks, schedules
            |
      API servers (any number, no state)
            |
   durable store: session log, queue, timers      object storage: files, snapshots
            |
      workers (run the agent loop, claim one session at a time)
            |
      one sandbox per session (runs commands, holds no secrets)
```

The local, single-binary mode stays. It uses the same interfaces with files or SQLite behind them.

## Stage 1: one trusted team, self-hosted

| ID | Capability | Today | What is needed |
| --- | --- | --- | --- |
| CLD-1 | **Durable store behind an interface** | Missing. Logs, schedules, tokens and memory are local files | A store interface; local files or SQLite, and Postgres. Same order and hashes on both |
| CLD-2 | **One writer per session, across machines** | Partial. A file lock, on one machine only | A lease with a number that rises on each claim, checked on every append, so a paused worker cannot write late |
| CLD-3 | **Any worker can continue a session** | Partial. Resume from the log works in a new process | Remove state held only in memory, such as pending approvals and message idempotency keys |
| CLD-4 | **No blind repeats after a crash** | Partial. An interrupted call is marked "outcome unknown" | Pass idempotency keys to tools; limit repeated recovery of a turn that keeps crashing |
| CLD-5 | **Remote sandbox** | Missing. The interface only wraps a local command | An interface to start, run, stream, cancel, copy files and stop; a container backend first |
| CLD-6 | **Workspace snapshots in object storage** | Partial. Local checkpoints before edits | Snapshots tied to a position in the log, restored into a new sandbox |
| CLD-7 | **Secrets stay out of the sandbox** | Partial. Host allowlist proxy, no credential insertion | The proxy adds the real credential for approved hosts only |
| CLD-8 | **Start a run and leave** | Partial. Reading events from a position and message idempotency keys work | Idempotent session creation; keys that survive a restart; reconnect tested across servers |
| CLD-9 | **Approvals that wait for days at no cost** | Partial. Approvals expire to "reject", but the turn waits in memory | Store the request, free the worker, re-check policy when answered, send it to a named person or channel |
| CLD-10 | **Schedules that work across servers** | Partial. Cron, missed-run and overlap rules work on one machine | Fire from the shared store; named time zones; tell the owner when a run fails |
| CLD-11 | **Signed inbound webhooks** | Missing | Verify the signature, drop duplicates, queue durably, label the content untrusted |
| CLD-12 | **Outbound webhooks** | Missing | Signed notices for finished, failed and approval needed; retries; protection against internal addresses |
| CLD-13 | **Always-on agents as named objects** | Missing. The planned `agent/*` methods do not exist | Create, pause, resume, stop; own mode, rules, credentials and budget; restart with backoff |
| CLD-14 | **Budgets over time and a kill switch** | Partial. Token, cost, time and step limits per session | Limits per day and per agent; stop everything at once, subagents included |
| CLD-15 | **Safe deploys** | Missing. No health check or clean stop on SIGTERM | Health and readiness checks; stop taking work, then finish or hand over the current step |
| CLD-16 | **Metrics and traces** | Missing. The interface exists with no exporter | OpenTelemetry export without prompt content; queue depth, oldest waiting item, cost |
| CLD-17 | **Production image and Compose file** | Missing. Development image only | Small non-root image, example with Postgres and object storage, tested backup and restore |
| CLD-18 | **Event format ready for growth** | Partial. Versioned protocol, sequence and hash chain | Tenant, project, agent version, claim number and cause on events, even with one tenant |
| CLD-19 | **Same SDK, local or remote** | Partial. SDKs can spawn locally or connect | One session API for both, with automatic reconnect |
| CLD-20 | **Sign-in to remote MCP servers** | Missing | OAuth and stored tokens; hosted agents cannot use local browser sessions |

## Stage 2: many customers

| ID | Capability | Today | What is needed |
| --- | --- | --- | --- |
| CLD-21 | **Organisations, projects and roles** | Partial. Owners and scoped tokens | Enforced on every path, with quotas and rate limits per tenant |
| CLD-22 | **Company sign-in (OIDC)** | Missing | Group-to-role mapping; an agent's schedules stop or move when its owner leaves |
| CLD-23 | **Stronger sandbox (gVisor, Kata or microVM)** | Missing | Belongs in stage 1 if untrusted people or code will run on it |
| CLD-24 | **Versioned agents and rollback** | Missing | Fixed versions of agent and environment; sessions pinned, with a way to migrate them |
| CLD-25 | **Sessions that last for weeks** | Partial. Compaction works; the log is one growing file | Log segments and snapshots that keep the hash chain checkable |
| CLD-26 | **Memory that can be reviewed** | Partial. Entries record their origin | Versions, undo, and rules for what untrusted content may write |
| CLD-27 | **Retention, deletion and audit export** | Missing | Encrypt each session with its own key, so deleting the key deletes the content without breaking the chain |
| CLD-28 | **Chat and email connectors** | Missing | Slack first; verified senders; approvals from chat need an explicit choice, not free text |
| CLD-29 | **Kubernetes (Helm) install** | Missing | Upgrades that do not strand running sessions |

## Stage 3: scale

| ID | Capability | Today |
| --- | --- | --- |
| CLD-30 | **Autoscaling, scale to zero and warm sandboxes** | Missing |
| CLD-31 | **Several regions and data residency** | Missing |
| CLD-32 | **Hosted service: billing, abuse handling, admin console** | Missing |

## From OpenWorker

[OpenWorker][ow] (MIT, SDK in beta) has a Rust engine with a similar aim.

- **Borrow:** session leases with a rising claim number checked on each event commit; workers that pull work; approvals
  and cancels handled ahead of queued turns; an "outcome unknown" result; the same SDK objects locally and remotely.
- **Do better:** its agent-made schedules appear to fire only in the single-host mode, and no webhook or chat trigger
  was found in the Rust engine. Its upgrade guide keeps old worker pools running for old sessions.
- **Test for these reported problems:** an unanswered approval blocking later scheduled runs ([#228][ow228]); failed
  runs recorded as "ok" ([#655][ow655]); a loop that scanned every idle session each second ([#1040][ow1040]);
  "no, don't approve" read as approval ([#520][ow520]).

## Hard to change later

Settle these before building: the event format, who owns a session and how appends work, the line between agent loop
and sandbox, whether a secret may ever enter a sandbox, and the tenant fields in IDs.

## Decisions needed

1. **First user.** Recommended: one trusted team per deployment, with tenant fields in the format from the start.
2. **Store.** Recommended: Postgres and S3-compatible storage. A separate workflow engine would be a second source of truth.
3. **Untrusted code.** If the public can run code on it, CLD-23 moves to stage 1.
4. **Unanswered approvals and unknown outcomes.** Recommended: expire to "reject", and pause and ask before repeating
   anything not known to be safe to repeat.
5. **Self-hosted only, or a hosted service too.** Hosting brings stage 2 forward.

## Suggested order

1. CLD-18, 1, 2, 3 and 4: the store and safe handover
2. CLD-5, 6 and 7: remote sandboxes
3. CLD-13, 10, 9, 14, 11 and 12: always-on agents
4. CLD-8, 15, 16, 17, 19 and 20: operating it

**Exit test for stage 1:** kill workers at every step of a long run. The log must stay one unbroken chain, and no
action with side effects may repeat silently.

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
