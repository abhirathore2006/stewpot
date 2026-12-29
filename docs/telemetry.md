# Telemetry

Stewpot can send traces, metrics and its audit log to an OpenTelemetry collector of yours. This is off until you turn it on, on
the computer that runs Stewpot, or [the administrator does](#for-everybody-on-a-computer):

```sh
stewpot telemetry send-to https://collector.example.com                       # tries the address first
stewpot telemetry send-to http://localhost:4318 --allow-internal              # a collector on this computer
stewpot telemetry send-to https://collector.example.com --with-header authorization   # asks for the value
stewpot telemetry send-to https://collector.example.com --audit-log --protobuf        # more, and in the other form
stewpot telemetry show
stewpot telemetry off                                                         # forgets the address and headers
```

The settings are `[telemetry]` in [`config.toml`](settings.md). The values of headers are kept apart from it, in the `auth` folder.

Every Stewpot process started after that sends its own: `run`, `serve`, `service` and `acp`. The address comes from that file or
the administrator's. A project's configuration cannot, and `OTEL_EXPORTER_OTLP_ENDPOINT` and the other usual variables are ignored,
because they are often set for other programs.

`[telemetry]` can also have `labels`, such as `labels = { team = "kitchen" }`, which go with everything that is sent.

## To a plugin

```sh
stewpot telemetry plugin acme.tap        # with --include-content or --audit-log for more
```

A [plugin](hooks-and-plugins.md#a-program-that-goes-on-running) with a `[telemetry]` part gets it instead of an address, in the same form as JSON. The
administrator's own telemetry is sent besides, and `forbid`, `only` or a lock on `telemetry` closes this way too.

## For everybody on a computer

In the [administrator's file](settings.md#the-administrators-file):

```toml
[telemetry]
endpoint = "https://collector.corp.example"
headers_file = "/etc/stewpot/telemetry-headers"   # lines like: authorization: Bearer …
signals = ["traces", "metrics", "logs"]           # logs are the audit log; without this, traces and metrics
encoding = "protobuf"                             # or "json", which is the default
labels = { team = "kitchen", "deployment.environment.name" = "production" }
```

This is sent whatever users set. They see it in `stewpot telemetry show`, without the values of headers, and cannot change it or
turn it off. Whoever runs a session is told where it goes and whether it holds content: in the terminal, in the web app, and for
other clients in the event `session.started`. What a user set up themselves is sent as well, separately, unless one of these
says otherwise:

```toml
[telemetry]
forbid = true                  # users cannot send any
only = ["*.corp.example"]      # users can send it to these hosts and no others, also not to this computer
forbid_content = true          # users cannot send prompts, answers or what tools read and write

[admin]
locked = ["telemetry"]         # users cannot have their own beside the one above
```

- `headers_file` has to be [protected](settings.md#who-can-change-it) like the settings. If it cannot be used, nothing starts and
  the reason is said. **Users can read it,** because Stewpot runs as them; agents' tools cannot. Use a key that can only write.
- If the collector does not answer, work goes on and what does not fit is dropped, so this is no proof of everything that was
  done. The log of the session, on the computer, is the full one.
- A running service follows a change after a restart.

## What is sent

OTLP over HTTP, to `/v1/traces`, `/v1/metrics` and `/v1/logs` under the address, as JSON or, with `--protobuf`, as protobuf.
The definitions are those of opentelemetry-proto 1.12. Names follow OpenTelemetry's
[conventions for generative AI](https://github.com/open-telemetry/semantic-conventions-genai), as they were in December 2026.
They are still in development and may change.

| Span | For | Parent |
| --- | --- | --- |
| `invoke_agent <agent>` | A turn | None, or for a subagent the tool call that started it |
| `chat <model>` | A model call with its retries, also for summaries and the reviewer (`stewpot.model_call.purpose`) | The turn |
| `execute_tool <tool>` | A tool call that ran | The turn |
| `stewpot.policy` | A policy decision, from the step before it | The turn |
| `stewpot.hook` | A hook | The turn |

| Metric | |
| --- | --- |
| `gen_ai.client.inference.duration`, `gen_ai.client.inference.usage.{input,output,cache_read.input,cache_write.input}_tokens` | Model calls. As the convention has it, `input_tokens` includes cached ones |
| `gen_ai.invoke_agent.duration`, `.inference_calls`, `.tool_calls`; `gen_ai.execute_tool.duration` | Turns and tools |
| `stewpot.cost` | US dollars, where the price is known |
| `stewpot.tool.outcomes`, `stewpot.approvals`, `stewpot.reviewer.verdicts`, `stewpot.compactions` | Stewpot's own; there is no convention for these |

These hold the names of agents, models, tools, MCP servers, hooks and rules, session and call IDs, times, counts and cost. They
do not hold prompts, answers, tool input or output, file names, folders, error messages, reasons or the name of your computer.

The **audit log** is sent only if asked for. Each record is an event of the session's log: `stewpot.session.started` and `closed`,
`policy.decided`, `approval.requested` and `resolved`, `mode.changed`, `config.loaded` and `changed`, `credential.used`,
`network.refused`, `context.untrusted`, `sensitive.found`, and `guardrail.checked` when a guardrail found something. It has the
tool, the rule or guardrail and what it decided, the mode, the client that asked, and `stewpot.event.seq`, its number in the log,
where the rest is. `stewpot.session.started` also has the features of Stewpot that are on, as `stewpot.flags`. In a session of an [external agent](external-agents.md), each record names it as `stewpot.external.agent`; how it was
started, what it says and what it asks for are content. Refusals, a session without a sandbox and dangerous mode have the
severity `WARN`. Reasons, hosts, folders and the names of what was loaded are content. When an [MCP server](mcp.md#when-a-server-ends)
ends or is back, `config.loaded` has `stewpot.mcp.server` and `stewpot.mcp.state`; why it ended is content.

What was done to [plugins and hooks](hooks-and-plugins.md#what-was-changed-and-by-whom) belongs to no session. Those records are
`stewpot.plugin.installed`, `updated`, `enabled`, `disabled` and `removed`, and `stewpot.hook.approved` and `revoked`, with the name, the
version, the hash, the effect, and how many programs, hosts and folders it may use. Which ones, where it came from and the name of the
user are content. The command that makes the change sends them. If the collector does not answer, only the record on the computer has it.

**`--include-content`** adds the reasons and hosts to the audit log, your message and the final answer to `invoke_agent`, and the input and output to `execute_tool`,
each up to 16 KiB. Stored model keys, the collector's headers, and the values of variables whose names contain `KEY`, `TOKEN`,
`SECRET`, `PASSWORD` or `CREDENTIAL` are taken out first, and so is what [masking](masking.md) recognises. A secret it does not
recognise is sent as it is.

## Without a collector

The [web app](web.md#calls-and-telemetry) shows the same spans for each session, under **Calls**, and saves them as OTLP JSON. That is made from
the session's log on your computer, holds no content, and works while telemetry is off.

## The trace goes along

Calls to MCP servers carry `traceparent` in `_meta`, so a server that sends traces to the same place shows up under the tool
call. [Remote agents](external-agents.md#remote-agents) get it as an HTTP header. Without telemetry nothing is added. The trace a client or an A2A caller sends is not taken over.

## When the collector is slow or gone

Agents only add to a list in memory, and never wait for the collector. Spans are sent every 5 seconds and metrics every minute.
Up to 2,048 spans and as many audit records wait; what comes on top is dropped, with a line in the log. An answer of 429, 502, 503 or 504, or none, is
tried again up to three times. When a command ends it waits up to 2 seconds for the last ones to leave.

The [rules for addresses](threat-model.md) are those for notifications: encrypted across the internet, internal addresses only with
`--allow-internal`, never the one where cloud machines hand out credentials, no redirects and no proxy. The lists of
[network control](network.md) hold as well.
