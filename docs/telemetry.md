# Telemetry

Stewpot can send traces and metrics to an OpenTelemetry collector of yours. This is off until you turn it on, on the computer
that runs Stewpot:

```sh
stewpot telemetry send-to https://collector.example.com                       # tries the address first
stewpot telemetry send-to http://localhost:4318 --allow-internal              # a collector on this computer
stewpot telemetry send-to https://collector.example.com --with-header authorization   # asks for the value
stewpot telemetry show
stewpot telemetry off                                                         # forgets the address and headers
```

The settings are `[telemetry]` in [`config.toml`](settings.md). The values of headers are kept apart from it, in the `auth` folder.

Every Stewpot process started after that sends its own: `run`, `serve`, `service` and `acp`. Only this command sets the
address. A project's configuration cannot, and `OTEL_EXPORTER_OTLP_ENDPOINT` and the other usual variables are ignored,
because they are often set for other programs.

## What is sent

OTLP over HTTP in its JSON form, to `/v1/traces` and `/v1/metrics` under the address. Names follow OpenTelemetry's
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

**`--include-content`** adds your message and the final answer to `invoke_agent`, and the input and output to `execute_tool`,
each up to 16 KiB. Stored model keys, the collector's headers, and the values of variables whose names contain `KEY`, `TOKEN`,
`SECRET`, `PASSWORD` or `CREDENTIAL` are taken out first, and so is what [masking](masking.md) recognises. A secret it does not
recognise is sent as it is.

## The trace goes along

Calls to MCP servers carry `traceparent` in `_meta`, so a server that sends traces to the same place shows up under the tool
call. [Remote agents](outside-agents.md#remote-agents) get it as an HTTP header. Without telemetry nothing is added. The trace a client or an A2A caller sends is not taken over.

## When the collector is slow or gone

Agents only add to a list in memory, and never wait for the collector. Spans are sent every 5 seconds and metrics every minute.
Up to 2,048 spans wait; what comes on top is dropped, with a line in the log. An answer of 429, 502, 503 or 504, or none, is
tried again up to three times. When a command ends it waits up to 2 seconds for the last ones to leave.

The [rules for addresses](threat-model.md) are those for notices: encrypted across the internet, internal addresses only with
`--allow-internal`, never the one where cloud machines hand out credentials, no redirects and no proxy.
