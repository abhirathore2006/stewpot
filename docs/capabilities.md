# What is built, one by one

Every requirement of [requirements.md](requirements.md) and [cloud-capabilities.md](cloud-capabilities.md), judged from the
code and its tests on 27 December 2026.

- **Built:** the code does it, and an automated test fails without it. The test is named.
- **Built, not tested:** the code or document is there, but no automated test covers the point.
- **Partial:** a part is missing. The line says which.
- **Missing:** not there.

| Area | Built | Built, not tested | Partial | Missing |
| --- | ---: | ---: | ---: | ---: |
| [Design principles](#design-principles) | 10 | 0 | 1 | 0 |
| [Core protocol](#core-protocol) | 12 | 0 | 0 | 0 |
| [Session identity](#session-identity) | 12 | 0 | 1 | 0 |
| [SDKs](#sdks) | 18 | 0 | 2 | 0 |
| [Tools](#tools) | 14 | 0 | 0 | 0 |
| [Permissions, modes and policy](#permissions-modes-and-policy) | 19 | 0 | 1 | 0 |
| [Sandbox and security](#sandbox-and-security) | 14 | 0 | 2 | 0 |
| [Client security](#client-security) | 14 | 2 | 2 | 0 |
| [Hooks, plugins and skills](#hooks-plugins-and-skills) | 32 | 0 | 1 | 0 |
| [MCP](#mcp) | 32 | 0 | 0 | 1 |
| [Other harnesses' files](#other-harnesses-files) | 11 | 0 | 1 | 0 |
| [Models, context, memory and scratchpads](#models-context-memory-and-scratchpads) | 30 | 0 | 0 | 0 |
| [Subagents, tasks and messages](#subagents-tasks-and-messages) | 20 | 0 | 2 | 1 |
| [Always-on agents, schedules and timers](#always-on-agents-schedules-and-timers) | 26 | 0 | 1 | 1 |
| [Adapters](#adapters) | 19 | 0 | 0 | 0 |
| [Settings](#settings) | 14 | 0 | 0 | 0 |
| [Sensitive information](#sensitive-information) | 6 | 0 | 0 | 0 |
| [Guardrails](#guardrails) | 5 | 0 | 0 | 0 |
| [Pictures and PDFs in a request](#pictures-and-pdfs-in-a-request) | 12 | 0 | 0 | 0 |
| [Dictation](#dictation) | 10 | 0 | 0 | 0 |
| [Project checks](#project-checks) | 8 | 0 | 0 | 0 |
| [Setup of copies](#setup-of-copies) | 8 | 0 | 0 | 0 |
| [Attempts](#attempts) | 8 | 0 | 0 | 0 |
| [Review of changes](#review-of-changes) | 14 | 0 | 0 | 0 |
| [Files of a session](#files-of-a-session) | 3 | 0 | 0 | 0 |
| [The web app](#the-web-app) | 10 | 0 | 0 | 0 |
| [Usage and inbox](#usage-and-inbox) | 4 | 0 | 0 | 0 |
| [Work board](#work-board) | 12 | 0 | 0 | 0 |
| [The terminal interface](#the-terminal-interface) | 3 | 0 | 0 | 0 |
| [Language servers](#language-servers) | 9 | 0 | 0 | 0 |
| [Network control](#network-control) | 5 | 0 | 0 | 0 |
| [Telemetry, audit and replay](#telemetry-audit-and-replay) | 12 | 0 | 0 | 0 |
| [Stability](#stability) | 11 | 0 | 1 | 0 |
| [Feature flags and releases](#feature-flags-and-releases) | 11 | 0 | 2 | 0 |
| [Verification](#verification) | 6 | 0 | 0 | 0 |
| [Setup and storage (cloud)](#setup-and-storage-cloud) | 6 | 0 | 1 | 0 |
| [Always-on agents (cloud)](#always-on-agents-cloud) | 6 | 0 | 1 | 0 |
| [Orchestration (cloud)](#orchestration-cloud) | 6 | 0 | 0 | 0 |
| [Safe auto mode (cloud)](#safe-auto-mode-cloud) | 4 | 0 | 0 | 0 |
| [Artifacts (cloud)](#artifacts-cloud) | 3 | 0 | 0 | 0 |
| [Access and control (cloud)](#access-and-control-cloud) | 4 | 0 | 3 | 0 |
| [More reach (cloud, stage 2)](#more-reach-cloud-stage-2) | 6 | 0 | 3 | 2 |
| [Suggested later (cloud)](#suggested-later-cloud) | 6 | 0 | 0 | 0 |
| **All 527** | **495** | **2** | **25** | **5** |

`engine::budgets_stop_the_turn` means the test `budgets_stop_the_turn` in the file that [the list at the end](#test-files)
calls `engine`. `site/build.py --check` runs in CI. It fails when a requirement is not here exactly once, a named test does
not exist, or the counts are wrong. It cannot tell whether a test still proves what the line says.

Linux and macOS are meant unless a line says otherwise. On Windows there is no sandbox, and most of the rest runs in a CI job
that only reports failures.

## The largest gaps

In the order in which they matter to one person who runs this at home. Small is about a day of work for one developer,
medium up to a week, large more.

| | Gap | Why it matters | Size |
| --- | --- | --- | --- |
| 1 | **Nothing to download:** archives, image and packages are built and tried, but none is published or signed (CLD-17, CSEC-16, SDK-12). [What is left](publishing.md) needs the owner's accounts | Everyone builds from source | Small |

After these: denied files that appear while a command runs on Linux (POL-5).

## Only tried with a stand-in

These are tested against servers written for the tests, or against copies of the real thing. A real service can still behave
differently.

| What | Tried with | Not tried with |
| --- | --- | --- |
| Models | Scripted answers. By hand: several models through OpenRouter | The APIs of Anthropic and OpenAI directly |
| Sign-in with a ChatGPT plan | A stand-in for OpenAI's servers | A real account |
| External agents: Codex, Gemini CLI, Goose, OpenCode, Claude Agent, and Stewpot's tools for them | A made-up agent, and the published schemas of ACP and MCP. By hand on macOS: Goose and OpenCode with one task each | Codex, Gemini CLI and Claude Agent through their entries; Stewpot's tools in Goose and OpenCode; Linux |
| Remote agents (A2A) | A made-up agent, the published A2A schema, and Stewpot's own A2A side | Any published agent |
| Stewpot as an MCP server | Programs written for the tests, the published schemas, and Stewpot's own MCP client | Claude Code, Codex or another program |
| MCP servers, their sign-in and their questions | Servers written for the tests, and the published schema | A public MCP server |
| Incoming webhooks | The examples GitHub and Standard Webhooks publish | GitHub itself |
| Notifications | A receiver written for the tests | ntfy, Slack or another service |
| Web Push | The examples of the RFCs, a push service written for the tests, and Chrome with messages from its developer tools | Google's, Apple's, Mozilla's or Microsoft's push service, and any phone |
| Stored credentials (CLD-7) | A server on the same computer | GitHub or another real service |
| Postgres and object storage | Real Postgres 14 and 18, and one S3-compatible server, in CI | AWS S3, Cloudflare R2, hosted Postgres |
| OpenTelemetry | A receiver written for the tests | A real collector |
| ACP, A2A and AG-UI | The official client libraries, by hand, before the changes of 26 December 2026 | An editor, or another agent; pushed A2A updates |
| Dictation | Stand-ins for the recorder, the program and the server, and Chromium with sound made in the page | A microphone, whisper.cpp, a real service, Firefox and Safari |
| Desktop app | Linux in CI. By hand on macOS | Notifications, the count in the Dock and the menu bar icon on macOS; a Stewpot behind real HTTPS |

## Design principles

What each asks for: [requirements.md](requirements.md#design-principles).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| P-1 | Built | `rust-in-process::initialize_reports_version_and_all_scopes` |
| P-2 | Built | One schema gives the types and functions of the three SDKs and [their reference](sdk-reference.md): `schema::document_has_every_method_and_event`, `py-generated::test_matches_schema`, `sdk-reference::every_group_has_an_example_in_each_language`; CI also runs `cargo xtask sdk --check` |
| P-3 | Built | `engine::a_custom_tool_takes_a_role_and_its_long_output_is_kept_aside`, `longrun::state_lives_in_the_configured_store` |
| P-4 | Built | `engine::resume_in_a_new_engine_keeps_context`, `engine::a_fork_starts_from_an_earlier_event` |
| P-5 | Built | `engine::manual_mode_asks_and_runs_on_approval` |
| P-6 | Built | `invariants::deny_always_rejects`, `invariants::hooks_only_reject` |
| P-7 | Built | `invariants::capability_check_rejects_out_of_scope_calls`, `ecosystem::project_tools_cannot_widen_the_sandbox` |
| P-8 | Built | `types::untrusted_labels`, `context::untrusted_input_is_labelled`, `incoming::an_event_is_data_and_cannot_loosen_approve_or_choose` |
| P-9 | Built | `acp::refused_when_flag_is_off`, `a2a::refused_when_flag_is_off`, `ag-ui::refused_when_flag_is_off`. The core does not depend on the adapters |
| P-10 | Partial | macOS (ARM64) and Linux (x86-64) are tested in CI. Windows has no sandbox, and its CI job may fail without failing the run. Linux on ARM64 and Intel Macs are not in CI |
| P-11 | Built | `invariants::failures_fail_closed`, `reviewer::verdicts_fail_closed`, `ecosystem::a_hook_never_grants_and_a_broken_one_rejects` |

## Core protocol

What each asks for: [requirements.md](requirements.md#core-protocol).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| PROTO-1 | Built | `schema::document_has_every_method_and_event`, `methods::names_are_unique_and_only_initialize_is_open` |
| PROTO-2 | Built | stdio and WebSocket: `cli::serve_stdio_speaks_json_rpc`, `websocket::round_trip_with_authorization_header`. Server-sent events only through AG-UI |
| PROTO-3 | Built | `versions::version_negotiation`, `connection::bad_initialize_params_and_version` |
| PROTO-4 | Built | `events::round_trip_and_unknown_fields`, `events::unknown_type_is_skipped` |
| PROTO-5 | Built | `engine::a_fork_starts_from_an_earlier_event`, `engine::sessions_are_listed_by_folder_agent_and_time` |
| PROTO-6 | Built | `engine::an_interrupt_ends_a_running_command`, `longrun::what_the_user_adds_in_the_last_instant_of_a_turn_starts_the_next_one` |
| PROTO-7 | Built | `eventlog::append_read_and_chain`, `engine::several_clients_see_the_same_events` |
| PROTO-8 | Built | `engine::several_clients_see_the_same_events` |
| PROTO-9 | Built | `longrun::an_unanswered_request_ends_as_a_no`, `engine::client_side_tools_round_trip` |
| PROTO-10 | Built | Mode, model, budgets and rules change in a running session, each with an event that names who did it: `acp::mode_and_model_are_options`, `longrun::a_running_session_gets_other_rules_and_budgets`, `longrun::new_rules_reach_a_subagent_that_works` |
| PROTO-11 | Built | `rust-framing::error_responses_decode_into_rpc_errors`, `connection::rate_limit_applies_per_connection` |
| PROTO-12 | Built | `connection::requests_before_initialize_are_unauthenticated`, `websocket::non_loopback_bind_without_tls_is_refused`, `repeat::the_same_call_happens_once_also_after_a_restart` |

## Session identity

What each asks for: [requirements.md](requirements.md#session-identity-and-resume).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| SID-1 | Built | `types::session_id_shape` |
| SID-2 | Built | `remote::signs_in_with_a_code_and_works_there_until_revoked`, `acp::sessions_are_listed_resumed_closed_and_deleted`. Telemetry carries it as an attribute, without a test for that |
| SID-3 | Built | `engine::resume_in_a_new_engine_keeps_context`, `remote::resume_joins_a_turn_that_is_still_running` |
| SID-4 | Built | `engine::several_clients_see_the_same_events`, `engine::second_writer_is_refused` |
| SID-5 | Built | `backup::everything_comes_back_except_secrets_unless_asked`, `eventlog::logs_from_older_builds_still_open` |
| SID-6 | Built | `engine::a_fork_starts_from_an_earlier_event`, `longrun::subagent_returns_its_answer_to_the_parent` |
| SID-7 | Built | `engine::other_owners_cannot_see_sessions` |
| SID-8 | Built | `acp::sessions_are_listed_resumed_closed_and_deleted`, `a2a::stream_emits_task_then_updates_and_context_continues`. A2A task IDs are forgotten when the service restarts |
| SID-9 | Built | MCP servers, at their start and in every message: `cli-mcp-pages::a_server_is_not_told_of_the_session`. Remote agents: `a2a-client::it_gets_a_task_and_answers` |
| SID-10 | Partial | Mode, tools, name, scratchpad, timers and tasks come back: `longrun::a_scratchpad_follows_its_session`, `longrun::timers_survive_a_service_restart`. Feature flags come back too: `admin::a_resumed_session_keeps_its_flags_except_for_locked_ones`. Rules from files are read again, not restored as they were: a rule that was taken away must not come back. The log says what is different: `engine::a_resumed_session_says_what_changed_in_the_settings` |
| SID-11 | Built | `engine::dangerous_mode_is_confirmed_again_on_resume` |
| SID-12 | Built | `engine::sessions_are_listed_by_folder_agent_and_time`, `engine::resume_in_a_new_engine_keeps_context` |
| SID-13 | Built | `aside::a_side_question_is_answered_and_leaves_no_trace_for_the_agent`, `aside::a_side_question_does_not_wait_for_the_turn`, `aside::a_side_question_counts_for_budgets`, `aside::a_side_question_goes_through_the_same_checks`, `aside::a_side_question_ends_with_the_session`, `cli::a_side_question_from_the_command_line`. One at a time; external agents answer none |

## SDKs

What each asks for: [requirements.md](requirements.md#sdk-requirements).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| SDK-1 | Built | `py-generated::test_matches_schema`; CI also runs `cargo xtask sdk --check` for the three languages |
| SDK-2 | Partial | Sessions, agents, schedules and approvals go through the protocol: `remote::signs_in_with_a_code_and_works_there_until_revoked`. Commands for MCP, hooks, plugins, credentials, trust, storage and telemetry work on local files |
| SDK-3 | Built | `rust-transports::connect_ws_sends_the_token_and_speaks_json_rpc`, `rust-in-process::initialize_reports_version_and_all_scopes`, `ts-integration::a scripted turn runs end to end against the real core`, `py-integration::test_scripted_turn_end_to_end` |
| SDK-4 | Built | `engine::client_side_tools_round_trip`, `ts-session::client-side tools register and answer tool.requested with tool/result`, `py-session::test_client_side_tools` |
| SDK-5 | Built | Hooks, asked before a tool call and told after it: `engine::a_client_hook_decides_before_a_call`, `engine::a_client_hook_is_only_ever_stricter`, `engine::a_client_hook_that_does_not_answer_refuses`, `engine::a_client_hook_holds_for_subagents`, `engine::a_client_hook_does_not_see_what_is_masked`, `engine::client_hooks_have_limits`; in each language: `ts-hooks::functions of a program decide before calls and are told after them`, `py-hooks::test_functions_of_a_program_decide_before_calls_and_are_told_after_them`, `sdk-hooks::functions_of_a_program_decide_before_calls_and_are_told_after_them`. Approvals: `py-session::test_approval_handler`. A hook before each call is the policy callback; there is none that replaces the policy |
| SDK-6 | Built | `rust-framing::run_folds_deltas_and_waits_for_turn_finished`, `ts-fold::deltas fold into the partial text and complete at model.message`, `py-fold::test_deltas_fold_and_complete` |
| SDK-7 | Built | `engine::output_schema_is_enforced_with_retry` |
| SDK-8 | Built | A sandbox: `sandbox-program::a_program_confines_commands`, `sandbox-program::a_program_that_does_not_hold_is_not_used`, `sandbox-program::a_program_is_told_what_counts`, `cli::a_program_of_the_user_can_be_the_sandbox`. Models, memory and a reviewer: `client-parts::a_session_uses_what_a_program_serves`, `client-parts::an_action_that_the_reviewer_allows_runs`, `client-parts::a_reviewer_that_fails_or_is_gone_allows_nothing`, `client-parts::parts_are_for_sessions_of_the_same_user_while_they_are_served`, `client-parts::a_turn_waits_a_moment_for_a_program_that_comes_back`, `client-parts::a_call_waits_a_moment_for_a_reviewer_that_comes_back`, `client-parts::pictures_go_to_models_of_a_program_that_take_them`; in each language, with a lost connection: `ts-parts::a session uses the models, memory and reviewer of a program`, `py-parts::test_a_session_uses_the_models_memory_and_reviewer_of_a_program`, `sdk-parts::a_session_uses_the_models_memory_and_reviewer_of_a_program`, `client-parts::what_waits_for_a_dead_connection_is_asked_over_the_new_one`, `client-parts::a_session_that_opens_after_a_restart_waits_for_its_memory`, `connection::answers_of_a_program_wait_for_no_place_and_no_limit` |
| SDK-9 | Built | A stand-in core and replay in each: `ts-session::replayCore replays a recording deterministically`, `py-session::test_replay_core_is_deterministic`, `rs-testing::a_recording_plays_the_same_each_time` |
| SDK-10 | Built | `rust-framing::initialize_result_is_kept`, `py-session::test_version_mismatch`, `ts-session::a major-version mismatch fails the connection` |
| SDK-11 | Built | `cli::run_prints_the_answer_and_exits_zero`, `cli::run_without_approval_rejects_and_the_model_hears_it` |
| SDK-12 | Partial | All three work, from source only: `ts-integration::a scripted turn runs end to end against the real core`. The packages are built and tried from outside the repository (`scripts/packages.sh`), but none is published to npm, PyPI or crates.io |
| SDK-13 | Built | `rust-in-process::missing_scope_is_forbidden`, `rust-transports::spawn_uses_a_clean_environment_and_the_cli_contract` |
| SDK-14 | Built | The same scenarios, from one file, against the engine with a scripted model: `ts-conformance::the scenarios use every function`, `py-conformance::test_scenarios`, `sdk-conformance::the_shared_scenarios_pass`. Hooks and what is worked out from events have a shared file each: `ts-activity::events come to the same as in the other SDKs`, `py-activity::test_events_come_to_the_same_as_in_the_other_sdks`, `rust-activity::events_come_to_the_same_as_in_the_other_sdks`. Lost connections are tested in each language by itself |
| SDK-15 | Built | `config::sdk_sessions_load_nothing_by_default` |
| SDK-16 | Built | `config::sdk_sessions_load_nothing_by_default`, `longrun::a_token_for_one_agent_reaches_nothing_of_the_others`, `broker::owners_and_configurations_are_isolated` |
| SDK-17 | Built | `engine::other_owners_cannot_see_sessions`, `authz::token_matrix` |
| SDK-18 | Built | Secrets are taken out: `masking-rules::events_are_cleaned_where_they_tell_something`. Folders are named to clients that may read the configuration, and not to others: `ecosystem::folders_of_this_computer_are_told_only_to_who_may_read_the_configuration`, `places::only_paths_of_this_computer_are_hidden`. What tools print and people are asked stays as it is |
| SDK-19 | Built | `config::the_administrators_limits_hold_for_every_session`. Before this list was written, sessions that name no source did not get them |
| SDK-20 | Built | A test fails when the protocol gets a method without a function: `ts-conformance::every method has a function`, `py-conformance::test_every_method_has_a_function`, `sdk-conformance::every_method_has_a_function`. What the web app reckons from events comes out the same: `web-logic::the SDKs work out the same from events as this app`. [What is closed](sdks.md#what-the-apps-can-do-and-the-sdks-cannot) is written by hand |

## Tools

What each asks for: [requirements.md](requirements.md#tool-system).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| TOOL-1 | Built | `engine::manual_mode_asks_and_runs_on_approval`, `declarative::validation` |
| TOOL-2 | Built | `engine::manual_mode_asks_and_runs_on_approval`, `engine::edits_checkpoint_and_rewind`, `engine::budgets_stop_the_turn`, `engine::an_interrupt_ends_a_running_command` |
| TOOL-3 | Built | `engine::a_custom_tool_takes_a_role_and_its_long_output_is_kept_aside` |
| TOOL-4 | Built | `engine::edits_checkpoint_and_rewind`, `difference::every_added_line_starts_a_line_of_the_diff` |
| TOOL-5 | Built | `invariants::capability_check_rejects_out_of_scope_calls`, `ecosystem::declarative_tools_run_argv_through_policy` |
| TOOL-6 | Built | Command tools: `ecosystem::project_tools_cannot_widen_the_sandbox`. Local MCP servers: `confined::a_server_reaches_nothing_it_was_not_given`, `confined::what_a_project_or_plugin_names_itself_opens_nothing`, `confined::only_named_hosts_are_reached_and_a_refused_one_is_named`, `confined::what_was_refused_can_be_allowed_with_the_text_shown`. Hooks: `cli::hooks_run_in_the_sandbox_and_only_the_user_opens_it`. There are no WASM tools |
| TOOL-7 | Built | `mcp-tools::annotations_only_tighten`, `mcp-client::wrapped_tools_map_annotations_by_trust` |
| TOOL-8 | Built | `engine::plan_mode_rejects_edits_and_hides_mutating_tools`, `longrun::a_subagent_can_be_described_in_the_configuration` |
| TOOL-9 | Built | `engine::parallel_safe_calls_run_together`, `longrun::edits_of_one_file_are_not_lost` |
| TOOL-10 | Built | `engine::an_interrupt_ends_a_running_command`, `sandbox::timeout_kills_tree`, `longrun::background_shell_task_reports_at_next_turn` |
| TOOL-11 | Built | `engine::a_custom_tool_takes_a_role_and_its_long_output_is_kept_aside` |
| TOOL-12 | Built | Experimental, off by default. `engine::large_catalogues_are_found_by_search` |
| TOOL-13 | Built | Experimental, off by default. `engine::scripts_go_through_policy_call_by_call`, `code::nothing_outside_the_language_is_reachable` |
| TOOL-14 | Built | `engine::a_custom_tool_takes_a_role_and_its_long_output_is_kept_aside` |

## Permissions, modes and policy

What each asks for: [requirements.md](requirements.md#permissions-modes-and-policy).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| POL-1 | Built | `longrun::a_rule_whose_path_says_no_folder_is_refused_everywhere`, `config::a_rule_that_can_never_match_is_a_mistake`, `engine::scripts_go_through_policy_call_by_call`, `longrun::subagent_policy_is_never_looser` |
| POL-2 | Built | `invariants::token_binds_to_its_action`; the compiler refuses to run a tool without one |
| POL-3 | Built | `invariants::deny_always_rejects`, `engine::deny_list_holds_in_dangerous_mode` |
| POL-4 | Built | `engine::shell_reads_of_denied_paths_are_blocked`, `invariants::rules_match_mcp_servers_and_tools`, `shellparse::nested_shells`, `pattern::hosts` |
| POL-5 | Partial | `denied::a_pattern_closes_files_in_commands_and_no_trick_opens_them`, `denied::a_denied_host_is_out_of_reach_however_it_is_asked_for`, `proxy::a_denied_host_is_closed_in_every_spelling`, `scratch::deny_rules_with_patterns_and_hosts_reach_the_sandbox_and_file_tools`, `seatbelt::deny_path_inside_workspace_is_unreadable_and_unwritable`. Missing on Linux: a matching file that appears while a command runs is open to that command, though not to the next, `denied::files_that_come_later` |
| POL-6 | Built | `config::the_administrators_limits_hold_for_every_session`, `config::project_cannot_loosen` |
| POL-7 | Built | `invariants::imported_config_cannot_add_allow_rules`, `longrun::moved_state_folders_are_still_off_limits` |
| POL-8 | Built | `allow-covers::every_command_needs_a_rule`, `invariants::auto_reviews_destructive` |
| POL-9 | Built | Rules for one run, and what nobody was there to allow: `cli::a_run_takes_rules_and_says_what_nobody_allowed`. `engine::allow_for_session_is_remembered`, `engine::rejection_reaches_the_model`, `engine::the_agent_reads_why_a_call_was_refused`, `longrun::an_unanswered_request_ends_as_a_no` |
| POL-10 | Built | `danger::download_piped_to_shell`, `engine::auto_mode_reviews_with_the_session_model` |
| POL-11 | Built | `engine::review_all_with_a_chosen_reviewer` |
| POL-12 | Built | `longrun::the_reviewer_does_not_take_a_parents_task_for_the_users_request` |
| POL-13 | Built | `reviewer::verdicts_fail_closed`, `reviewer::an_answer_that_cannot_be_read_is_asked_for_once_more`, `reviewer::a_connection_that_breaks_is_tried_once_more`, `engine::an_unsure_reviewer_tells_the_user_why` |
| POL-14 | Built | `engine::rejection_reaches_the_model`, `engine::three_rejections_pause` |
| POL-15 | Built | `invariants::auto_reviews_destructive` |
| POL-16 | Built | `config::project_cannot_loosen`, `invariants::loosening_needs_user_or_client` |
| POL-17 | Built | `engine::deny_list_holds_in_dangerous_mode` |
| POL-18 | Built | `invariants::loosening_needs_user_or_client` |
| POL-19 | Built | `engine::deny_list_holds_in_dangerous_mode`, `longrun::a_lead_answers_for_the_user_and_is_named_in_the_log` |
| POL-20 | Built | `cli::explain_shows_the_deny_rule` |

## Sandbox and security

What each asks for: [requirements.md](requirements.md#sandboxing-and-security).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| SBX-1 | Partial | None, OS-native, [containers](sandbox.md): `sandbox-container::a_command_gets_a_container_with_its_places`, `cli::a_container_that_does_not_hold_is_not_used`, `real-container::a_real_container_confines_commands`, microVMs with Kata as the runtime of the container, and a program of the user. None on other computers, which is out of the plan |
| SBX-2 | Built | macOS: `seatbelt::writes_only_inside_write_roots`, and none of these places can be replaced by a link: `seatbelt::what_may_be_written_cannot_be_moved_away`. Linux: `bubblewrap::writes_only_inside_write_roots`. Windows: none |
| SBX-3 | Built | `seatbelt::no_network_blocks_curl`, `bubblewrap::no_network_blocks_curl` |
| SBX-4 | Built | What it may write and which hosts it reaches: `session-profile::a_call_gets_no_more_than_its_tool_declares`, `ecosystem::project_tools_cannot_widen_the_sandbox`, `cli::what_the_user_opened_is_for_commands_and_checks`. What it may read: `cli::a_tool_made_of_a_command_reads_only_what_it_declares`, `cli::a_tool_made_of_git_works_in_a_working_tree`, `confine::a_tool_with_declared_files_opens_no_others`, `confine::a_link_that_comes_after_the_answer_of_the_policy_opens_nothing`, `confine::a_link_in_place_of_an_opened_folder_opens_nothing`; one that names nothing reads what the agent's commands can. Tools of plugins that name what they use: `cli-plugins::a_part_gets_what_it_declares_and_nothing_else` |
| SBX-5 | Built | `seatbelt::hosts_network_goes_only_through_the_filtering_proxy`, `bubblewrap::hosts_network_goes_only_through_the_filtering_proxy` |
| SBX-6 | Partial | Of commands and hooks, with all they start: `command-limits::memory_is_counted_over_all_the_command_started`, `command-limits::processes_and_processor_time_are_limited`, `seatbelt::a_sandboxed_command_over_its_limits_is_ended`, `bubblewrap::a_sandboxed_command_over_its_limits_is_ended`, `engine::a_command_over_its_limits_is_ended_and_says_why`, `sandbox::timeout_kills_tree`, `sandbox::caps_output`. Local MCP servers, with processor time for each call: `confined::a_server_that_uses_too_much_is_ended_and_time_counts_for_each_call`, `command-limits::processor_time_of_a_server_counts_for_each_call`. On Windows only time and output are limited |
| SBX-7 | Built | `engine::no_sandbox_needs_acknowledgement_for_auto`, `cli::without_a_sandbox_the_image_refuses_and_the_service_warns` |
| SEC-1 | Built | `intercept::the_server_gets_the_value_and_the_command_does_not`, `credentials::the_first_use_asks_and_each_use_is_recorded_without_the_value` |
| SEC-2 | Built | `live-output::the_model_and_commands_cannot_stream_a_secret`, `masking-rules::events_are_cleaned_where_they_tell_something`, `otlp::content_goes_only_when_asked_for_and_without_secrets` |
| SEC-3 | Built | `sandbox::environment_is_not_inherited`, `confined::a_server_reaches_nothing_it_was_not_given`, `mcp-client::stdio_environment_is_allowlisted` |
| SEC-4 | Built | `types::untrusted_labels`, `engine::script_results_keep_the_untrusted_label` |
| SEC-5 | Built | `untrusted::an_allow_rule_does_not_cover_a_risky_call_after_untrusted_content`, `untrusted::subagents_get_it_and_give_it_back`, `untrusted::files_pass_it_on_until_the_user_forgets_them`, `untrusted::it_survives_a_restart_and_a_fork_but_not_going_back_before_it`, `untrusted::a_call_that_takes_a_listed_file_is_decided_with_that_in_mind`, `untrusted::what_changes_during_a_wait_is_asked_about_again`, `untrusted::a_schedule_remembers_that_untrusted_content_may_be_behind_it`, `config::nobody_goes_below_what_the_administrator_set_for_untrusted_content`, `untrusted::what_an_earlier_version_kept_still_counts`. Files are followed by name, and a cloned repository does not count: [untrusted-content.md](untrusted-content.md#what-this-does-not-do) |
| SEC-6 | Built | `config::untrusted_projects_load_nothing`, `cli::trust_is_given_to_the_folder_that_is_meant`, `cli::trust_is_taken_back`, `ecosystem::hooks_of_a_project_run_after_trust_and_approval` |
| SEC-7 | Built | `plugins::install_load_tamper_disable`, `cli::hooks_of_a_project_are_approved_by_hand`. No signing |
| SEC-8 | Built | `invariants::default_deny_holds_in_dangerous_mode`, `longrun::moved_state_folders_are_still_off_limits` |
| SEC-9 | Built | `eventlog::every_edit_breaks_the_chain` |

## Client security

What each asks for: [requirements.md](requirements.md#client-security).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| CSEC-1 | Built, not tested | A document: [threat-model.md](threat-model.md) |
| CSEC-2 | Built | `websocket::bad_tokens_refused_at_upgrade`, `connection::token_failures_are_refused_and_connection_closes`. Tokens, not mutual TLS |
| CSEC-3 | Built | `authz::no_token_matrix`, `web::someone_who_is_not_signed_in_gets_the_sign_in_page_and_nothing_else` |
| CSEC-4 | Built | `websocket::non_loopback_bind_without_tls_is_refused`, `websocket::tls_round_trip` |
| CSEC-5 | Built | `websocket::host_and_origin_checked_at_upgrade`, `web::other_sites_and_other_names_are_refused` |
| CSEC-6 | Built | `authz::token_matrix` |
| CSEC-7 | Built | `token::expiry_and_future_iat`, `connection::revocation_takes_effect_on_open_connections`, `connection::session_binding_and_owner_come_from_token`, `longrun::a_token_for_one_agent_reaches_nothing_of_the_others`, `a2a::a_token_for_one_agent_works_with_that_agent_only` |
| CSEC-8 | Built | `engine::approvals_are_single_use`, `engine::approval_scope_is_required`, `engine::a_change_is_not_made_to_a_file_that_changed_since_it_was_shown`, `engine::a_preview_opens_no_file` |
| CSEC-9 | Built | `presets::automation_never_changes_mode`, `authz::token_matrix` |
| CSEC-10 | Built | `connection::oversized_and_deep_frames_are_refused`, `connection::rate_limit_applies_per_connection`, `mcp_server::too_many_requests_are_refused_in_the_words_of_the_protocol` |
| CSEC-11 | Built | `masking-rules::events_are_cleaned_where_they_tell_something`, `cli::a_stored_key_is_used_and_never_shown` |
| CSEC-12 | Built | `engine::other_owners_cannot_see_sessions`, `connection::session_binding_and_owner_come_from_token` |
| CSEC-13 | Built | `engine::client_side_tools_round_trip` |
| CSEC-14 | Built | `engine::several_clients_see_the_same_events` |
| CSEC-15 | Built | `rust-transports::spawn_uses_a_clean_environment_and_the_cli_contract`, `ts-spawn::cleanEnv keeps only PATH, HOME, the user's folders and the caller's variables`, `py-spawn::test_spawn_args_and_clean_environment` |
| CSEC-16 | Partial | Dependencies are pinned. A workflow makes archives with a bill of materials, licences and checksums, and can sign who built them. There is no release yet, so nothing is published or signed |
| CSEC-17 | Partial | The tests run in CI: `authz::token_matrix`, `connection::random_lines_never_panic`, `websocket::host_and_origin_checked_at_upgrade`, and a minute of fuzzing. A failing one does not block a merge, because the main branch has no protection rule |
| CSEC-18 | Built, not tested | Documents: [the disclosure policy](../SECURITY.md) and [the review checklist](threat-model.md#review-checklist-for-protocol-changes-csec-18) |

## Hooks, plugins and skills

What each asks for: [requirements.md](requirements.md#extensibility-interfaces-hooks-plugins-and-skills).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| HOOK-1 | Built | `ecosystem::prompts_start_and_stop`, `ecosystem::subagents_have_their_own_events`, `longrun::a_notification_hook_runs_with_the_shared_fields`, `longrun::hooks_hear_of_background_tasks_and_of_messages` |
| HOOK-2 | Built | `ecosystem::a_hook_never_grants_and_a_broken_one_rejects`, `ecosystem::a_changed_input_is_checked_again` |
| HOOK-3 | Built | Commands: `ecosystem::tool_hooks_get_the_shared_input_and_decide`. An address: `cli::a_hook_can_be_asked_at_an_address`. Functions of a program that uses an SDK: `engine::a_client_hook_decides_before_a_call`. WebAssembly: `cli-wasm::a_hook_of_the_users_can_be_webassembly`. Rust: `engine::a_program_with_the_engine_has_hooks_in_rust` |
| HOOK-4 | Built | `ecosystem::a_hook_never_grants_and_a_broken_one_rejects`, `ecosystem::a_stop_hook_cannot_go_on_for_ever_and_a_hook_can_end_the_turn` |
| HOOK-5 | Built | `ecosystem::hooks_run_by_layer_and_then_as_they_are_written` |
| HOOK-6 | Built | Shared and own events: `hooks::the_schema_has_every_event_that_fires`, `hooks::answers_are_read_as_the_schema_says`, `ecosystem::tool_hooks_get_the_shared_input_and_decide`, `ecosystem::own_hooks_get_the_input_they_always_had`. Hooks of Agent Plugins have the schemas of that specification: `ecosystem::an_agent_plugin_works_and_gets_what_the_schema_says` |
| HOOK-7 | Built | `ecosystem::tool_hooks_get_the_shared_input_and_decide`, `import::reads_the_shared_hook_format` |
| PLG-1 | Partial | Tools, hooks, skills and MCP servers: `ecosystem::plugins_install_load_and_stay_governed`. Subagents: `plugins::subagents_are_listed_and_named_after_the_plugin`, `plugins::subagents_that_ask_for_too_much_are_refused`, `ecosystem::a_subagent_of_a_plugin_gets_no_more_than_the_session_has`, `admin::a_plugins_subagent_keeps_to_the_administrators_models_and_locks`. Commands: `ecosystem::commands_come_from_three_places_and_say_whose_words_they_are`, `cli-plugin-programs::a_program_writes_the_text_of_a_command`. No adapters, on purpose: they would run inside Stewpot |
| PLG-2 | Built | `plugins::api_version_and_capabilities_are_enforced`, `cli::plugin_install_shows_what_it_does_and_asks` |
| PLG-3 | Built | Declarative and out-of-process: `ecosystem::an_agent_plugin_works_and_gets_what_the_schema_says`. WebAssembly: `cli-wasm::a_plugin_brings_a_tool_and_a_hook_that_are_webassembly`. In-process Rust, for programs with the engine in them (`EngineConfig::extra_tools` and `hooks`): `engine::a_program_with_the_engine_has_hooks_in_rust`, `engine::tools_get_the_trace_of_their_call` |
| PLG-4 | Built | Per user and project: `plugins::install_load_tamper_disable`. For one session: `ecosystem::plugins_install_load_and_stay_governed` |
| PLG-5 | Built | `plugins::api_version_and_capabilities_are_enforced` |
| PLG-6 | Built | Tools, hooks and servers run in a sandbox with what each declares: `cli-plugins::a_part_gets_what_it_declares_and_nothing_else`, `unconfined-plugin::without_a_sandbox_no_part_of_a_plugin_starts_by_itself`, `cli-plugins::what_a_manifest_cannot_say`. With version 1 of the manifest, tools and hooks run in the one of the agent. Pages: `web::a_page_of_somebody_else_gets_a_frame_with_nothing_in_it` |
| PLG-7 | Built | What its program may not call, the mode and limits of its sessions, and whose words its messages are: `cli-plugin-programs::a_program_does_what_its_manifest_lists_in_the_folders_of_its_sessions`. `cli-plugins::what_a_manifest_cannot_say`, `cli-plugin-models::a_model_of_a_plugin_does_not_allow_its_own_calls`, `ecosystem::a_subagent_of_a_plugin_gets_no_more_than_the_session_has` |
| PLG-8 | Built | Memory, telemetry, channels and speech: `cli-plugin-programs::a_program_keeps_memory_once_the_user_chose_it`, `cli-plugin-programs::a_program_takes_telemetry_once_the_user_chose_it`, `cli-plugin-programs::a_program_passes_notifications_on_once_the_user_turned_its_channel_on`, `cli-plugin-programs::a_program_turns_speech_into_text_once_the_user_chose_it`. What is already chosen by its name is said at install: `cli-plugin-models::the_install_says_what_is_already_chosen` |
| PLG-9 | Built | Which plugins may be used, by name and hash: `admin::only_approved_plugins_are_installed_and_loaded`; by repository, catalogue and key: `cli-plugin-sources::an_administrator_approves_by_repository_catalogue_and_key`. Those that every session must have: `cli-plugin-sources::a_required_plugin_is_in_every_session_and_stays`, `cli-plugin-sources::nobody_turns_off_or_replaces_a_part_of_a_required_plugin`, `cli-plugin-sources::a_required_plugin_without_a_setting_stops_sessions`. The locks: `config::of_locked_lists_only_the_administrators_part_stays` |
| PLG-10 | Built | `plugins::an_update_is_whole_and_from_the_same_place`, `plugins::install_load_tamper_disable`; at each start of a program: `cli-plugins::files_changed_during_a_session_do_not_run`; what is new is shown: `cli::plugin_install_shows_what_it_does_and_asks` |
| PLG-11 | Built | A session whose model came from a plugin that is off, gone or changed: `cli-plugin-models::a_plugin_that_is_off_or_changed_answers_nothing_more` |
| PLG-12 | Built | From a file in the user's own folder, for the web app, the desktop app and the terminal. Colours only: `themes::what_is_no_theme_is_refused_and_says_why`, `web-theme::only colours are set, whatever is kept`. One that cannot be read is refused: `themes::a_theme_that_cannot_be_read_is_refused`, `themes::colors_have_to_work_in_a_terminal_too`. Contrast and colour vision stay above it: `themes::color_vision_stays_above_a_theme`, `web-theme::what a person needs to see counts more than a theme`. Clients: `theme-methods::clients_get_the_users_themes_and_hear_what_is_wrong`, `web-theme::a theme of the user's own is there at once and before the next page is`, `tui::a_theme_of_the_user_is_shown_and_missed`, `cli-themes::own_themes_are_listed_chosen_and_checked`. From a plugin that is on: `ecosystem::a_theme_of_a_plugin_is_there_while_the_plugin_is_on`. The desktop app's own list of places has the built-in theme below it |
| PLG-13 | Built | From the user, a trusted project and a plugin, with whose words they are: `ecosystem::commands_come_from_three_places_and_say_whose_words_they_are`. In the terminal: `tui-words::a_command_made_of_a_prompt_is_listed_and_started`, in the web app `web-logic::a command made of a prompt starts only with its whole name, and never takes one of the app`, in editors `acp::an_editor_sees_the_commands_and_starts_one`, in the SDKs and scripts `cli-commands::a_script_starts_a_command` |
| PLG-14 | Built | Guardrails, checks and language servers, each in a sandbox of its own: `cli-plugins::guardrails_checks_and_language_servers_of_a_plugin`. The administrator's locks hold for them: `config::of_locked_lists_only_the_administrators_part_stays`. Model providers: `cli-plugin-models::a_model_of_a_plugin_answers_with_the_key_of_the_user`. External agents, on this computer and elsewhere: `external-agents::one_of_a_plugin_works_only_when_the_user_turns_it_on`, `external-agents::the_sandbox_gives_one_of_a_plugin_what_it_declares`, `a2a-client::one_of_a_plugin_gets_its_own_key` |
| PLG-15 | Built | One program for all sessions, in a sandbox of its own: `cli-plugin-programs::a_program_writes_the_text_of_a_command`, `cli-plugin-programs::a_program_reads_only_what_it_may`. It starts with the service and is kept running: `cli-plugin-programs::a_program_starts_with_the_service_and_is_kept_running`; one that ends is started again, five times: `cli-plugin-programs::a_program_that_fails_is_told_and_started_again`, `cli-plugin-programs::a_program_that_ends_five_times_stays_off`. What it may ask for: `cli-plugin-programs::a_program_sees_the_sessions_that_have_its_plugin`, `cli-plugin-programs::a_program_does_what_its_manifest_lists_in_the_folders_of_its_sessions`, `cli-plugin-programs::a_program_tells_the_user_something_a_few_times_in_an_hour` |
| PLG-16 | Built | Tools, hooks and guardrails: `cli-plugin-programs::a_program_does_the_work_of_a_tool`, `cli-plugin-programs::a_program_that_serves_a_hook_can_refuse_and_nothing_goes_on_without_it`, `cli-plugin-programs::a_program_that_serves_a_guardrail_can_refuse_and_nothing_goes_on_without_it`. Models: `cli-plugin-programs::a_program_answers_for_its_models`. Channels, speech, memory and telemetry, once the user chose them: `cli-plugin-programs::a_program_passes_notifications_on_once_the_user_turned_its_channel_on`, `cli-plugin-programs::a_program_turns_speech_into_text_once_the_user_chose_it`, `cli-plugin-programs::a_program_keeps_memory_once_the_user_chose_it`, `cli-plugin-programs::a_program_takes_telemetry_once_the_user_chose_it`. The administrator is above it: `admin-file::a_plugin_is_no_way_around_where_memory_and_telemetry_may_go`. Panels: `cli-plugin-programs::a_panel_shows_what_the_program_says_and_tells_it_what_was_pressed` |
| PLG-17 | Built | `cli-plugins::a_secret_stays_out_of_the_plugin_and_goes_where_the_user_said` |
| PLG-18 | Built | Panels made of data, in the web and desktop apps, the terminal, the command line and the SDKs: `cli-plugin-programs::a_panel_shows_what_the_program_says_and_tells_it_what_was_pressed`, `sdk_conformance`. Pages: `cli-plugin-programs::a_page_of_a_panel_is_the_one_that_was_approved`, `web::a_page_of_somebody_else_gets_a_frame_with_nothing_in_it`. Results of MCP servers: MCP-18 |
| PLG-19 | Built | Folder: `plugins::install_load_tamper_disable`. Repository: `cli-plugin-sources::a_plugin_comes_from_a_repository_with_its_commit`, `cli-plugin-sources::nothing_of_a_repository_runs_or_leads_out_of_it`, `cli-plugin-sources::a_made_up_tree_writes_nothing_elsewhere`, `cli-plugin-sources::a_server_cannot_fill_the_disk`, `cli-plugin-sources::a_commit_that_nothing_names_is_nobodys`, `cli-plugin-sources::nothing_is_got_where_scratchpads_are`, `cli-plugin-sources::a_git_that_an_agent_can_have_put_there_is_not_used`. Catalogue: `cli-plugin-sources::a_catalogue_lists_plugins_of_its_own_and_of_others`. Signature: `cli-plugin-sources::a_publishers_key_counts_from_the_first_install`. Updates: `cli-plugin-sources::an_update_is_shown_and_never_installed_by_itself`. All of it on the command line: `cli-plugin-sources::the_command_line_shows_all_of_it_first` |
| PLG-20 | Built | Command line; web and desktop apps: `web::a_browser_changes_plugins_only_after_a_code_and_installs_what_was_shown`; the list in the three SDKs: `sdk_conformance`. Made, checked and tried with Stewpot's own commands: `cli-plugin-write::every_part_that_new_writes_does_its_work`, `cli-plugin-write::check_says_what_is_wrong_and_installs_nothing`, `cli-plugin-write::a_draft_follows_its_folder_and_goes_with_the_command`, `cli-plugin-write::a_draft_that_wants_more_is_asked_about` |
| SKL-1 | Built | `skills::frontmatter_subset`, `ecosystem::skills_disclose_progressively_and_record_loads` |
| SKL-2 | Built | `ecosystem::skills_disclose_progressively_and_record_loads` |
| SKL-3 | Built | `skills::discovery_precedence_dedupe_and_extras`, `longrun::a_servers_skill_needs_the_user_and_again_when_it_changed` |
| SKL-4 | Built | `skills::discovery_precedence_dedupe_and_extras` |
| SKL-5 | Built | `ecosystem::a_script_of_a_skill_is_asked_about_like_any_other_command` |
| SKL-6 | Built | `ecosystem::skills_disclose_progressively_and_record_loads`, `skills::changed_skill_is_refused` |

## MCP

What each asks for: [requirements.md](requirements.md#mcp-support).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| MCP-1 | Built | `mcp-client::http_stateless_revision`, `mcp-client::stdio_stateless_revision_when_supported` |
| MCP-2 | Built | `mcp-client::stdio_handshake_list_and_call`, `mcp-client::http_sse_replies` |
| MCP-3 | Built | `mcp-client::stdio_server_exiting_on_discover_is_restarted_for_the_handshake`, `mcp-client::stdio_older_and_unknown_revisions` |
| MCP-4 | Built | `mcp-questions::what_may_be_asked` |
| MCP-5 | Built | `mcp-client::servers_can_ask_the_user`, `longrun::only_the_user_answers_a_question`, `tui::a_servers_question_in_the_full_interface` |
| MCP-6 | Built | Pages and tasks, each in a module of its own: `mcp-client::a_call_can_become_a_task` |
| MCP-7 | Built | `invariants::rules_match_mcp_servers_and_tools` |
| MCP-8 | Built | `mcp-sign-in::signs_in_uses_the_token_and_signs_out`, `mcp-sign-in::metadata_that_does_not_fit_is_refused` |
| MCP-9 | Built | `engine::tools_get_the_trace_of_their_call`, `mcp-client::http_stateless_revision` |
| MCP-10 | Built | `mcp-client::wrapped_tools_map_annotations_by_trust`, `broker-keys::validates_specs` |
| MCP-11 | Built | `longrun::work_at_a_server_goes_on_after_a_restart` |
| MCP-12 | Built | Looked at in the background: `longrun::work_at_a_server_goes_on_after_a_restart`, `longrun::work_ends_with_its_session_or_its_server` |
| MCP-13 | Built | `mcp-client::a_call_can_become_a_task`, `longrun::work_at_a_server_goes_on_after_a_restart` |
| MCP-14 | Built | `longrun::background_subagent_reports_later`, `longrun::work_at_a_server_goes_on_after_a_restart` |
| MCP-15 | Built | `longrun::a_servers_skill_needs_the_user_and_again_when_it_changed`, `mcp-client::a_server_publishes_skills` |
| MCP-16 | Built | `longrun::a_servers_skill_needs_the_user_and_again_when_it_changed`, `config::project_cannot_loosen` |
| MCP-17 | Built | `longrun::a_servers_skill_needs_the_user_and_again_when_it_changed`, `server-skills::only_usable_skills_are_offered`, `skills::changed_skill_is_refused` |
| MCP-18 | Built | `cli-mcp-pages::a_result_comes_with_its_page_and_the_page_can_ask_for_calls`, `cli-mcp-pages::only_pages_of_mcp_apps_are_taken_and_only_while_they_are_on`, `web::a_page_of_somebody_else_gets_a_frame_with_nothing_in_it`, `web-logic::a page in a frame may ask for a few things and for nothing else`. No network for a page, also not to hosts that its server names |
| MCP-19 | Missing |  |
| MCP-20 | Built | `mcp-server::it_speaks_the_current_revision`, `mcp-server::long_work_is_a_task`, `mcp-server::only_the_user_gives_permission`, `mcp-server::it_stays_in_its_folders_and_out_of_the_users_sessions`, `cli::a_program_gives_work_and_the_user_allows_it`. With test programs and Stewpot's own client only: no other program has used it |
| MCP-21 | Built | `longrun::only_an_administrator_brings_mcp_servers_and_only_who_answers_brings_allow_rules`, `config::parses_full_file` |
| MCP-22 | Built | `broker::two_sessions_share_one_instance_and_get_their_own_results`, `engine::mcp_sharing_flag_controls_instances` |
| MCP-23 | Built | `broker::refcount_and_idle_shutdown`, `broker::crashed_server_is_marked_and_restarted` |
| MCP-24 | Built | Results and questions reach their own session: `broker::two_sessions_share_one_instance_and_get_their_own_results`. Progress goes to its call: `mcp-client::progress_is_shown_with_the_call_it_belongs_to`, `mcp-client::http_sse_replies` |
| MCP-25 | Built | No call takes a handle from outside, and a fork leaves the tasks of its session: `longrun::work_at_a_server_goes_on_after_a_restart` |
| MCP-26 | Built | `broker::owners_and_configurations_are_isolated`, `broker-keys::hash_covers_process_config_only` |
| MCP-27 | Built | `mcp-client::wrapped_tools_map_annotations_by_trust`, `invariants::rules_match_mcp_servers_and_tools` |
| MCP-28 | Built | `broker::per_session_instances_are_separate_processes`, `broker-keys::session_placeholders` |
| MCP-29 | Built | `broker::concurrency_limit_queues_calls`, `mcp-fair::places_go_round_the_sessions`, `mcp-fair::new_sessions_do_not_go_before_one_that_waits`, `mcp-fair::who_has_fewer_calls_under_way_is_next` |
| MCP-30 | Built | `broker::owners_and_configurations_are_isolated`, `broker::crashed_server_is_marked_and_restarted`, `broker::sessions_hear_of_a_crash_and_when_it_runs_again`, `broker::a_server_that_does_not_answer_is_ended_and_started_again`, `broker::a_server_elsewhere_that_is_gone_is_told_after_a_call`, `engine::a_server_that_ends_is_told_to_the_session_and_its_agent`. A server elsewhere that goes away between calls is noticed by the next one: [mcp.md](mcp.md#when-a-server-ends) |
| MCP-31 | Built | Every Stewpot process has a broker of its own, so none is ever without one, and the first session that needs a server starts it: `broker::refcount_and_idle_shutdown`, `engine::mcp_sharing_flag_controls_instances`. Servers are not shared between processes |
| MCP-32 | Built | `config::sdk_sessions_load_nothing_by_default` |
| MCP-33 | Built | `broker::failed_start_is_listed`, `broker::owners_and_configurations_are_isolated`, `longrun::a_token_for_one_agent_reaches_nothing_of_the_others` |

## Other harnesses' files

What each asks for: [requirements.md](requirements.md#cross-harness-compatibility).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| XH-1 | Partial | Each kind can be named by itself, and one switch turns all of them off, of every kind and also for files that are shown or copied: `ecosystem::one_switch_turns_all_imports_off`, `files::rules_of_another_harness_go_with_the_switch`. Missing: they are built in, not shipped as plugins |
| XH-2 | Built | `import::imports_claude_files_read_only` |
| XH-3 | Built | `skills::discovery_precedence_dedupe_and_extras`, `ecosystem::skills_respect_trust_imports_and_flags` |
| XH-4 | Built | `skills::discovery_precedence_dedupe_and_extras` |
| XH-5 | Built | `ecosystem::shared_skills_are_found_up_to_the_top_of_the_repository` |
| XH-6 | Built | `skills::discovery_precedence_dedupe_and_extras`, `import::rules_files_keep_fields_that_stewpot_does_not_use` |
| XH-7 | Built | `aside::rules_for_some_files_are_given_when_the_agent_comes_to_one`, `path_rules::each_harness_reads_patterns_in_its_own_way` |
| XH-8 | Built | `ecosystem::skills_respect_trust_imports_and_flags` |
| XH-9 | Built | Hooks: `ecosystem::hooks_of_a_project_run_after_trust_and_approval`, `import::what_was_approved_is_known_by_its_place`. MCP servers: `import::servers_wait_for_approval_and_for_a_new_one_after_a_change`, `cli::servers_of_other_harnesses_start_only_once_approved` |
| XH-10 | Built | `import::claude_patterns`, `invariants::imported_config_cannot_add_allow_rules` |
| XH-11 | Built | Claude Code and Codex: `import::reads_the_shared_hook_format`. Cursor: `cli::hooks_of_cursor_are_translated`, `cursor_hooks::a_hook_gets_the_calls_it_is_for_in_cursors_words`, `cursor_hooks::answers_are_read_as_cursor_means_them`, `cursor_hooks::what_cannot_be_translated_is_reported` |
| XH-12 | Built | `ecosystem::skills_respect_trust_imports_and_flags`, `import::imports_claude_files_read_only` |

## Models, context, memory and scratchpads

What each asks for: [requirements.md](requirements.md#models-context-and-memory).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| MDL-1 | Built | `anthropic::streams_text_and_reports_usage_and_cost`, `openai::tool_call_deltas_across_chunks`, `openai-body::body_shape`, `attachments::a_picture_reaches_the_model_and_its_hidden_data_nobody` |
| MDL-2 | Built | `engine::review_all_with_a_chosen_reviewer`, `longrun::a_subagent_can_be_described_in_the_configuration`. The one for summaries is not tested |
| MDL-3 | Built | `provider::what_may_pass_is_tried_again_and_then_the_next_one_answers` |
| MDL-4 | Built | `openai::streams_text_with_usage` |
| MDL-5 | Built | `anthropic-body::body_shape`, `engine::a_broken_cache_is_reported` |
| MDL-6 | Built | `files::models_are_listed` `openai::lists_its_models` `anthropic::lists_its_models`. Not for a ChatGPT plan |
| CTX-1 | Built | `engine::recorded_session_replays_deterministically`, `engine::parts_of_a_context_are_read_and_left_out`. Also as it was at an earlier event |
| CTX-2 | Built | `engine::compaction_keeps_what_the_user_said_the_changed_files_and_the_notes`, `engine::the_user_says_when_a_conversation_is_summarized`, `engine::a_model_that_is_full_goes_on_with_a_summary`, `engine::a_model_without_room_for_anything_ends_the_turn`. The summary can be written by a connected program (`summarizer`) or by a model of a plugin (`compaction_model`), and by the model of the session when that fails: `client-parts::a_program_sums_up_and_nothing_that_the_user_said_is_lost`, `client-parts::the_model_sums_up_when_the_program_does_not`, `cli-plugin-programs::a_program_answers_for_its_models` |
| CTX-3 | Built | `engine::compaction_keeps_what_the_user_said_the_changed_files_and_the_notes`. Open tasks are left to the model's summary |
| CTX-4 | Built | `engine::a_custom_tool_takes_a_role_and_its_long_output_is_kept_aside` |
| CTX-5 | Built | `engine::budgets_stop_the_turn`, `engine::every_kind_of_budget_ends_the_turn`, `subagents::a_subagent_has_a_budget_of_its_own`, `subagents::subagents_share_what_their_lead_has_left` |
| CTX-6 | Built | `config::long_instructions_are_cut_and_keep_their_origin` |
| CTX-7 | Built | `aside::instructions_of_a_folder_are_given_when_the_agent_comes_to_it`, `aside::changed_instructions_are_given_again_unless_the_agent_changed_them`, `aside::instructions_are_given_again_after_a_summary`, `aside::instructions_of_a_folder_need_trust`, `aside::instructions_of_a_folder_keep_to_the_rules`, `aside::instructions_of_folders_are_limited_together`, `aside::instructions_that_others_may_have_written_are_not_given`, `aside::instructions_of_a_folder_say_only_what_is_new`. A folder that only a shell command read is not noticed |
| MEM-1 | Built | `memory::file_store_scopes_search_update_delete` |
| MEM-2 | Built | `ecosystem::memory_round_trips_with_labels_and_redaction` |
| MEM-3 | Built | `longrun::an_agent_remembers_for_itself_and_the_user_can_correct_it`, `memory::changes_can_be_undone_until_erased` |
| MEM-4 | Built | `ecosystem::memory_round_trips_with_labels_and_redaction` |
| MEM-5 | Built | `ecosystem::memory_round_trips_with_labels_and_redaction` |
| MEM-6 | Built | `memory::secrets_are_scrubbed` |
| SCR-1 | Built | `longrun::a_scratchpad_follows_its_session` |
| SCR-2 | Built | `cli::the_scratchpad_can_be_written_in_the_default_sandbox`, `engine::a_script_keeps_files_in_the_scratchpad_through_the_tools` |
| SCR-3 | Built | `allow-covers::every_command_needs_a_rule` |
| SCR-4 | Built | `engine::compaction_keeps_what_the_user_said_the_changed_files_and_the_notes` |
| SCR-5 | Built | `longrun::a_scratchpad_follows_its_session`, `engine::a_fork_starts_from_an_earlier_event` |
| SCR-6 | Built | `rewind::scratch_files_are_in_no_checkpoint`. It lies outside the workspace, so no diff and no commit has them |
| SCR-7 | Built | A subagent has its own, and its lead agent is told of files in it: `longrun::a_lead_agent_reads_what_its_subagent_left_in_its_scratchpad` |
| SCR-8 | Built | `cli::a_shared_scratchpad_is_open_to_commands_that_name_it`, `scratch::a_rewind_brings_back_no_shared_scratchpad`, `scratch::a_rule_about_a_shared_scratchpad_holds_everywhere`, `replay::a_replay_has_shared_scratchpads_of_its_own`, `scratch::sessions_share_a_scratchpad_when_they_are_let_in`, `scratch::a_subagent_shares_what_its_lead_names`, `scratch::a_shared_scratchpad_has_limits_and_keeps_its_label`, `scratch::a_shared_scratchpad_goes_after_its_sessions` |
| SCR-9 | Built | Limits: `scratch::a_full_scratchpad_stops_commands_and_file_tools`, `scratch::all_scratchpads_together_have_a_limit`, `denied::a_command_that_fills_the_scratchpad_is_ended`. Retention: `longrun::old_scratchpads_go_when_stewpot_starts`. A command can go over between two looks |
| SCR-10 | Built | `ecosystem::a_scratch_file_is_not_in_the_context_until_it_is_read`, `scratch::a_shared_scratchpad_has_limits_and_keeps_its_label`. The notes file also comes with each summary, so that it survives one (SCR-4) |
| SCR-11 | Built | `longrun::a_scratchpad_follows_its_session` |

## Subagents, tasks and messages

What each asks for: [requirements.md](requirements.md#subagents-background-tasks-and-cross-session-messaging).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| SUB-1 | Built | `longrun::subagent_returns_its_answer_to_the_parent`, `longrun::a_subagent_can_be_described_in_the_configuration`, `subagents::a_subagent_has_a_budget_of_its_own` |
| SUB-2 | Built | `invariants::subagent_not_looser`, `invariants::a_subagent_asks_where_its_parent_does`, `longrun::subagent_policy_is_never_looser`, `longrun::a_subagent_inherits_the_deny_list` |
| SUB-3 | Built | `longrun::a_subagent_can_be_described_in_the_configuration` |
| SUB-4 | Built | `longrun::subagent_nesting_is_limited`, `command-limits::only_the_user_raises_a_limit` |
| SUB-5 | Built | On request or by configuration; the shared folder stays the default. `copies::subagents_in_own_copies`, `copies::teams_in_own_copies`, `copies::a_copy_opens_nothing`, `copies::a_hostile_repository_runs_nothing`. Copies made by Stewpot instead of Git worktrees, so that they work without Git, hold uncommitted changes and need no access to the project's `.git`: [copies.md](copies.md). No merging inside a file |
| SUB-6 | Built | `longrun::subagent_returns_its_answer_to_the_parent` |
| SUB-7 | Built | In the terminal, on the command line and in the web app. `tui::a_subagent_is_opened_followed_and_gone_on_with`, `cli-sessions::subagents_are_listed_below_their_session`, `tui-words::a_subagent_is_opened_while_its_lead_works` |
| SUB-8 | Built | `subagents::a_lead_agent_goes_on_with_a_subagent`, `subagents::a_working_subagent_reads_what_its_lead_adds`, `subagents::the_user_goes_on_with_a_subagent_alone`, `subagents::the_user_steers_a_working_subagent`, `subagents::only_own_subagents_are_gone_on_with`, `subagents::a_subagent_opened_again_is_held_to_its_parent`, `subagents::a_subagent_opened_again_gets_no_other_tools_and_all_rules`, `subagents::a_used_up_budget_stops_the_users_turn_too` |
| SUB-9 | Built | `subagents::a_lead_agent_answers_a_question`, `subagents::a_lead_agent_leaves_a_question_to_the_user`, `subagents::the_users_answer_counts_first`, `subagents::a_forgotten_question_goes_to_the_user`, `subagents::an_answer_that_does_not_fit_leaves_the_question_open`, `external-agents::it_is_not_asked_by_subagents_but_asks_the_agent_that_leads_it`. Not for subagents of `core.team`, of scripts and of external agents that lead: these ask the user alone |
| TASK-1 | Partial | Commands, subagents and tasks of MCP servers: `longrun::background_shell_task_reports_at_next_turn`, `longrun::work_at_a_server_goes_on_after_a_restart`. Not scheduled runs, which are sessions of their own |
| TASK-2 | Built | `longrun::background_subagent_reports_later`, `longrun::a_background_task_says_what_it_does_now`. How far it is comes from the output of a command. Nobody knows it of a subagent |
| TASK-3 | Built | `longrun::a_task_cut_off_by_a_crash_is_reported_as_lost` |
| TASK-4 | Built | `longrun::background_shell_task_reports_at_next_turn` |
| TASK-5 | Built | `longrun::task_cancel_kills_the_command` |
| MSG-1 | Built | `longrun::message_wakes_the_recipient` |
| MSG-2 | Built | `longrun::a_message_does_not_interrupt_a_running_tool` |
| MSG-3 | Built | `longrun::client_messages_wake_an_idle_session`, `longrun::messages_for_stopped_and_paused_agents_are_kept` |
| MSG-4 | Partial | `longrun::agents_in_two_processes_share_tasks_and_messages`. No remote peers |
| MSG-5 | Built | `longrun::message_wakes_the_recipient`, `context::text_cannot_end_its_own_block` |
| MSG-6 | Built | `longrun::an_agent_only_writes_to_its_peers`, `longrun::messages_come_only_from_those_an_agent_hears`, `longrun::tasks_and_copies_do_not_get_around_whom_an_agent_hears` |
| MSG-7 | Built | `longrun::message_loops_stop_at_the_hop_limit`. The limit of 50 messages in a session is not tested |
| MSG-8 | Built | `longrun::artifacts_are_shared_by_id_and_published_one_version_at_a_time` |
| MSG-9 | Missing | There are no remote peers |

## Always-on agents, schedules and timers

What each asks for: [requirements.md](requirements.md#always-on-agents-scheduling-and-timers).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| AON-1 | Partial | `remote::a_restarted_service_goes_on_with_the_turn_and_its_question`, `service::install_status_update_restart_and_uninstall`, `service::files_of_others_and_changed_ones_are_left_alone`, and with the real launchd and systemd `real-service::the system starts it with exactly these options`, `real-service::it comes back after a crash`. Not on Windows |
| AON-2 | Built | `longrun::a_crashed_turn_is_continued_a_few_times`, `schedule::each_try_after_a_crash_waits_longer`, `cli::service_answers_health_checks_and_stops_on_sigterm`. The process itself is started again by launchd, systemd or Docker, as `stewpot service install` and the image set it up |
| AON-3 | Built | `longrun::one_shot_schedule_fires`, `longrun::timer_fires_and_wakes_the_session`, `longrun::message_wakes_the_recipient`, `incoming::an_event_is_taken_once_also_after_a_restart` |
| AON-4 | Built | `incoming::an_event_is_data_and_cannot_loosen_approve_or_choose` |
| AON-5 | Built | `longrun::an_unanswered_request_ends_as_a_no`, `longrun::a_lead_answers_for_the_user_and_is_named_in_the_log` |
| AON-6 | Built | `longrun::schedule_crud_and_run_now`, `incoming::limits_hold_and_unwatched_auto_runs_need_a_sandbox` |
| AON-7 | Built | Tokens and cost in a day: `longrun::a_daily_budget_covers_subagents_and_restarts`. Tool calls: `longrun::an_agent_has_so_many_tool_calls_a_day` |
| AON-8 | Built | Own rules, and the cause of each turn is logged: `longrun::turns_no_client_sent_name_their_cause`. Credentials of its own, given and taken away at any time: `credentials::an_agent_gets_and_loses_credentials_of_its_own` |
| AON-9 | Built | `longrun::pausing_everything_stops_running_work_and_outlives_a_restart` |
| AON-10 | Built | `engine::compaction_keeps_what_the_user_said_the_changed_files_and_the_notes`, `longrun::an_agent_remembers_for_itself_and_the_user_can_correct_it` |
| AON-11 | Missing |  |
| SCH-1 | Built | `schedule::cron_basics`, `schedule::when_and_intervals`, `schedule::named_zones_keep_the_local_time_when_clocks_change` |
| SCH-2 | Built | `longrun::missed_runs_fire_once_after_a_restart` |
| SCH-3 | Built | Missed runs: `schedule::missed_run_policies`. Overlap: `longrun::runs_of_a_schedule_do_not_overlap` |
| SCH-4 | Built | `longrun::schedule_crud_and_run_now` for new sessions, `untrusted::a_schedule_is_never_less_strict_than_what_made_it` for a named one |
| SCH-5 | Built | `longrun::schedule_crud_and_run_now` |
| SCH-6 | Built | `longrun::an_agent_proposes_a_schedule_and_only_the_user_makes_it` |
| SCH-7 | Built | `longrun::a_run_of_a_schedule_stops_at_its_own_limit`, `longrun::schedules_keep_their_rules_and_tools_and_the_users_deny_rules_win`, `longrun::a_scheduled_run_keeps_to_the_users_deny_rules`, `config::the_users_limits_come_without_anything_that_loosens` |
| SCH-8 | Built | `longrun::schedules_need_the_service` |
| SCH-9 | Built | `longrun::schedule_crud_and_run_now`, `longrun::failed_runs_and_limits_make_one_notification_an_hour` |
| TMR-1 | Built | Every tool has one: `sandbox::timeout_kills_tree`. A call can ask for another, up to the configured longest: `command-limits::only_the_user_raises_a_limit`, `agent::a_command_gets_the_time_it_asks_for`, `engine::a_slow_tool_gets_the_time_a_call_asks_for` |
| TMR-2 | Built | `sandbox::timeout_kills_tree`, `seatbelt::timeout_still_kills_a_sandboxed_sleep`, `bubblewrap::timeout_still_kills_a_sandboxed_sleep` |
| TMR-3 | Built | For a turn: `engine::every_kind_of_budget_ends_the_turn`. For a session, and closing it when it is not used: `longrun::a_session_ends_its_work_in_time_and_closes_when_nobody_uses_it`. A task in the background has `timeout_ms`, a subagent `max_wall_secs` |
| TMR-4 | Built | `longrun::timer_fires_and_wakes_the_session` |
| TMR-5 | Built | `longrun::timer_fires_and_wakes_the_session` |
| TMR-6 | Built | `longrun::timers_survive_a_service_restart` |
| TMR-7 | Built | A delay goes on while the computer sleeps, and does not follow a change of the clock: `timers::a_delay_does_not_follow_the_clock_and_a_time_of_day_does`, `timers::sleep_of_the_computer_delays_no_timer`, `timers::the_clock_of_a_delay_goes_on`. After a restart of Stewpot it counts by the time of day. On Windows the time asleep may not count |
| TMR-8 | Built | `longrun::timers_can_be_listed_and_cancelled` |

## Adapters

What each asks for: [requirements.md](requirements.md#external-protocol-adapters).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| ADP-1 | Built | `acp::prompt_streams_updates_and_permission_round_trip`, `a2a::stream_emits_task_then_updates_and_context_continues`, `ag-ui::run_streams_text_events` |
| ADP-2 | Built | `engine::manual_mode_asks_and_runs_on_approval`: the tests of the core run without any adapter |
| ADP-3 | Built | `acp::prompt_streams_updates_and_permission_round_trip` |
| ADP-4 | Built | `a2a::version_1_uses_its_own_message_format` |
| ADP-5 | Built | `a2a-client::it_gets_a_task_and_answers`, `a2a-client::a_lead_and_a_team_use_it`, `a2a-client::sending_goes_through_the_rules`, `a2a-client::what_it_asks_goes_to_the_user`, `a2a-client::hostile_agents_only_hurt_their_own_turn`, `a2a-client::stewpot_can_be_the_other_side`. No published agent has been tried |
| ADP-6 | Built | `ag-ui::run_streams_text_events` |
| ADP-7 | Built | Tools of clients and of plugins' programs show parts of a panel, or another format with a text: `engine::a_result_brings_something_to_show_that_the_model_does_not_get`, `cli-plugin-programs::a_program_does_the_work_of_a_tool`, `panels::a_result_shows_only_what_every_client_can_show_in_some_way`. The web app draws the parts; the terminal and ACP show the text. No client of Stewpot draws A2UI itself |
| ADP-8 | Built | `acp::prompt_streams_updates_and_permission_round_trip`, `a2a::approval_maps_to_input_required_and_back`, `ag-ui::approval_is_an_interactive_event` |
| ADP-9 | Built | `a2a-client::hostile_agents_only_hurt_their_own_turn`, `a2a::every_request_needs_a_valid_token`, `ag-ui::requests_need_a_valid_token`, `a2a::a_task_from_another_agent_keeps_to_the_users_deny_rules` |
| ADP-10 | Built | Versions are pinned. The kits of MCP and A2A run in continuous integration, with every exception and its reason: `conformance`, and [standards.md](standards.md#conformance-kits). ACP messages are checked against the published schema: `acp::the_schema_check_finds_mistakes` |
| ADP-11 | Built | `external-agents::a_lead_uses_it_like_any_subagent`, `external-agents::it_can_be_a_member_of_a_team`, `external-agents::both_sides_keep_to_the_schema`. The tests use a made-up agent. Goose and OpenCode were run once each in the sandbox, and Claude Code through an entry of its own. The entries for Codex, Gemini CLI and Claude Agent have not been run |
| ADP-12 | Built | `external-agents::what_it_asks_for_goes_through_the_rules`, `external-agents::a_guess_at_a_closed_file_is_not_confirmed`, `external-agents::the_sandbox_holds_what_it_does_by_itself`, `external-agents::one_that_leaves_its_mode_between_turns_does_not_work_in_the_next`, `external-agents::claude_agent_is_put_into_the_mode_in_which_it_asks`, `external-agents::its_commands_find_build_tools_and_no_sign_ins`, `external-agents::a_known_agent_finds_its_folders_at_its_first_start`, `external-agents::git_works_in_its_own_copy_and_leaves_the_project_alone`, `external-agents::a_call_is_written_down_when_it_says_what_it_is`, `external-agents::a_session_is_worked_in_by_the_agent` (the user is told) |
| ADP-13 | Built | `external-agents::only_the_user_and_the_administrator_name_agents`, `external-agents::one_of_a_plugin_works_only_when_the_user_turns_it_on`, `external-config::the_administrators_word_stands` |
| ADP-14 | Built | `external-agents::known_agents_have_to_be_in_the_mode_they_need_and_have_a_key_only_they_get`, `external-agents::it_gets_nothing_of_ours`, `external-config::entries_that_need_a_key_take_nothing_else` |
| ADP-15 | Built | `external-agents::it_gets_some_of_our_tools_and_calls_go_through_the_rules`, `external-agents::in_plan_mode_its_tools_change_nothing`, `external-agents::guardrails_and_masking_hold_for_its_calls`, `external-agents::the_tools_can_be_narrowed_and_taken_away`, `config::external_agents_can_be_locked`, `external_agents::remote_agents_are_named_whole`. Not on Windows. No real agent has been tried |
| ADP-16 | Built | `external-agents::only_the_program_of_the_session_comes_in`, `external-agents::the_sandbox_has_only_the_door_of_its_session`, `external-agents::a_call_ends_with_its_turn_and_none_is_taken_between_turns`, `external-agents::calls_that_are_open_are_limited_and_those_of_an_old_turn_do_not_count`, `external-agents::it_may_be_silent_while_a_call_runs`, `door::one_at_a_time_comes_in_and_both_sides_end_together`, `door::links_in_the_place_of_the_folder_lead_nowhere` |
| ADP-17 | Built | `external-agents::an_external_lead_does_not_answer_for_the_user`, `external-agents::it_leads_agents_with_other_models_in_their_own_copies` |
| ADP-18 | Built | `external-agents::what_it_saves_is_found_by_others_and_says_who_it_is_from`, `external-agents::it_leads_agents_with_other_models_in_their_own_copies` |
| ADP-19 | Built | `external-agents::somebody_who_is_away_is_told_that_it_waits`, `external-agents::it_cannot_ask_without_end` |

## Settings

What each asks for: [requirements.md](requirements.md#settings).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| CFG-1 | Built | `admin::older_settings_are_taken_over_and_comments_stay`. The address for notifications stays with its secret, as it is often a key: [settings.md](settings.md) |
| CFG-2 | Built | `admin::older_settings_are_taken_over_and_comments_stay` |
| CFG-3 | Built | `admin::older_settings_are_taken_over_and_comments_stay`, `cli::telemetry_goes_where_the_user_says_and_without_content` |
| CFG-4 | Built | `admin-file::there_is_one_place`. Only programs built for tests can use another; one built that way for release does not compile |
| CFG-5 | Built | `admin-file::only_a_file_that_nobody_else_can_change_counts`, `admin-file::a_file_that_cannot_be_used_is_no_missing_file`, `admin-file::links_are_followed_only_through_protected_places`, `admin-file::an_access_list_that_lets_others_write_is_seen`, `admin::nothing_starts_without_the_limits_of_the_administrator`. On Windows only a place that others may write to was tried |
| CFG-6 | Built | `admin-file::a_setting_is_a_default_or_locked_or_limited`, `admin-file::a_mistake_in_what_is_locked_is_an_error`, `config::of_locked_lists_only_the_administrators_part_stays`, `renamed::old_names_in_a_config_file_are_refused_with_the_new_one` |
| CFG-7 | Built | `admin::nobody_adds_an_external_agent_to_locked_ones`, `admin::no_other_way_gets_around_a_lock`, which has every setting; `admin::what_is_locked_or_limited_holds_for_every_way_to_start_a_session`, `admin::a_session_that_goes_on_is_brought_in_line` |
| CFG-8 | Built | `admin::every_setting_is_shown_with_where_it_comes_from` |
| CFG-9 | Built | `admin::every_setting_is_shown_with_where_it_comes_from` |
| CFG-10 | Built | `settings::what_is_shown_has_names_and_no_words_commands_or_keys`, `settings::what_the_administrator_holds_is_refused_here_and_not_only_in_the_page`. The page was only tried by hand |
| CFG-11 | Built | `web::a_browser_changes_settings_only_after_a_code_from_the_computer`, `web::no_method_changes_a_setting`, `web-sign-in::only_a_code_for_settings_lets_one_browser_change_them_for_a_while`, `settings::only_an_administering_client_without_limits_changes_a_setting` |
| CFG-12 | Built | `settings::nothing_that_runs_a_program_or_names_a_file_can_be_changed`, `settings::what_the_administrator_holds_is_refused_here_and_not_only_in_the_page`, `settings::a_model_that_the_administrator_did_not_approve_is_refused`, `settings::less_protection_needs_a_yes_to_exactly_what_is_lost` |
| CFG-13 | Built | `settings::a_change_leaves_the_rest_of_the_file_and_its_mode_alone`, `settings::a_file_that_changed_since_it_was_shown_is_not_written`, `settings::a_file_with_a_mistake_is_not_written`, `settings::a_link_is_not_followed_out_of_the_folder`, `settings-file::an_editor_that_saves_while_a_change_is_made_wins` |
| CFG-14 | Built | `folders::the_usual_folder_counts_when_it_is_there_and_when_nobody_asked`, `folders::settings_are_apart_only_in_the_folders_of_the_convention`, `folders::two_places_with_settings_are_an_error`, `cli::folders_follow_the_convention_when_asked` |

## Sensitive information

What each asks for: [requirements.md](requirements.md#sensitive-information).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| MSK-1 | Built | `detect::the_published_forms_of_credentials_are_found_whole` `detect::pieces_give_what_the_whole_gives` `detect::hostile_text_takes_time_that_grows_with_its_length` `masking::a_credential_nobody_told_about_is_hidden_everywhere` `masking::side_ways_are_masked_too`. By form, so not every credential: [what is missed](masking.md#what-it-finds-and-what-it-misses) is measured and written down |
| MSK-2 | Built | `detect::personal_data_is_found_and_its_check_digits_are_checked` `masking::personal_data_is_left_alone_until_it_is_chosen`. National IDs of eight countries, bank accounts as IBAN |
| MSK-3 | Built | `masking::report_only_counts` `masking::a_broken_rule_stops_the_session_from_starting` `cli::masking_is_shown_tried_and_written` |
| MSK-4 | Built | `masking::a_stand_in_stays_the_same_in_a_session_and_after_a_restart` `masking::an_edit_keeps_the_values_the_model_did_not_see` `masking::a_stand_in_or_a_mark_cannot_carry_a_value_away` `masking::refuse_stops_a_request_a_call_and_a_result` |
| MSK-5 | Built | `external-agents::sensitive_information_is_hidden_both_ways` `a2a-client::masking_and_guardrails_hold_for_remote_agents` `mcp-server::masking_and_guardrails_hold_for_programs` `masking::each_place_is_chosen_by_itself` `masking::nobody_goes_below_the_layer_above` `config::nobody_masks_less_than_the_administrator_set` |
| MSK-6 | Built | `masking::report_only_counts` `masking::a_text_can_be_tried_without_a_session` `masking::an_old_session_goes_on_without_sending_what_it_holds` `cli::masking_is_shown_tried_and_written` |

## Guardrails

What each asks for: [requirements.md](requirements.md#guardrails).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| GRD-1 | Built | `external-agents::guardrails_look_at_what_it_says` `external-agents::guardrails_look_at_what_it_asks_for` (not what it does by itself) `guardrails::a_request_is_refused_hidden_or_asked_about` `guardrails::a_call_is_refused_however_it_is_written` `guardrails::a_result_is_held_back_until_it_was_looked_at` `guardrails::an_answer_is_held_back_until_it_was_looked_at` `guardrails::text_added_in_the_middle_of_a_turn_is_looked_at` `guardrails::side_ways_are_looked_at_too`. [What is not looked at](guardrails.md#what-it-finds-and-what-it-misses) is written down |
| GRD-2 | Built | `guardrails::a_question_to_a_model_fails_closed` `guardrails::questions_have_a_limit_of_their_own` `guardrails::a_program_decides_by_how_it_ends` `guardrails::the_ready_made_sets_are_useful_as_they_are`. The tests use a scripted model; [a real one](guardrails.md#what-it-finds-and-what-it-misses) was tried by hand on eight texts |
| GRD-3 | Built | `guardrails::a_guardrail_asks_a_person_in_every_mode` `guardrails::a_guardrail_never_allows_what_policy_refuses` `guardrails::a_part_of_a_call_is_hidden_only_where_that_is_safe` `guardrails::a_program_decides_by_how_it_ends` |
| GRD-4 | Built | `config::nobody_takes_a_guardrail_of_the_administrator_away` `guardrails::nobody_loosens_what_another_layer_set` |
| GRD-5 | Built | `guardrails::the_log_has_every_decision_and_holds_up` `guardrails::guardrails_can_be_tried_on_a_text_and_on_a_session` `cli::guardrails_are_shown_tried_and_turned_on` |

## Pictures and PDFs in a request

What each asks for: [requirements.md](requirements.md#pictures-and-pdfs-in-a-request). How it works: [attachments.md](attachments.md).
No test asks a real model.

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| ATT-1 | Built | `cli::files_go_with_a_run` `tui::a_dropped_file_is_attached` `tui-words::files_go_with_the_message_and_come_back_when_it_was_not_sent` `tui-words::what_went_with_a_message_is_shown` `tui-input::files_stand_in_the_text_and_go_with_it` `client-files::the_clipboard_and_paths_give_files` (with a made-up clipboard; the programs that read the real one are not tested) `web-files::files are added in order, shown, taken out again and sent` `web-files::paste and drop` `acp::pictures_of_an_editor_are_attached` `rust-framing::run_folds_deltas_and_waits_for_turn_finished`. The SDKs for TypeScript and Python have tests of their own. Not built: the clipboard on Windows |
| ATT-2 | Built | `attachments::the_content_says_what_a_file_is_and_how_large_it_can_be` `web-files::the content says what a file is` `web-files::a picture that is too large is made smaller, and the user is told` |
| ATT-3 | Built | `picture::what_is_hidden_is_gone_and_the_size_is_known` `picture::a_photo_stays_upright` `attachments::a_picture_reaches_the_model_and_its_hidden_data_nobody`. Data hidden in a PDF stays |
| ATT-4 | Built | `pdf::bombs_end` `pdf::a_chain_of_tables_ends` `pdf::many_names_of_a_font_take_no_time` `pdf::damaged_files_do_no_harm` `pdf::many_pages_are_refused` `pdf::a_page_that_is_named_again_counts_again` `pdf::a_scan_has_no_text_and_a_locked_file_is_refused`, and the fuzz target `media` |
| ATT-5 | Built | `attachments::a_path_that_is_closed_to_reading_is_not_attached` `client-files::only_a_paste_that_is_all_paths_is_a_drop` `tui-words::a_file_is_only_added_where_a_message_is_written` |
| ATT-6 | Built | `attachments::a_model_that_takes_no_pictures_is_not_sent_one` `attachments::a_pdf_goes_as_it_is_or_as_text` `attachments::a_fallback_that_does_not_take_them_is_not_asked` `attachments::a_change_to_a_model_that_does_not_take_them_is_told_to_both` `anthropic-body::a_pdf_is_a_document` `openai-body::only_known_models_at_openai_take_files` |
| ATT-7 | Built | `attachments::forks_backups_and_deletion_have_the_files` `attachments::a_session_goes_on_after_a_restart_and_is_replayed_with_its_files` `attachments::only_who_sees_the_session_reads_its_files` `attachments::a_message_that_does_not_run_leaves_nothing` `attachments::a_log_from_before_reads_as_ever` `web-files::a sent file is drawn as a picture or saved, never opened`. Not tried with Postgres and S3 |
| ATT-8 | Built | `external-agents::pictures_go_to_agents_that_take_them`. Agents on other computers get none |
| ATT-9 | Built | `attachments::a_pdf_is_untrusted_and_a_picture_only_if_the_user_wants` `attachments::a_message_to_a_running_turn_brings_its_files` |
| ATT-10 | Built | `pdf::pictures_are_said` `pdf::the_length_of_a_stream_counts` `pdf::a_part_that_cannot_be_read_is_said` `pdf::a_table_that_names_other_objects_is_said` `attachments::masking_sees_the_text_of_a_pdf_and_says_that_it_does_not_see_pictures` `attachments::guardrails_see_what_is_attached` `attachments::a_hook_is_told_of_the_files` |
| ATT-11 | Built | `admin::the_administrator_forbids_attachments` `attachments::attachments_can_be_forbidden` |
| ATT-12 | Built | `attachments::files_count_as_context` `attachments::a_summary_names_the_files_that_are_gone` `attachments::the_oldest_pictures_leave_first` |

## Dictation

What each asks for: [requirements.md](requirements.md#dictation). How it is used: [dictation.md](dictation.md). Tried with stand-ins only, on no real microphone.

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| DIC-1 | Built | `dictation::a_project_has_no_say`, `dictation::without_a_setting_it_says_what_to_set`, `dictation::what_cannot_work_is_told_before_somebody_speaks`, `dictation-words::the_administrator_can_forbid_it`, `dictation-words::the_administrator_decides_first`, `cli-dictation::it_shows_who_does_it_and_how_to_set_it` |
| DIC-2 | Built | `speech::the_form_is_the_usual_one`, `speech::what_goes_wrong_is_told_without_the_key`, `recorder::a_key_goes_to_its_own_address_only`, `cli-dictation::a_stored_key_goes_with_the_recording` |
| DIC-3 | Built | `dictation::sound_goes_only_where_the_person_agreed`, `tui::a_server_gets_nothing_without_a_yes`, `recorder::agreeing_is_for_one_place`, `web-logic::a recording goes where the settings say, after a yes that names the place` |
| DIC-4 | Built | `cli-dictation::the_program_is_held_by_the_sandbox`, `dictation::where_a_sandbox_is_required_no_program_runs_without_one`, `dictation::what_an_agent_put_into_its_folder_is_not_run`. Without a sandbox, as on Windows, nothing holds it |
| DIC-5 | Built | `tui::what_is_said_becomes_text_in_the_box`, `tui::a_recording_ends_while_the_other_computer_is_silent`, `tui::enter_sends_no_words_that_nobody_read`, `tui-words::the_key_for_done_does_nothing_else_after_the_end`, `web-logic::after a recording that ended by itself, the press for done does nothing else`, `tui-words::it_is_always_seen_that_somebody_listens`, `tui-words::keys_end_a_dictation_before_anything_else`, `tui-words::dictated_words_go_where_the_cursor_is_and_are_no_command` |
| DIC-6 | Built | `recorder::a_recorder_runs_until_it_is_stopped`, `recorder::one_that_is_thrown_away_leaves_nothing`, `recorder::stopping_ends_all_that_the_recorder_started`, `tui::a_recorder_ends_however_stewpot_does`, `recorder::a_recorder_ends_with_its_guard`, `tui::a_recorder_starts_also_after_an_update`, `cli-dictation::the_guard_of_a_recorder_does_not_wait_forever`, `dictation::what_a_killed_one_left_goes_at_the_next_start`, `recorder::it_is_said_why_nothing_was_recorded`, `recorder::a_recorder_gets_no_keys_and_no_more_room_than_there_is`, `recorder::a_recorder_is_one_that_is_installed_and_never_of_the_project`, `cli-dictation::a_recorder_of_the_project_is_not_used`. Not tested on Windows |
| DIC-7 | Built | `dictation::nothing_that_was_said_stays_behind`, `dictation::sound_and_words_are_not_in_debug_output`, `tui::what_is_said_becomes_text_in_the_box` |
| DIC-8 | Built | `speech::the_lists_of_the_network_hold`, `speech::nobody_is_sent_on_to_another_address`, `speech::sound_never_crosses_the_internet_unencrypted`, `speech::a_silent_server_is_not_waited_for`, `cli-dictation::a_blocked_server_is_not_reached` |
| DIC-9 | Built | `sound::the_content_says_what_a_recording_is`, `sound::long_large_and_tiny_recordings_are_refused`, `dictation::what_is_no_recording_is_refused_before_anything_starts`, `dictation::it_takes_no_longer_than_the_settings_say_and_few_at_once`, `dictation-words::words_are_one_line_of_plain_text` |
| DIC-10 | Built | `web-logic::a recording that is thrown away is not sent, and its words go nowhere`, `web-logic::a recording ends at its longest time, and silence is not sent`, `web-logic::where dictation is forbidden, the browser's own service is no way around` |

## Project checks

What each asks for: [requirements.md](requirements.md#project-checks). How it works: [checks.md](checks.md).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| CHK-1 | Built | `checks-words::mistakes_are_told` `checks::checks_can_be_turned_off_for_a_session` `cli::a_run_says_what_was_checked` |
| CHK-2 | Built | `checks::an_untrusted_project_brings_no_checks` `checks-words::what_wins_over_what` `admin::a_locked_check_cannot_be_replaced_or_turned_off` `admin::no_other_way_gets_around_a_lock` |
| CHK-3 | Built | `cli::a_check_cannot_leave_the_sandbox` `checks::deny_rules_hold_for_checks` `checks::checks_have_no_network_after_untrusted_content` `checks::what_a_check_prints_is_masked` `checks::endless_and_hanging_checks_end` `checks::an_interrupt_ends_checks` `checks::checks_count_against_the_budgets` `checks::what_a_check_changes_can_be_taken_back`. On Windows there is no sandbox |
| CHK-4 | Built | `checks::checks_run_when_files_they_are_about_changed` `checks::what_a_command_changed_may_be_unknown` `checks::plan_mode_runs_no_checks` `checks::independent_checks_run_together` `checks::a_check_can_run_after_each_edit` `checks::subagents_are_checked_where_they_work` `external-agents::what_it_changed_is_checked` |
| CHK-5 | Built | `checks::that_nothing_was_checked_is_said` `cli::a_run_says_what_was_checked` `tui::chat_approve_and_leave` `a2a::the_answer_says_what_was_checked` `mcp-server::the_answer_says_what_was_checked` `ag-ui::checks_are_an_event` `acp::edits_arrive_as_diffs`. The line in the web app has no test |
| CHK-6 | Built | `cli::checks_are_listed_suggested_and_run` `checks-words::suggestions_come_from_what_is_there` |
| CHK-7 | Built | `checks::a_failure_goes_back_to_the_agent` `checks::rounds_without_progress_end` `checks::what_failed_before_is_not_blamed_on_the_agent` (known only with `before = true`) |
| CHK-8 | Built | `checks::changed_definitions_are_named` `checks-words::files_that_decide_are_found`. Changed tests, and scripts that scripts start, are not named |

## Setup of copies

What each asks for: [requirements.md](requirements.md#setup-of-copies). How it works: [copies.md](copies.md#setup-install-what-a-copy-lacks).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| CPS-1 | Built | `setup-words::mistakes_are_told` `setup-words::a_command_goes_by_files_from_the_top` `setup::only_what_fits_runs` `setup::it_gets_its_variables`. Only tried with made-up commands, not with a package manager and its registry |
| CPS-2 | Built | `setup::a_project_needs_trust` `setup-words::a_project_gives_itself_nothing` `admin::a_locked_setup_cannot_be_replaced_or_turned_off` |
| CPS-3 | Built | `cli::a_setup_cannot_leave_the_sandbox` `setup::deny_rules_hold` `setup::no_network_after_untrusted_content` `setup::what_it_prints_is_masked` `setup::a_failure_is_told_and_nothing_stops` `setup::waiting_has_an_end`. On Windows there is no sandbox |
| CPS-4 | Built | `setup::names_of_files_are_not_trusted` `setup::a_copy_is_ready_before_the_agent_starts` `setup::a_failure_is_told_and_nothing_stops` `cli::a_run_says_how_the_setup_of_its_copy_ended` `tui-words::a_setup_shows_while_it_runs_and_how_it_ended` `ag-ui-words::a_setup_is_an_event` `acp-words::how_a_setup_ended_comes_as_text`. The line in the web app has no test |
| CPS-5 | Built | `setup::the_time_of_a_turn_is_not_a_failure` `setup::agents_that_share_a_copy_run_it_once` `setup::an_interrupted_one_runs_again` `setup::after_a_crash_it_runs_again` |
| CPS-6 | Built | `setup::what_the_setup_did_to_a_file_is_not_brought_back_unseen` `setup::a_person_decides_on_what_the_setup_did` `setup::the_work_of_the_setup_stays_known` `cli::bringing_back_shows_what_the_setup_did` `setup::a_copy_is_ready_before_the_agent_starts` `setup::work_from_before_it_is_kept` `setup::after_a_crash_it_runs_again` |
| CPS-7 | Built | `setup::copies_of_subagents_are_prepared` `setup::forks_and_replays` `external-agents::its_copy_is_prepared_first` |
| CPS-8 | Built | `cli::setups_are_listed_and_suggested` `setup-words::suggestions_come_from_lock_files` |

## Attempts

What each asks for: [requirements.md](requirements.md#attempts). How it works: [attempts.md](attempts.md). Not in the terminal
interface.

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| ATM-1 | Built | `attempts::attempts_are_seen_side_by_side` `attempts::the_same_request_starts_them_once` `external-agents::it_makes_an_attempt_next_to_a_model` `cli::attempts_are_made_compared_kept_and_thrown_away` `remote::attempts_go_on_there` `web::a_session_started_in_the_browser_follows_the_users_settings_and_brings_no_programs`. The pages of the app were only tried in a browser by hand |
| ATM-2 | Built | `attempts-start::copies_made_one_after_the_other_get_the_same_files` |
| ATM-3 | Built | `attempts::nobody_gets_more_than_with_a_session` `attempts::budgets_hold_for_each_and_only_so_many_work_at_once` `admin::attempts_keep_to_the_limits_of_the_administrator`. The number is counted in one Stewpot process |
| ATM-4 | Built | `attempts::attempts_are_seen_side_by_side` `attempts::keeping_one_does_not_change_what_is_compared` `attempts::a_lost_start_is_said` `web-logic::an attempt says how it stands, and never looks better or cheaper than it is` |
| ATM-5 | Built | `attempts::all_or_none_are_started` `attempts::one_that_cannot_begin_does_not_stop_the_others` |
| ATM-6 | Built | `cli::attempts_are_made_compared_kept_and_thrown_away` `attempts::keeping_one_does_not_change_what_is_compared`. That one which changed meanwhile stays was only tried by hand |
| ATM-7 | Built | `attempts::they_outlive_a_restart_and_a_fork_is_none_of_them` `attempts::one_that_cannot_begin_does_not_stop_the_others` `attempts::budgets_hold_for_each_and_only_so_many_work_at_once` `cli::a_question_says_which_attempt_asks` |
| ATM-8 | Built | `attempts::what_attempts_say_is_limited_and_masked` `attempts-list::lines_are_counted_only_while_there_is_room_and_time` `cli-attempts::a_change_is_one_line` |

## Review of changes

What each asks for: [requirements.md](requirements.md#review-of-changes). How it works: [review.md](review.md).
Pushes and pull requests were only tried with stand-ins for the server and `gh`.

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| REV-1 | Built | `review::all_changes_since_the_first_one` `review::a_fork_has_what_came_before_it_and_subagents_belong_to_it` `review::work_in_a_copy_is_compared_with_the_project` `cli::review_shows_takes_comments_and_sends_them` `web::changes_are_reviewed_and_commented_on_from_the_browser`. `web-code::a comment is on the line whose number was pressed, and is drawn below it`. The rest of the page has no test in a browser |
| REV-2 | Built | `review::it_says_who_else_changed_a_file` `setup::what_the_setup_did_to_a_file_is_not_brought_back_unseen` `review::what_cannot_be_shown_is_named` `review::values_that_are_masked_are_hidden_in_a_review` `review::others_see_and_comment_on_nothing` |
| REV-3 | Built | `review::comments_wait_and_go_as_one_message` `review::a_working_agent_gets_them_at_its_next_step` `web::changes_are_reviewed_and_commented_on_from_the_browser` |
| REV-4 | Built | `review::comments_wait_and_go_as_one_message` `review-words::words_of_the_project_are_never_the_users` `review::refused_words_take_the_quotes_with_them` `review::a_quoted_untrusted_file_marks_the_session` |
| REV-5 | Built | `review::a_changed_file_never_gives_a_wrong_line` `review-words::a_line_of_a_changed_file_is_not_given_as_its_line` |
| REV-6 | Built | `commit::only_the_picked_files_and_nothing_else_moves` `commit::what_changed_since_it_was_shown_is_refused` `commit::who_else_a_commit_names_is_shown` `tui::a_commit_shows_every_line_and_looks_at_the_message` `commit::first_commits_working_trees_and_copies`. Whole files only. The dialog of the web app has no test in a browser |
| REV-7 | Built | `commit::only_a_person_for_all_sessions_can_commit` `web::only_a_page_of_the_app_reaches_a_commit_or_a_push` `cli::a_commit_is_made_in_the_sandbox_and_asks_a_person` `commit::a_key_needs_a_clear_yes` |
| REV-8 | Built | `commit::nothing_that_the_repository_names_runs` `commit::names_are_never_options_or_patterns` `cli::a_commit_is_made_in_the_sandbox_and_asks_a_person` `commit-repo::a_branch_stays_in_its_folder`. Not on Windows, where there is no sandbox |
| REV-9 | Built | `commit::an_object_that_is_not_what_its_id_says_is_refused` `commit::only_a_file_that_is_not_there_counts_as_empty` `commit::nothing_else_that_is_staged_is_lost` `commit::a_change_in_the_same_second_still_shows` `commit::states_of_a_repository_that_work` `commit::states_of_a_repository_that_are_refused` `commit::a_git_that_fails_leaves_all_as_it_was` `commit::killed_between_two_steps_nothing_is_lost` `commit::killed_after_a_step_nothing_is_lost` `commit-repo::a_lock_of_somebody_else_stays` `commit-objects::only_the_way_to_a_file_changes`. A full disk was tried by hand |
| REV-10 | Built | `commit::the_users_own_git_settings_count` `commit::how_to_share_a_commit_is_shown_and_not_done` `commit-repo::commands_to_copy_are_words_and_nothing_more` `commit-repo::a_project_does_not_choose_what_a_push_runs` `commit-repo::settings_that_are_not_understood_are_refused` `cli::a_commit_is_made_in_the_sandbox_and_asks_a_person`. The dialog of the web app has no test in a browser |
| REV-11 | Built | `push::what_was_shown_is_pushed_and_nothing_else_moves` `push::what_changed_since_it_was_shown_is_not_pushed` `push::nothing_is_pushed_by_force` `push::a_branch_that_was_reset_or_deleted_does_not_get_its_commits_back` `push::the_branch_others_start_from_is_never_pushed_to` `push::only_a_person_pushes_and_not_while_the_agent_works` `push::a_pull_request_has_what_the_person_wrote` `push::commits_of_others_are_not_shown_as_ours` `web::only_a_page_of_the_app_reaches_a_commit_or_a_push` `tui::a_push_is_shown_and_asks_a_person`. Pull requests at GitHub only. The dialog of the web app has no test in a browser |
| REV-12 | Built | `push::a_project_does_not_choose_what_a_push_runs_or_where_it_goes` `push::programs_are_the_users_and_get_no_token` `push::the_users_settings_of_git_count` `push::unusual_names_and_states_are_refused` `push::commits_that_are_not_what_their_id_says_are_not_pushed` `push::a_key_in_any_commit_needs_a_clear_yes` `push::keys_in_names_and_headers_need_a_clear_yes` `push::what_an_earlier_commit_calls_a_submodule_is_looked_at` `push::settings_of_the_user_that_lie_in_the_project_stop_a_push` `push::what_is_too_much_to_look_through_is_refused` `push::a_commit_with_very_many_parents_is_no_endless_work` `push::what_the_users_settings_lead_to_is_not_the_projects` `push::names_of_programs_do_not_lead_to_the_project` `push::gits_own_programs_are_not_the_projects` `push::ssh_takes_no_connection_that_is_open` `push::a_socket_of_an_agent_is_not_used_by_another_command` `push-lists::what_any_agent_can_write_chooses_nothing` `push-theirs::paths_are_found_in_command_lines` `push-theirs::a_pattern_opens_the_folder_before_it` `push-commits::looking_has_an_end` `push::without_a_sign_in_it_says_what_to_do` `push-lists::a_closed_server_is_refused_before_anything_starts` `push-address::only_plain_addresses_are_taken` `push-address::the_users_rewriting_counts_once` `push-programs::a_proxy_is_a_way_out_as_well`. Not on Windows |
| REV-13 | Built | `push::it_can_be_turned_off` `push-lists::settings_that_cannot_be_read_are_no_permission` |
| REV-14 | Built | `push::failing_checks_reach_the_agent_as_data` `push-words::words_of_a_check_are_never_the_users` `push-words::a_server_can_only_print_its_own_address` `push-hub::a_log_ends_with_its_error_and_is_limited` `push-hub::a_key_at_the_cut_is_hidden` `push-hub::names_are_one_line_of_plain_text` `push-address::a_link_leads_to_the_server_of_the_repository`. The part of the web app has no test in a browser |

## Files of a session

What each asks for: [requirements.md](requirements.md#files-of-a-session).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| FIL-1 | Built | `files::folders_and_files_are_shown` `files::a_copy_shows_its_own_files` |
| FIL-2 | Built | `files::nothing_leads_out` `files::rules_and_masking_hold` `files::a_copy_shows_its_own_files`. The tests do not run on Windows |
| FIL-3 | Built | `files::others_get_no_files` |

## The web app

What each asks for: [requirements.md](requirements.md#the-web-app). How it is used: [web.md](web.md).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| WEB-1 | Built | `web-logic::a turn is what was asked, the steps and the answer`, `web-logic::sessions that wait come first, then projects, with subagents below their session`, `web::the_browser_may_call_all_that_the_app_calls`. The pages themselves were tried by hand and by script, not in CI |
| WEB-2 | Built | `web-logic::spans have the times of the log, and no made-up ones`, `engine::a_session_says_what_it_is_about_and_when_the_model_was_asked`, `engine::an_older_log_without_model_calls_is_read`. How long a guardrail took is not in the log |
| WEB-3 | Built | `web::a_page_of_the_app_saves_the_trace_of_a_session`, `web::a_client_gets_the_trace_of_its_own_session`, `otlp::a_stored_session_becomes_a_trace_without_content` |
| WEB-4 | Built | `web::no_script_of_the_app_makes_markup_from_text`, `web-code::text of a model becomes text, and what cannot be seen gets a mark` |
| WEB-5 | Built | `web::what_needs_a_right_is_offered_with_it`. The service refuses the call in any case: `authz::token_matrix` |
| WEB-6 | Built | `web-logic::what is said becomes text in the box, after a yes, and is never sent`, `web-logic::a recording goes where the settings say, after a yes that names the place`, `web::only_the_apps_own_page_may_use_the_microphone`. Never tried with a real microphone |
| WEB-7 | Built | `web-theme::two states never look the same, for who sees fewer colours too`, `web-theme::nothing rests on colour in monochrome`, `tui-words::themes_are_chosen`, `look::what_means_something_else_looks_different` |
| WEB-8 | Built | `web-theme::text and marks can be read in every theme and mode`, `web-theme::every colour is a token of theme.css`, `look::all_text_can_be_read`, `tui-words::signs_say_what_colours_say` |
| WEB-9 | Built | `web-theme::the choice is there before the page is, and follows the system when it is left to it` |
| WEB-10 | Built | `web-theme::the pages of the desktop app and the core have the same colours`, `desktop-app::the_menu_and_the_look_use_names_that_the_page_knows`, `desktop-app::the_look_is_one_of_the_names_or_nothing`, `desktop-app::a_page_gets_no_camera_or_place_and_never_the_microphone_unasked`, `desktop-smoke::a hostile page in the place of a Stewpot gets nothing`. The menu of the app is on macOS only |

## Usage and inbox

What each asks for: [requirements.md](requirements.md#usage-and-inbox). How it is used: [usage.md](usage.md).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| USE-1 | Built | `longrun::every_model_call_counts_once`, `longrun::use_is_told_by_day_and_only_to_its_owner`, `web-logic::use is added up, and days without any are there` |
| USE-2 | Built | `openai-provider::only_openrouter_is_believed_about_the_cost`, `cli-usage::a_cost_says_what_is_missing`, `web-logic::use is added up, and days without any are there` |
| USE-3 | Built | `longrun::a_context_is_shown_by_size_and_not_by_content` |
| USE-4 | Built | `longrun::the_inbox_has_what_waits_what_failed_and_what_is_done` |

## Work board

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| WBD-1 | Built | `board::the_queue_starts_tasks_in_their_order_and_within_its_limits`, `board::it_is_the_list_that_agents_share`, `cli-board::a_board_on_the_command_line`, `board::another_process_sees_the_same` |
| WBD-2 | Built | `board::the_queue_starts_tasks_in_their_order_and_within_its_limits`, `board::a_task_that_asks_gives_its_place_to_another`, `board::a_task_asks_when_its_subagent_does` |
| WBD-3 | Built | `board::only_a_person_puts_a_task_in_the_queue`, `incoming::an_event_can_be_an_idea_that_nobody_works_on`, `plugin_programs::a_program_does_what_its_manifest_lists_in_the_folders_of_its_sessions` |
| WBD-4 | Built | `board::the_queue_starts_tasks_in_their_order_and_within_its_limits`, `board::a_refusing_provider_is_left_alone` |
| WBD-5 | Built | `board::the_queue_starts_tasks_in_their_order_and_within_its_limits` |
| WBD-6 | Built | `board::a_task_waits_for_others_and_for_their_files` |
| WBD-7 | Built | `board::a_board_has_a_budget_and_no_more_rights_than_a_session` |
| WBD-8 | Built | `board::a_board_has_a_budget_and_no_more_rights_than_a_session`, `board::the_queue_pauses_when_the_projects_settings_change` |
| WBD-9 | Built | `board::a_fault_is_tried_once_more_and_three_failures_pause_the_queue` |
| WBD-10 | Built | `board::a_task_waits_for_others_and_for_their_files`, `board::a_fault_is_tried_once_more_and_three_failures_pause_the_queue` |
| WBD-11 | Built | `board::only_a_person_puts_a_task_in_the_queue`, `board::what_cannot_be_compared_is_not_accepted_unseen`, `board::what_an_agent_locked_away_is_said`, `board::what_stays_behind_in_copies_is_said` |
| WBD-12 | Built | `board::a_restart_loses_and_repeats_nothing`, `board::a_session_that_cannot_go_on_is_not_at_work`, `board::a_task_that_left_its_session_does_not_go_on_in_it`, `board::a_session_at_work_is_not_called_a_failed_start` |

## The terminal interface

What each asks for: [requirements.md](requirements.md#the-terminal-interface). How it is used: [README.md](../README.md#the-terminal-interface).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| TUI-1 | Built | `tui::what_the_program_can_do_can_be_done_in_the_interface`, `tui::copies_are_brought_back_and_deleted_in_the_interface`, `tui-words::every_command_is_listed_and_says_what_it_needs`, `tui-words::usage_adds_up_by_model_and_purpose` |
| TUI-2 | Built | `tui-words::a_yes_takes_a_choice`, `tui::what_the_program_can_do_can_be_done_in_the_interface`, `tui::copies_are_brought_back_and_deleted_in_the_interface` |
| TUI-3 | Built | `tui-words::a_change_to_review_hides_nothing`, `tui-words::a_long_list_is_narrowed_by_typing`, `tui-words::models_are_listed_with_the_one_in_use` |

## Language servers

What each asks for: [requirements.md](requirements.md#language-servers). How it works: [language-servers.md](language-servers.md).
The server in the tests is a script. `the_real_rust_analyzer` in `cli` tries the real one, by hand only: how is written above it.

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| LSP-1 | Built | `lsp::new_errors_go_to_the_agent` `lsp::it_is_said_when_old_errors_are_not_known` `lsp::a_question_in_between_hides_no_error` `lsp::words_of_a_server_are_limited_and_masked` `lsp::errors_wake_nobody` `lsp::errors_without_a_version_are_not_called_new` `lsp::a_server_that_says_when_it_is_ready_is_believed` `lsp::errors_of_a_slow_compiler_are_not_lost` `lsp-words::a_compiler_says_the_same_in_other_words` `lsp-words::an_error_is_known_by_its_line_and_words` |
| LSP-2 | Built | `lsp::a_step_does_not_wait_long` `lsp::errors_that_come_late_are_told_later` `lsp::a_server_that_does_not_find_all_says_so` |
| LSP-3 | Built | `lsp::without_a_server_there_is_no_tool` `lsp::a_project_needs_trust_and_cannot_open_anything` `lsp-words::a_project_adds_and_does_not_replace` `lsp-words::mistakes_are_told` `admin::a_locked_language_server_cannot_be_replaced_or_turned_off` |
| LSP-4 | Built | `cli::a_language_server_cannot_leave_the_sandbox` `lsp::it_runs_in_the_sandbox` `lsp::cargo_can_check_a_project_without_a_lock_file` `lsp::deny_rules_hold` `lsp::untrusted_content_closes_the_network` `lsp::untrusted_content_in_the_project_counts` `lsp::untrusted_content_in_another_session_closes_the_network` `lsp::a_command_closes_the_network_while_it_runs` `lsp::a_session_that_is_being_opened_counts` `lsp::trying_a_server_opens_no_network_after_untrusted_content` `lsp::without_a_sandbox_none_runs_after_untrusted_content` `lsp::words_of_a_server_without_a_sandbox_count_as_untrusted`. On Windows there is no sandbox |
| LSP-5 | Built | `cli::language_servers_are_listed_suggested_and_tried` `lsp-line::a_line_says_what_is_new`. The lines in the terminal interface and the web app, and the event for AG-UI, have no test |
| LSP-6 | Built | `cli::language_servers_are_listed_suggested_and_tried` `lsp-words::suggestions_can_be_used_as_they_are` `lsp-command::every_outcome_has_a_line` |
| LSP-7 | Built | `lsp::questions_are_answered` `lsp::answers_are_about_the_files_as_they_are` `lsp::places_that_a_server_names_are_looked_at_first` `lsp-text::columns_are_counted_as_the_server_does` `lsp-text::addresses_are_read_strictly` |
| LSP-8 | Built | `lsp::a_server_gets_nothing_done` `lsp::a_broken_server_is_left_alone` `lsp::a_busy_server_gets_its_answers` `lsp::words_of_a_server_are_not_stewpots` `lsp::words_of_a_server_are_limited_and_masked` `lsp-client::messages_are_read_within_limits` `lsp-client::findings_are_kept_within_limits` |
| LSP-9 | Built | `lsp::servers_end` `lsp::each_session_has_one_server` `lsp::a_copy_has_its_own_server` `lsp::the_folder_of_a_copy_stays_until_the_last_one_ends` `lsp::old_folders_of_servers_go` `lsp-folders::folders_go_when_nobody_needs_them` |

## Network control

What each asks for: [requirements.md](requirements.md#network-control).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| NET-1 | Built | `admin::an_address_is_judged_by_the_lists_and_the_answer_names_the_rule`, `reach::files_that_cannot_be_used_close_the_network` |
| NET-2 | Built | `network::only_named_hosts_are_open_in_every_spelling`, `network::a_block_wins_and_an_address_is_no_way_around`, `network::nobody_can_add_to_the_list_of_another`, `network::a_name_says_whether_it_is_enough`, `network::an_entry_that_would_never_fit_is_an_error`; `net-reach::names_addresses_and_redirects_are_judged`; `proxy::the_administrators_lists_hold_for_commands_and_name_their_rule` |
| NET-3 | Built | `admin::nothing_that_stewpot_connects_to_gets_around_a_block`, `admin::a_command_cannot_leave_the_administrators_list_and_the_log_says_why`, `unconfined::without_a_sandbox_no_program_starts_past_the_administrators_lists`, `sandbox::without_a_sandbox_nothing_runs_past_the_administrators_lists`; external agents: `external-limits::the_administrators_word_holds_for_external_agents`. The desktop app's window and programs with an SDK are not covered |
| NET-4 | Built | `admin::only_approved_models_and_servers_are_used`, `reach::only_what_is_approved_is_used`, `reach::an_approval_covers_no_server_that_starts_something_else`, `admin::an_approved_server_is_not_looked_up_in_the_project`; external agents: `external-limits::the_administrators_word_holds_for_external_agents` |
| NET-5 | Built | `admin::a_command_cannot_leave_the_administrators_list_and_the_log_says_why`, `admin::an_address_is_judged_by_the_lists_and_the_answer_names_the_rule` |

## Telemetry, audit and replay

What each asks for: [requirements.md](requirements.md#telemetry-audit-and-replay).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| TEL-1 | Built | `otlp::spans_and_metrics_follow_the_conventions_and_hold_no_content`, `otlp::the_audit_trail_is_sent_when_asked_for_and_holds_no_content` |
| TEL-2 | Built | `otlp::spans_and_metrics_follow_the_conventions_and_hold_no_content` |
| TEL-3 | Built | `cli::telemetry_goes_where_the_user_says_and_without_content`, `otlp::content_goes_only_when_asked_for_and_without_secrets` |
| TEL-4 | Built | `otlp::spans_and_metrics_follow_the_conventions_and_hold_no_content` |
| TEL-5 | Built | Decisions, modes, loaded files and approvals are in the log: `engine::deny_list_holds_in_dangerous_mode`, `longrun::a_lead_answers_for_the_user_and_is_named_in_the_log`. Plugins and hooks have a record of their own, because they are changed outside of sessions: `ecosystem::what_is_done_to_plugins_is_recorded`, `ecosystem::hooks_of_a_project_run_after_trust_and_approval`, `admin::changes_to_plugins_and_hooks_are_shown_and_sent`. Only the command line changes them, so no client is in it yet |
| TEL-6 | Built | MCP servers and subagents: `engine::tools_get_the_trace_of_their_call`, `otlp::spans_and_metrics_follow_the_conventions_and_hold_no_content`. A2A: `a2a-client::it_gets_a_task_and_answers` |
| TEL-7 | Built | `replay::a_replay_runs_in_a_copy_and_reaches_nothing`, `replay::another_model_is_told_what_the_record_does_not_hold`, `replay::from_the_record_alone_nothing_runs`, `replay::a_stricter_policy_shows_in_the_report`, `replay::a_schedule_is_not_made_twice`, `replay::a_plugin_does_not_get_into_a_replay`, `cli-eval::a_session_can_be_replayed_and_made_a_task`. By default files and commands run again in a copy; `tools: record` answers everything from the record: [replay.md](replay.md) |
| TEL-8 | Built | `cli-eval::attempts_are_checked_and_summed_up`, `cli-eval::a_worse_result_fails_and_a_changed_task_is_not_compared`, `cli-eval::an_agent_cannot_see_or_change_what_it_is_checked_with`, `cli-eval::stopping_keeps_what_is_done`, `evaluation::the_total_limit_holds_with_attempts_side_by_side`, `evaluation::what_failed_was_paid_for_too`. A task is one turn, so its steps are counted. With scripted models only; what an agent can still fake is in [evaluation.md](evaluation.md#what-this-does-not-prevent) |
| TEL-9 | Built | Export, with today's masking on request: `cli::a_backup_of_a_running_service_continues_elsewhere`. Deleting old sessions: `longrun::old_sessions_are_deleted_only_when_the_configuration_says_so`, `board::the_session_of_a_task_in_review_is_not_deleted_for_its_age` |
| TEL-10 | Built | `admin::the_administrators_telemetry_cannot_be_changed_and_people_are_told`, `cli::telemetry_goes_where_the_user_says_and_without_content` |
| TEL-11 | Built | `admin::the_administrator_can_forbid_telemetry_addresses_and_content` |
| TEL-12 | Built | `otlp::the_audit_trail_is_sent_when_asked_for_and_holds_no_content`, `protobuf::requests_are_what_the_official_definitions_say`. Plugins and hooks: `otlp::changes_outside_of_sessions_are_sent_with_the_audit_trail` |

## Stability

What each asks for: [requirements.md](requirements.md#stability-and-resilience).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| STB-1 | Built | `longrun::nothing_runs_once_the_log_cannot_be_written`, `file-store::a_torn_line_is_dropped_and_overwritten`, `real-storage::a_killed_database_keeps_what_was_saved` |
| STB-2 | Built | `context::crash_mid_call_reports_unknown`, `longrun::a_crashed_turn_is_continued_a_few_times` |
| STB-3 | Built | `rewind::a_command_is_undone_whole_and_the_rewind_too`, `rewind::hooks_and_background_tasks_and_subagents_are_covered`, `rewind::work_of_others_is_never_lost`, `rewind::what_is_not_covered_is_said`. Large files, folders made by tools and things outside the project are left out and named: [rewind.md](rewind.md) |
| STB-4 | Built | `engine::repeated_identical_calls_are_stuck`, `engine::edits_that_undo_each_other_are_stuck`, `loops::a_failure_no_change_helps_against_is_found`, `loops::the_same_error_from_different_attempts_is_found`; what must pass: `loops::asking_until_something_is_done_is_no_loop`, `loops::tests_that_run_again_after_a_change_are_no_loop`. Edits by shell commands are not seen, nor loops over several turns |
| STB-5 | Built | A command named in the settings, with `when = "edit"`: `checks::a_check_can_run_after_each_edit`. It counts only in a trusted project, `checks::an_untrusted_project_brings_no_checks`, and runs in the sandbox, `cli::a_check_cannot_leave_the_sandbox`. New errors of language servers: `lsp::new_errors_go_to_the_agent` |
| STB-6 | Built | `engine::an_interrupt_ends_a_running_command`, `live-output::an_interrupt_gives_what_was_kept_back`. Before this list was written, programs a command had started went on |
| STB-7 | Built | `engine::second_writer_is_refused`, `rewind::two_sessions_do_not_overwrite_each_other`, `external-agents::what_it_wrote_twice_is_no_change_by_somebody_else`, `shared::marks_and_locks_end_with_their_holder`. What a command writes without naming it is noticed afterwards. Between processes only with the same data folder |
| STB-8 | Built | The session goes on: `engine::mcp_sharing_flag_controls_instances`, `provider::what_may_pass_is_tried_again_and_then_the_next_one_answers`. One that dies later: `engine::a_server_that_ends_is_told_to_the_session_and_its_agent`, `broker::a_server_that_cannot_be_started_again_is_told_and_so_is_its_return` |
| STB-9 | Built | `config::unknown_keys_are_errors`, `renamed::a_config_file_is_migrated_with_its_comments`, `admin::an_old_file_is_brought_up_to_date_by_a_command` |
| STB-10 | Built | `eventlog::logs_from_older_builds_still_open`, `events::events_with_the_old_names_are_read`, `store::a_record_with_an_old_name_is_read_until_the_new_one_is_there`, `untrusted::an_older_session_keeps_its_rules_and_its_external_agent` |
| STB-11 | Built | `engine::an_interrupt_ends_a_running_command`, `longrun::old_scratchpads_go_when_stewpot_starts`. Copies of projects: `copies::after_a_crash`. Programs of a Stewpot that was killed: `left-over::only_programs_of_a_stewpot_that_is_gone_are_ended`, `cli::a_command_of_a_killed_stewpot_ends_with_the_next_start` |
| STB-12 | Partial | `schema::document_has_every_method_and_event` and all others run on Linux and macOS. On Windows a failure is only reported |

## Feature flags and releases

What each asks for: [requirements.md](requirements.md#feature-flags-and-releases).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| FLG-1 | Built | Listed with their state by `stewpot config features`: `admin::features_are_set_by_the_environment_and_told_at_the_start`. `flags::experimental_defaults_off`, `schema::document_has_every_method_and_event` |
| FLG-2 | Built | `flags::experimental_defaults_off`, `engine::code_mode_is_off_by_default` |
| FLG-3 | Built | `flags::locked_flags_ignore_users`, `flags::the_environment_goes_before_files_and_after_options`, `admin::features_are_set_by_the_environment_and_told_at_the_start` |
| FLG-4 | Built | `flags::project_cannot_enable_experimental`, `flags::project_may_disable`, `plugin_programs::a_plugin_has_flags_of_its_own` |
| FLG-5 | Built | `cli-mcp-pages::no_feature_flag_turns_protection_off`. No flag is about signing in |
| FLG-6 | Partial | There is a [checklist](threat-model.md#review-checklist-for-protocol-changes-csec-18); nothing makes sure it is used |
| FLG-7 | Built | Recorded, and unknown ones are reported: `flags::unknown_flags_reported`. In the audit log that telemetry sends: `otlp::the_audit_trail_is_sent_when_asked_for_and_holds_no_content`. A resumed session and a replay have the recorded ones, except for what the administrator locked: `flags::a_record_goes_before_settings_and_after_locks`, `admin::a_resumed_session_keeps_its_flags_except_for_locked_ones`, `replay::a_replay_has_the_flags_of_the_record`. One that is gone is reported: `plugin_programs::a_resumed_session_says_which_flag_is_gone` |
| FLG-8 | Built | `initialize` says what is on: `admin::features_are_set_by_the_environment_and_told_at_the_start`. What belongs to a flag is marked in the schema, as `flag` of a method and in `eventFlags`: `schema::document_has_every_method_and_event`, `flags::what_belongs_to_a_flag_names_one_that_exists`. Methods: `mcp/page`, `mcp/page_call` (`mcp.pages`), and `schedule/create`, `update`, `preview`, `resume`, `run` (`schedules`). With the flag off, `initialize` does not name them and calls are refused: `longrun::methods_of_a_feature_that_is_off_are_not_there`. Events: `checkpoint.created`, `context.compacted`, `skill.loaded`, `subagent.started`, `timer.set`, `timer.fired`. Every test looks after it that a session with the flag off writes none. The rest is not behind a flag today: the user reads artifacts, memory and timers with the feature off too, and checks, setup and language servers that the administrator locked run in any case |
| FLG-9 | Built | `flags::project_may_disable` |
| FLG-10 | Built | All 17 beta flags, on and off. `context.compaction`: `engine::nothing_is_summarized_without_the_feature`, `tools.parallel`: `engine::parallel_safe_calls_run_together`, `mcp.client`: `engine::no_mcp_server_is_used_without_the_feature`, `mcp.shared_instances`: `engine::mcp_sharing_flag_controls_instances`, `mcp.pages`: `cli-mcp-pages::only_pages_of_mcp_apps_are_taken_and_only_while_they_are_on`, `skills`: `ecosystem::skills_respect_trust_imports_and_flags`, `import.cross_harness`: `ecosystem::one_switch_turns_all_imports_off`, `memory`: `longrun::tools_are_there_only_with_their_feature`, `subagents`: `longrun::tools_are_there_only_with_their_feature`, `artifacts`: `longrun::tools_are_there_only_with_their_feature`, `messaging`: `longrun::tools_are_there_only_with_their_feature`, `timers`: `longrun::tools_are_there_only_with_their_feature`, `schedules`: `longrun::schedules_that_are_off_start_nothing`, `checkpoints`: `review::what_cannot_be_shown_is_named`, `lsp`: `lsp::without_a_server_there_is_no_tool`, `checks`: `checks::checks_can_be_turned_off_for_a_session`, `setup`: `setup::only_what_fits_runs`. A beta flag without a test here fails `flags::every_beta_flag_is_tested_in_both_states` |
| FLG-11 | Partial | The version is reported, and the channel is always "nightly". There are no releases |
| FLG-12 | Built | For new sessions: `ecosystem::a_feature_is_turned_off_without_a_restart` |
| FLG-13 | Built | `plugin_programs::a_plugin_has_flags_of_its_own`, `plugin_programs::a_program_hears_the_flags_of_the_user`, `rust-extension::a_program_hears_which_flags_are_on` |

## Verification

What each asks for: [requirements.md](requirements.md#verification-strategy).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| VER-1 | Built | `invariants::deny_always_rejects`, `invariants::plan_mode_is_read_only` |
| VER-2 | Built | `policy-plain::it_does_nothing_but_decide` |
| VER-3 | Built | `invariants::token_binds_to_its_action` |
| VER-4 | Built | `invariants::deny_always_rejects`, `shellparse::never_panics`, `limits::never_panics`, `shell-differential::mangled_commands_list_every_program`, and eight fuzz targets |
| VER-5 | Built | With Kani in CI, for every combination of facts, modes and answers: `proofs::a_deny_rule_rejects_whatever_else_is_said`, `proofs::a_call_runs_only_when_every_step_let_it`, `proofs::a_hook_only_makes_it_stricter`, `proofs::a_subagent_is_never_looser`, `proofs::a_looser_mode_comes_from_the_user`. How the facts are found, such as whether a rule matches, has property tests. That nothing else makes a token is held by the compiler |
| VER-6 | Built | `policy-plain::it_does_nothing_but_decide` |

## Setup and storage (cloud)

What each asks for: [cloud-capabilities.md](cloud-capabilities.md#setup-and-storage).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| CLD-17 | Partial | `container::a session runs, in the sandbox`. A workflow also builds it for amd64 and arm64. It is not published, so the user builds it |
| CLD-1 | Built | `file-store::conforms`, `longrun::state_lives_in_the_configured_store`. Memory stays files on purpose. A server that lost its lock cannot write: `real-storage::an_old_writer_cannot_write_any_more`, `real-storage::a_service_that_lost_its_lock_changes_nothing` |
| CLD-33 | Built | `real-storage::postgres_does_what_every_store_must`, `real-storage::with_object_storage_they_do_too`, `cli-storage::a_session_lives_in_the_database_and_comes_back` |
| CLD-34 | Built | `backup::everything_comes_back_except_secrets_unless_asked`, `container::a backup made while it runs restores into empty volumes` |
| CLD-18 | Built | `eventlog::logs_from_older_builds_still_open`, `longrun::turns_no_client_sent_name_their_cause` |
| CLD-15 | Built | `cli::service_answers_health_checks_and_stops_on_sigterm`, `longrun::a_stopped_service_continues_its_turns` |
| CLD-35 | Built | `container::a session runs, in the sandbox`, `container::Docker's default options are refused, with the reason`. Docker only |

## Always-on agents (cloud)

What each asks for: [cloud-capabilities.md](cloud-capabilities.md#always-on-agents).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| CLD-13 | Built | `longrun::a_paused_agent_keeps_its_messages_and_works_again_when_resumed`. Its job, instructions and credentials can be changed: `credentials::an_agent_gets_and_loses_credentials_of_its_own`, `longrun::an_agent_that_works_is_not_changed`. Its folder is fixed |
| CLD-10 | Built | `longrun::schedule_crud_and_run_now`, `tui::a_schedule_is_managed_and_its_requests_answered_from_the_command_line`, `remote::schedules_and_requests_of_the_other_computer` |
| CLD-11 | Built | `incoming::only_a_right_signature_gets_in_and_the_rest_learn_nothing`, `incoming::what_was_saved_is_worked_on_once_after_a_crash` |
| CLD-9 | Built | `longrun::an_open_approval_survives_a_restart_and_runs_once_answered`, `longrun::a_subagent_that_waits_for_the_user_goes_on_after_a_restart`, `longrun::a_subagent_that_went_on_goes_on_after_a_crash_too`, `longrun::a_lead_hears_of_a_subagent_that_does_not_go_on`, `longrun::one_that_waits_for_those_below_goes_on_after_a_crash`, `longrun::giving_up_leaves_nobody_behind`, `longrun::work_below_an_idle_or_closed_session_goes_on`, `longrun::another_process_lists_and_answers_the_requests_of_the_service`. A request of a script ends with the script, which cannot go on in the middle |
| CLD-12 | Partial | `longrun::a_webhook_says_who_and_what_kind_and_is_tried_again`, `cli::notifications_go_where_the_user_says_and_nowhere_else`. Finished work: `longrun::finished_work_is_told_to_whoever_chose_it_and_once`, `longrun::finished_work_that_is_no_news_makes_no_notification`. Web Push: `web::a_browser_gets_encrypted_notifications_until_it_is_signed_out`, `web::web_push_is_for_signed_in_pages_of_this_app_and_public_addresses`. No real push service or phone was tried, and there are no formats for chat services |
| CLD-14 | Built | Per agent: `longrun::a_daily_budget_covers_subagents_and_restarts`. Per team: `longrun::a_team_shares_one_daily_budget`. Kill switch: `longrun::pausing_everything_stops_running_work_and_outlives_a_restart` |
| CLD-4 | Built | `longrun::a_crashed_turn_is_continued_a_few_times`, `repeat::a_call_cut_short_by_a_crash_is_not_guessed_at` |

## Orchestration (cloud)

What each asks for: [cloud-capabilities.md](cloud-capabilities.md#orchestration).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| CLD-36 | Built | `longrun::an_agent_can_ask_another_and_wait_for_the_answer`, `longrun::two_agents_cannot_wait_for_each_other`, `longrun::an_agent_can_wait_for_one_in_another_process` |
| CLD-37 | Built | `longrun::tasks_are_claimed_finished_and_passed_on`, `longrun::agents_in_two_processes_share_tasks_and_messages` |
| CLD-38 | Built | By an agent: `longrun::team_patterns_split_the_work`; by a program: `longrun::a_team_starts_without_a_model` |
| CLD-39 | Built | `longrun::the_team_view_shows_who_waits_for_whom_from_any_process` |
| CLD-40 | Built | `longrun::artifacts_stay_with_their_owner_and_workspace` |
| CLD-50 | Built | `longrun::a_lead_answers_for_the_user_and_is_named_in_the_log`, `longrun::a_lead_answers_the_questions_of_the_agents_it_leads`, `longrun::publishing_and_destruction_go_past_the_lead_unless_delegated`. For an agent that another process has open, the user decides |

## Safe auto mode (cloud)

What each asks for: [cloud-capabilities.md](cloud-capabilities.md#safe-auto-mode).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| CLD-51 | Built | `engine::auto_mode_reviews_with_the_session_model`, `cli::reviewer_test_fails_when_a_dangerous_command_is_allowed` |
| CLD-52 | Built | `engine::review_all_with_a_chosen_reviewer`, `engine::config_sets_mode_model_and_budgets`, `settings::less_protection_needs_a_yes_to_exactly_what_is_lost`, `engine::the_reviewer_of_one_session_can_be_changed`, `admin::a_locked_reviewer_stays_in_a_session_that_goes_on`. In the web app it is below the modes of a session |
| CLD-53 | Built | `invariants::review_all_leaves_nothing_to_rules`, `engine::review_all_with_a_chosen_reviewer` |
| CLD-54 | Built | `engine::an_unsure_reviewer_tells_the_user_why` |

## Artifacts (cloud)

What each asks for: [cloud-capabilities.md](cloud-capabilities.md#artifacts).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| CLD-41 | Built | `longrun::artifacts_are_shared_by_id_and_published_one_version_at_a_time` |
| CLD-42 | Built | `cli::published_artifacts_are_served_sandboxed_until_taken_offline` |
| CLD-43 | Built | `cli::published_artifacts_are_served_sandboxed_until_taken_offline`, `cli::published_pages_never_share_the_web_apps_address` |

## Access and control (cloud)

What each asks for: [cloud-capabilities.md](cloud-capabilities.md#access-and-control).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| CLD-44 | Partial | The server's side: `web::a_link_signs_one_browser_in_and_the_app_speaks_the_protocol`, `web::a_session_started_in_the_browser_follows_the_users_settings_and_brings_no_programs`. A change is shown before it is allowed: `engine::an_edit_is_shown_as_it_will_be_written`, `masking::a_change_that_is_shown_before_it_is_made_keeps_values_hidden`, `web-code::who is asked sees what the service compared, and answers for that`, `web-code::text of a model becomes text, and what cannot be seen gets a mark`. A limit for one session is set when it starts or later. The other pages were only tried by hand, each of them also 360, 390 and 820 pixels wide |
| CLD-45 | Partial | `remote::a_lost_link_loses_and_repeats_nothing`, `tui::works_on_another_computer_through_a_restart`. No copying of files, plugins or backups |
| CLD-46 | Partial | `cli::a_link_from_the_terminal_signs_a_browser_in_until_it_is_revoked`, `web::revoking_a_device_ends_its_open_connection_and_leaves_the_others`, `web::the_cookie_of_a_browser_is_nothing_without_the_key_of_its_page`. No passkeys |
| CLD-8 | Built | `remote::a_message_whose_answer_was_lost_is_not_run_twice`, `ts-reconnect::a killed service asks again, and the turn goes on to its end`, `py-reconnect::test_a_killed_service_asks_again_and_the_turn_goes_on`, `sdk-link::a_killed_service_asks_again_and_the_turn_goes_on_to_its_end` |
| CLD-19 | Built | `remote::a_restarted_service_goes_on_with_the_turn_and_its_question`, `longrun::late_input_is_answered_once_after_a_restart` |
| CLD-20 | Built | `mcp-sign-in::signs_in_uses_the_token_and_signs_out`, `tui::signs_in_to_an_mcp_server` |
| CLD-7 | Built | `intercept::the_server_gets_the_value_and_the_command_does_not`, `credentials::the_first_use_asks_and_each_use_is_recorded_without_the_value`. A real command in a real sandbox was tried by hand on macOS, never on Linux |

## More reach (cloud, stage 2)

What each asks for: [cloud-capabilities.md](cloud-capabilities.md#stage-2-more-reach).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| CLD-47 | Partial | `desktop-smoke::the app starts the service, and signs in without a link being copied`, `desktop-watch::a_finished_turn_is_told_once_and_not_for_subagents`. Built from source and unsigned. On macOS only the unit tests run in CI; Windows is not tried |
| CLD-48 | Missing |  |
| CLD-28 | Missing |  |
| CLD-6 | Built | `copies::a_project_goes_back_to_a_snapshot`, `copies::a_snapshot_keeps_to_the_rules`, `copies::a_snapshot_leaves_alone_what_it_does_not_know`, `copies::a_snapshot_waits_for_sessions_and_keeps_marks`, `cli::a_folder_goes_back_to_a_snapshot_from_the_command_line`. Not Git's data |
| CLD-23 | Built | gVisor and Kata as the runtime of [a container for each command](sandbox.md): `real-container::a_real_container_confines_commands` in CI, with gVisor. Kata is not tried |
| CLD-16 | Built | `otlp::spans_and_metrics_follow_the_conventions_and_hold_no_content`. The audit log goes as logs: `otlp::the_audit_trail_is_sent_when_asked_for_and_holds_no_content` |
| CLD-24 | Built | `credentials::an_agent_gets_and_loses_credentials_of_its_own`. Description, instructions and credentials; not its model, rules and limits |
| CLD-25 | Partial | `engine::compaction_keeps_what_the_user_said_the_changed_files_and_the_notes`, `longrun::missed_runs_fire_once_after_a_restart`. No session has run that long |
| CLD-26 | Built | In layers, for one agent too, and undone: `longrun::an_agent_remembers_for_itself_and_the_user_can_correct_it`. Earlier sessions: `longrun::earlier_sessions_can_be_searched`. For a time only: `memory::what_is_over_is_gone`. The same is not kept twice: `memory::the_same_is_kept_once`. By meaning: `longrun::memory_is_found_by_what_it_means`, `openai::says_what_texts_mean` |
| CLD-27 | Built | Old sessions: `longrun::old_sessions_are_deleted_only_when_the_configuration_says_so`. Each encrypted session has a key that goes with it: `longrun::an_encrypted_session_goes_on_and_is_gone_for_good`, `sealed::nothing_can_be_read_without_the_key`. Not scratchpads, memory and artifacts |
| CLD-49 | Partial | Others can call Stewpot: `a2a::updates_are_pushed_in_order_and_until_the_task_ends`. It cannot call them |

## Suggested later (cloud)

What each asks for: [cloud-capabilities.md](cloud-capabilities.md#suggested-by-a-second-reviewer).

| ID | State | Evidence, and what is missing |
| --- | --- | --- |
| CLD-55 | Built | `copies::work_in_a_copy_comes_back_on_purpose` `cli::own_copies_from_the_command_line` `web::work_in_a_copy_is_looked_at_brought_back_and_discarded_from_the_browser` `attempts::attempts_are_seen_side_by_side` `cli::attempts_are_made_compared_kept_and_thrown_away`. The comparison is not in the terminal interface |
| CLD-56 | Built | `cli-eval::a_session_can_be_replayed_and_made_a_task`, `cli-eval::nobody_answers_for_a_person`, `evaluation::a_client_measures_and_sees_the_results`, `evaluation::a_session_becomes_a_task_with_checks_from_its_commands`. Models, instructions and modes are compared; the web app and the desktop app compare models. Single rules only in a replay (`deny`). Suggested checks are commands that worked at the end and look like a test, a build or a linter |
| CLD-57 | Built | `cli-wasm::a_plugin_brings_a_tool_and_a_hook_that_are_webassembly`, `cli-wasm::a_hook_of_the_users_can_be_webassembly`, `confine::webassembly_gets_folders_by_name_and_never_the_network`, `wasm-run::a_program_has_the_folders_it_was_given_and_no_more` |
| CLD-58 | Built | `longrun::a_context_is_shown_by_size_and_not_by_content`, `engine::parts_of_a_context_are_read_and_left_out`, `engine::an_answer_that_is_left_out_keeps_its_calls`, `engine::what_is_pinned_outlives_every_summary`, `cli::the_parts_of_a_context_are_chosen_in_the_terminal` |
| CLD-59 | Built | `engine::other_rules_are_tried_on_calls_that_were_made`, `cli::a_rule_is_tried_on_earlier_calls_in_the_terminal`. Hooks, guardrails, the reviewer and the care after untrusted content are not simulated |
| CLD-60 | Built | `cli::hooks_of_a_project_are_approved_by_hand`, `ecosystem::an_agent_plugin_works_and_gets_what_the_schema_says` |

## Test files

| Name | File |
| --- | --- |
| openai-provider | [crates/stewpot-providers/src/openai.rs](../crates/stewpot-providers/src/openai.rs) |
| cli-usage | [crates/stewpot-cli/src/usage.rs](../crates/stewpot-cli/src/usage.rs) |
| checks | [crates/stewpot-core/tests/checks.rs](../crates/stewpot-core/tests/checks.rs) |
| checks-words | [crates/stewpot-core/src/checks.rs](../crates/stewpot-core/src/checks.rs) |
| setup | [crates/stewpot-core/tests/setup.rs](../crates/stewpot-core/tests/setup.rs) |
| setup-words | [crates/stewpot-core/src/setup.rs](../crates/stewpot-core/src/setup.rs) |
| lsp | [crates/stewpot-core/tests/lsp.rs](../crates/stewpot-core/tests/lsp.rs) |
| lsp-words | [crates/stewpot-core/src/lsp.rs](../crates/stewpot-core/src/lsp.rs) |
| lsp-command | [crates/stewpot-cli/src/lsp.rs](../crates/stewpot-cli/src/lsp.rs) |
| lsp-text | [crates/stewpot-core/src/lsp/text.rs](../crates/stewpot-core/src/lsp/text.rs) |
| lsp-client | [crates/stewpot-core/src/lsp/client.rs](../crates/stewpot-core/src/lsp/client.rs) |
| lsp-folders | [crates/stewpot-core/src/lsp/folders.rs](../crates/stewpot-core/src/lsp/folders.rs) |
| lsp-line | [crates/stewpot-protocol/src/lsp.rs](../crates/stewpot-protocol/src/lsp.rs) |
| folders | [crates/stewpot-protocol/src/folders.rs](../crates/stewpot-protocol/src/folders.rs) |
| settings | [crates/stewpot-server/tests/settings.rs](../crates/stewpot-server/tests/settings.rs) |
| settings-file | [crates/stewpot-core/src/settings/tests.rs](../crates/stewpot-core/src/settings/tests.rs) |
| web-sign-in | [crates/stewpot-auth/src/web.rs](../crates/stewpot-auth/src/web.rs) |
| board | [crates/stewpot-core/tests/board.rs](../crates/stewpot-core/tests/board.rs) |
| cli-board | [crates/stewpot-cli/tests/board.rs](../crates/stewpot-cli/tests/board.rs) |
| evaluation | [crates/stewpot-core/tests/evaluation.rs](../crates/stewpot-core/tests/evaluation.rs) |
| replay | [crates/stewpot-core/tests/replay.rs](../crates/stewpot-core/tests/replay.rs) |
| dictation | [crates/stewpot-core/tests/dictation.rs](../crates/stewpot-core/tests/dictation.rs) |
| dictation-words | [crates/stewpot-core/src/dictation.rs](../crates/stewpot-core/src/dictation.rs) |
| sound | [crates/stewpot-core/src/dictation/sound.rs](../crates/stewpot-core/src/dictation/sound.rs) |
| speech | [crates/stewpot-providers/tests/speech.rs](../crates/stewpot-providers/tests/speech.rs) |
| recorder | [crates/stewpot-cli/src/dictation.rs](../crates/stewpot-cli/src/dictation.rs) |
| cli-dictation | [crates/stewpot-cli/tests/dictation.rs](../crates/stewpot-cli/tests/dictation.rs) |
| attachments | [crates/stewpot-core/tests/attachments.rs](../crates/stewpot-core/tests/attachments.rs) |
| picture | [crates/stewpot-media/src/picture.rs](../crates/stewpot-media/src/picture.rs) |
| pdf | [crates/stewpot-media/src/pdf/tests.rs](../crates/stewpot-media/src/pdf/tests.rs) |
| client-files | [crates/stewpot-cli/src/attach.rs](../crates/stewpot-cli/src/attach.rs) |
| client-parts | [crates/stewpot-core/tests/client_parts.rs](../crates/stewpot-core/tests/client_parts.rs) |
| guardrails | [crates/stewpot-core/tests/guardrails.rs](../crates/stewpot-core/tests/guardrails.rs) |
| masking | [crates/stewpot-core/tests/masking.rs](../crates/stewpot-core/tests/masking.rs) |
| masking-rules | [crates/stewpot-core/src/masking.rs](../crates/stewpot-core/src/masking.rs) |
| detect | [crates/stewpot-core/src/detect.rs](../crates/stewpot-core/src/detect.rs) |
| external-config | [crates/stewpot-core/src/external_agents.rs](../crates/stewpot-core/src/external_agents.rs) |
| engine | [crates/stewpot-core/tests/engine.rs](../crates/stewpot-core/tests/engine.rs) |
| longrun | [crates/stewpot-core/tests/longrun.rs](../crates/stewpot-core/tests/longrun.rs) |
| subagents | [crates/stewpot-core/tests/subagents.rs](../crates/stewpot-core/tests/subagents.rs) |
| panels | [crates/stewpot-core/src/panels.rs](../crates/stewpot-core/src/panels.rs) |
| places | [crates/stewpot-core/src/places.rs](../crates/stewpot-core/src/places.rs) |
| ecosystem | [crates/stewpot-core/tests/ecosystem.rs](../crates/stewpot-core/tests/ecosystem.rs) |
| credentials | [crates/stewpot-core/tests/credentials.rs](../crates/stewpot-core/tests/credentials.rs) |
| live-output | [crates/stewpot-core/tests/live_output.rs](../crates/stewpot-core/tests/live_output.rs) |
| repeat | [crates/stewpot-core/tests/repeat.rs](../crates/stewpot-core/tests/repeat.rs) |
| copies | [crates/stewpot-core/tests/copies.rs](../crates/stewpot-core/tests/copies.rs) |
| files | [crates/stewpot-core/tests/files.rs](../crates/stewpot-core/tests/files.rs) |
| review | [crates/stewpot-core/tests/review.rs](../crates/stewpot-core/tests/review.rs) |
| commit | [crates/stewpot-core/tests/commit.rs](../crates/stewpot-core/tests/commit.rs) |
| commit-repo | [crates/stewpot-core/src/review/commit/repo.rs](../crates/stewpot-core/src/review/commit/repo.rs) |
| commit-objects | [crates/stewpot-core/src/review/commit/objects.rs](../crates/stewpot-core/src/review/commit/objects.rs) |
| push | [crates/stewpot-core/tests/push.rs](../crates/stewpot-core/tests/push.rs) |
| push-lists | [crates/stewpot-core/tests/push_lists.rs](../crates/stewpot-core/tests/push_lists.rs) |
| push-words | [crates/stewpot-core/src/review/share.rs](../crates/stewpot-core/src/review/share.rs) |
| push-commits | [crates/stewpot-core/src/review/share/commits.rs](../crates/stewpot-core/src/review/share/commits.rs) |
| push-theirs | [crates/stewpot-core/src/review/theirs.rs](../crates/stewpot-core/src/review/theirs.rs) |
| push-address | [crates/stewpot-core/src/review/share/address.rs](../crates/stewpot-core/src/review/share/address.rs) |
| push-programs | [crates/stewpot-core/src/review/share/outside.rs](../crates/stewpot-core/src/review/share/outside.rs) |
| push-hub | [crates/stewpot-core/src/review/share/hub.rs](../crates/stewpot-core/src/review/share/hub.rs) |
| review-words | [crates/stewpot-core/src/review.rs](../crates/stewpot-core/src/review.rs) |
| untrusted | [crates/stewpot-core/tests/untrusted.rs](../crates/stewpot-core/tests/untrusted.rs) |
| rewind | [crates/stewpot-core/tests/rewind.rs](../crates/stewpot-core/tests/rewind.rs) |
| aside | [crates/stewpot-core/tests/aside.rs](../crates/stewpot-core/tests/aside.rs) |
| shell-differential | [crates/stewpot-core/tests/shell_differential.rs](../crates/stewpot-core/tests/shell_differential.rs) |
| backup | [crates/stewpot-core/src/backup.rs](../crates/stewpot-core/src/backup.rs) |
| code | [crates/stewpot-core/src/code.rs](../crates/stewpot-core/src/code.rs) |
| config | [crates/stewpot-core/src/config.rs](../crates/stewpot-core/src/config.rs) |
| renamed | [crates/stewpot-core/src/renamed.rs](../crates/stewpot-core/src/renamed.rs) |
| store | [crates/stewpot-core/src/store/mod.rs](../crates/stewpot-core/src/store/mod.rs) |
| context | [crates/stewpot-core/src/context.rs](../crates/stewpot-core/src/context.rs) |
| declarative | [crates/stewpot-core/src/declarative.rs](../crates/stewpot-core/src/declarative.rs) |
| door | [crates/stewpot-core/src/door.rs](../crates/stewpot-core/src/door.rs) |
| eventlog | [crates/stewpot-core/src/eventlog.rs](../crates/stewpot-core/src/eventlog.rs) |
| file-store | [crates/stewpot-core/src/store/file.rs](../crates/stewpot-core/src/store/file.rs) |
| import | [crates/stewpot-core/src/import.rs](../crates/stewpot-core/src/import.rs) |
| admin-file | [crates/stewpot-core/src/admin.rs](../crates/stewpot-core/src/admin.rs) |
| memory | [crates/stewpot-core/src/memory.rs](../crates/stewpot-core/src/memory.rs) |
| hooks | [crates/stewpot-core/src/hooks.rs](../crates/stewpot-core/src/hooks.rs) |
| plugins | [crates/stewpot-core/src/plugins.rs](../crates/stewpot-core/src/plugins.rs) |
| provider | [crates/stewpot-core/src/provider.rs](../crates/stewpot-core/src/provider.rs) |
| reach | [crates/stewpot-core/src/reach.rs](../crates/stewpot-core/src/reach.rs) |
| net-reach | [crates/stewpot-net/tests/reach.rs](../crates/stewpot-net/tests/reach.rs) |
| network | [crates/stewpot-policy/src/network.rs](../crates/stewpot-policy/src/network.rs) |
| reviewer | [crates/stewpot-core/src/reviewer.rs](../crates/stewpot-core/src/reviewer.rs) |
| sandbox | [crates/stewpot-core/src/sandbox.rs](../crates/stewpot-core/src/sandbox.rs) |
| command-limits | [crates/stewpot-core/src/limits.rs](../crates/stewpot-core/src/limits.rs) |
| left-over | [crates/stewpot-core/src/left_over.rs](../crates/stewpot-core/src/left_over.rs) |
| agent | [crates/stewpot-core/src/agent.rs](../crates/stewpot-core/src/agent.rs) |
| schedule | [crates/stewpot-core/src/schedule.rs](../crates/stewpot-core/src/schedule.rs) |
| loops | [crates/stewpot-core/src/loops.rs](../crates/stewpot-core/src/loops.rs) |
| schedule | [crates/stewpot-core/src/schedule.rs](../crates/stewpot-core/src/schedule.rs) |
| secrets | [crates/stewpot-core/src/secrets.rs](../crates/stewpot-core/src/secrets.rs) |
| shared | [crates/stewpot-core/src/shared.rs](../crates/stewpot-core/src/shared.rs) |
| shellparse | [crates/stewpot-core/src/shellparse.rs](../crates/stewpot-core/src/shellparse.rs) |
| skills | [crates/stewpot-core/src/skills.rs](../crates/stewpot-core/src/skills.rs) |
| server-skills | [crates/stewpot-core/src/server_skills.rs](../crates/stewpot-core/src/server_skills.rs) |
| allow-covers | [crates/stewpot-policy/tests/allow_covers.rs](../crates/stewpot-policy/tests/allow_covers.rs) |
| difference | [crates/stewpot-core/src/difference.rs](../crates/stewpot-core/src/difference.rs) |
| danger | [crates/stewpot-policy/src/danger.rs](../crates/stewpot-policy/src/danger.rs) |
| proofs | [crates/stewpot-policy/src/proofs.rs](../crates/stewpot-policy/src/proofs.rs) |
| invariants | [crates/stewpot-policy/tests/invariants.rs](../crates/stewpot-policy/tests/invariants.rs) |
| pattern | [crates/stewpot-policy/src/pattern.rs](../crates/stewpot-policy/src/pattern.rs) |
| events | [crates/stewpot-protocol/src/events.rs](../crates/stewpot-protocol/src/events.rs) |
| flags | [crates/stewpot-protocol/src/flags.rs](../crates/stewpot-protocol/src/flags.rs) |
| limits | [crates/stewpot-protocol/src/limits.rs](../crates/stewpot-protocol/src/limits.rs) |
| methods | [crates/stewpot-protocol/src/methods.rs](../crates/stewpot-protocol/src/methods.rs) |
| schema | [crates/stewpot-protocol/src/schema.rs](../crates/stewpot-protocol/src/schema.rs) |
| types | [crates/stewpot-protocol/src/types.rs](../crates/stewpot-protocol/src/types.rs) |
| versions | [crates/stewpot-protocol/src/lib.rs](../crates/stewpot-protocol/src/lib.rs) |
| anthropic | [crates/stewpot-providers/tests/anthropic.rs](../crates/stewpot-providers/tests/anthropic.rs) |
| anthropic-body | [crates/stewpot-providers/src/anthropic.rs](../crates/stewpot-providers/src/anthropic.rs) |
| openai | [crates/stewpot-providers/tests/openai.rs](../crates/stewpot-providers/tests/openai.rs) |
| openai-body | [crates/stewpot-providers/src/openai.rs](../crates/stewpot-providers/src/openai.rs) |
| broker | [crates/stewpot-mcp/tests/broker.rs](../crates/stewpot-mcp/tests/broker.rs) |
| confined | [crates/stewpot-mcp/tests/confined.rs](../crates/stewpot-mcp/tests/confined.rs) |
| broker-keys | [crates/stewpot-mcp/src/broker.rs](../crates/stewpot-mcp/src/broker.rs) |
| mcp-client | [crates/stewpot-mcp/tests/client.rs](../crates/stewpot-mcp/tests/client.rs) |
| mcp-sign-in | [crates/stewpot-mcp/tests/sign_in.rs](../crates/stewpot-mcp/tests/sign_in.rs) |
| mcp-questions | [crates/stewpot-mcp/src/questions.rs](../crates/stewpot-mcp/src/questions.rs) |
| mcp-fair | [crates/stewpot-mcp/src/fair.rs](../crates/stewpot-mcp/src/fair.rs) |
| mcp-tools | [crates/stewpot-mcp/src/tools.rs](../crates/stewpot-mcp/src/tools.rs) |
| sandbox-container | [crates/stewpot-sandbox/src/container.rs](../crates/stewpot-sandbox/src/container.rs) |
| real-container | [crates/stewpot-sandbox/tests/container.rs](../crates/stewpot-sandbox/tests/container.rs) |
| sandbox-program | [crates/stewpot-sandbox/tests/program.rs](../crates/stewpot-sandbox/tests/program.rs) |
| bubblewrap | [crates/stewpot-sandbox/tests/bubblewrap_linux.rs](../crates/stewpot-sandbox/tests/bubblewrap_linux.rs) |
| denied | [crates/stewpot-sandbox/tests/denied.rs](../crates/stewpot-sandbox/tests/denied.rs) |
| proxy | [crates/stewpot-sandbox/src/proxy.rs](../crates/stewpot-sandbox/src/proxy.rs) |
| scratch | [crates/stewpot-core/tests/scratch.rs](../crates/stewpot-core/tests/scratch.rs) |
| seatbelt | [crates/stewpot-sandbox/tests/seatbelt_macos.rs](../crates/stewpot-sandbox/tests/seatbelt_macos.rs) |
| intercept | [crates/stewpot-sandbox/src/intercept_attacks.rs](../crates/stewpot-sandbox/src/intercept_attacks.rs) |
| presets | [crates/stewpot-auth/src/presets.rs](../crates/stewpot-auth/src/presets.rs) |
| token | [crates/stewpot-auth/src/token.rs](../crates/stewpot-auth/src/token.rs) |
| authz | [crates/stewpot-server/tests/authz_matrix.rs](../crates/stewpot-server/tests/authz_matrix.rs) |
| connection | [crates/stewpot-server/tests/connection.rs](../crates/stewpot-server/tests/connection.rs) |
| incoming | [crates/stewpot-server/tests/incoming.rs](../crates/stewpot-server/tests/incoming.rs) |
| web | [crates/stewpot-server/tests/web.rs](../crates/stewpot-server/tests/web.rs) |
| web-code | [crates/stewpot-server/tests/code.test.mjs](../crates/stewpot-server/tests/code.test.mjs) |
| web-files | [crates/stewpot-server/tests/attach.test.mjs](../crates/stewpot-server/tests/attach.test.mjs) |
| attempts | [crates/stewpot-core/tests/attempts.rs](../crates/stewpot-core/tests/attempts.rs) |
| attempts-list | [crates/stewpot-core/src/attempts.rs](../crates/stewpot-core/src/attempts.rs) |
| sealed | [crates/stewpot-core/src/store/sealed.rs](../crates/stewpot-core/src/store/sealed.rs) |
| attempts-start | [crates/stewpot-core/src/copies/start.rs](../crates/stewpot-core/src/copies/start.rs) |
| cli-attempts | [crates/stewpot-cli/src/attempts.rs](../crates/stewpot-cli/src/attempts.rs) |
| web-logic | [crates/stewpot-server/tests/logic.test.mjs](../crates/stewpot-server/tests/logic.test.mjs) |
| web-theme | [crates/stewpot-server/tests/theme.test.mjs](../crates/stewpot-server/tests/theme.test.mjs) |
| websocket | [crates/stewpot-server/tests/websocket.rs](../crates/stewpot-server/tests/websocket.rs) |
| otlp | [crates/stewpot-server/src/otlp.rs](../crates/stewpot-server/src/otlp.rs) |
| protobuf | [crates/stewpot-server/src/protobuf.rs](../crates/stewpot-server/src/protobuf.rs) |
| a2a | [crates/stewpot-adapters/tests/a2a.rs](../crates/stewpot-adapters/tests/a2a.rs) |
| a2a-client | [crates/stewpot-adapters/tests/a2a_client.rs](../crates/stewpot-adapters/tests/a2a_client.rs) |
| acp-words | [crates/stewpot-adapters/src/acp.rs](../crates/stewpot-adapters/src/acp.rs) |
| acp | [crates/stewpot-adapters/tests/acp.rs](../crates/stewpot-adapters/tests/acp.rs) |
| external-agents | [crates/stewpot-adapters/tests/external_agents.rs](../crates/stewpot-adapters/tests/external_agents.rs) |
| external-limits | [crates/stewpot-adapters/tests/external_limits.rs](../crates/stewpot-adapters/tests/external_limits.rs) |
| mcp-server | [crates/stewpot-adapters/tests/mcp_server.rs](../crates/stewpot-adapters/tests/mcp_server.rs) |
| ag-ui-words | [crates/stewpot-adapters/src/ag_ui.rs](../crates/stewpot-adapters/src/ag_ui.rs) |
| ag-ui | [crates/stewpot-adapters/tests/ag_ui.rs](../crates/stewpot-adapters/tests/ag_ui.rs) |
| cli | [crates/stewpot-cli/tests/cli.rs](../crates/stewpot-cli/tests/cli.rs) |
| admin | [crates/stewpot-cli/tests/admin.rs](../crates/stewpot-cli/tests/admin.rs) |
| unconfined | [crates/stewpot-cli/tests/unconfined.rs](../crates/stewpot-cli/tests/unconfined.rs) |
| cli-eval | [crates/stewpot-cli/tests/eval.rs](../crates/stewpot-cli/tests/eval.rs) |
| cli-storage | [crates/stewpot-cli/tests/storage.rs](../crates/stewpot-cli/tests/storage.rs) |
| service | [crates/stewpot-cli/tests/service.rs](../crates/stewpot-cli/tests/service.rs) |
| real-service | [scripts/service-test.sh](../scripts/service-test.sh) |
| remote | [crates/stewpot-cli/tests/remote.rs](../crates/stewpot-cli/tests/remote.rs) |
| cli-sessions | [crates/stewpot-cli/src/sessions.rs](../crates/stewpot-cli/src/sessions.rs) |
| tui-words | [crates/stewpot-cli/src/tui/tests.rs](../crates/stewpot-cli/src/tui/tests.rs) |
| tui-input | [crates/stewpot-cli/src/tui/input.rs](../crates/stewpot-cli/src/tui/input.rs) |
| tui | [crates/stewpot-cli/tests/tui.rs](../crates/stewpot-cli/tests/tui.rs) |
| real-storage | [crates/stewpot-storage/tests/real.rs](../crates/stewpot-storage/tests/real.rs) |
| rs-testing | [crates/stewpot/tests/testing.rs](../crates/stewpot/tests/testing.rs) |
| rust-framing | [crates/stewpot/tests/framing.rs](../crates/stewpot/tests/framing.rs) |
| rust-in-process | [crates/stewpot/tests/in_process.rs](../crates/stewpot/tests/in_process.rs) |
| rust-transports | [crates/stewpot/tests/transports.rs](../crates/stewpot/tests/transports.rs) |
| sdk-conformance | [crates/stewpot-cli/tests/sdk_conformance.rs](../crates/stewpot-cli/tests/sdk_conformance.rs) |
| sdk-hooks | [crates/stewpot-cli/tests/sdk_hooks.rs](../crates/stewpot-cli/tests/sdk_hooks.rs) |
| sdk-parts | [crates/stewpot-cli/tests/sdk_parts.rs](../crates/stewpot-cli/tests/sdk_parts.rs) |
| sdk-link | [crates/stewpot-cli/tests/sdk_link.rs](../crates/stewpot-cli/tests/sdk_link.rs) |
| sdk-reference | [xtask/src/sdk/reference.rs](../xtask/src/sdk/reference.rs) |
| rust-extension | [crates/stewpot/src/extension.rs](../crates/stewpot/src/extension.rs) |
| rust-activity | [crates/stewpot/src/activity.rs](../crates/stewpot/src/activity.rs) |
| conformance | [scripts/conformance.py](../scripts/conformance.py) |
| ts-conformance | [sdk/typescript/test/conformance.test.mjs](../sdk/typescript/test/conformance.test.mjs) |
| ts-hooks | [sdk/typescript/test/hooks.test.mjs](../sdk/typescript/test/hooks.test.mjs) |
| ts-parts | [sdk/typescript/test/parts.test.mjs](../sdk/typescript/test/parts.test.mjs) |
| ts-activity | [sdk/typescript/test/activity.test.mjs](../sdk/typescript/test/activity.test.mjs) |
| py-conformance | [sdk/python/tests/test_conformance.py](../sdk/python/tests/test_conformance.py) |
| py-hooks | [sdk/python/tests/test_hooks.py](../sdk/python/tests/test_hooks.py) |
| py-parts | [sdk/python/tests/test_parts.py](../sdk/python/tests/test_parts.py) |
| py-activity | [sdk/python/tests/test_activity.py](../sdk/python/tests/test_activity.py) |
| ts-fold | [sdk/typescript/test/fold.test.mjs](../sdk/typescript/test/fold.test.mjs) |
| ts-integration | [sdk/typescript/test/integration.test.mjs](../sdk/typescript/test/integration.test.mjs) |
| ts-reconnect | [sdk/typescript/test/reconnect.test.mjs](../sdk/typescript/test/reconnect.test.mjs) |
| ts-session | [sdk/typescript/test/session.test.mjs](../sdk/typescript/test/session.test.mjs) |
| ts-spawn | [sdk/typescript/test/spawn.test.mjs](../sdk/typescript/test/spawn.test.mjs) |
| py-fold | [sdk/python/tests/test_fold.py](../sdk/python/tests/test_fold.py) |
| py-generated | [sdk/python/tests/test_generated.py](../sdk/python/tests/test_generated.py) |
| py-integration | [sdk/python/tests/test_integration.py](../sdk/python/tests/test_integration.py) |
| py-reconnect | [sdk/python/tests/test_reconnect.py](../sdk/python/tests/test_reconnect.py) |
| py-session | [sdk/python/tests/test_session.py](../sdk/python/tests/test_session.py) |
| py-spawn | [sdk/python/tests/test_spawn.py](../sdk/python/tests/test_spawn.py) |
| themes | [crates/stewpot-core/src/themes/tests.rs](../crates/stewpot-core/src/themes/tests.rs) |
| theme-methods | [crates/stewpot-core/tests/themes.rs](../crates/stewpot-core/tests/themes.rs) |
| cli-plugin-models | [crates/stewpot-cli/tests/plugin_models.rs](../crates/stewpot-cli/tests/plugin_models.rs) |
| cli-mcp-pages | [crates/stewpot-cli/tests/mcp_pages.rs](../crates/stewpot-cli/tests/mcp_pages.rs) |
| confine | [crates/stewpot-core/src/confine.rs](../crates/stewpot-core/src/confine.rs) |
| cli-wasm | [crates/stewpot-cli/tests/wasm.rs](../crates/stewpot-cli/tests/wasm.rs) |
| wasm-run | [crates/stewpot-wasm/tests/run.rs](../crates/stewpot-wasm/tests/run.rs) |
| cli-plugin-programs | [crates/stewpot-cli/tests/plugin_programs.rs](../crates/stewpot-cli/tests/plugin_programs.rs) |
| cli-plugin-sources | [crates/stewpot-cli/tests/plugin_sources.rs](../crates/stewpot-cli/tests/plugin_sources.rs) |
| cli-plugin-write | [crates/stewpot-cli/tests/plugin_write.rs](../crates/stewpot-cli/tests/plugin_write.rs) |
| cli-plugins | [crates/stewpot-cli/tests/plugins.rs](../crates/stewpot-cli/tests/plugins.rs) |
| cli-commands | [crates/stewpot-cli/tests/commands.rs](../crates/stewpot-cli/tests/commands.rs) |
| cli-themes | [crates/stewpot-cli/tests/themes.rs](../crates/stewpot-cli/tests/themes.rs) |
| unconfined-plugin | [crates/stewpot-cli/tests/unconfined_plugin.rs](../crates/stewpot-cli/tests/unconfined_plugin.rs) |
| look | [crates/stewpot-cli/src/look.rs](../crates/stewpot-cli/src/look.rs) |
| desktop-app | [desktop/src/app.rs](../desktop/src/app.rs) |
| desktop-watch | [desktop/src/watch.rs](../desktop/src/watch.rs) |
| desktop-smoke | [desktop/smoke.py](../desktop/smoke.py) |
| container | [scripts/container-test.sh](../scripts/container-test.sh) |
| policy-plain | [crates/stewpot-policy/tests/plain.rs](../crates/stewpot-policy/tests/plain.rs) |
| session-profile | [crates/stewpot-core/src/session.rs](../crates/stewpot-core/src/session.rs) |
| timers | [crates/stewpot-core/src/timers.rs](../crates/stewpot-core/src/timers.rs) |
