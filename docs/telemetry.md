# Telemetry

Telemetry sends traces, metrics and the audit log of your sessions to an OpenTelemetry collector of yours.

**Applies to:** collectors that take OTLP over HTTP. It is off until you turn it on, or [the administrator does](#for-everybody-on-a-computer). Without a collector, see the same spans under **Calls** in the [web app](web.md#calls-and-telemetry).

## Turn it on

1. Name the address. The command tries it first.

   ```sh
   stewpot telemetry send-to http://localhost:4318 --allow-internal
   ```

   ```text
   Traces, metrics, without prompts, answers or what tools read and write, go to localhost:4318.
   A running service starts with this after a restart.
   ```

2. Run a session. Your collector gets its spans when the turn ends.

   ```sh
   stewpot run "What does the README say?"
   ```

3. If you use the service, restart it: `stewpot service restart`.

| Option of `send-to` | What it does |
| --- | --- |
| `--allow-internal` | Allows an address on this computer or in your network, and `http://` there |
| `--with-header NAME` | Sends a header with each request, such as `authorization`. Asks for its value |
| `--audit-log` | Sends the audit log too |
| `--include-content` | Sends prompts, answers and what tools read and write too |
| `--protobuf` | Sends protobuf in place of JSON |

> **Warning: exposure of secrets.** With `--include-content`, a secret that [masking](masking.md) does not recognise is sent as it is.

`stewpot telemetry show` says what is sent and where. `stewpot telemetry off` stops it and forgets the address and the headers.

The settings are `[telemetry]` in [`config.toml`](settings.md). The values of headers are kept apart, in the `auth` folder. `labels = { team = "kitchen" }` there go with everything that is sent.
A project cannot set the address, and `OTEL_EXPORTER_OTLP_ENDPOINT` and similar variables are ignored, because they are often set for other programs.

## To a plugin

```sh
stewpot telemetry plugin acme.tap        # with --include-content or --audit-log for more
```

A [plugin](write-plugins.md#a-program-that-goes-on-running) with a `[telemetry]` part gets it instead of an address, in the same form as JSON. The
administrator's own telemetry is sent besides, and `forbid`, `only` or a lock on `telemetry` closes this way too.

## For everybody on a computer

In the [administrator's file](administrator.md):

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

- `headers_file` has to be [protected](administrator.md#limits) like the settings. If it cannot be used, nothing starts and
  the reason is said. **Users can read it,** because Stewpot runs as them; agents' tools cannot. Use a key that can only write.
- If the collector does not answer, work goes on and what does not fit is dropped, so this is no proof of everything that was
  done. The log of the session, on the computer, is the full one.
- A running service follows a change after a restart.

## What is sent

The data goes as OTLP over HTTP to `/v1/traces`, `/v1/metrics` and `/v1/logs` under the address, as JSON or, with `--protobuf`, as protobuf.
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

What was done to [plugins and hooks](plugins.md#what-was-changed-and-by-whom) belongs to no session. Those records are
`stewpot.plugin.installed`, `updated`, `enabled`, `disabled` and `removed`, and `stewpot.hook.approved` and `revoked`, with the name, the
version, the hash, the effect, and how many programs, hosts and folders it may use. Which ones, where it came from and the name of the
user are content. The command that makes the change sends them. If the collector does not answer, only the record on the computer has it.

**`--include-content`** adds the reasons and hosts to the audit log, your message and the final answer to `invoke_agent`, and the input and output to `execute_tool`,
each up to 16 KiB. Stored model keys, the collector's headers, and the values of variables whose names contain `KEY`, `TOKEN`,
`SECRET`, `PASSWORD` or `CREDENTIAL` are taken out first, and so is what [masking](masking.md) recognises. A secret it does not
recognise is sent as it is.

## Traces of others

Calls to MCP servers carry `traceparent` in `_meta`, so a server that sends traces to the same place shows up under the tool
call. [Remote agents](external-agents.md#remote-agents) get it as an HTTP header. Without telemetry nothing is added. The trace a client or an A2A caller sends is not taken over.

## Limits

Agents only add to a list in memory, and never wait for the collector. Spans are sent every 5 seconds and metrics every minute.
Up to 2,048 spans and as many audit records wait; what comes on top is dropped, with a line in the log. An answer of 429, 502, 503 or 504, or none, is
tried again up to three times. When a command ends it waits up to 2 seconds for the last ones to leave.

The [rules for addresses](threat-model.md) are those for notifications: encrypted across the internet, internal addresses only with
`--allow-internal`, never the one where cloud machines hand out credentials, no redirects and no proxy. The lists of
[network control](network.md) hold as well.

## If something goes wrong

| Message or sign | Cause | Do this |
| --- | --- | --- |
| `the address must start with https://; nothing was changed` | It starts with `http://` | For a collector on this computer or in your network, add `--allow-internal`. Otherwise use HTTPS |
| Nothing arrives from the service | It started before the change | `stewpot service restart` |
| Nothing arrives at all | The collector does not take OTLP over HTTP, or answers with an error | Look at the log of Stewpot, and of the collector |
