# Supported standards

The standards that Stewpot follows, in which version, and how far. "Not offered" and "not used" mean that the part is missing.

| Standard | Version | What works |
| --- | --- | --- |
| [Model Context Protocol](#model-context-protocol) | 2026-07-28; also 2025-11-25, 2025-06-18, 2025-03-26, and 2024-11-05 as a client only | Client and server, for tools |
| [Agent Client Protocol](#agent-client-protocol) | v1 | Agent and client, over stdio |
| [Agent2Agent](#agent2agent) | 1.0; 0.3 as a server only | Server and client, JSON-RPC over HTTP |
| [OpenTelemetry](#opentelemetry) | OTLP over HTTP with JSON or Protobuf | Sends traces and metrics, and logs if you choose them |
| AG-UI | 0.0.37 | Server, over server-sent events |
| Standard Webhooks | 1.0.0, `v1` signatures | [Sends](notifications.md) and [receives](webhooks.md#what-is-accepted) |
| Web Push | RFC 8030, 8188, 8291 and 8292 | Sends [notifications](notifications.md) to browsers |
| GitHub webhooks | `X-Hub-Signature-256` | [Receives](webhooks.md) |
| Hooks of Claude Code and Codex | As of December 2026 | Command hooks, with [differences](hooks.md#where-stewpot-differs) |
| Agent Plugins | 1.0.0 and 1.1.0 | Installs and runs them, with [differences](write-plugins.md#agent-plugins) |
| Agent Skills | `SKILL.md` | Local, in plugins and from MCP servers |

## Conformance kits

The official kits of MCP and A2A run in the continuous integration of Stewpot.

| Kit | Result |
| --- | --- |
| MCP 0.2.0, Stewpot as a client, revision 2026-07-28 | 31 of the 32 scenarios that count pass in full, all of those about signing in among them. In `request-metadata` one check gives a warning: Stewpot speaks one revision without a handshake, so it has no other to try |
| The same, revision 2025-11-25 | 16 of the 18 that count. Servers of this revision cannot ask the user, and a stream that ends without an answer is not taken up again |
| The same, as a server | `server-stateless`, `tools-list` and `caching` pass where they apply, and `server-initialize`, `ping` and `tools-list` of 2025-11-25. The other scenarios want tools, resources and prompts that only the kit's own test server has, and were not run. One check wants pages in a browser on this computer let in. Stewpot refuses them until you name them |
| A2A, commit `5e6f37c`, Stewpot as a server, JSON-RPC | 69 tests pass, 6 fail, and 187 do not apply, most of them for gRPC, REST and push notifications. Five of the six want an agent that answers with prepared files or without a task. The sixth wants an unknown `contextId` refused, and then counts the refusal as a failure |

As a client, the kit also runs seven scenarios for each revision that do not count, and Stewpot fails them: six about the
optional extensions for signing in without a user and for keys bound to a program (DPoP), which are not built, and
`json-schema-2020-12-preservation`, because the program that is tested does not send a server's schemas back. Results are from
29 December 2026.

## Model Context Protocol

Specification: <https://modelcontextprotocol.io/specification/2026-07-28>.

### Stewpot as the client

See [Connect MCP servers](mcp.md).

| Part | State |
| --- | --- |
| Tools over stdio and Streamable HTTP | Built. The deprecated transport with HTTP and SSE is not supported |
| Older revisions | Built. Stewpot falls back when a server does not speak the current one |
| Questions of a server during a call (`input_required`) | Built, for forms and pages |
| Sign-in (OAuth 2.1 with PKCE) | Built. Not yet tried with a real service |
| Tasks extension | Built. Not yet tried with a real server. Tasks of revision 2025-11-25 are not supported |
| Skills extension | Built. Not yet tried with a real server. `skills/get` and `directoryRead` are not used |
| MCP Apps, `2026-01-26` | Built, stricter than the specification |
| `traceparent` in `_meta` | Sent when [telemetry](telemetry.md) is on. `tracestate` and `baggage` are not sent |
| Resources, prompts, completion, `subscriptions/listen`, cache times | Not used. A changed list of tools is seen when the server starts again |
| Roots, sampling, logging | Not declared |

### Stewpot as the server

See [Use Stewpot from another agent](mcp-server.md). Of published clients, none has been tried yet.

| Part | State |
| --- | --- |
| Revision 2026-07-28 on stdio and Streamable HTTP | Built for tools; results fit the published schema |
| 2025-11-25, 2025-06-18, 2025-03-26 | Built, with `initialize`; over HTTP without sessions and streams |
| Tasks extension | Built: `tasks/get`, `tasks/cancel`; `tasks/update` is accepted and has nothing to answer. Not built: `subscriptions/listen`, so programs poll |
| Work that waits for the user | A state in the result, or the task's message. No elicitation, as the program could answer that itself |
| Sign-in over HTTP | Stewpot's own tokens. The authorization of the specification (OAuth) is optional and not built |
| Progress, logging, resources, prompts | Not built, and not declared |

### Differences from the specification

How questions differ from the specification, or narrow it:

- Only on 2026-07-28 and only during a tool call. Servers of older revisions are told that nobody can be asked.
- When nobody answers in time, or nobody can, the server gets `cancel`, not `decline`: nobody said no. A server that then asks
  again, or that has asked ten times, ends the call with an error.
- A form that asks for a password, key, token, code or card number is refused, and the call ends with an error. This goes by the
  English words in the form.
- `pattern`, and rules for the whole form such as `allOf`, are refused, as the specification leaves them out. Fields are shown in
  alphabetical order, those that must be filled in first; the server's order is lost.
- Pages open only at `https` addresses, or `http` on this computer, and never with a user name in the address.
- Editors on ACP show no such questions: they are closed at once. A caller over A2A hears that the owner was asked, but not what.

How pages differ from the specification, or narrow it:

- The frame is one, on Stewpot's own address, and the browser gives it an opaque origin by its policy. The specification wants two frames on another
  origin. So there is no storage, and `_meta.ui.domain` is not used.
- Domains and permissions in `_meta.ui` are not given. The frame has no network at all, no WebRTC and no `XSLTProcessor`, and a page cannot put
  frames in itself.
- Not there: `resources/read`, `ui/update-model-context`, `notifications/message`, `sampling/createMessage`, and any display mode but `inline`. Asking for one
  is answered with an error, or with `inline`.
- `ui/message` puts the text into the message box. The user sends it, or does not.
- Pages of plugins use the same messages, with an act of the panel for each tool.

How sign-in differs from the specification, or narrows it:

- A request that lacks a permission fails with a message to the user. It is not sent again by itself after signing in again.
- Stewpot hosts no client metadata document, because it has no public address yet. A user can give the address of their own.
  Without one, it uses the deprecated dynamic registration, and registers anew at each sign-in.
- The `resource` in a server's metadata may also be a folder above the server's address on the same origin, as the official
  libraries allow. RFC 9728 wants it to be the same as the address the metadata was looked up for.
- Metadata that has moved is not followed: every redirect is refused. Addresses inside the network need `--allow-internal`.
- Servers from before protected resource metadata (revision 2025-03-26) cannot be signed in to.
- `private_key_jwt`, client credentials and the authorization extensions are not supported.

Also:

- Tool schemas are JSON Schema 2020-12 unless `$schema` names draft 4, 6, 7 or 2019-09. References to other addresses are never
  fetched. A tool whose schema cannot be used is left out.
- A server that uses `x-mcp-header` wrongly loses only that tool.

## Agent Client Protocol

`stewpot acp`. Version 2 is a preview and is not offered. Specification: <https://agentclientprotocol.com>.

| Part | State |
| --- | --- |
| Every message Stewpot sends fits the published schema | Built |
| `session/list`, `resume`, `close` | Built, always advertised |
| `session/delete` | Built. Advertised and accepted only with `stewpot acp --allow-delete` |
| `session/set_config_option`: mode, and model if there is a choice (`--offer-model`) | Built |
| Authentication methods, session forks, audio | Not offered |

Where Stewpot differs or the standard leaves a choice:

- The mode `dangerous` cannot be chosen by an editor.
- Subagent sessions are not listed. A session can be opened only with the folder it has.
- `session/close` acts only on sessions open on this connection. For others it succeeds and does nothing.
- `session/delete` is final, takes subagent sessions along, and fails while the session works, while another process has it
  open, and for the session a named agent lives in. Artifacts stay.
- MCP servers that come with `session/load` or `session/resume` are ignored; the session keeps those it was created with.

### Starting other agents

Stewpot as the client: [external agents](external-agents.md). Of published agents, Claude Code, Goose 1.64.0 and OpenCode 1.19.6 have been run, once or twice each, on 27 and
28 December 2026.

| Part | State |
| --- | --- |
| `initialize`, `session/new`, `session/prompt`, `session/cancel` | Built; every message fits the published schema |
| `session/request_permission` | Built. Only `allow_once` and `reject_once` are ever chosen |
| `fs/*`, `terminal/*` | Built. Offered only when the session has such a tool and is not in plan mode |
| Message, thought and tool call updates | Built |
| Tokens and cost | `usage_update`, the older `usage` of an answer, and `token_usage`, which is a proposal and not in the schema yet |
| `session/load`, `resume`, `fork`, modes, configuration options, commands, plans, elicitation, authentication, MCP servers for the agent | Not used |

- A terminal's output is there when the command has ended, not while it runs.
- An agent that leaves the mode it was started in is ended, if its entry names one.

## Agent2Agent

`stewpot service --a2a`. Specification: <https://a2a-protocol.org/v1.0.0/specification/>. Stewpot answers other agents,
and can [call them](#calling-other-agents).

| Part | State |
| --- | --- |
| Messages, streams, tasks, cancel, list | Built |
| Approvals as `input-required` | Built |
| Push updates: the four `TaskPushNotificationConfig` operations and the configuration that comes with a message | Built. Off unless the service runs with `--a2a-push`; the card says which |
| Push addresses are checked | Built |
| File parts, gRPC, HTTP+JSON, extended card, `tenant` | Not supported; the specified errors |

Where Stewpot differs or the standard leaves a choice:

- Answers show a push configuration without `credentials` and `token`.
- Configurations, like task records, are in memory: they do not survive a restart of the service.
- Pieces of an answer are gathered for up to a second. A receiver that falls far behind gets the whole task instead.
- An update is tried four times: at once, then after about 5 seconds, 5 minutes and 30 minutes. After that, or a 410, the
  configuration is dropped.
- Only schemes whose credentials can be sent as they are, so not `Digest`. `token` goes into `X-A2A-Notification-Token`, as in
  version 0.3 and the official libraries; the 1.0 text names no header for it.
- At most 5 configurations for a task and 200 in all. Adding one to a finished task is an `UnsupportedOperationError`.

### Calling other agents

Stewpot as the client, version 1.0 only: [remote agents](external-agents.md#remote-agents). No published agent has been
tried yet.

| Part | State |
| --- | --- |
| Every request fits the published schema | Built, for sending messages |
| `SendStreamingMessage`, `SendMessage`, `GetTask`, `SubscribeToTask` | Built |
| `CancelTask` | Built |
| `INPUT_REQUIRED`, `AUTH_REQUIRED` | Built: a question to the user. No credentials are passed on |
| Signatures of agent cards | Built: ES256, ES384, EdDSA and RS256, with keys from the user only; `jku` is not fetched |
| Files in answers | Named, not loaded |
| Security schemes of the card, extensions, push updates, extended card, 0.3, gRPC, HTTP+JSON | Not used. A required extension is an error |

- The card is used for the address and for whether it can stream. An address on another server is refused unless the user
  named it.

## OpenTelemetry

See [Send telemetry](telemetry.md).

- Traces and metrics are sent once you name a collector. Logs are sent when `signals` names them.
- JSON is used unless `encoding` is `protobuf`. gRPC and compression are not supported.
- The `OTEL_*` variables are ignored.
- An MCP call is one `execute_tool` span with `mcp.method.name`, not two spans.
- A slow or dead collector does not hold an agent up.
- No real collector has been tried yet.
