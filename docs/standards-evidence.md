# Evidence for standards

The external standards Stewpot follows, in which version, how far, and the tests that show it. The page for users is [Supported standards](standards.md). Test names are in the crate
given with them; run one with `cargo test -p <crate> <name>`.

The official conformance kits of MCP and A2A run in continuous integration; see [Conformance kits](#conformance-kits). The
rest is checked against the published schemas where there are any, and against test programs written for this project. The adapters have also been
used with the official client libraries for ACP v1, A2A 1.0 and 0.3, and AG-UI, before the changes of 26 December 2026.

| Standard | Version | Supported | Section |
| --- | --- | --- | --- |
| Agent Client Protocol | v1 (schema 1.39.1) | Agent side and client side, on stdio | [ACP](#agent-client-protocol) |
| Agent2Agent | 1.0; 0.3 as a server only | Server side and client side, JSON-RPC over HTTP | [A2A](#agent2agent) |
| Model Context Protocol | 2026-07-28; 2025-11-25, 2025-06-18, 2025-03-26, 2024-11-05 (client only) | Client side and server side, tools only | [MCP](#model-context-protocol) |
| OpenTelemetry | OTLP 1.x over HTTP with JSON or Protobuf; GenAI conventions as of December 2026, in development | Sending traces, metrics and, if chosen, logs | [OpenTelemetry](#opentelemetry) |
| AG-UI | 0.0.37 | Server side, server-sent events | [Others](#others) |
| Standard Webhooks | 1.0.0 | Sending and receiving, `v1` signatures | [Others](#others) |
| Claude Code and Codex hooks | as of December 2026 | Command hooks | [Others](#others) |
| Agent Plugins | 1.0.0 and 1.1.0 | Installing and running | [Others](#others) |
| Agent Skills | `SKILL.md` | Local, in plugins and from MCP servers | [Others](#others) |

## Conformance kits

`python3 scripts/conformance.py` runs them. It names every check that may fail, with the reason, and fails when another one
does, or when one of these passes.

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

## Agent Client Protocol

`stewpot acp`. Version 2 is a preview and is not offered. Specification: <https://agentclientprotocol.com>.

| Part | State | Test in `stewpot-adapters`, file `acp` |
| --- | --- | --- |
| Every message Stewpot sends fits the published schema | Built | All of them, through `conforms`; `the_schema_check_finds_mistakes` |
| `session/list`, `resume`, `close` | Built, always advertised | `sessions_are_listed_resumed_closed_and_deleted`, `long_lists_come_in_pages` |
| `session/delete` | Built. Advertised and accepted only with `stewpot acp --allow-delete` | `deleting_is_offered_only_with_the_scope_and_never_removes_a_working_session`; in `stewpot-core`: `deleting_a_session_takes_its_subagents_and_nothing_else` |
| `session/set_config_option`: mode, and model if there is a choice (`--offer-model`) | Built | `mode_and_model_are_options` |
| Authentication methods, session forks, audio | Not offered | |

Where Stewpot differs or the standard leaves a choice:

- The mode `dangerous` cannot be chosen by an editor.
- Subagent sessions are not listed. A session can be opened only with the folder it has.
- `session/close` acts only on sessions open on this connection. For others it succeeds and does nothing.
- `session/delete` is final, takes subagent sessions along, and fails while the session works, while another process has it
  open, and for the session a named agent lives in. Artifacts stay.
- MCP servers that come with `session/load` or `session/resume` are ignored; the session keeps those it was created with.

### Starting other agents

Stewpot as the client: [Use external agents](external-agents.md). The tests are in `stewpot-adapters`, file `external_agents`, with a
made-up agent. Of published agents, Claude Code, Goose 1.64.0 and OpenCode 1.19.6 have been run, once or twice each, on 27 and
28 December 2026.

| Part | State | Test |
| --- | --- | --- |
| `initialize`, `session/new`, `session/prompt`, `session/cancel` | Built; every message fits the published schema | `both_sides_keep_to_the_schema`, `stopping_and_starting_again` |
| `session/request_permission` | Built. Only `allow_once` and `reject_once` are ever chosen | `what_it_asks_for_goes_through_the_rules`, `only_options_for_this_once_are_chosen` |
| `fs/*`, `terminal/*` | Built. Offered only when the session has such a tool and is not in plan mode | `plan_mode_lets_it_change_nothing_by_asking` |
| Message, thought and tool call updates | Built | `a_session_is_worked_in_by_the_agent` |
| Tokens and cost | `usage_update`, the older `usage` of an answer, and `token_usage`, which is a proposal and not in the schema yet | `cached_tokens_are_counted_once`, `budgets_hold` |
| `session/load`, `resume`, `fork`, modes, configuration options, commands, plans, elicitation, authentication, MCP servers for the agent | Not used | |

- A terminal's output is there when the command has ended, not while it runs.
- An agent that leaves the mode it was started in is ended, if its entry names one.

## Agent2Agent

`stewpot service --a2a`. Specification: <https://a2a-protocol.org/v1.0.0/specification/>. Stewpot answers other agents,
and can [call them](#calling-other-agents).

| Part | State | Test in `stewpot-adapters`, file `a2a` |
| --- | --- | --- |
| Messages, streams, tasks, cancel, list | Built | `version_1_uses_its_own_message_format`, `stream_emits_task_then_updates_and_context_continues` |
| Approvals as `input-required` | Built | `approval_maps_to_input_required_and_back` |
| Push updates: the four `TaskPushNotificationConfig` operations and the configuration that comes with a message | Built. Off unless the service runs with `--a2a-push`; the card says which | `updates_are_pushed_in_order_and_until_the_task_ends`, `a_deleted_push_config_gets_nothing_more_and_version_0_3_gets_the_task` |
| Push addresses are checked | Built | `push_addresses_inside_the_network_are_refused_and_redirects_not_followed` |
| File parts, gRPC, HTTP+JSON, extended card, `tenant` | Not supported; the specified errors | `version_1_uses_its_own_message_format` |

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

Stewpot as the client, version 1.0 only: [Use external agents](external-agents.md#remote-agents). The tests are in
`stewpot-adapters`, file `a2a_client`, with a made-up agent and with Stewpot's own server side. No published agent has been
tried.

| Part | State | Test |
| --- | --- | --- |
| Every request fits the published schema | Built, for sending messages | `it_gets_a_task_and_answers`; `the_schema_check_finds_mistakes` |
| `SendStreamingMessage`, `SendMessage`, `GetTask`, `SubscribeToTask` | Built | `it_gets_a_task_and_answers`, `without_streaming_and_after_a_break_it_is_looked_after` |
| `CancelTask` | Built | `stopping_tells_it_to_stop` |
| `INPUT_REQUIRED`, `AUTH_REQUIRED` | Built: a question to the user. No credentials are passed on | `what_it_asks_goes_to_the_user` |
| Signatures of agent cards | Built: ES256, ES384, EdDSA and RS256, with keys from the user only; `jku` is not fetched | `a_signature_counts_only_with_a_key_of_the_users`, `an_rsa_signature_of_the_rfc`, `the_canonical_form_is_that_of_the_specification` |
| Files in answers | Named, not loaded | `it_gets_a_task_and_answers` |
| Security schemes of the card, extensions, push updates, extended card, 0.3, gRPC, HTTP+JSON | Not used. A required extension is an error | |

- The card is used for the address and for whether it can stream. An address on another server is refused unless the user
  named it.

## Model Context Protocol

Specification: <https://modelcontextprotocol.io/specification/2026-07-28>. This compares the client with that revision, by the
requirements in [requirements.md](requirements.md). The tests are in `stewpot-mcp` unless noted.

| ID | Requirement | State | Test, or what is missing |
| --- | --- | --- | --- |
| MCP-1 | Revision 2026-07-28 | Built for tools | `http_stateless_revision` checks every request against the published schema, and its server checks headers against the body; `stdio_stateless_revision_when_supported`; `marked_parameters_become_headers` (`x-mcp-header`); `http_stateless_cancels_by_closing`. Not used: resources, prompts, completion, `subscriptions/listen` and cache times, so a changed tool list is seen only when the server starts again |
| MCP-2 | stdio and Streamable HTTP | Built | `stdio_handshake_list_and_call`, `http_json_with_legacy_session`, `http_sse_replies`. The deprecated HTTP+SSE transport is not supported |
| MCP-3 | Fall back to older revisions | Built | `stdio_older_and_unknown_revisions`, `stdio_discover_timeout_falls_back`, `stdio_server_exiting_on_discover_is_restarted_for_the_handshake`, `other_versions_of_a_modern_server` |
| MCP-4 | No Roots, Sampling or Logging | Built | `replies_to_server_requests`; none of them is declared |
| MCP-5 | `input_required` becomes a question | Built | Forms and pages: `servers_can_ask_the_user` (every retry checked against the published schema), `a_question_does_not_hold_the_servers_place`, `http_stateless_revision` (only coming back); in `stewpot-core`: `only_the_user_answers_a_question`, `only_the_flat_schema_is_a_form`, `answers_must_fit`, `secrets_are_not_asked_for_in_forms`; in `stewpot-cli`: `a_servers_question_in_the_full_interface`, `a_servers_question_in_plain_lines`, `nobody_at_the_terminal_closes_a_question`. Also tried with a server written with the official Python library 2.4.1 (form accepted, declined and closed), and in a browser with a local server. Differences below |
| MCP-6 | Extensions as separate modules | Built | Three are declared: `io.modelcontextprotocol/ui`, see MCP-18, `io.modelcontextprotocol/tasks` and `io.modelcontextprotocol/skills`. A result of one that the server did not name is refused (`a_call_can_become_a_task`, `http_stateless_revision`) |
| MCP-7 | The policy sees every call | Built | `wrapped_tools_map_annotations_by_trust`; in `stewpot-policy`: `rules_match_mcp_servers_and_tools` |
| MCP-8 | Authorization | Built, not yet tried with a real service | `signs_in_uses_the_token_and_signs_out` (discovery, PKCE with S256, `resource`, state, revocation), `answers_that_are_not_ours_are_not_used` (state, `iss`), `metadata_that_does_not_fit_is_refused` (issuer, resource, no redirects), `stewpot_is_known_in_the_order_of_the_spec` (registration), `tokens_are_renewed_once_and_not_lost`, `a_missing_permission_is_asked_for_at_the_next_sign_in`; in `stewpot-cli`: `signs_in_to_an_mcp_server`. Differences below |
| MCP-9 | Trace context in `_meta` | Built for `traceparent`, when telemetry is on | `http_stateless_revision`; in `stewpot-core`: `tools_get_the_trace_of_their_call`. `tracestate` and `baggage` are not sent |
| MCP-10 | Entries have transport, tool filter and trust | Built | `wrapped_tools_map_annotations_by_trust`, `validates_specs` |
| MCP-11 to 13 | Tasks extension: handles in the event log, polling, input and cancellation | Built, not yet tried with a real server | `a_call_can_become_a_task`; in `stewpot-core`: `work_at_a_server_goes_on_after_a_restart`, `work_ends_with_its_session_or_its_server`. Notifications about tasks are not subscribed to. `ttlMs` is not used: a task counts as lost when the server says that it does not know it. The tasks of revision 2025-11-25 are not supported |
| MCP-14 | One task abstraction | Built | In `stewpot-core`: `background_subagent_reports_later`, `background_shell_task_reports_at_next_turn`, `work_at_a_server_goes_on_after_a_restart` |
| MCP-15 to 17 | Skills extension, by opt-in | Built, not yet tried with a real server | `a_server_publishes_skills`; in `stewpot-core`: `a_servers_skill_needs_the_user_and_again_when_it_changed`, `only_usable_skills_are_offered`. `skills/get` and `directoryRead` are not used, and skills with `dynamic` files are not offered |
| MCP-18 | MCP Apps, `2026-01-26` | Built, stricter than the specification | `a_result_comes_with_its_page_and_the_page_can_ask_for_calls` and `only_pages_of_mcp_apps_are_taken_and_only_while_they_are_on` in `stewpot-cli`, file `mcp_pages`; `a_tool_says_who_may_call_it_and_which_page_it_has` |

### Stewpot as the server

MCP-20: [Use Stewpot from another agent](mcp-server.md). The tests are in `stewpot-adapters`, file `mcp_server`, unless noted. Stewpot's own client gets
along with it (`an_mcp_client_can_use_it`). No other published client has been tried.

| Part | State | Test |
| --- | --- | --- |
| Revision 2026-07-28 on stdio and Streamable HTTP | Built for tools; results fit the published schema | `it_speaks_the_current_revision`, `requests_that_break_the_rules_get_the_right_errors` |
| 2025-11-25, 2025-06-18, 2025-03-26 | Built, with `initialize`; over HTTP without sessions and streams | `older_programs_shake_hands_first` |
| Tasks extension | Built: `tasks/get`, `tasks/cancel`; `tasks/update` is accepted and has nothing to answer. Not built: `subscriptions/listen`, so programs poll | `long_work_is_a_task` |
| Work that waits for the user | A state in the result, or the task's message. No elicitation, as the program could answer that itself | `only_the_user_gives_permission`, `permission_comes_from_another_process` |
| Sign-in over HTTP | Stewpot's own tokens. The authorization of the specification (OAuth) is optional and not built | `a_token_gives_no_more_than_its_scopes` |
| Progress, logging, resources, prompts | Not built, and not declared | |

How questions (MCP-5) differ from the specification, or narrow it:

- Only on 2026-07-28 and only during a tool call. Servers of older revisions are told that nobody can be asked.
- When nobody answers in time, or nobody can, the server gets `cancel`, not `decline`: nobody said no. A server that then asks
  again, or that has asked ten times, ends the call with an error.
- A form that asks for a password, key, token, code or card number is refused, and the call ends with an error. This goes by the
  English words in the form.
- `pattern`, and rules for the whole form such as `allOf`, are refused, as the specification leaves them out. Fields are shown in
  alphabetical order, those that must be filled in first; the server's order is lost.
- Pages open only at `https` addresses, or `http` on this computer, and never with a user name in the address.
- Editors on ACP show no such questions: they are closed at once. A caller over A2A hears that the owner was asked, but not what.

How pages (MCP-18) differ from the specification, or narrow it:

- The frame is one, on Stewpot's own address, and the browser gives it an opaque origin by its policy. The specification wants two frames on another
  origin. So there is no storage, and `_meta.ui.domain` is not used.
- Domains and permissions in `_meta.ui` are not given. The frame has no network at all, no WebRTC and no `XSLTProcessor`, and a page cannot put
  frames in itself.
- Not there: `resources/read`, `ui/update-model-context`, `notifications/message`, `sampling/createMessage`, and any display mode but `inline`. Asking for one
  is answered with an error, or with `inline`.
- `ui/message` puts the text into the message box. The user sends it, or does not.
- Pages of plugins use the same messages, with an act of the panel for each tool.

How sign-in (MCP-8) differs from the specification, or narrows it:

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
  fetched. A tool whose schema cannot be used is left out. (`stewpot-core`: `schemas_are_2020_12_unless_they_say_otherwise`)
- A server that uses `x-mcp-header` wrongly loses only that tool (`http_stateless_revision`).

## OpenTelemetry

`stewpot telemetry`. What is sent: [Send telemetry](telemetry.md). The tests are in `stewpot-server` unless noted.

| ID | Requirement | State | Test, or what is missing |
| --- | --- | --- | --- |
| TEL-1 | Traces, metrics and logs in OpenTelemetry form | Partial | `spans_and_metrics_follow_the_conventions_and_hold_no_content`. **No logs signal**; the event log stays on the computer |
| TEL-2 | Spans for turns, model calls, tools, hooks and policy decisions | Built | The same |
| TEL-3 | Off by default; content only by opt-in, redacted | Built | `content_goes_only_when_asked_for_and_without_secrets`; in `stewpot-cli`: `telemetry_goes_where_the_user_says_and_without_content` |
| TEL-4 | Metrics for tokens, cache, cost, latency, tools, approvals, verdicts and compactions | Built | `spans_and_metrics_follow_the_conventions_and_hold_no_content`. |
| TEL-6 | Trace context to MCP servers, subagents and A2A peers | Built | MCP and subagents: see MCP-9 and the first test. A2A: `it_gets_a_task_and_answers` in `stewpot-adapters`, file `a2a_client`. Stewpot does not take over the trace of its callers |

Where Stewpot differs or the standard leaves a choice:

- JSON only, not Protobuf or gRPC, and not compressed. A collector's usual HTTP port takes JSON.
- The `OTEL_*` variables are ignored, on purpose.
- An MCP call is one `execute_tool` span with `mcp.method.name`, not two spans.
- A slow or dead collector never holds an agent up: `a_collector_that_never_answers_holds_nobody_up`. Retries follow OTLP:
  `only_some_answers_are_worth_another_try`.
- There is no published JSON schema for OTLP, so its shape is checked by hand-written tests. No real collector has been tried.

## Others

| Standard | Tests |
| --- | --- |
| AG-UI | `stewpot-adapters`, file `ag_ui`: `run_streams_text_events`, `approval_is_an_interactive_event` |
| Standard Webhooks | `stewpot-server`: `signature_matches_the_published_one`; `stewpot-core`: `a_webhook_says_who_and_what_kind_and_is_tried_again`. What differs: [Get notifications](notifications.md). Receiving: `stewpot-server`: `standard_example`, and file `incoming`. What differs: [Start work from webhooks](webhooks.md#what-is-accepted) |
| Web Push (RFC 8030, 8188, 8291, 8292) | `stewpot-server`: `the_published_example_comes_out_byte_for_byte`, `keys_are_derived_as_published`, `a_proof_is_what_the_standard_describes`, with the values of the RFCs, and file `web`: `a_browser_gets_encrypted_notifications_until_it_is_signed_out`. No real push service has been tried |
| GitHub webhooks (`X-Hub-Signature-256`) | `stewpot-server`: `github_example`, with the values GitHub publishes, and file `incoming`. No event from GitHub itself has been tried |
| Hooks | `stewpot-core`, file `ecosystem`: `tool_hooks_get_the_shared_input_and_decide`, `hooks_of_a_project_run_after_trust_and_approval`. What differs: [hooks-and-plugins.md](hooks.md#where-stewpot-differs) |
| Agent Plugins | `stewpot-core`: `an_agent_plugin_works_and_gets_what_the_schema_says`, `servers_and_hooks_are_checked_one_by_one`. What differs: [hooks-and-plugins.md](write-plugins.md#agent-plugins) |
| Agent Skills | `stewpot-core`: `skills_disclose_progressively_and_record_loads`, `skills_respect_trust_imports_and_flags` |
