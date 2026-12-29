<!-- Copied from the requirements doc https://claude.ai/artifact/8Le8iYMEdZmzt6AwFvGETd on 2026-12-24. The doc is the source of truth. -->
# Agent harness: protocol and capabilities requirements
2026-12-21 · @Abhimanyu

## Purpose and scope
The harness is an embeddable, SDK-first runtime for coding and general-purpose AI agents, written in Rust. This document sets its protocol and capability requirements. Each requirement has an ID; MUST, SHOULD and MAY carry their usual requirement meanings.
Decided on 21 December 2026: the harness is built from scratch, not as a fork, and the first release covers milestones M0 to M3 plus a basic MCP client.
In scope:
- A core library with a versioned client protocol and SDKs for JavaScript/TypeScript, Python and Rust
- A tool system with declared, enforced capabilities, including user-defined tools
- Permission modes (manual, auto, plan, dangerous), a deny list and a reviewer model
- Sandboxing, hooks, plugins, skills, memory and scratchpads
- Client security from the first commit
- MCP client and server support at revision 2026-07-28, with the Skills and Tasks extensions and shared global servers
- Reading configuration and skills written for other harnesses
- Subagents, background tasks and cross-session messaging
- Always-on agents, schedules and timers
- Adapters for AG-UI, A2UI, MCP Apps, A2A and ACP
- Telemetry, audit, replay, resilience and feature-flagged releases
Non-goals for the first release:
- A plugin marketplace
- A desktop GUI (there is one now, see [desktop.md](desktop.md))
- Vector-database memory
- Multi-agent orchestration beyond subagents and messaging
- A Rattle implementation of any component
- Hosting or serving model inference

## Design principles
Every later requirement follows from these eleven rules; where a requirement and a principle conflict, the principle wins.
|ID |Principle |
|P-1 |Library first. The core is an embeddable Rust crate. The CLI, TUI and server use only its public API. |
|P-2 |Protocol is the source of truth. One typed schema defines every method, event and type. SDKs and reference docs are generated from it. |
|P-3 |No private access for built-ins. Default tools, memory and sandboxes implement the same interfaces third parties use. |
|P-4 |Event-sourced sessions. Every step is an event in an append-only log. Resume, fork, replay, audit and telemetry all read that log. |
|P-5 |Headless by default. The core has no UI assumptions. Approvals and questions are requests that a client answers. |
|P-6 |Deny beats allow. The deny list is checked first in every mode. Extensions can tighten policy and can never loosen it. |
|P-7 |Declared is not trusted. A tool’s capability declaration is enforced by the core and the sandbox, not taken on faith. |
|P-8 |Untrusted content is data. Tool output, web pages, MCP results, messages from other sessions and imported config never carry authority. |
|P-9 |External protocols are adapters. MCP, A2A, AG-UI and the rest live outside the core and translate to the internal protocol. |
|P-10 |Platform independent. Linux, macOS and Windows on x86-64 and ARM64 are first-class. Where a sandbox backend is OS-specific, the gap is reported, not hidden. |
|P-11 |Fail closed. A timeout, crash or malformed reply in any policy component counts as a rejection. |

## Architecture
The harness has four layers: clients, one authenticated protocol, a Rust core library, and host services behind interfaces.[EMBED ]
Clients never reach the core directly; every call passes authentication and schema validation first. Inside the core, the policy crate decides every tool call before the tool runtime runs it. External protocols (ACP, AG-UI, A2A) are adapters that sit with the clients and speak the same core protocol as the SDKs.

## Core protocol
Clients drive the harness through one JSON-RPC 2.0 protocol: they call methods, receive an ordered event stream, and answer requests the core sends them. Method and event names below are proposals to be fixed in the schema.
|ID |Requirement |
|PROTO-1 |A single machine-readable schema MUST define all methods, events, requests and types, and MUST be the input for SDK generation. |
|PROTO-2 |The protocol MUST run over stdio and WebSocket, and SHOULD run over HTTP with server-sent events. The in-process Rust API MUST use the same types. |
|PROTO-3 |Client and core MUST negotiate a protocol version and a capability set at connect. Within a major version, changes MUST be additive. |
|PROTO-4 |Receivers MUST ignore unknown fields and MUST be able to skip unknown event types. |
|PROTO-5 |Sessions MUST support create, resume, fork, list and close. A fork MUST start from any earlier event. |
|PROTO-6 |A turn MUST support send, interrupt and steer (a message queued for the next step boundary). |
|PROTO-7 |Events MUST be append-only and carry a per-session sequence number. A client MUST be able to subscribe from any sequence number. |
|PROTO-8 |Several clients MAY attach to one session. All MUST receive the same ordered events. |
|PROTO-9 |Requests from core to client (approval, question, client-side tool call) MUST carry an ID and a timeout. On timeout the default MUST be rejection. |
|PROTO-10 |Mode, policy and configuration changes MUST be methods, and each MUST be recorded as an event with its origin. |
|PROTO-11 |Errors MUST use typed codes and state whether a retry can succeed. |
|PROTO-12 |Network transports MUST require authentication, MUST bind to localhost by default, and SHOULD accept idempotency keys on mutating calls. |

### Methods
|Group |Methods |
|Session |session/create, session/resume, session/fork, session/list, session/close, session/ask |
|Turn |turn/send, turn/interrupt, turn/steer |
|Events |events/subscribe |
|Dictation |dictation/get, dictation/transcribe |
|Themes |theme/list, theme/get |
|Approvals |approval/respond, question/respond |
|Tools |tool/register, tool/list, tool/result |
|Policy |mode/set, policy/get, policy/explain |
|Config |config/get, config/explain |
|Tasks |task/list, task/get, task/start_team, task/cancel |
|Messaging |message/send |

### Event envelope
Every event carries: session ID, sequence number, timestamp, type, the turn and tool-call IDs it belongs to, a provenance label, and trace IDs.

### Event types
- Lifecycle: session.started, turn.started, turn.finished, error
- Model: model.delta, model.message, usage.updated
- Tools: tool.requested, tool.started, tool.output, tool.finished, file.changed
- Policy: policy.decided, approval.requested, approval.resolved, mode.changed
- Extensions: hook.ran, skill.loaded, instructions.loaded, checks.started, checks.finished, setup.started, setup.finished, lsp.diagnostics
- Context: context.compacted, checkpoint.created
- Background: task.updated, message.received, subagent.started, subagent.finished
- On the side: side_question.answered
- UI: ui.block (a typed payload such as A2UI or MCP Apps content)

### Session identity and resume
Every session has one universal ID that every client, adapter and log uses, so a session started anywhere can be resumed from anywhere the caller is authorised.
|ID |Requirement |
|SID-1 |Every session MUST have one universal ID, a UUIDv7, assigned at creation and never reused. |
|SID-2 |The same ID MUST be used by the CLI, all SDKs, service mode, adapters, the event log, the scratchpad, telemetry and the audit trail. |
|SID-3 |session/resume MUST accept the ID from any client with sufficient scope, over any transport. |
|SID-4 |Resuming a session that is already live MUST attach to it. It MUST NOT create a second writer. |
|SID-5 |The ID MUST stay stable across restarts, upgrades, and export and import to another machine. |
|SID-6 |A fork MUST get a new ID and record its parent ID and the event it forked from. A subagent has its own ID linked to its parent. |
|SID-7 |The ID is an identifier, not a credential. Knowing it grants nothing; token scope decides access. |
|SID-8 |Adapters MUST map the universal ID to external identifiers (A2A task and context IDs, ACP session IDs) so resume works through any protocol. |
|SID-9 |The ID SHOULD NOT be sent to MCP servers or remote agents unless configured, since it lets them correlate activity. |
|SID-10 |A resumed session MUST restore its policy snapshot, tool set, feature flags, open tasks, timers and scratchpad. |
|SID-11 |A session in dangerous mode MUST have that mode confirmed again on resume by a client holding the mode scope. |
|SID-12 |Sessions MAY have human-readable names that resolve to the ID. session/list MUST filter by workspace, agent and time. |
|SID-13 |A user MUST be able to ask a session something on the side, also while its agent works. The session’s model answers from what the session knows, without tools. The agent MUST see neither the question nor the answer. Hooks, masking, guardrails and budgets MUST hold as for any request, and the log MUST say what was asked, answered and spent. |

## SDK requirements
The SDK is the product: anything the CLI can do, an SDK user can do with the same calls. The CLI is rebuilt on the SDK as the conformance test for that claim.
|ID |Requirement |
|SDK-1 |The JavaScript/TypeScript and Python SDKs MUST be generated from the protocol schema, and the Rust client crate MUST share its types. |
|SDK-2 |The CLI MUST use only the public protocol. A CLI feature that needs a private call is a defect in the protocol. |
|SDK-3 |An SDK MUST support three embeddings: spawn the core as a subprocess over stdio, connect to a running server, and (Rust only) link in-process. |
|SDK-4 |A caller MUST be able to define a tool as a function plus a schema and a capability declaration. The core calls it back over the protocol. |
|SDK-5 |A caller MUST be able to register hooks, approval handlers and policy callbacks. Callbacks can reject or tighten and cannot grant. |
|SDK-6 |Events MUST be exposed as a typed async stream, with helpers that fold deltas into complete messages. |
|SDK-7 |A caller MUST be able to supply a JSON Schema for the final result. The core validates the output and retries on mismatch within the turn budget. |
|SDK-8 |A caller SHOULD be able to supply out-of-process implementations of the provider, sandbox, memory and reviewer interfaces. |
|SDK-9 |Each SDK MUST ship a test kit: a scripted fake model, recorded-session fixtures and deterministic replay. |
|SDK-10 |SDK major versions MUST track protocol major versions. Every SDK MUST report the protocol version it speaks. |
|SDK-11 |A non-interactive CI mode MUST exist, with exit codes, machine-readable output and no prompts. |

### Languages and isolation
An SDK session starts from nothing: it sees only the tools, servers and configuration its caller passes in.
|ID |Requirement |
|SDK-12 |Three SDKs MUST be first-class: JavaScript/TypeScript (one typed package, usable from plain JavaScript), Python and Rust. |
|SDK-13 |The Rust SDK MUST be a separate client crate with a stable API, distinct from the internal core crates. It supports in-process and out-of-process use. |
|SDK-14 |All three SDKs MUST pass the same conformance suite. |
|SDK-15 |An SDK session MUST NOT load user or project configuration, MCP servers, hooks, plugins, skills, memory or other harnesses’ files unless the caller names each source. A caller MAY name a repository or folder, which loads the configuration found there, such as its MCP server file, subject to the trust rules for imported configuration. |
|SDK-16 |The core MUST NOT return configuration the caller did not supply. MCP server definitions, credentials, host file paths and other sessions stay hidden. |
|SDK-17 |config/get and config/explain MUST be scoped to the caller’s own configuration. |
|SDK-18 |Errors and events sent to an SDK client MUST NOT reveal host configuration or secrets. Folders of the computer outside of the session are named only to clients that may read the configuration, such as a person at the command line. |
|SDK-19 |The administrator-level deny list and security settings MUST still apply to SDK sessions. |
|SDK-20 |Each SDK MUST have a typed function, of the same name, for everything the web and desktop apps do over the protocol. What the apps can do and an SDK cannot MUST be closed on purpose, and listed with the reason. |

## Tool system
Every tool, built-in or custom, is the same object: a schema, a capability declaration and an executor. A custom search or edit tool is therefore a drop-in replacement for the built-in one.
|ID |Requirement |
|TOOL-1 |A tool MUST declare a namespaced name, a description, an input JSON Schema, capabilities and limits. An output schema is optional. |
|TOOL-2 |The harness MUST ship built-in tools for four roles: read, search, edit and shell. They MUST use only the public tool interface. |
|TOOL-3 |A custom tool MAY claim a role and replace the built-in for it. One tool is active per role in a tool set. |
|TOOL-4 |A tool in the edit role MUST return a structured list of file changes (path, hash before, hash after, diff). Checkpoints, diffs and post-edit hooks depend on it. |
|TOOL-5 |Tools MUST reach files, network and processes only through a context object supplied by the core, which checks each access against the declaration. |
|TOOL-6 |Out-of-process and WASM tools MUST run in a sandbox scoped to their declaration. In-process Rust tools are trusted code. |
|TOOL-7 |MCP tool annotations MUST be mapped into capabilities as hints from an untrusted source, never as grants. |
|TOOL-8 |Each agent, subagent and mode MUST have a configurable tool set. Plan mode exposes read-only tools only. |
|TOOL-9 |Tools marked parallel-safe MAY run concurrently. Writers MUST be serialised per path. |
|TOOL-10 |Every tool MUST honour cancellation and a timeout. A long-running tool MUST return a task handle instead of blocking the turn. |
|TOOL-11 |Output over the declared cap MUST be truncated, with the full result stored outside the context and a pointer returned. |
|TOOL-12 |Large catalogues SHOULD load schemas on demand through a tool-search tool. |
|TOOL-13 |Code mode MAY expose tools as typed functions inside a sandboxed script runtime. Each inner call MUST pass the policy pipeline on its own. |
|TOOL-14 |Name and role conflicts MUST resolve by explicit precedence, and config/explain MUST show which tool won. |

### Capability declaration
|Field |Meaning |
|fs_read |Path scopes the tool may read (workspace, named roots, globs) |
|fs_write |Path scopes the tool may write |
|network |Hosts the tool may contact; empty means none |
|exec |Whether it may start processes, and which binaries |
|effect |read_only, mutating or destructive |
|idempotent |Safe to retry after a failure |
|parallel |Safe to run alongside other calls |
|long_running |Returns a task handle |
|secrets |Named credentials it needs from the broker |
|timeout, max_output |Limits the core enforces |

### Ways to define a tool
|Route |Runs in |Suited to |
|Declarative command template |Sandboxed subprocess |Wrapping a CLI, such as a custom grep |
|SDK function (TypeScript, Python) |The host application |App-specific logic |
|MCP server |Its own process or remote |Sharing across harnesses |
|WASM component |Sandboxed runtime |Portable, untrusted distribution |
|Rust trait |The core process |Performance and deep integration |
A declarative definition:

## Permissions, modes and policy
Four modes share one decision pipeline, and the deny list sits above the mode so that no mode, including dangerous, can skip it.

### Modes
|Mode |Allow rule matches |No rule matches |Reviewer model |Deny list |
|Manual |Run |Ask the user |Off |Enforced |
|Auto |Run |Reviewer decides |On |Enforced |
|Plan |Run if read-only |Reject mutating calls |Off |Enforced |
|Dangerous |Run |Run |Off |Enforced |

### Decision pipeline
Every tool call passes these steps in order. The first step that decides ends the pipeline.
- Deny list. A match rejects.
- Capability check. A call outside the tool’s declaration or the active tool set rejects.
- Hooks. A pre-tool hook may reject or narrow the call.
- Allow rules. A match approves.
- Mode fallback. Manual asks, auto reviews, plan rejects mutating calls, dangerous approves.

### Requirements
|ID |Requirement |
|POL-1 |Every tool call MUST pass the pipeline, including each inner call in code mode and every subagent call. |
|POL-2 |The executor MUST accept only an approval token that the pipeline alone can create. |
|POL-3 |The deny list MUST be evaluated first in every mode. A match rejects and nothing overrides it. |
|POL-4 |Deny and allow rules MUST match on: tool name, parsed command (after shell parsing, including nested shells), resolved read and write paths, network hosts, and MCP server and tool names. |
|POL-5 |Path and host denies MUST also be enforced by the sandbox whenever a backend is active. |
|POL-6 |Rules come from system, user, project and session layers. Deny lists are unioned; a lower layer MUST NOT remove a higher layer’s entry. |
|POL-7 |The deny list MUST NOT be changed by the model, a hook, a plugin, a skill, an MCP server, a message or imported config. Imported config MAY add entries. |
|POL-8 |Allow rules MUST apply in manual and auto modes. |
|POL-9 |In manual mode an unmatched call MUST raise an approval request offering allow once, allow for the session, or reject. With no client attached it times out to reject. |
|POL-10 |In auto mode an unmatched call MUST pass static danger checks and then the reviewer model. |
|POL-11 |The reviewer MUST sit behind an ActionReviewer interface with a configurable model. |
|POL-12 |Reviewer input MUST be limited to the user’s requests, the proposed action, its declared capabilities, the working directory and the name of a subagent that acts. It MUST NOT include raw tool output or fetched content. |
|POL-13 |The reviewer MUST return allow, reject or escalate with a reason. A timeout, error or malformed verdict counts as reject; a malformed one, or one lost with the connection, MAY be asked for once more. |
|POL-14 |A rejection MUST be returned to the main model with its reason. After three consecutive rejections the turn pauses and asks the user. |
|POL-15 |Read-only calls MAY skip the reviewer. Calls declared destructive MUST always be reviewed in auto mode. |
|POL-16 |Dangerous mode MUST be enabled only by an explicit user flag or SDK session option. Config files, the model, hooks, plugins and messages MUST NOT enable it. |
|POL-17 |Dangerous mode MUST be marked in every audit event and shown to every client. It does not disable the sandbox. |
|POL-18 |Any actor MAY switch to a stricter mode. Only a user or client MAY switch to a less strict one. |
|POL-19 |Every decision MUST be logged with its deciding source: deny rule, capability check, hook, allow rule, reviewer or user. |
|POL-20 |policy/explain MUST return the decision and the deciding rule for a hypothetical call without running it. |

### Static danger checks
These run before the reviewer in auto mode and reject or escalate without a model call:
- Piping a download into a shell
- Recursive or forced deletion outside the workspace
- Force pushes and history rewrites
- Writes to credential files, shell profiles or the harness’s own config
- Changes to permissions or ownership outside the workspace
- Commands that disable security tooling

## Sandboxing and security
The sandbox is the security boundary that holds when policy logic or the reviewer is wrong; the other controls here limit what reaches it.

### Sandbox
|ID |Requirement |
|SBX-1 |A Sandbox interface MUST support these backends: none, OS-native, container, microVM and remote. |
|SBX-2 |OS-native backends MUST exist for Linux and macOS in the first release. The Windows backend is an open question. |
|SBX-3 |The default profile MUST allow writes only inside the workspace and MUST deny network access except to an allowlist. |
|SBX-4 |Each tool call MUST run under a profile narrowed to that tool’s capability declaration. |
|SBX-5 |Network egress MUST be enforced inside the sandbox or by a proxy the sandbox cannot bypass. |
|SBX-6 |Each tool call MUST have CPU, memory, time and output limits. |
|SBX-7 |Where no backend is available, the harness MUST say so at session start and MUST require explicit acknowledgement before auto or dangerous mode. |

### Security controls
|ID |Requirement |
|SEC-1 |Tools MUST obtain credentials by name from a secrets broker. Secret values MUST NOT enter the model context. |
|SEC-2 |Known secret values MUST be redacted from tool output, logs and telemetry. |
|SEC-3 |Subprocess environments MUST be built from an allowlist, not inherited whole. |
|SEC-4 |All content MUST carry a provenance label: user, system, tool, web, MCP server, other session or imported config. |
|SEC-5 |Once untrusted content is in the context, policy MAY tighten. Calls that combine network access and writes SHOULD then always be reviewed. |
|SEC-6 |An untrusted project MUST NOT load project config, hooks, MCP servers or plugins. |
|SEC-7 |Plugins and imported executables MUST be pinned by version and content hash. A changed hash requires re-approval. Signing SHOULD follow. |
|SEC-8 |The default deny list MUST protect SSH keys, cloud credentials, and the harness’s own config, policy and audit files. |
|SEC-9 |The audit log SHOULD be hash-chained so that tampering is detectable. |

## Client security
Client security is part of the first milestone: no build of the harness, including a debug build, accepts a call that is unauthenticated, out of scope or malformed.
|ID |Requirement |
|CSEC-1 |A threat model covering clients, transports and trust boundaries MUST exist before the first feature commit and MUST be updated with every protocol change. |
|CSEC-2 |Every transport MUST authenticate. Over stdio, trust extends only to the spawning process. Local sockets and pipes are owner-only. Network transports need a token or mutual TLS. |
|CSEC-3 |No build MUST ever open an unauthenticated network listener. |
|CSEC-4 |Any transport that is not loopback MUST use TLS. |
|CSEC-5 |WebSocket and HTTP transports MUST check Origin and Host headers, to block cross-site and DNS-rebinding attacks from a browser. |
|CSEC-6 |Client tokens MUST be scoped. Scopes: read events, send turns, answer approvals, change mode, manage config, manage schedules, administer. |
|CSEC-7 |Tokens MUST default to least privilege, expire, be revocable, and be bound to named sessions or agents. |
|CSEC-8 |An approval response MUST come from a client holding the approval scope, MUST match the request ID, and MUST be single-use. |
|CSEC-9 |Switching to a less strict mode MUST need its own scope, which automation tokens do not get by default. |
|CSEC-10 |Every inbound message MUST be validated against the schema, with size, depth and rate limits per client. |
|CSEC-11 |Secret values MUST NOT be sent to any client. Configuration and events are redacted to the client’s scope. |
|CSEC-12 |A client MUST see only the sessions its token covers. Sessions of different owners are isolated. |
|CSEC-13 |Tool results and hook outputs supplied by a client MUST be treated as untrusted input. |
|CSEC-14 |The client identity MUST be recorded on every event it causes. |
|CSEC-15 |SDKs MUST be secure by default: a clean environment for the spawned core, a private pipe, and no network listener unless asked. |
|CSEC-16 |SDK and core releases MUST be signed, with pinned dependencies and a published bill of materials. |
|CSEC-17 |CI MUST run an authentication and authorisation matrix, protocol-parser fuzzing and origin-check tests from the first commit. A failing security test blocks the merge. |
|CSEC-18 |Protocol changes MUST have a security review, and a vulnerability disclosure policy MUST be published with the first release. |

## Extensibility: interfaces, hooks, plugins and skills
The core exposes twelve interfaces; hooks, plugins and skills are the three packaged ways to use them without writing Rust.

### Extension interfaces
|Interface |Replaces or adds |
|ModelProvider |A model API, including local models |
|Tool |A tool, in any role |
|Sandbox |An isolation backend |
|MemoryStore |Where cross-session memory is kept |
|ContextStrategy |Compaction and retrieval |
|PermissionPolicy |Extra policy checks (tighten only) |
|ActionReviewer |The auto-mode reviewer |
|TelemetrySink |Where traces, metrics and logs go |
|Transport |A client transport for the core protocol |
|SkillSource |Where skills are discovered |
|ConfigSource |A configuration dialect, including other harnesses’ |
|ProtocolAdapter |An external protocol such as A2A or AG-UI |

### Hooks
|ID |Requirement |
|HOOK-1 |Hooks MUST fire on: session start and end, user prompt submitted, before and after a model call, before and after a tool call, before compaction, subagent start and stop, task update, message received, notification, and turn stop. |
|HOOK-2 |A hook MAY observe, reject, narrow a call’s input, or add context. Added context is labelled as hook-provided. A hook MUST NOT grant a permission. |
|HOOK-3 |Hooks MUST be definable as a command (JSON on stdin and stdout), an HTTP or JSON-RPC endpoint, an SDK callback, a WASM component or a Rust function. |
|HOOK-4 |Every hook MUST have a timeout. A failing or timed-out pre-tool hook rejects the call by default. |
|HOOK-5 |Hooks MUST run in a deterministic order: by config layer, then by declaration order. Each run is logged as hook.ran. |
|HOOK-6 |Hook input and output MUST be part of the protocol schema. |
|HOOK-7 |Event names SHOULD follow the vocabulary Claude Code and Codex share, so hooks written for them import without translation. Built: see [hooks-and-plugins.md](hooks-and-plugins.md). |

### Plugins
|ID |Requirement |
|PLG-1 |A plugin MUST be a bundle with a manifest listing what it contributes: tools, hooks, skills, MCP servers, subagents, commands and adapters. |
|PLG-2 |The manifest MUST declare the capabilities the plugin needs. The user approves them at install and the core enforces them. For the Agent Plugins format, which has no such field, they are worked out from the content. Built. |
|PLG-3 |Four tiers MUST be supported: declarative, out-of-process, WASM and in-process Rust. |
|PLG-4 |Plugins MUST be enabled or disabled per user, project and session. |
|PLG-5 |The plugin API MUST be versioned. An incompatible plugin is refused with a clear error. |
|PLG-6 |Every part a plugin brings MUST be data, a program in the sandbox, or a page in a frame of its own. Code of a plugin MUST NOT run inside Stewpot. |
|PLG-7 |A plugin MUST NOT allow a call, answer an approval, change a mode, widen a sandbox or replace the reviewer, whatever it declares. A session it starts MUST NOT have more than the plugin. Its words MUST NOT count as the user's, also for the reviewer. |
|PLG-8 |Installing a model provider, external agent, theme or memory MUST change nothing until the user or the administrator chooses it. |
|PLG-9 |The locks and lists of the administrator MUST hold for every kind of part. The administrator MUST be able to allow, require and forbid plugins, and to turn them off. |
|PLG-10 |An approval MUST cover the exact content. It MUST be compared when a plugin is loaded and when a program of it starts. An update that wants more MUST ask again, and the old version stays if it is refused. A plugin of the same name from elsewhere is another plugin. |
|PLG-11 |A part that is not there any more MUST NOT be replaced silently. A session whose model came from it stops with an error. |
|PLG-12 |A plugin MUST be able to bring themes, as colours and not as CSS, for the web app, the desktop app and the terminal. One that cannot be read is refused. |
|PLG-13 |A plugin, the user and a trusted project MUST be able to bring commands, which work in every client. |
|PLG-14 |A plugin MUST be able to bring model providers, external agents, guardrails, checks and language servers. |
|PLG-15 |A plugin MUST be able to bring a program that starts with Stewpot or when it is first used, is watched and started again, and speaks the client protocol. What it may ask for is a list of its own, enforced for each call. |
|PLG-16 |Such a program MUST be able to serve commands, notification channels, tools, hooks, model providers, speech to text, telemetry, memory and views. |
|PLG-17 |A plugin MUST be able to declare settings. A secret MUST go only to its declared hosts, and not to the program. |
|PLG-18 |A plugin MUST be able to bring panels: as data that every client draws, and as pages in a sandboxed frame with an origin of its own and no network. Approvals MUST be drawn by Stewpot alone. |
|PLG-19 |Plugins MUST be installable from a folder, a git repository and a catalogue, with the commit and hash kept. A signature, if there is one, MUST be checked. Updates MUST NOT install by themselves. |
|PLG-20 |All of it MUST be there in the command line, the web app, the desktop app and the three SDKs, and a plugin MUST be possible to make, check and try with Stewpot's own commands. |

### Skills
|ID |Requirement |
|SKL-1 |Skills MUST use the Agent Skills format: a folder with a SKILL.md whose frontmatter gives a name and a description. |
|SKL-2 |Only a skill’s name and description enter the context by default. The body loads when the skill is used, and a skill.loaded event records it. |
|SKL-3 |Skills MUST be discoverable from local folders, plugins and MCP servers through one SkillSource interface. |
|SKL-4 |Unknown frontmatter fields MUST be preserved and reported, not dropped. |
|SKL-5 |A skill MUST NOT grant permissions. Scripts bundled with a skill run as ordinary tool calls through the policy pipeline. |
|SKL-6 |Each skill MUST carry its origin and a content hash. Skills from MCP servers require per-server opt-in. |

## MCP support
The harness targets MCP revision 2026-07-28 with the Tasks and Skills extensions, as both client and server. “MCP 2.0” is an informal label for Skills over MCP, Tasks, Elicitation and File Uploads; the protocol itself is versioned by date (specification, changelog).
|Piece |Status in the spec |Identifier |
|Core revision |Stable |2026-07-28 |
|Tasks |Final extension |io.modelcontextprotocol/tasks |
|Skills over MCP |Final extension |io.modelcontextprotocol/skills |
|Elicitation |Core feature |Part of the core revision |
|File Uploads |Experimental extension |Not yet fixed |

### Client
|ID |Requirement |
|MCP-1 |The client MUST implement 2026-07-28: stateless requests carrying protocol version and client capabilities in _meta, and server/discover. |
|MCP-2 |The client MUST support stdio and Streamable HTTP transports. |
|MCP-3 |The client MUST fall back to the handshake-based 2025-11-25 revision for servers that have not moved, and SHOULD support older ones. |
|MCP-4 |The harness MUST NOT depend on Roots, Sampling or Logging, which 2026-07-28 deprecates. |
|MCP-5 |A result with resultType input_required MUST be routed to the client as a question or approval request, then retried with the answer. |
|MCP-6 |Each MCP extension MUST be a separate module negotiated per server, so new extensions do not change the core. |
|MCP-7 |Every MCP tool call MUST pass the policy pipeline. Server and tool names are matchable in deny and allow rules. |
|MCP-8 |Authorization MUST follow the spec, including issuer validation. Tokens live in the secrets broker. |
|MCP-9 |OpenTelemetry trace context MUST be propagated in _meta so traces span the harness and its servers. |
|MCP-10 |Server entries MUST record transport, command or URL, an enabled-tools filter and a trust level. |

### Tasks
|ID |Requirement |
|MCP-11 |A task handle MUST be written to the session event log when it is created, so the task survives a restart. |
|MCP-12 |A scheduler MUST poll open tasks and emit task.updated events. Polling MUST NOT block the turn. |
|MCP-13 |Mid-flight input requests and cancellation MUST be supported. |
|MCP-14 |MCP tasks, the harness’s own background jobs and subagents MUST share one task abstraction in the client protocol. |

### Skills over MCP
|ID |Requirement |
|MCP-15 |Server-published skills MUST load through the SkillSource interface and behave like local skills. |
|MCP-16 |Server skills are untrusted instructions. They MUST require per-server opt-in and MUST show their origin. |
|MCP-17 |A skill whose content hash changes MUST be re-approved before use. |

### Other
|ID |Requirement |
|MCP-18 |A page that an MCP server brings for a result (MCP Apps) SHOULD reach every client that can show one. The result says that there is a page, and its text stays for all others. |
|MCP-19 |File Uploads MAY be implemented behind a flag while it remains experimental. |
|MCP-20 |The harness SHOULD run as an MCP server, exposing session start and control as tools and long runs as Tasks. |

### Global servers and shared instances
A global server is defined once at user or system level and is available to every session. By default one running instance serves all of them through a broker, and sharing can be switched off per server.
|ID |Requirement |
|MCP-21 |Servers MUST be definable at system, user, project and session scope. A user-scope (global) server is available to every session of that user with no per-project configuration. |
|MCP-22 |A global server MUST default to one shared instance. Each server MUST have an instance setting, shared or per_session, that turns sharing off. |
|MCP-23 |A broker MUST own shared instances: start on first use, count references, shut down after a configurable idle period, and restart with backoff after a crash. |
|MCP-24 |The broker MUST multiplex sessions over one connection, rewrite request IDs, and route results, progress and input requests only to the originating session. |
|MCP-25 |Task handles, state handles and cached results MUST be bound to the session that created them. Another session presenting one is refused. |
|MCP-26 |An instance MUST be shared only among sessions with the same owner, credentials and server configuration. Any difference starts a separate instance. |
|MCP-27 |Every call through a shared instance MUST still pass the calling session’s own policy pipeline and tool filter. |
|MCP-28 |A server whose configuration refers to session-specific values (working directory, workspace paths) MUST run per session. The harness SHOULD warn when a shared server speaks a legacy stateful revision. |
|MCP-29 |Per-server concurrency limits and fair queuing MUST stop one session from starving the others. |
|MCP-30 |A configuration change MUST start a new instance and drain the old one. A crash MUST surface as an event in every session using the server. |
|MCP-31 |The broker runs in service mode, or is started by the first session that needs it. If no broker is available, servers fall back to per-session instances with a notice. |
|MCP-32 |SDK sessions get no global servers unless the caller names them (SDK-15). |
|MCP-33 |Clients MUST be able to list servers with scope, instance mode, state and attached session count, limited to what their token covers. |

## Cross-harness compatibility
The harness reads skills and configuration written for other harnesses through read-only adapters, and never writes into their folders. Text imports load once a project is trusted; anything executable arrives disabled until the user approves it.

### Locations to read
|Ecosystem |Item |Location |
|Shared |Skills |.agents/skills/, ~/.agents/skills/ |
|Shared |Instructions |AGENTS.md |
|Claude Code |Skills |.claude/skills/, ~/.claude/skills/ |
|Claude Code |Instructions |CLAUDE.md |
|Claude Code |Path-scoped rules |.claude/rules/*.md |
|Codex |Skills |.agents/skills/ in every directory up to the repo root, /etc/codex/skills |
|Codex |Config |.codex/config.toml, ~/.codex/config.toml |
|Codex |Hooks |hooks.json beside each config layer, or [hooks] in config.toml |
|Cursor |Skills |.cursor/skills/, ~/.cursor/skills/ |
|Cursor |Rules |.cursor/rules/*.mdc and *.md, legacy .cursorrules |
|Cursor |MCP servers |.cursor/mcp.json, ~/.cursor/mcp.json |
|Cursor |Hooks |.cursor/hooks.json, ~/.cursor/hooks.json |
Paths come from the Codex configuration docs and two cross-agent guides (dev.to, cubic.dev).

### Normalised model
Every adapter translates into seven internal types: instructions, path-scoped rules, skills, MCP server definitions, hooks, permissions, and subagents or commands.

### Requirements
|ID |Requirement |
|XH-1 |Each ecosystem MUST be a separate ConfigSource adapter, shipped as a plugin, and individually switchable. One setting MUST turn all imports off. |
|XH-2 |Adapters MUST be read-only. The harness’s own config folder always takes precedence. |
|XH-3 |Precedence MUST be: own config, then .agents/, then vendor folders in a user-set order; project before home. |
|XH-4 |The same item found in several folders MUST be loaded once, keyed on resolved path and content hash. |
|XH-5 |Skill discovery MUST walk from the working directory up to the repo root, as Codex does. |
|XH-6 |Vendor-specific fields MUST be preserved and reported. Examples: Cursor’s paths, Claude Code’s disable-model-invocation, Codex’s agents/openai.yaml. |
|XH-7 |Path-scoped rules MUST load when the agent touches a matching path, honouring each dialect’s glob field. |
|XH-8 |Instructions, rules and skills MUST load only after the project is trusted, each labelled with its origin. |
|XH-9 |Imported hooks and MCP servers MUST arrive as disabled proposals. The user approves each once; a changed hash needs re-approval. |
|XH-10 |Imported permissions MUST only tighten. A foreign file MUST NOT add an allow rule or change the mode. |
|XH-11 |Claude Code and Codex hooks SHOULD map directly. Cursor hooks need event-name and input translation. Unsupported events MUST produce a warning. |
|XH-12 |config/explain MUST list every imported item, its origin, and every item skipped with the reason. |

## Models, context and memory
Model access, context assembly and memory are each behind an interface, and all three are deterministic functions of the event log plus configuration.

### Models
|ID |Requirement |
|MDL-1 |ModelProvider MUST normalise streaming, tool calling, reasoning content, image input, token usage and cache control across providers. |
|MDL-2 |Separate models MUST be configurable for the main agent, the reviewer, compaction and each subagent. |
|MDL-3 |Providers MUST retry transient and rate-limit errors with backoff, and MUST support an ordered fallback chain. |
|MDL-4 |Local and OpenAI-compatible endpoints MUST be supported. |
|MDL-5 |The prompt MUST be ordered to keep a stable cacheable prefix. A change that breaks the cache SHOULD be reported in usage.updated. |
|MDL-6 |Clients MUST be able to list the models of the providers. The lists are other computers' words: they MUST be limited, and a provider that gives none MUST be named with the reason. |

### Context
|ID |Requirement |
|CTX-1 |The assembled context for any step MUST be reproducible from the event log and MUST be inspectable through the protocol. |
|CTX-2 |Compaction MUST run at a configurable threshold through the ContextStrategy interface and emit context.compacted. |
|CTX-3 |Compaction MUST keep user instructions, open tasks and the list of changed files. The original events stay in the log. |
|CTX-4 |Tool results over a size threshold MUST be stored outside the context with a pointer the agent can read. |
|CTX-5 |Hard budgets MUST exist for tokens, cost, wall time and turns, per session and per subagent. Reaching one stops the run with an event. |
|CTX-6 |Instruction files MUST load with a provenance label and a size cap. |
|CTX-7 |In a trusted project an agent MUST get the AGENTS.md of a subfolder once, when it first reads or changes something there, under the deny rules and masking of any file and limited in size, one by one and together. A changed one MUST be given again, but never one that the agent may have written, that may hold untrusted content, or that belongs to another repository. No link MUST lead out. |

### Memory
|ID |Requirement |
|MEM-1 |The default MemoryStore MUST be plain files plus search, with user, project and session scopes. |
|MEM-2 |A memory write MUST be a tool call that passes the policy pipeline and records its origin. |
|MEM-3 |Users MUST be able to list, edit and delete memory. |
|MEM-4 |Memory is data. It MUST NOT change policy, mode or permissions. |
|MEM-5 |Content derived from untrusted sources MUST keep its label when written to memory, and SHOULD need approval in manual mode. |
|MEM-6 |Secrets MUST NOT be written to memory. |

### Scratchpads
A scratchpad is a session’s working space for agent scripts, intermediate files and notes. It lives outside the workspace, so experiments never land in the repository.
|ID |Requirement |
|SCR-1 |Each session MUST have a scratch directory keyed by its session ID, outside the workspace, exposed to tools as the named root scratch. |
|SCR-2 |The scratch root MUST be writable inside the default sandbox profile. Commands start in the workspace, since most are about the project, and are told where the scratchpad is. Code mode has files only through the file tools and their rules, also those in the scratchpad. |
|SCR-3 |A script in the scratchpad runs only as an ordinary tool call through the policy pipeline. Writing a script there grants nothing. |
|SCR-4 |Each scratchpad MUST include a notes file the agent can read and update, which survives compaction. |
|SCR-5 |The scratchpad MUST persist across resume. A fork gets a copy. |
|SCR-6 |Scratch files MUST NOT appear in workspace diffs, checkpoints of the repository or commits. |
|SCR-7 |A subagent MUST have its own scratchpad, which its parent MAY read. Files pass between sessions by reference (MSG-8). |
|SCR-8 |Named scratchpads shared by several sessions MAY exist. Each session needs explicit permission to join one. |
|SCR-9 |Size and file-count quotas MUST apply. A retention period after session close MUST be configurable, with cleanup at startup. |
|SCR-10 |Scratch content enters the context only when the agent reads it, and content from untrusted sources keeps its label. |
|SCR-11 |Clients MUST be able to list and read a session’s scratchpad within their token’s scope. |

## Subagents, background tasks and cross-session messaging
Subagents, background work and messages between sessions share two mechanisms: a single task abstraction and a per-session mailbox. Sessions exchange messages and artifacts, never context.

### Subagents
|ID |Requirement |
|SUB-1 |A subagent MUST be a session of its own, a child of the one that started it, with its own context, tool set, model and budget. It returns a summary and artifacts to its parent. |
|SUB-2 |A subagent’s policy MUST NOT be looser than its parent’s. It inherits the deny list, and its mode is at most as permissive. |
|SUB-3 |Subagents MUST be definable declaratively (name, description, prompt, tools, model). |
|SUB-4 |Nesting depth and fan-out MUST be limited by configuration. |
|SUB-5 |Parallel subagents that edit the same repository SHOULD each work in a separate git worktree. |
|SUB-6 |Events of a subagent MUST link to the parent turn so a client can follow the whole tree. |
|SUB-7 |Clients MUST show subagents with the session they belong to, and let the user follow one while it works and read it after it has ended. |
|SUB-8 |The user and the parent MUST be able to write to a subagent that works, which it reads at its next step, and to go on with one that has ended, with its context. Only who asked gets the answer. What it may do is worked out anew from its parent each time. |
|SUB-9 |A lead agent MAY answer a question of its subagent or leave it to the user. The user’s answer MUST count first, and an answer of a model MUST NOT be taken for the user’s words. |

### Background tasks
|ID |Requirement |
|TASK-1 |One task type MUST cover MCP tasks, long shell commands, subagents and scheduled work. |
|TASK-2 |A task MUST have an ID, a kind, a state (working, input required, completed, failed, cancelled), progress and a result pointer. |
|TASK-3 |Tasks MUST persist in the event log. After a restart each is resumed or reported as lost, never silently dropped. |
|TASK-4 |A task’s completion MUST be delivered at the next step boundary and MAY wake an idle session. |
|TASK-5 |Clients MUST be able to list, inspect and cancel tasks. |

### Cross-session messaging
|ID |Requirement |
|MSG-1 |Each session MUST have an address. message/send appends a message.received event to the recipient’s log. |
|MSG-2 |Messages MUST be delivered at step boundaries and MUST NOT interrupt a running tool. |
|MSG-3 |Delivery MUST be at-least-once with message IDs for de-duplication, ordered per sender. |
|MSG-4 |Local sessions MUST use an in-process broker. Remote peers use A2A. Parent and subagent use the same path. |
|MSG-5 |A message is untrusted input labelled with its sender. It MUST NOT change the recipient’s mode, permissions or deny list. |
|MSG-6 |Sending and receiving MUST be permissions, with an allowlist of peers per session. |
|MSG-7 |Hop counts and a per-session message budget MUST prevent loops between agents. |
|MSG-8 |Sessions MUST share data by passing files or named artifacts by reference. |
|MSG-9 |Remote peers MUST be authenticated. A2A agent card signatures MUST be verified when present. |

## Always-on agents, scheduling and timers
An always-on agent is a session owned by a service process instead of a terminal. Schedules and timers are the two ways it, or any session, acts later. Protocol methods for this section are agent/*, schedule/* and timer/*.

### Always-on agents
|ID |Requirement |
|AON-1 |A service mode MUST host many sessions, keep them alive across client disconnects, and install as an OS service on Linux, macOS and Windows. |
|AON-2 |A supervisor MUST restart a crashed agent with backoff, resume it from its event log, and expose a health check. |
|AON-3 |A session MUST be startable or wakeable by a trigger: a schedule, a timer, an inbound message, a task completion, a webhook or an adapter event. |
|AON-4 |Trigger content is untrusted input unless it comes from an authenticated owner. |
|AON-5 |An unattended agent MUST declare its mode at deployment. Unanswered approvals time out to rejection and MAY be routed to a named client or channel. |
|AON-6 |Dangerous mode on an unattended agent MUST require an active sandbox. |
|AON-7 |Per-period budgets (tokens, cost, actions per day) MUST pause the agent and notify its owner when reached. |
|AON-8 |Each agent MUST have its own credentials from the secrets broker and its own rules. The audit trail attributes every action to the agent and the trigger. |
|AON-9 |Any agent MUST be pausable and stoppable at once through the protocol. |
|AON-10 |A long-lived agent SHOULD handle each trigger in a bounded context, using compaction and memory for continuity. |
|AON-11 |Chat-platform connectors MAY be provided as adapters outside the core. |

### Scheduling
|ID |Requirement |
|SCH-1 |Schedules MUST support one-shot times, fixed intervals and cron expressions, each with an IANA time zone. |
|SCH-2 |Schedules MUST be persisted and survive restarts. |
|SCH-3 |Each schedule MUST have a missed-run policy (skip, run once, run all) and an overlap policy (skip, queue, replace). Defaults: run once, skip. |
|SCH-4 |A firing MUST either start a fresh session or resume a named one, as configured. The stored prompt is a complete instruction. |
|SCH-5 |Clients MUST be able to create, list, update, delete and run a schedule now. |
|SCH-6 |An agent creating a schedule is a tool call. It MUST pass the policy pipeline and record who asked for it. |
|SCH-7 |A schedule MUST store the mode, tool set and rules it was created with. A run MUST NOT be looser than its creator was. The current deny list always applies. |
|SCH-8 |If the service is not running, creating a schedule MUST fail with a clear error instead of being accepted. |
|SCH-9 |Next fire time and run history MUST be visible. Failed runs notify the owner. |

### Timers
|ID |Requirement |
|TMR-1 |Every command and tool call MUST have a timeout: a declared default, with a per-call override up to a configured maximum. |
|TMR-2 |On timeout the whole process tree MUST be killed and the result MUST say it timed out. |
|TMR-3 |Deadlines MUST be settable on tasks, turns and sessions, and an idle timeout on sessions. |
|TMR-4 |A timer tool MUST let the agent ask to be woken after a duration or at a time, with a note. |
|TMR-5 |A fired timer MUST arrive as a timer.fired event at a step boundary and MAY wake an idle session. |
|TMR-6 |Timers MUST be durable. One that expired during downtime fires once at restart. |
|TMR-7 |Durations MUST use a monotonic clock. Absolute times use the wall clock and tolerate clock changes. |
|TMR-8 |Clients MUST be able to list and cancel timers. Count and maximum duration per session MUST be limited. |

## External protocol adapters
Each external protocol is a separate adapter crate that translates to the core protocol, so the core depends on none of them and any can be replaced as the protocols change.
|Protocol |Connects |Harness role |
|ACP |Agent and code editor, or agent and agent |Server and client |
|A2A 1.0 |Agent and agent |Server and client |
|AG-UI |Agent and frontend application |Event server |
|A2UI |Agent-generated UI components |Emits payloads |
|MCP Apps |UI shipped by an MCP server |Host that forwards payloads |
A2A reached version 1.0.0 on 12 March 2026, with a 1.0.1 patch on 26 May 2026 (A2A specification). AG-UI covers communication with a frontend and A2UI covers generated components; they are complementary (CopilotKit overview).
|ID |Requirement |
|ADP-1 |Every adapter MUST implement ProtocolAdapter and MUST use only the public client protocol. |
|ADP-2 |The core MUST build and run with no adapter present. |
|ADP-3 |An ACP server adapter SHOULD ship first, to give editor integrations without per-editor work. |
|ADP-4 |The A2A adapter SHOULD target version 1.0, publish an agent card at /.well-known/agent-card.json, and map sessions and background tasks to A2A tasks. |
|ADP-5 |As an A2A client, the harness SHOULD reach remote agents either as a tool or as a messaging peer. |
|ADP-6 |The AG-UI adapter MAY map the event stream to AG-UI events over server-sent events or WebSocket. |
|ADP-7 |A2UI content MUST travel as typed ui.block events, and pages of MCP Apps as MCP-18 says. A client that cannot render one falls back to its text form. |
|ADP-8 |Approval and question requests MUST carry through every adapter: an interactive event in AG-UI, an input-required state in A2A, a permission request in ACP. |
|ADP-9 |Adapters that listen on a network MUST authenticate callers. Content from remote agents is untrusted input. |
|ADP-10 |Each adapter MUST pin the protocol version it implements and SHOULD run the protocol’s conformance kit where one exists. |
|ADP-11 |As an ACP client, the harness SHOULD run other coding agents that are installed on the computer, such as Claude Code, Codex, Gemini CLI, Goose and OpenCode, as subagents and as members of a team. |
|ADP-12 |What such an agent asks for over the protocol (permissions, files, terminals) MUST go through the policy pipeline. What it does by itself MUST be held by the sandbox and its own copy of the project, and the user MUST be told which of the two applies. |
|ADP-13 |Only the user and the administrator MAY say which external agents can be started or called. A project or a model MUST NOT add one. A plugin MAY bring one, which MUST stay off until the user or the administrator turns on that one. |
|ADP-14 |The harness MUST NOT read, copy or send the sign-in of another agent's program. That program signs in by itself, by the rules of its maker. |
|ADP-15 |An external agent on this computer SHOULD get a small set of the harness's own tools: memory, subagents, messages, shared tasks and questions to the user. Each call MUST pass the same checks as a call of the harness's own agent. Tools that approve, commit or change settings, rules, mode or sign-ins MUST NOT be among them. The user and the administrator MAY take tools away for each agent; a project MAY only take them away; remote agents MUST get none. |
|ADP-16 |Such a call MUST belong to one session, end with it, and carry no more rights than it. The way to the tools MUST NOT need a network or a secret in the sandbox, and MUST be closed to other sessions. |
|ADP-17 |An external agent MUST NOT approve a request, also not of an agent it leads. Subagents it starts MUST work in their own copies. |
|ADP-18 |Memory that an external agent saves, or an agent that works for one, MUST name it, MUST be marked as untrusted and MUST NOT be put into the prompt of a session. Such an agent MUST NOT change entries of others or write to the user scope, and reads that scope only if the user says so. |
|ADP-19 |Questions of an external agent MUST be shown as its own, MUST be limited in number, and MUST NOT ask for passwords or keys. Its questions and approval requests MUST reach the notifications. |

## Settings
One file for the user and one for the administrator. The program that people run enforces them; a program they built themselves does not.
|ID |Requirement |
|CFG-1 |What a user sets MUST be in one file, `config.toml` in Stewpot’s folder in their home. Settings that earlier versions kept elsewhere MUST be moved without losing any. |
|CFG-2 |Commands that change that file MUST keep the user’s comments and order. |
|CFG-3 |Keys and values of headers MUST NOT be in it. It names them. |
|CFG-4 |An administrator MUST be able to have a file that holds for everybody on the computer, at one fixed place. No option, variable, folder or client MUST be able to name another. |
|CFG-5 |That file MUST count only when nobody but the administrator can change it, its folders or the links to it. If it is there but is not protected, cannot be read or has a mistake, no session starts, and the reason is said. |
|CFG-6 |The administrator MUST be able to say for every setting, in one way, whether it is a default, locked, or a limit that users can only make stricter. |
|CFG-7 |What is locked or limited MUST hold for every way to start or continue a session. |
|CFG-8 |A command MUST show every setting that counts, where it comes from and whether it is locked. |
|CFG-9 |A command MUST check an administrator’s file before it is put in place. |
|CFG-10 |The web app MUST show every setting that counts, where it comes from and whether it is locked, without words to mask, commands, addresses with keys, or other secrets. |
|CFG-11 |Settings MUST be changed from the web app only by a person: with a code made on the computer that runs Stewpot, for one browser and a short time. No method of the protocol, token, agent, tool, plugin or adapter MUST be able to. |
|CFG-12 |Only settings on a fixed list MUST be changeable there, and only in the user’s own file. None MUST start a program or name a file or folder. What the administrator holds MUST be refused by the service. A change that protects less MUST say what no longer holds and need a yes to that. |
|CFG-13 |A change MUST keep comments, order, everything else in the file and its mode, and MUST NOT be written through a link, over a file that changed since it was shown, or when the result has a mistake. |
|CFG-14 |Folders MUST follow the XDG convention for a user who asks for it, and stay in ~/.stewpot for one who has that. Secrets, trust and sessions MUST be where only the user can read them, and every folder that could count MUST be closed to agents. Settings in two such places MUST be an error, not a guess. |

## Sensitive information
Credentials that Stewpot was given are hidden already (SEC-2). This is about what nobody told it of: a key in a file, a customer's address in a log.
|ID |Requirement |
|MSK-1 |Common forms of credentials MUST be recognised without being told of them, in everything that is stored, shown or sent. |
|MSK-2 |Personal and payment data SHOULD be recognised: email addresses, phone numbers, card numbers, bank accounts and national IDs. Each kind MUST be selectable, and numbers with a checksum MUST be checked with it. |
|MSK-3 |The user and the administrator MUST be able to add patterns and words of their own. |
|MSK-4 |For each kind the action MUST be selectable: hide it, put a stand-in for it whose value only this computer knows, refuse, or only report. |
|MSK-5 |It MUST be selectable where this holds: what the model provider gets, what is stored and shown, telemetry, and what goes to tools and servers outside. |
|MSK-6 |What was hidden MUST be counted by kind and never repeated. A command MUST show what would be hidden in a text or a past session. |

## Guardrails
Rules decide which calls may run (POL). Guardrails look at the content: what goes in, what tools bring and what comes out.
|ID |Requirement |
|GRD-1 |Guardrails MUST be configurable in one place, for four moments: a request, a tool call, a tool's result and the final answer. |
|GRD-2 |A guardrail MUST be able to look for words and patterns, for sensitive information (MSK) and for sizes, ask a model a question in plain words, or run a program. |
|GRD-3 |A guardrail MUST be able to refuse, ask a person, hide the found part, or only report. One that fails MUST count as refusing, unless it only reports. |
|GRD-4 |The administrator's guardrails MUST hold for every session, and nobody below may loosen them. A project MAY only add stricter ones. |
|GRD-5 |Every decision of a guardrail MUST be in the log with its name. A command MUST try guardrails on a text or a past session without running anything. |

## Pictures and PDFs in a request
What the user adds to a message, by paste, drop or path.
|ID |Requirement |
|ATT-1 |A user MUST be able to add pictures and PDFs to a message in the terminal, on the command line, in the web app and through the SDKs, to see what is added, and to take it out again. |
|ATT-2 |The engine MUST check number, bytes, pixels and pages, whatever the client did. The type MUST be decided by the content. SVG and HTML MUST NOT count as pictures. |
|ATT-3 |Data hidden in a picture, such as the place it was taken, MUST be removed before it is stored or sent. |
|ATT-4 |Reading a PDF MUST be bounded in time and memory, and MUST NOT run anything in it. |
|ATT-5 |A path MUST be read by the client the user sits at, under the rules that close files to reading, and the user MUST see that a pasted path becomes a file. A model MUST NOT be able to attach one. |
|ATT-6 |A model MUST get a file as it is when it takes that, and the text of a PDF otherwise. What it does not take in any form MUST be refused before anything is sent, naming the model. Nothing may be left out silently. |
|ATT-7 |The content MUST be kept with the session and covered by its chain of hashes. Resuming, forks, replays, backups and deletion MUST cover it. Only who may read the session may read it, and no client may show it as a page. |
|ATT-8 |An external agent MUST be given pictures when it says that it takes them. Otherwise the message MUST be refused with the reason. |
|ATT-9 |An attached document MUST count as untrusted content before a model sees it. Pictures MUST count when the user or the administrator says so. |
|ATT-10 |Masking and guardrails MUST look at the text of PDFs. That masking cannot look into pictures MUST be said. |
|ATT-11 |The administrator MUST be able to forbid pictures, PDFs or both, for every session. |
|ATT-12 |Files MUST count in token estimates. When a conversation is summed up or has too many, the model MUST be told which it does not see any more. |

## Dictation

|ID |Requirement |
|--|--|
|DIC-1 |Who turns speech into text MUST be named by the user or the administrator, never by a project. The administrator MUST be able to forbid it. Nothing MUST be built in or downloaded, and without a setting the user MUST be told what to set. When what is set cannot run now, that MUST be said before somebody speaks. |
|DIC-2 |A server MUST be one with the usual address for transcriptions, with a model and a key like that of a model provider. The key MUST go to its own address only, and MUST NOT be shown. |
|DIC-3 |Before sound goes to a server, the person MUST agree to that place by its name. The sound MUST NOT go to another one. A web page MUST ask also before sound goes to a Stewpot, and name the computer that it runs on. |
|DIC-4 |A program MUST run in the sandbox without network, and MUST find only the recording, its model and what the user names. |
|DIC-5 |While the terminal records, that MUST be visible with the time. A key MUST end it and another throw it away, also while something else waits for another computer. When a recording ended by itself, the next press of that key MUST NOT approve, send or record anything. The text MUST go into the box where the cursor is, and MUST NOT be sent. |
|DIC-6 |A recorder MUST be one the user installed or named, started without a shell, and MUST end with Stewpot, with all that it started, also when Stewpot is killed (macOS and Linux). A file it wrote MUST be deleted, also after an error, and at the next start when that was not possible. That no recorder is there, that nothing was heard and that the system may refuse the microphone MUST be said. |
|DIC-7 |Logs, events and telemetry MUST NOT hold the sound or the words. |
|DIC-8 |A server MUST be reached under the lists of the network, encrypted outside the own network, without following redirects, and within a time limit. |
|DIC-9 |Size, length, kind and number of recordings MUST be checked by content before anything starts. The text MUST be limited, without control characters, and never a command. |
|DIC-10 |The web and desktop app MUST use what the user set up before the speech service of the browser, and MUST NOT use that service where the administrator forbids dictation, or where what was set up cannot run now. |

## Project checks
What a project has to find its own mistakes: format, types, lint, tests.
|ID |Requirement |
|CHK-1 |Checks MUST be configurable by the administrator, the user and a trusted project. Each MUST be possible to turn off, for good and for one session. |
|CHK-2 |A check of a project MUST need the same trust as its hooks, and MUST NOT replace one of the user or the administrator. What the administrator locked MUST run. |
|CHK-3 |Checks MUST run in the session's folder and sandbox, with its deny rules, network rules, masking and limits. An interrupt MUST end them. |
|CHK-4 |When an agent wants to end a turn in which files changed, the checks for these files MUST run. Without changes and in plan mode none may run. |
|CHK-5 |How each ended MUST be an event with name, command, outcome, time and output, and MUST be shown at the end of the turn. When files changed and nothing was checked, that MUST be said. |
|CHK-6 |A command MUST list the checks of a folder and suggest some from what the project has, without running or adding any. Another MUST run them. |
|CHK-7 |What fails MUST go back to the agent as data, for a limited number of rounds without progress. One that failed before the agent's changes MUST NOT be blamed on it when that is known. |
|CHK-8 |When files that decide what the checks do changed in the session, the result MUST name them. |

## Setup of copies
What a new copy of a project (SUB-5) needs before an agent can work in it, such as installed packages.
|ID |Requirement |
|CPS-1 |The administrator, the user and a trusted project MUST be able to name commands that prepare a new copy, with a time limit, variables and the files that say whether a project needs them. |
|CPS-2 |A command of a project MUST need the same trust as its hooks, and MUST NOT replace one of the user or the administrator. What the administrator locked MUST run. |
|CPS-3 |They MUST run in the sandbox, with deny rules, masking and limits, and write only in the copy and where the user or the administrator said. The network MUST be closed unless one of them named hosts, and closed after untrusted content unless they said otherwise beforehand. |
|CPS-4 |They MUST be over before the agent starts. How each ended MUST be an event with name, command, outcome, time and output, and MUST be shown. A failure MUST reach the agent as data, and whoever started it. |
|CPS-5 |They MUST run once in each copy, also when several sessions start in it at the same time. Interrupted ones MUST end with all they started, and run again before the next turn. |
|CPS-6 |What they change MUST NOT count as a change of the agent: not in the difference, not when work is brought back, and not for checks. Changes from before them MUST still count. When a file comes back that they changed too, that MUST be shown before, and when an agent brings it back a person MUST decide unless the mode is dangerous. |
|CPS-7 |This MUST hold for every way a session gets a copy of its own: directly, as a fork, as a subagent and for external agents. A replay MUST NOT run any. |
|CPS-8 |Stewpot MUST list them for a folder and suggest some from its lock files, without running or adding any. |

## Attempts

|ID |Requirement |
|--|--|
|ATM-1 |A person MUST be able to give one task to two to six attempts at once, each by a model or an external agent they choose, the same one more than once if they like, each in its own copy of the project: in the web and desktop app, on the command line and through the protocol. |
|ATM-2 |All attempts at a task MUST begin with the same files, also when the project changes while the copies are made, and in projects without Git. |
|ATM-3 |Starting several MUST NOT give more than starting a session: the same rights, rules and limits of the administrator hold for each. Budgets hold for each attempt, and the number that works at the same time MUST be limited. A client that is limited to some sessions MUST see only those attempts and start none. |
|ATM-4 |They MUST be shown side by side with model, state, time, tokens, cost, checks, changed files and answer, each with its difference from the start, and any two with the difference between them. This MUST still hold after one was brought back. What is not known, such as a price or how a file was, MUST be said and not guessed. |
|ATM-5 |If a session or copy cannot be made, none MUST begin, and nothing MUST be left or spent. If one turn cannot begin, the others MUST go on, and that one MUST say why. |
|ATM-6 |Only a person chooses. Work MUST come back only as that of any copy does, with a preview and conflicts, and copies MUST only go after it was shown what is lost and somebody agreed. One that changed meanwhile MUST stay. |
|ATM-7 |Each attempt MUST be a session like any other: it can be opened, answered, stopped, gone on with and deleted by itself, and outlives a restart. Who is asked MUST be told by which attempt. |
|ATM-8 |Names, answers and output come from models and projects: they MUST be limited, masked and shown as text. Deny rules MUST hold in the comparison. A list of tasks MUST NOT read their files, and a difference MUST only be made for files that were asked for. |

## Review of changes

|ID |Requirement |
|--|--|
|REV-1 |A person MUST be able to see everything a session changed in one place, by file, from before its first change until now, or for an own copy against the project. Subagents in the same folder and the session it was forked from count. |
|REV-2 |Who else changed a file, and what cannot be shown, MUST be said with the reason. Stewpot MUST NOT guess. Deny rules and masking MUST hold there. |
|REV-3 |Comments on lines and files MUST wait, also through a reload and a restart, until the person sends them, and reach the agent as one message. |
|REV-4 |The comments are the user's words. File names and quoted lines are the project's: they MUST be read from the file by Stewpot, go to the agent as data, and mark the session when the file holds untrusted content. |
|REV-5 |When the file changed since, the person and the agent MUST be told so, and no other line MUST be named instead. |
|REV-6 |A person MUST be able to commit picked files from there. The commit MUST hold exactly what was shown, compared with the last commit, or be refused. What else is staged MUST stay as it is. |
|REV-7 |Only a person MUST be able to commit: at a terminal, or in a signed-in browser on a page of the app. No method of the protocol and no tool MUST lead there. What masking knows as a key MUST need a clear yes. |
|REV-8 |A commit MUST NOT run anything that the repository names, such as hooks and filters, and Git MUST run in the sandbox without network. File names and messages MUST never be options, patterns or shell words. |
|REV-9 |Before a commit, everything that is read from the repository MUST be checked against its ID. Only a file that is not there MUST count as empty: what cannot be read, is not understood or is unusual MUST be refused with the reason, before the branch or the index changes. Cut short at any step, no commit and nothing staged MUST be lost. |
|REV-10 |The settings of Git that change what a commit holds MUST count, the user's as well, or the file be left out with the reason. That hooks do not run and the commit is not signed MUST be said before it is made, and where signing is set there MUST be none. Commands to push and open a pull request MUST be shown for the user's own terminal, and not for the default branch. |
|REV-11 |A person MUST be able to push the branch and open a pull request. Server, repository, address, branch, base and each commit MUST be shown first, and exactly that be pushed, or nothing. Only a person MUST be able to, as with a commit, and not while the agent works. It MUST NOT force, MUST NOT change a branch that is another on the server than was shown, and MUST NOT push to the branch that others start from. What was done, where and by which client MUST be an event. |
|REV-12 |Git and `gh` run with the user's sign-in, so nothing of the project MUST choose what runs or where it goes: not its settings, hooks, folders or names, nor a file of the user's settings, or a program they name, that any agent of the user can write. Every commit and new file that goes MUST be checked against its ID, and what masking knows as a key in any of them, their names, the title or the text MUST need a clear yes. What is too much to check MUST NOT be pushed. Stewpot MUST NOT read, keep or pass on a token. The lists of hosts MUST hold before anything starts. |
|REV-13 |The user and the administrator MUST be able to turn pushes, pull requests and checks off, and a project MUST NOT turn them on again. A setting that cannot be read MUST count as off. |
|REV-14 |A person MUST be able to see the pull request of the branch and its checks, and give the failed ones to the agent as one message. What comes from the server MUST be limited, shown as text and masked, go to the agent as untrusted data and never as the user's words. It MUST be asked for only when somebody looks. |

## Files of a session

|ID |Requirement |
|--|--|
|FIL-1 |A person MUST be able to look through the folder a session works in, its own copy if it has one, read its text files and find files by name, also when the session is closed. |
|FIL-2 |Nothing MUST lead out of that folder, and links MUST NOT be followed. What a deny rule closes MUST NOT be named or read, however it is asked for, and what masking hides in the log MUST be hidden. |
|FIL-3 |This MUST need the right to send requests: who may only read the log MUST get no files from it. |

## The web app

|ID |Requirement |
|--|--|
|WEB-1 |The web app MUST show what a session said, changed and called, its files, its subagents and what it used, in one place, with an address for each view. |
|WEB-2 |Every turn, model call, tool call and policy decision MUST be listed with its time, tokens and cost, under the names used for telemetry. What the log does not say MUST NOT be made up. |
|WEB-3 |A person MUST be able to save the trace of a session as OTLP without a collector. It MUST hold no content. |
|WEB-4 |Text from models, tools, files and servers MUST be shown as text. The app MUST load nothing from elsewhere, and need no inline script or style. |
|WEB-5 |A client MUST be offered only what it may do. |
|WEB-6 |Dictated words MUST go into the message box and never be sent by themselves. When the sound may leave the device, the person MUST be asked first. Only the app’s own page MUST be able to use the microphone. |
|WEB-7 |There MUST be light, dark and high-contrast themes, and colours for red-green and blue-yellow colour blindness and for none at all, in the web app, the desktop app and the terminal, with the same names. |
|WEB-8 |Text MUST have a contrast of 4.5:1, in high contrast 7:1, and borders and focus 3:1. Nothing MUST be said by colour alone. |
|WEB-9 |The chosen theme MUST be there before the page is drawn. |
|WEB-10 |The desktop app MUST have the same look, a menu with the usual commands and keys, and no new way for a page to reach the computer. |

## Usage and inbox

|ID |Requirement |
|---|---|
|USE-1 |What models used MUST be shown by day, project, agent, model and kind of work, from the logs, with every model call counted once. |
|USE-2 |A cost MUST only be shown as known when it is. Where a price is missing, the sum MUST say so. |
|USE-3 |What fills a session's context SHOULD be shown by size, without its contents. |
|USE-4 |What waits for the user, what failed and what is finished MUST be in one list. What the user has looked at MUST leave it on every device, and an open request MUST stay. |

## Work board

|ID |Requirement |
|---|---|
|WBD-1 |Tasks of a project MUST be seen in columns: ideas, queue, working, needs you, review and done. It MUST be the list that named agents share, and no second one. |
|WBD-2 |The state of a task that was started MUST come from its session. Neither an agent nor a person can set it to something that did not happen. |
|WBD-3 |Only a person puts a task in the queue or accepts it as done. Agents, plugins, webhooks and other programs MUST only add ideas. |
|WBD-4 |When picking up is on, the next task that can start MUST start by itself once there is room, in the order the person gave. No model decides that. It MUST be off for a project until a person turns it on. |
|WBD-5 |The number that works at once and the number that waits for review MUST be limited. When either is reached, nothing new starts. |
|WBD-6 |A task MUST NOT start before those it comes after are done, nor while a running one is about the same files. |
|WBD-7 |Each started task MUST have a copy of the project of its own and a budget, and the board one for a day. What is used up MUST stop new starts. |
|WBD-8 |A queued task MUST NOT get more than a session of the person would: the same rules, approvals and limits of the administrator hold. Dangerous mode MUST NOT be the mode of a board. |
|WBD-9 |A fault such as a lost connection MUST be tried again once at most, and a wrong result not at all. After three failures in a row the queue MUST pause and say so. |
|WBD-10 |Each waiting task MUST say why it waits. A person MUST be told when one needs them, and that the queue paused. |
|WBD-11 |Text that is untrusted MUST stay marked as such when it becomes a task, also after a person put it in the queue. It MUST be limited, masked and shown as text. |
|WBD-12 |After a restart no task MUST be lost, started twice or left as working when nothing works on it. |

## The terminal interface

|ID |Requirement |
|--|--|
|TUI-1 |The commands of the terminal interface MUST cover the models, going back, own copies, the review of changes with comments, forks, side questions and what was used. The help MUST list all of them, and all MUST be reachable on a small screen. |
|TUI-2 |What changes files or deletes something MUST be shown first and need a yes that is not the first choice. |
|TUI-3 |A change to review MUST be shown whole, with characters that hide something spelled out. Names from models, projects and servers MUST be limited and shown as text in every list. |

## Language servers
Programs that read a project as an editor does, and say what is wrong in it. They run code of the project.
|ID |Requirement |
|LSP-1 |After a step in which files changed, errors that a language server newly reports for them MUST go to the agent as data, limited in number and size. When it is not known which were there before, that MUST be said. |
|LSP-2 |A step MUST NOT wait for a server longer than a limit that can be set. When nothing is known because the server was not ready, or less because something in it does not work, that MUST be said. |
|LSP-3 |Servers MUST be configurable by the administrator, the user and a trusted project. One that nobody configured MUST NOT start, and none in a folder that is not trusted. A project MUST NOT replace another's or open the sandbox, and what the administrator locked MUST stay as it is. |
|LSP-4 |A server MUST run in the sandbox: it reads the project, writes only in its own folder and where the user allows it, and has no network unless the user gives it some. Deny rules MUST hold. After untrusted content it MUST NOT have network, also when the text came into another session in that folder, when the command that brings it still runs, and when a person only tries the server. Words of a server that no sandbox holds MUST count as untrusted content. |
|LSP-5 |What was found MUST be an event with server, file, line and message, and MUST be shown to people in one line. |
|LSP-6 |A command MUST list the servers of a folder, suggest some from what the project has, and try one, without installing any. |
|LSP-7 |An agent MUST be able to ask for definitions, uses, symbols, descriptions and errors. That MUST change nothing, and MUST NOT show anything of files that deny rules close or that are outside the project. |
|LSP-8 |What a server sends MUST be limited in size, number, nesting and time, and masked. What it wants to have changed, run or opened MUST be refused. One that is broken MUST NOT hurt the session, and MUST NOT be started without end. |
|LSP-9 |Each session MUST have its own servers. They MUST end with the session, with Stewpot, and after a time without use, with everything they started. What they built MUST go when nobody used it for long. |

## Network control
The sandbox closes the network to commands (SBX-3, SBX-5). This is about one policy for every way out.
|ID |Requirement |
|NET-1 |The administrator MUST be able to allow only named hosts. The user, a project, a plugin or a credential MUST NOT be able to add to them. |
|NET-2 |The administrator and the user MUST be able to block hosts, with wildcards. A block MUST win over every permission. |
|NET-3 |Both lists MUST hold for every way out: commands, tools, MCP servers, model providers, webhooks, notifications, telemetry and credentials. |
|NET-4 |The administrator SHOULD be able to say which model providers, models and MCP servers may be used. |
|NET-5 |A refused connection MUST be in the log with the rule that refused it. A command MUST say whether an address may be reached, and why. |

## Telemetry, audit and replay
The event log is the single record: telemetry is a projection of it, the audit trail is a filtered view of it, and replay re-runs it.
|ID |Requirement |
|TEL-1 |Traces, metrics and logs MUST be emitted in OpenTelemetry form through the TelemetrySink interface. |
|TEL-2 |Spans MUST cover each turn, model call, tool call, hook run and policy decision. |
|TEL-3 |Remote export MUST be off by default. Prompt and tool content MUST NOT be exported unless the user opts in, and redaction applies first. |
|TEL-4 |Metrics MUST include tokens in and out, cache reads and writes, cost, latency, tool outcomes, approval counts, reviewer verdicts and compactions. |
|TEL-5 |The audit trail MUST record every policy decision, mode change, config load, plugin install and approval, each with actor and source. |
|TEL-6 |Trace context MUST propagate to MCP servers, subagents and A2A peers. |
|TEL-7 |Replay MUST re-run a recorded session with recorded tool results against a changed prompt, model or policy, and report the differences. |
|TEL-8 |An evaluation runner SHOULD execute a task suite headless and report pass rate, cost and turn counts. |
|TEL-9 |Session logs MUST be exportable in a documented format, with a redaction step. Retention MUST be configurable and local by default. |
|TEL-10 |The administrator MUST be able to set the telemetry address, its headers and labels such as team and environment for everybody. Users MUST NOT be able to change or turn off what is set there. |
|TEL-11 |The administrator MUST be able to forbid telemetry, allow only named addresses, and forbid sending content. |
|TEL-12 |Log records for the audit trail MUST be exportable over OTLP, and the protobuf encoding SHOULD be supported. |

## Stability and resilience
A long run must survive a crash, a bad edit, a looping model and a failing dependency without losing work or corrupting the workspace.
|ID |Requirement |
|STB-1 |The event log MUST be durable at every step boundary. After a crash, resume continues from the last completed step. |
|STB-2 |A tool call interrupted by a crash MUST be marked as outcome unknown and reported to the model. It MUST NOT be silently re-run unless declared idempotent. |
|STB-3 |Files MUST be snapshotted before each edit. Rewind MUST restore both files and conversation to any checkpoint. |
|STB-4 |Stuck detection MUST catch repeated identical calls, edit and revert cycles, and turns without progress, then pause or stop according to mode. |
|STB-5 |A configurable check SHOULD run after edits (language-server diagnostics, or a build or test command) and feed its result back to the agent. |
|STB-6 |Interrupt MUST stop the model stream and running tools within a bounded time and clean up child processes. |
|STB-7 |Each session log MUST have one writer. Two sessions editing one workspace MUST detect the conflict. |
|STB-8 |A failing MCP server, provider or sandbox backend MUST surface as an event and MUST NOT end the session. |
|STB-9 |Configuration MUST be validated at load with precise errors, and MUST be schema-versioned with migrations. |
|STB-10 |Session logs MUST stay readable by later releases within a major version. |
|STB-11 |Orphaned processes, worktrees and temporary files MUST be cleaned up at session close and at startup. |
|STB-12 |Continuous integration MUST run the test and protocol conformance suites on Linux, macOS and Windows. |

## Feature flags and releases
Every new capability ships behind a named flag with a declared stage, so releases can be frequent while unfinished work stays off by default. Security controls are never flags.
|ID |Requirement |
|FLG-1 |A flag registry MUST be part of the protocol schema. Each flag has a name, description, stage, default, owner and target removal release. |
|FLG-2 |Stages MUST be experimental, beta, stable and deprecated. Experimental flags default to off. A stable flag is removed within two releases. |
|FLG-3 |Flags MUST be settable in system and user config, by environment variable, by CLI option and as an SDK session option. An administrator MAY lock a flag. |
|FLG-4 |Project config and imported config MUST NOT turn an experimental flag on. They MAY turn flags off. |
|FLG-5 |Authentication, the deny list, the policy pipeline, sandbox enforcement and redaction MUST NOT be disableable by any flag. |
|FLG-6 |A feature that touches a security boundary MUST pass security review before it leaves the experimental stage. |
|FLG-7 |The active flag set MUST be recorded in session.started and in telemetry. Resume and replay use the recorded set, and report any flag that no longer exists. |
|FLG-8 |Clients MUST see active flags during capability negotiation. Methods and events behind a flag are marked in the schema and absent when it is off. |
|FLG-9 |Flag evaluation MUST be local and deterministic by default, with no network call. A remote provider MAY be added through an interface for percentage rollouts. |
|FLG-10 |CI MUST test every beta flag in both states. |
|FLG-11 |Releases MUST come in stable, beta and nightly channels with per-channel flag defaults. Version and channel are reported to clients. |
|FLG-12 |A flag-gated feature SHOULD be switchable off at runtime without a restart. |
|FLG-13 |Plugins MAY declare their own flags under their namespace. |

## Verification strategy
The harness is written in Rust, with verification effort concentrated on one small policy crate. Rattle, the proof-carrying language Anthropic published on 17 December 2026, is kept as a possible later target for that crate only.

### Why Rattle is not the implementation language
|Constraint |Detail from the Rattle docs |
|Platform |x86-64 Linux is the only target |
|Standard library |Cannot start a process; only some system calls; no mmap or io_uring |
|Ecosystem |No package manager, procedural macros or build scripts |
|Foreign code |A foreign function’s contract is taken as an axiom, and no theorem then covers the executable |
|Maturity |A research preview whose threat model lists known holes, including stale proof caches that accepted false statements |
Source: the Rattle repository (README, language guide and threat model).

### Requirements
|ID |Requirement |
|VER-1 |Rule matching, the decision pipeline, mode rules and the approval token MUST live in one policy crate. |
|VER-2 |The policy crate MUST do no I/O, MUST forbid unsafe, MUST NOT use async, and MUST keep dependencies minimal. |
|VER-3 |The approval token type MUST be constructible only inside the policy crate, and the executor MUST require it. |
|VER-4 |The policy crate, command parser, path resolver and protocol parsers MUST have property tests and fuzzing. |
|VER-5 |The invariants below SHOULD be checked with a Rust verification tool. Kani is the candidate. |
|VER-6 |The policy crate SHOULD stay within a Rust subset that Rattle can express: no procedural macros, no foreign calls. |

### Invariants to check
- A deny-list match rejects in every mode.
- No approval token exists without a completed pipeline run for that exact call.
- Output from a hook, plugin or reviewer can move a decision only toward rejection.
- A subagent’s policy is never looser than its parent’s.
- A switch to a less strict mode has a user or client origin.

### What this does not cover
Verification here says nothing about model behaviour, the host’s I/O code or the sandbox backends. Those rely on testing, the sandbox boundary and review.

### When to revisit Rattle
- It gains maintained releases or targets beyond x86-64 Linux
- A customer or compliance need calls for machine-checked proofs down to the binary

## Milestones
Seven milestones in order, with client security and the policy crate in the first one so that nothing is built on an unprotected protocol.
- M0, foundations and security baseline. Protocol schema and event types, threat model, client authentication with scoped tokens, the policy crate with deny list and approval token, the feature-flag registry, and CI with fuzzing on three operating systems. Exit: tests show every unauthenticated or out-of-scope call is refused and the deny-list invariants hold.
- M1, core loop. Sessions with universal IDs, the event log, scratchpads, one model provider, the four built-in tools, manual mode and the scripted fake model. Exit: a recorded session replays deterministically.
- M2, SDKs. Generated JavaScript/TypeScript and Python SDKs, the Rust client crate, SDK isolation, and the CLI rebuilt on the SDK. Exit: the CLI uses no private call, and an SDK session loads no ambient configuration.
- M3, safe autonomy. Linux and macOS sandboxes, auto mode with the reviewer, plan and dangerous modes, hooks, checkpoints, stuck detection and budgets. Exit: a red-team suite of dangerous commands is rejected in auto mode and blocked by the deny list in dangerous mode.
- M4, ecosystem. MCP 2026-07-28 client with Tasks and Skills, global servers with shared instances, custom tools (declarative, SDK and WASM), plugins, and the cross-harness adapters. Exit: a project configured for another harness runs with its skills and instructions imported and its hooks awaiting approval.
- M5, long-running agents. Subagents, the task abstraction, timers, schedules, service mode for always-on agents, and cross-session messaging. Exit: a scheduled agent survives a service restart and fires its missed run once.
- M6, reach. ACP, A2A and AG-UI adapters, MCP server mode, a Windows sandbox backend, replay and the evaluation runner. Exit: each adapter passes its protocol’s conformance tests where they exist.

## Open questions and items to verify
Fifteen points need a decision or a check against primary documentation before the affected section is final.

### Decisions
- Product name and licence.
- Windows sandbox backend.
- WASM runtime and component-model version for plugins and tools.
- Script runtime for code mode.
- Default reviewer model and its per-session cost budget.
- Whether dangerous mode may ever run with no sandbox, and whether that needs a second explicit flag.
- SDK isolation, decided on 21 December 2026: SDK sessions load no ambient configuration unless the caller names a source, which may be a repository or folder, and the core returns no configuration the caller did not supply.
- The original request named a protocol “agi”; this document reads it as A2UI. Confirm.
- Universal session ID: this document defines its own UUIDv7-based ID. Confirm no external cross-harness session standard was meant.
- Shared MCP instances outside service mode: confirm that the first session may start the broker automatically.

### To verify
- Skills over MCP method names. Secondary sources report skills/list, skills/get and delivery through resources/read; check against the extension’s own specification (SEP-2640).
- Coverage of 2026-07-28, Tasks and Skills in the official Rust MCP SDK.
- Claude Code’s current locations for settings, hooks, subagents and MCP server definitions, before the adapter is written.
- The ACP version to target and its permission-request shape.
- Kani’s fit for the five policy invariants, or an alternative Rust verification tool.

## Sources
- Model Context Protocol specification, 2026-07-28 and its changelog
- A2A specification
- Rattle repository
- Harness Engineering: a source-code study of eleven coding agents
- Codex advanced configuration
- One SKILL.md, many agents and Agent skills across coding agents
- MCP vs. A2A vs. AG-UI
