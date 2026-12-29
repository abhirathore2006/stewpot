# How the pages were checked

This record says, for each page of the site, which statements were checked against the program and how. It is for people who change the docs. It is not on the site.

**Program:** built from commit 925f5ae; its command line is the same as at a32c609, which is the source that was read. Where a run and the source differ, the source counts.
**Runs:** macOS on Apple silicon, 2026-12-30, with an empty home folder of their own, the sandbox on, and the scripted model of the tests (`--fake-model`). No real key and no real model.
**All rows** have this date and commit unless they say otherwise. "Read" means that the named source was read, and not that it ran.

## Checked by every `python3 site/build.py --check`

| What | Taken from |
| --- | --- |
| Commands, subcommands and options that a page names | The definitions in `crates/stewpot-cli/src` |
| Settings, in blocks of TOML and in the text | The types that read `config.toml`, `task.toml`, themes and plugin manifests |
| Numbers in tables with a column of defaults, for 24 settings | The constants and `unwrap_or` in the source, named in `WHERE` in `site/names.py` |
| The title of a page begins with its name in the sidebar, and its first sentence is short and whole | The pages |
| Features, protocol methods, `STEWPOT_` variables | `schema/stewpot.schema.json` and the source |
| Links and headings, no requirement ids or test names on the site | The pages |

Proof that it notices a change, each time with one name changed in the source and then put back:

| Changed | What the check said |
| --- | --- |
| Command `Rewind` in `main.rs` | ``rewind.md: … there is no command rewind`` |
| Setting `after_untrusted` in `config.rs` | `untrusted-content.md: there is no setting after_untrusted` |
| Feature `tools.code_mode` in the schema | `settings.md: there is no feature tools.code_mode`. The first try did not notice it, and the check was extended |
| Method `session/fork` in the schema | `copies.md: there is no method session/fork` |
| `DEFAULT_MAX_STEPS` in `agent.rs` to 201 | `limits.md: the default of budgets.max_steps_per_turn is 201, not 200`. The first version of the check let this through, and was corrected |
| The name of `COMPACT_AT` in `agent.rs` | `the default of compact_at is no longer where WHERE says` |
| In `sessions.md`, 100000 for `scratch_max_files` | `the default of storage.scratch_max_files is 200000, not 100000` |

The parser for commands was compared with the program: 210 commands, their options against `--help`, no difference. The check does not know messages or what a command does. Those are below.

## Made from the source

`command-reference` and `settings-reference` are made at each build. 24 defaults in `settings-reference` are read from the source at each build. The 16 in
`DEFAULTS` in `site/build.py` are written by hand, because the source has no single value for them.

## Search

The built site was served on this computer and searched in headless Chrome by pressing keys, 2026-12-30. For `credential`, `rewind`, `postgres`, `max_steps_per_turn`, `after_untrusted`
and `docker`, the page about it was among the first four results. The lists of headings beside the pages were results too, and are now added after the index is made.

## install.md

| Statement | How | Result |
| --- | --- | --- |
| The install script installs, refuses a damaged archive and an address without TLS, and says so when nothing is released | Ran `install.sh` with an archive made here | As written |
| `stewpot --version`, `stewpot doctor` | Ran | As written |
| What `service install` writes, limits for restarts and logs, messages | Ran with `--dry-run`; read `install.rs` | As written |
| Rust versions | Read `Cargo.toml`, `desktop/Cargo.toml`, the CI job `msrv` | As written |
| `cargo install`, Linux, Windows, the real service, a download from a release | **Not tried.** There is no release, and the service of this computer was not touched | |

## models.md

| Statement | How | Result |
| --- | --- | --- |
| Storing and removing a key, messages, mode 0600, that a key is not tried out | Ran `login` and `logout` with made-up keys | As written |
| Which model counts: option, `config.toml`, variable, default | Ran with a server address where nothing listens | As written |
| Default models | Read `providers` in `setup.rs` | As written |
| Error without a model | Ran `run` | As written |
| Signing in with a plan, real answers of any provider | **Not tried**, needs accounts | |

## quick-start.md, index.md and README.md

| Statement | How | Result |
| --- | --- | --- |
| Start screen, asking before a change, `y`, the summary line, `/quit` | By hand in a terminal | As written |
| `review`, `rewind` with preview, `resume last "…"` | Ran | As written |
| `trust`, `--list`, `--remove` | Ran | As written |
| `trust` with a relative path | Ran: `sub` and `./sub` are right, and `.` trusted every folder in the program that was run. For the repair, read `cli::trust_is_given_to_the_folder_that_is_meant` of 5d57f74, **not run** | As written, with the repair |
| Exit codes and behaviour without a terminal | Ran; read `exit_for` in `run.rs` | As written |

## permissions.md and auto-mode.md

| Statement | How | Result |
| --- | --- | --- |
| Modes: manual asks for reading too, plan refuses changes | Ran each; read `in_mode` in `settle.rs` | As written |
| `explain`, `simulate` | Ran | Output as shown |
| A deny rule for `.env` holds for the file tool, `cat .e*` and `cat $(echo .env)` | Ran the three calls | All refused |
| Writing outside the project is refused | Ran | `write outside declared scope` |
| `[sandbox] write` | Read `Session::capabilities` in `session.rs` and `cli::a_command_writes_where_the_user_opened_a_folder`, which are newer than the program that was run. That one refused a write that the command line shows | As written. **Not run** with the new program |
| `[sandbox] write` takes folders only, counts for checks, and not for `[tools.NAME]` | Read `cli::what_the_user_opened_is_for_commands_and_checks` and the code of that change, 5d57f74. **Not run**: it is newer than the program that was run | As written |
| 44 cases of `reviewer-test`, when it fails; pause after three refusals | Read `reviewer.rs`, `agent.rs` | As written |
| How well a real model reviews | **Not tried**, needs a paid model | |

## limits.md

| Statement | How | Result |
| --- | --- | --- |
| Memory limit ends the command | Ran with a limit of 200 MB | Message as shown |
| `time = "off"` is an error | Ran `config check` | As written |
| Token limit ends the turn, exit code 2 | Ran with `--max-tokens 100` | As written |
| Defaults: 10 and 2 minutes, 4 hours in the background, 200 steps, 16 subagents, depth 3 | Read `limits.rs`, `tasks.rs` (`BACKGROUND_MAX`), `agent.rs` | As written |
| Limits for processor time and processes; Linux and Windows | **Not tried**; read only | |

## sessions.md

| Statement | How | Result |
| --- | --- | --- |
| `resume` with ID, name, `last`, and that a lone prompt fails | Ran | As written |
| `sessions delete` needs `--yes` without a terminal | Ran | `deleted 1 of 1` |
| `export`, `--json`, `storage show` | Ran | As written |
| Limits and days for scratchpads | Read `limits.rs` and `config.rs` of `stewpot-core` | As written |
| After a crash: `Outcome unknown`, three stops, `--salvage` | **Read only**; there are tests in `crates/stewpot-core/tests` | |

## terminal.md

| Statement | How | Result |
| --- | --- | --- |
| `/limits`, `/rules`, `/usage`, `/team`, `/board`, `/tasks`, `/status`, `/mode`, `/help`, `/quit`, unknown command and theme | Typed each one | As written |
| Keys `y`, shift+tab, wait of 0.6 seconds | By hand, and `GUARD` in the source | As written |
| Other keys and commands | Read `COMMANDS` in `view.rs` and the key handling | |
| ctrl+v, ctrl+t, dropped files | **Read only**, need a clipboard and a microphone | |

## settings.md

| Statement | How | Result |
| --- | --- | --- |
| Features by variable, a wrong name | Ran `config show` with `STEWPOT_FLAGS` | As written |
| What a trusted project can and cannot do: model, mode, sandbox, budgets, allow rules | Ran `config show` with such a file | Three left out with the reason, two counted |
| Project cannot turn features on | Ran, and read `resolve_in` in `flags.rs` | As written |
| Order of folders, the steps to move them | Ran `doctor` for four cases, and the steps | As written |
| Each message of the table | Caused each mistake | As written |
| What the web app may change, 10 and 15 minutes | Read `Setting::parse` in `settings.rs`, and `web.rs` of `stewpot-auth` | `compact_at` and `compaction_model` were listed before; they cannot be changed there |

## web.md

| Statement | How | Result |
| --- | --- | --- |
| Start, sign-in link, `web devices`, `web revoke`, page of a browser that was signed out | Ran the service on another port, with a headless Chrome | As written; signed out within 5 seconds |
| Left side, **More**, tabs, buttons of a request, **Allow once** | Used each in that browser | As written. The earlier text named other pages |
| Files closed by a deny rule are not listed | `.env` was in the folder and not in the list | As written |
| Changing settings with a code | Did it | `This browser can change settings until …` |
| Refusals: no TLS, `--web-url` without HTTPS, another host name | Ran each | Messages as shown, and 403 |
| Keys | Read `app.js`. Tabs are 1 to 6 there; the list in the app says 1 to 5 and leaves out Plugins | The page follows the code |
| 30 days, 10 and 15 minutes | Read `stewpot-auth/src/web.rs` | As written |
| A proxy or certificate, a phone, the microphone, push messages | **Not tried** | |

## instructions.md

| Statement | How | Result |
| --- | --- | --- |
| `AGENTS.md` in a subfolder, a rules file with `paths` | Ran a session that read a file there, with and without trust, and with `--import claude` | `Follows web/AGENTS.md`, `Follows .claude/rules/css.md`; nothing without trust |
| Folders for skills | Made one skill in each of five folders and let a session ask for them | Without an import: project and user. With `--import claude`: also `.claude/skills` |
| `agents`, `codex`, `cursor` | Read `collect_dirs` in `skills.rs` and `import.rs` | As written |
| Imports off | Ran with `--disable import.cross_harness` | All listed as skipped |
| Sizes | Read the constants in `instructions.rs`, `config.rs`, `skills.rs` | As written |
| An `AGENTS.md` that the session changed is not given | **Read only** | |

## commands.md

| Statement | How | Result |
| --- | --- | --- |
| Your own and a project's command, `--command`, words with quotes, the added text | Ran both, and read the exported session | As shown |
| Messages for a wrong name and a wrong file | Caused the first two | As shown; the third is read in `commands.rs` |
| Commands in an editor | **Read only** | |

## memory.md

| Statement | How | Result |
| --- | --- | --- |
| `list`, `add`, `--user`, `--days`, `undo`, `forget`, `store`, limits of `--days` and of an entry | Ran | As written |
| 500 entries, 8 KiB, 10 seconds | Read `memory.rs`, `memory_meaning.rs` | As written |
| `search_model` | **Not tried**, needs a model | |

## rewind.md, snapshots.md and usage.md

| Statement | How | Result |
| --- | --- | --- |
| Going back after a command changed three files, with preview, without a terminal, with a file changed by somebody else | Ran | Messages as shown |
| Snapshots: create, diff, restore, delete | Ran | As shown. `delete` does not ask |
| Sizes and times | Read `shared.rs`, `checkpoint.rs`, `copies.rs`, `copies/saved.rs` | As written |
| `usage`, `context` with `--parts`, `--part`, `--pin`, `--leave-out`, `--restore`, an empty `inbox` | Ran | As written |
| Conflicts between sessions, an inbox with entries, `--overwrite`, `--file` | **Read only** | |
| How long going back takes | Left out; the measured times were from an earlier version | |

## agents.md, subagents.md and schedules.md

| Statement | How | Result |
| --- | --- | --- |
| `agents` create, list, update, versions, rollback, limits, team, tasks, pause, resume, stop, delete; the messages without a model, when paused, and for a cost limit without a price | Ran each | As written |
| `schedules` add with each kind of time, list, show, change, pause, resume, run, remove; that a run does not have your allow rules; `approvals`; `inbox` | Ran with the service of the test home | As written. The request waited 7 days as said |
| `schedules add` without the service | Ran | The message as written, and with a requirement number behind it that readers cannot know |
| Clock changes, missed times | Read the tests in `schedule.rs` | As written |
| A subagent may never do more | Read `subagent.rs` | As written |
| Two agents in one program with one leading, `approvals answer`, messages between programs, following a subagent in the web app | **Not tried**. Taken over from the earlier text and the comments in `leads.rs` and `agents.rs` | |

## administrator.md

| Statement | How | Result |
| --- | --- | --- |
| The example, `config check FILE`, `config show --with FILE` against a user's file with other values, both messages about names | Ran | As shown |
| Which settings can be locked or limited | `SETTINGS` in `admin.rs`; the reference page is made from it | As written |
| Sessions, SDKs, lists that are locked, who may own the file | **Read only**, in `admin.rs` | |
| The file at its place in `/etc`, Windows | **Not tried**, needs administrator rights | |

## checks.md

| Statement | How | Result |
| --- | --- | --- |
| Suggestions, `checks`, `checks run` with one that fails, a session with one that fails, `--skip-check` | Ran | As written |
| Defaults, limits | Read the constants and types in `checks.rs` | As written. The earlier text read as if `parallel` were on by default; it is off |
| `before`, untrusted content, where checks run, what the administrator locks | **Read only** | |

## backup.md

| Statement | How | Result |
| --- | --- | --- |
| Backup, restore into an empty home, a second restore | Ran, and compared the list of sessions | As written |
| What is in it | Listed the file; read `FILES` and `SECRETS` in `backup.rs` | As written |
| Docker Compose, `--with-secrets`, `--replace`, another user name | **Not tried** | |

## network.md

| Statement | How | Result |
| --- | --- | --- |
| Lists, `network show`, `network check` for five hosts, a wrong entry | Ran | As written |
| A command cannot reach a host that `only` leaves out, although `sandbox.network` is `["*"]` | Ran a request to a real host | Refused, with the event |
| All other rows of "What asks the lists" | **Read only**, taken over from the earlier text | |

## untrusted-content.md

| Statement | How | Result |
| --- | --- | --- |
| A command that reached a host marks the session; `ls` goes on; the next command with network is refused without a terminal; the file is listed, marks a second session, and is forgotten | Ran `curl` against a server on this computer | Output as shown |
| `explain`, `untrusted list`, `untrusted forget` with and without a file, `--after-untrusted ask` | Ran | As written |
| Rules with `after_untrusted`, answers for the session, modes, project, client scope | Read `untrusted::a_rule_can_say_that_it_counts_after_untrusted_content`, `untrusted::approvals_for_the_session_count_only_when_given_after`, `untrusted::in_auto_mode_the_reviewer_decides_and_gets_no_untrusted_content`, `untrusted::a_project_and_a_weak_client_can_only_make_it_stricter` | As written |
| The administrator's value is the least | Read `config::nobody_goes_below_what_the_administrator_set_for_untrusted_content` | A client can go below the user's own value; the page says so |
| How it spreads and what ends it | Read the tests for subagents, messages, files, memory, copies, tasks, artifacts, schedules, forks, restarts and summaries in `tests/untrusted.rs` | As written |
| Which calls are risky | Read `risk` in `untrusted.rs` | Proposing a schedule and sending to a remote agent were missing |
| How well a model reviews in auto mode; dangerous mode | **Not tried** | The page says the first |

## guardrails.md

| Statement | How | Result |
| --- | --- | --- |
| `use`, `sets`, `show`, `drop`, `try`, a run with two guardrails, a broken rule | Ran | Output as shown |
| The five examples under Limits | Ran `guardrails try` | As shown |
| What each `then` does at each moment, order, layers, limits, programs, what is held back | Read all tests in `tests/guardrails.rs` and `guardrails.rs` | As written. With no `model` in a file, the first of another file is taken: added |
| A real model answering a question | **Not tried** | |

Taken off the page, because nobody can repeat it: a count of 27 December 2026 (`prompt-injection` found 7 of 14 made-up attempts and none in 1,219 documents, `destructive-commands` 10 of 15; a real model judged eight texts rightly).

## masking.md

| Statement | How | Result |
| --- | --- | --- |
| The run with `.env`, `show`, `try`, `set`, `--mask`, a refused request, an unknown kind; the value is not in the log | Ran, with made-up values | Output as shown |
| All examples under "What is found and what is not" | Ran `masking try` with a rule for every kind | As shown |
| Edits, stand-ins, places, layers, refusals, old sessions, subagents, artifacts | Read all tests in `tests/masking.rs` | As written |
| The counts of `cargo run --example scan` of 27 December 2026 | **Not repeated**, taken off the page | |

## credentials.md

| Statement | How | Result |
| --- | --- | --- |
| `add` and `remove` refuse without a terminal; an unknown name | Ran | As written |
| Storing and using one | **Not tried.** The command wants a person at a terminal, and that was not got around | |
| Every row of "What is refused" | Read the tests in `intercept_attacks.rs`, which use a server on the same computer and a made-up value | As written |
| Asking, refusing, removing, subagents, forks, scopes, agents | Read the tests in `tests/credentials.rs` | As written |
| Real services, and programs such as Git or `gh` with a credential | **Not tried**; the page says so. The earlier list of programs that worked was taken off | |

## sandbox.md

| Statement | How | Result |
| --- | --- | --- |
| The example program confines a script that writes outside; `doctor`; a program that does not hold; a wrong path; a missing image | Ran on macOS | Output as shown |
| What a program is told, that one a command could change runs nothing | Read the tests in `tests/program.rs` | As written |
| What a container has | Read `container.rs` and `container::a_real_container_confines_commands`, which CI runs on Linux with Docker, Podman and gVisor | As written |
| A container on macOS, Kata Containers | **Not tried**; the page says so | |

## known-limits.md

| Statement | How | Result |
| --- | --- | --- |
| A second name of a denied file shows its content, and a command cannot make one | Ran on macOS with a deny rule for a folder and a hard link made before | As written |
| `cd /tmp && cat y` | Ran `stewpot explain`: judged as reading only, in the project | As written |
| Files that appear during a command, on Linux and macOS; an unfinished search | Read `bubblewrap_linux::files_that_come_later`, `denied::nothing_runs_when_not_every_match_can_be_found` | As written |
| Local sockets with any host | Read `bubblewrap_linux::unix_sockets_are_out_of_reach_without_full_network` | As written |
| How often limits are looked at; how they end | Read `limits.rs`: 100 to 500 ms, 2 s for servers, 200 ms to 10 s for scratchpads | As written |
| What is denied from the start; what counts as publishing; words of forms; approvals end after 5 minutes; 44 cases; 15 minutes | Read `danger.rs`, `agents.rs`, `questions.rs`, `engine.rs`, `reviewer_cases.json`, `web.rs` | As written |
| A token for one agent | Read `longrun::a_token_for_one_agent_reaches_nothing_of_the_others` | The page said that this is not built. It is, and the entry was taken off |
| What is fuzzed | Read `scripts/fuzz.sh` and the CI job | Media files were missing |
| Windows, Docker with Podman, rootless or SELinux | **Not tried**; the page says so for the last | |

## threat-model.md

The page was made shorter: 170 rows with details became 70. The details of a protection are on the page of its feature. Each row rests on the tests named here, whose text was read in part or whole; they were
not run, as cargo was not used. CI runs them on macOS and Linux.

| Section | Tests that were read |
| --- | --- |
| Where it is checked | `connection::oversized_and_deep_frames_are_refused`, `authz_matrix::token_matrix`, `engine::other_owners_cannot_see_sessions`. The old page said 4 MiB; the code has 16 MiB |
| Network: sign-in | `websocket::host_and_origin_checked_at_upgrade`, `websocket::non_loopback_bind_without_tls_is_refused`, `web::other_sites_and_other_names_are_refused`, `web::unsafe_addresses_are_refused`, `web::revoking_a_device_ends_its_open_connection_and_leaves_the_others`, `web::someone_who_is_not_signed_in_gets_the_sign_in_page_and_nothing_else`, `web::no_script_of_the_app_makes_markup_from_text`, `remote::only_safe_addresses`, `remote::certificates_are_checked` |
| Network: tokens, answers, repeats | `connection::revocation_takes_effect_on_open_connections`, `connection::rate_limit_applies_per_connection`, `longrun::a_token_for_one_agent_reaches_nothing_of_the_others`, `engine::approvals_are_single_use`, `repeat::the_same_call_happens_once_also_after_a_restart` |
| Network: webhooks, notifications, settings | `incoming::only_a_right_signature_gets_in_and_the_rest_learn_nothing`, `incoming::an_event_is_taken_once_also_after_a_restart`, `incoming::an_event_is_data_and_cannot_loosen_approve_or_choose`, `web::web_push_is_for_signed_in_pages_of_this_app_and_public_addresses`, `settings::only_an_administering_client_without_limits_changes_a_setting`, `settings::nothing_that_runs_a_program_or_names_a_file_can_be_changed` |
| What an agent reads | `engine::deny_list_holds_in_dangerous_mode`, `engine::shell_reads_of_denied_paths_are_blocked`, `engine::three_rejections_pause`, `engine::repeated_identical_calls_are_stuck`, `attachments::a_picture_reaches_the_model_and_its_hidden_data_nobody`, and the tests of the sections on untrusted content and masking |
| Programs | `denied::a_pattern_closes_files_in_commands_and_no_trick_opens_them`, `denied::a_denied_host_is_out_of_reach_however_it_is_asked_for`, `denied::nothing_runs_when_not_every_match_can_be_found`, `bubblewrap_linux::hosts_network_goes_only_through_the_filtering_proxy`, `bubblewrap_linux::the_environment_cannot_load_code_outside_the_sandbox`, `seatbelt_macos::what_may_be_written_cannot_be_moved_away`, `cli::git_asks_where_a_repository_names_a_program`, `engine::a_command_over_its_limits_is_ended_and_says_why`, `engine::no_sandbox_needs_acknowledgement_for_auto`, `cli::without_a_sandbox_the_image_refuses_and_the_service_warns`, `rewind::two_sessions_do_not_overwrite_each_other`, `rewind::work_of_others_is_never_lost`, `rewind::a_rewind_writes_nothing_outside` |
| A repository | `ecosystem::hooks_of_a_project_run_after_trust_and_approval`, `ecosystem::project_tools_cannot_widen_the_sandbox`, `commit::nothing_that_the_repository_names_runs`, `push::what_was_shown_is_pushed_and_nothing_else_moves`, `push::nothing_is_pushed_by_force`, `push::a_key_in_any_commit_needs_a_clear_yes`, `copies::a_hostile_repository_runs_nothing`, `copies::a_copy_opens_nothing`, `lsp::it_runs_in_the_sandbox` |
| Servers and plugins | `confined::a_server_reaches_nothing_it_was_not_given`, `confined::only_named_hosts_are_reached_and_a_refused_one_is_named`, `sign_in::answers_that_are_not_ours_are_not_used`, `sign_in::metadata_that_does_not_fit_is_refused`, `cli-plugins::a_part_gets_what_it_declares_and_nothing_else`, `cli-plugins::what_a_manifest_cannot_say`, `cli-plugin-sources::nothing_of_a_repository_runs_or_leads_out_of_it`, `cli-plugin-sources::an_update_is_shown_and_never_installed_by_itself`, `cli-wasm::a_plugin_brings_a_tool_and_a_hook_that_are_webassembly`, `ecosystem::a_hook_never_grants_and_a_broken_one_rejects`, `skills::changed_skill_is_refused` |
| Other agents | `external_agents::the_sandbox_holds_what_it_does_by_itself`, `external_agents::it_gets_some_of_our_tools_and_calls_go_through_the_rules`, `external_agents::agents_that_start_each_other_end_somewhere`, `a2a_client::the_key_and_the_task_go_to_the_users_server_only`, `mcp_server::only_the_user_gives_permission`, `mcp_server::it_stays_in_its_folders_and_out_of_the_users_sessions`, `longrun::message_loops_stop_at_the_hop_limit`, `longrun::subagent_policy_is_never_looser`, `longrun::a_subagent_inherits_the_deny_list`, `longrun::a_lead_cannot_approve_what_its_own_rules_refuse`, `longrun::publishing_and_destruction_go_past_the_lead_unless_delegated`, `longrun::an_agent_proposes_a_schedule_and_only_the_user_makes_it`, `longrun::schedules_keep_their_rules_and_tools_and_the_users_deny_rules_win`, `replay::a_replay_runs_in_a_copy_and_reaches_nothing`, `eval::an_agent_cannot_see_or_change_what_it_is_checked_with` |
| People | `admin::nothing_starts_without_the_limits_of_the_administrator`, `admin::nothing_that_stewpot_connects_to_gets_around_a_block`, `admin::the_administrators_telemetry_cannot_be_changed_and_people_are_told`, `unconfined::without_a_sandbox_no_program_starts_past_the_administrators_lists`, `postgres::an_unknown_certificate_gets_no_password`, `dictation::sound_goes_only_where_the_person_agreed` |
| What is proved | Read `proofs.rs` and the CI job. **Not run here** |
| Read only, no test found | That an external agent does not start without a sandbox: `external_agents.rs`. Marked on the page |

## mcp.md

| Statement | How | Result |
| --- | --- | --- |
| Listing, a call that asks, a rule for the server, the note about untrusted content, a refused host and a refused file with the lines to add, the host after it was allowed | Ran with a small server of our own | Output as shown. That a rule without `after_untrusted` stops counting after the first answer was missing on the page |
| Approving a server of another tool, a changed file, an entry with a variable, revoking, `stewpot changes` | Ran with a made-up `.mcp.json` | As written |
| Signing in | Ran only the refusal without a terminal. Read `sign_in::signs_in_uses_the_token_and_signs_out`, `sign_in::a_missing_permission_is_asked_for_at_the_next_sign_in` | **Not tried** with a real service |
| Files and folders of own and other servers; keys only by name | Read `confined::arguments_open_folders_only_for_the_users_own_servers`, `confined::folders_are_opened_by_name_and_what_the_user_closed_stays_closed` | As written |
| `trust` | Read `client::wrapped_tools_map_annotations_by_trust` | As written |
| Questions, long work, skills, pages | Read `longrun::only_the_user_answers_a_question`, `longrun::work_at_a_server_goes_on_after_a_restart`, `longrun::a_servers_skill_needs_the_user_and_again_when_it_changed`, `mcp_pages::a_result_comes_with_its_page_and_the_page_can_ask_for_calls` | **Not seen** in a browser |
| Times | Read `BrokerConfig` in `broker.rs`, `client.rs`, `tasks.rs` | 60 s, 30 s, 3 min, 5 times, 10 min, 1 h |
| `npx`, `uvx`, Docker, the keychain, versions of Node and Safari | **Not tried.** The versions were taken off the page | |

## external-agents.md

| Statement | How | Result |
| --- | --- | --- |
| Turning on, listing, running, the request, the own copy, a file outside, plan mode, `own_copy = false`, `tools`, a refused message to a remote agent, all messages in the last table but "no sandbox" | Ran with a small agent of our own that speaks ACP | Output as shown |
| Keys, environment, home folder | Read `external_agents::it_gets_nothing_of_ours` | As written |
| Files, hosts and plan mode in the sandbox; build tools; Git | Read `external_agents::the_sandbox_holds_what_it_does_by_itself`, `external_agents::its_commands_find_build_tools_and_no_sign_ins`, `external_agents::git_works_in_its_own_copy_and_leaves_the_project_alone` | As written |
| Stewpot's tools and memory | Read `external_agents::it_leads_agents_with_other_models_in_their_own_copies`, `external_agents::what_it_saves_is_found_by_others_and_says_who_it_is_from`, `external_agents::only_the_program_of_the_session_comes_in` | As written |
| The administrator's lists | Read the names of the five parts of `external_limits::the_administrators_word_holds_for_external_agents` | **(read)** |
| Remote agents | Read `a2a_client::sending_goes_through_the_rules`, `a2a_client::the_key_and_the_task_go_to_the_users_server_only` | As written. No published agent tried |
| The known agents: programs, hosts, folders, modes | Read `KNOWN` in `external_agents.rs` | As written. Goose and OpenCode were run on 28 December 2026, not again for this check; Codex, Gemini CLI and `claude-acp` **not tried**. What their makers say was **not read again** |
| Limits | Read `external_agents.rs`, `acp_client.rs`, `a2a_client.rs` | As written |

## mcp-server.md

| Statement | How | Result |
| --- | --- | --- |
| `mcp serve`: tools, a task that needs permission, `stewpot approvals`, another folder, the home folder, `--mode dangerous` | Ran with a small MCP client of our own | Output as shown |
| Over HTTP: address, token, the call without one | Ran with `--adapter-bind` on another port | As shown |
| Permission; folders and sessions; scopes; nesting and the limit; masking; tasks | Read `mcp_server::only_the_user_gives_permission`, `mcp_server::it_stays_in_its_folders_and_out_of_the_users_sessions`, `mcp_server::a_token_gives_no_more_than_its_scopes`, `mcp_server::circles_end`, `mcp_server::masking_and_guardrails_hold_for_programs`, `mcp_server::long_work_is_a_task` | As written |
| Turning it off | Read `Server::send` in `mcp_server.rs`. The page said that this turns all off; it stops work, not looking | Corrected. **(read)** |
| The five programs | **Not tried**; their documentation was not read again | |

## hooks.md

| Statement | How | Result |
| --- | --- | --- |
| The hook that refuses, a missing command, one that asks, a refused write and the grant for it | Ran them in the terminal | Output as shown |
| Listing, approving and changing a hook of Claude Code, an event that is not supported | Ran with a made-up `.claude/settings.json` | As shown. That a changed hook no longer refuses in a new session is now a warning |
| A hook cannot allow; one that is broken refuses; `ask`; a changed input; the limit of 8 | Read `ecosystem::a_hook_never_grants_and_a_broken_one_rejects`, `ecosystem::ask_reaches_the_user_in_every_mode_and_a_permission_hook_can_deny`, `ecosystem::a_changed_input_is_checked_again`, `ecosystem::a_stop_hook_cannot_go_on_for_ever_and_a_hook_can_end_the_turn` | As written |
| A script that changes during a session | Read `ecosystem::hooks_of_a_project_run_after_trust_and_approval` | Refuses the call |
| A hook at an address | Read the test of it in `crates/stewpot-cli/tests/cli.rs` | As written |
| Times | Read `hooks.rs` | They were missing on the page |
| Hooks of Codex and Cursor | Read the names of the tests in `cursor_hooks.rs` | **(read)** |
| Windows; WebAssembly | **Not tried** | |

## plugins.md

| Statement | How | Result |
| --- | --- | --- |
| Making, installing, listing, showing, turning off and on, removing, `--without-plugin`, a changed copy, settings, `stewpot changes`, all messages in the last table | Ran with plugins that `stewpot plugin new` made. `install --yes` was used, as there was no terminal | Output as shown |
| The question before the install | Seen up to the question. **Not answered**, as that needs a terminal | |
| Repositories: what is installed, nothing runs, keys and versions | Read `plugin_sources::what_was_shown_is_installed_and_nothing_else`, `plugin_sources::nothing_of_a_repository_runs_or_leads_out_of_it`, `plugin_sources::a_publishers_key_counts_from_the_first_install`. A changed and a removed signature: ran with a folder | As written. A real server was **not tried** |
| Catalogues, wanted plugins, flags | Read the tests' names in `plugin_sources.rs` and `plugin_programs.rs` | **(read)** |
| Keys stay out of the plugin | Read `plugins::a_secret_stays_out_of_the_plugin_and_goes_where_the_user_said` | As written |
| Download limits | Read `plugins.rs`, `fetched.rs` | 64 MiB, 10,000 files, 512 MiB |
| The plugin page of the web app; Windows | **Not tried** | |

## write-plugins.md

| Statement | How | Result |
| --- | --- | --- |
| All examples of a manifest | Each put into a folder and given to `stewpot plugin check` | All can be installed. The one for WebAssembly could not: `paths` and `input_schema` were missing. Corrected |
| `new`, `check`, `sign`, and the messages in the last table but "ended 5 times" | Ran them | Output as shown |
| `dev` | Ran up to its question. Read `plugin_write::a_draft_that_wants_more_is_asked_about` | As written |
| Each part has only what it declares; none runs without a sandbox | Read `plugins::a_part_gets_what_it_declares_and_nothing_else`, `unconfined_plugin::without_a_sandbox_no_part_of_a_plugin_starts_by_itself`, `plugins::files_changed_during_a_session_do_not_run` | As written |
| What the program may ask for, and how often | Read `plugin_programs::a_program_does_what_its_manifest_lists_in_the_folders_of_its_sessions`, `programs.rs` | As written |
| Starting again, and after five times | Read `plugin_programs::a_program_that_ends_five_times_stays_off` | As written |
| Limits of panels | Read `panels.rs` | As written |
| The examples in TypeScript | **Not run** for this check | |
| A WebAssembly program, pages in a browser, signing on Windows, differences from the Agent Plugins specification | **Not tried** | |

## sdks.md

| Statement | How | Result |
| --- | --- | --- |
| A session with a function as a tool and a hook that refuses, a hook that throws, a method that does not exist | Ran a program with the Python SDK from `sdk/python` | As written: "Rejected by policy (Hook careful): delete files one by one", then "the hook failed" |
| The code on the page | `reference.rs` of `xtask` compares it with the example programs, and `sdk_conformance::the_examples_of_the_reference_run` runs those. **Not run** for this check; the blocks were not changed | |
| Lost connections | Read `sdk_link::what_was_sent_and_not_answered_happens_once`, `sdk_link::tokens_only_go_over_safe_connections`, `link.rs` | As written |
| Models, memory, reviewer and summaries of a program; times | Read `client_parts::a_reviewer_that_fails_or_is_gone_allows_nothing`, `client_parts.rs` | 5 s, 10 s, 1 min, 2 min |
| TypeScript and Rust | **Not run** | |

## repeating-calls.md

| Statement | How | Result |
| --- | --- | --- |
| Same key twice, other content, a key that is too long, a repeat after a restart | Ran against `stewpot serve --stdio` | As written; the task was there once |
| Which calls take a key | `site/build.py --check` compares the table with the source. Eight were missing | Corrected |
| What is stored | Looked at the file; read `repeat::nothing_of_the_call_is_stored_in_the_clear`, `repeat::the_answer_is_deleted_with_the_session` | The page said that no message is in it. An answer can repeat some of what was sent. Corrected |
| After a crash; 24 and 48 hours | Read `repeat::a_call_cut_short_by_a_crash_is_not_guessed_at`, `repeat::keys_are_forgotten_after_a_day` | As written |

## deploy.md

| Statement | How | Result |
| --- | --- | --- |
| Compose files, variables, options | `docker compose config` accepts both files; read them and the `Dockerfile` | As written |
| Where the state is in the container | Read the `Dockerfile` (`HOME=/data`) and `scripts/container-test.sh` | The page named `/data/config.toml` and `/data/auth`. It is `/data/.stewpot/…`. Corrected |
| Building, starting, signing in, a session, an upgrade, a backup | **Not run** here, as it needs a long build. `scripts/container-test.sh` does it in CI, with and without the AppArmor profile | |
| A proxy with HTTPS, Debian 13, moving to a database in the container | **Not tried** | |

## storage.md

| Statement | How | Result |
| --- | --- | --- |
| `storage show`, `check`; a move of files to another folder; refused while the service runs; no `[storage.postgres]` | Ran them | Output as shown |
| Encrypted sessions; the key goes with the session; the old copy keeps its own key | Ran: made a session, looked for its text in the files, moved it, deleted it | As written |
| Postgres and S3 | Read `real::a_move_there_and_back`, `real::an_old_writer_cannot_write_any_more`, `real::a_cut_line_loses_and_invents_nothing`, `postgres::without_encryption_nothing_is_sent`, `lib::secrets_come_from_private_files` | As written. **Not run**, as there is no database here |
| Shared scratchpads, times when the storage is away | Read `postgres.rs` | **(read)** |

## telemetry.md

| Statement | How | Result |
| --- | --- | --- |
| Turning on and off, what arrives with and without content and audit log, names of spans and metrics, the refused address | Ran with a small collector on this computer. A word from the prompt and the command was in what arrived only with `--include-content` | As written |
| The audit log holds no content; secrets are taken out; a collector that is silent | Read `otlp::the_audit_trail_is_sent_when_asked_for_and_holds_no_content`, `otlp::content_goes_only_when_asked_for_and_without_secrets`, `otlp::a_collector_that_never_answers_holds_nobody_up` | As written |
| Limits | Read `otlp.rs` | 5 s, 1 min, 2 s, 2,048, 16 KiB |
| The administrator's telemetry, protobuf, a plugin, a real collector | **Not tried** | |

## approved.md

| Statement | How | Result |
| --- | --- | --- |
| Models, reviewers, servers; a user's file approves nothing | Read `admin::only_approved_models_and_servers_are_used` | As written |
| An approved name is not looked up in the project; variables | Read `admin::an_approved_server_is_not_looked_up_in_the_project` | As written |
| Plugins by name, folder, hash, repository, catalogue, key | Read `admin::only_approved_plugins_are_installed_and_loaded`, `plugin_sources::an_administrator_approves_by_repository_catalogue_and_key` | As written |
| Required plugins | Read `plugin_sources::a_required_plugin_is_in_every_session_and_stays`, `plugin_sources::nobody_turns_off_or_replaces_a_part_of_a_required_plugin` | As written |
| All of it with a file in `/etc` | **Not tried**, needs administrator rights | |

## review.md

| Statement | How | Result |
| --- | --- | --- |
| `review`, `--file`, `comment`, `send`; a line that is not there | Ran them in a Git folder with a scripted model | Output as shown |
| `commit`, `push`, `pr`, `checks` refuse without a terminal | Ran them | Messages as shown |
| Only a person commits; nothing of the repository runs; a commit holds what was shown; states of a repository | Read `commit::only_a_person_for_all_sessions_can_commit`, `commit::nothing_that_the_repository_names_runs`, `commit::what_changed_since_it_was_shown_is_refused`; looked up `commit::states_of_a_repository_that_work`, `commit::states_of_a_repository_that_are_refused` by name | As written. Each row of the table of states has a state in these tests, except damaged `packed-refs`, for which the check in `review/commit/repo.rs` was read |
| Never by force, never to a branch others start from, no program that a project names, turning off | Read `push::nothing_is_pushed_by_force`, `push::the_branch_others_start_from_is_never_pushed_to`, `push::a_project_does_not_choose_what_a_push_runs_or_where_it_goes`, `push::programs_are_the_users_and_get_no_token`, `push::it_can_be_turned_off` | As written |
| Limits | Read the constants in `review.rs` and `review/share` | 200 comments, 500 commits, 100,000 files, 1 GiB, 90 s, 15 s, 5 failed checks |
| A commit at a terminal, a push to a real server, a pull request | **Not tried** | |

## copies.md

| Statement | How | Result |
| --- | --- | --- |
| `run --own-copy`, `copies`, `diff`, `apply`, `--yes`, a conflict, `discard`, `--unmerged` | Ran them in a Git folder with a scripted model | Output as shown |
| Setup: order, a failure, no network, what it makes is not in the difference, the suggestion for npm | Ran with two commands of our own | As written |
| A closed file is not copied; nothing of a repository runs; work outlives its session; `own_copy` in the settings | Read `copies::a_copy_opens_nothing`, `copies::a_hostile_repository_runs_nothing`, `copies::work_outlives_its_session`, `copies::configured`, `copies::programs_cannot_write_to_the_source` | As written |
| Setup after untrusted content; the question about files that it changed | Read `setup::no_network_after_untrusted_content`, `setup::a_person_decides_on_what_the_setup_did` | As written |
| Limits | Read `copies.rs`, `setup.rs` | 200,000 files, 4 GiB, a week, 600 s and 3600 s |
| Btrfs, XFS, Git LFS, `reftable`, the locks of an administrator | **Not tried** | |

## attempts.md

| Statement | How | Result |
| --- | --- | --- |
| Start, list, show, `diff` with one and two, `keep`, `discard`, one model only | Ran them with a scripted model under two names | Output as shown |
| All or none; rights as for a session; limits for each and six at once | Read `attempts::all_or_none_are_started`, `attempts::nobody_gets_more_than_with_a_session`, `attempts::budgets_hold_for_each_and_only_so_many_work_at_once`, `attempts::keeping_one_does_not_change_what_is_compared` | As written |
| Real models, external agents, `--remote` | **Not tried** | |

## language-servers.md

| Statement | How | Result |
| --- | --- | --- |
| `lsp`, `lsp test`, a new error after a change, a folder that is not trusted | Ran with clangd 17 on a Mac | Output as shown |
| Sandbox, trust, network after untrusted content, what a server asks for, limits, a broken server, no sandbox | Read `lsp::it_runs_in_the_sandbox`, `lsp::a_project_needs_trust_and_cannot_open_anything`, `lsp::untrusted_content_closes_the_network`, `lsp::untrusted_content_in_another_session_closes_the_network`, `lsp::a_server_gets_nothing_done`, `lsp::words_of_a_server_are_limited_and_masked`, `lsp::a_broken_server_is_left_alone`, `lsp::without_a_sandbox_none_runs_after_untrusted_content` | As written |
| Limits | Read `lsp.rs`, `lsp/folders.rs` | 10 errors, 300 characters, 3 s and 60 s, 900 s, 3 min, a day |
| rust-analyzer, gopls, pyright, typescript-language-server; Windows | **Not tried** | |

## work-board.md

| Statement | How | Result |
| --- | --- | --- |
| `board`, `add`, `--after`, `set`, `on`, `off`, `queue`, `ideas`, `remove`, `done`; the service starts tasks in order; a task about the same file waits; accepting work that is still in its copy is refused | Ran them with a scripted model and the service | Output as shown |
| Only a person queues; three failures pause; a changed project pauses; a task that asks gives up its slot; no dangerous mode | Read `board::only_a_person_puts_a_task_in_the_queue`, `board::a_fault_is_tried_once_more_and_three_failures_pause_the_queue`, `board::the_queue_pauses_when_the_projects_settings_change`, `board::a_task_that_asks_gives_its_place_to_another`, `board::a_board_has_a_budget_and_no_more_rights_than_a_session` | As written |
| Limits | Read `board.rs` | 2 to 16 slots, 3 to 50 in review, 5 and 25 million tokens, 5 GiB, 50 files, once a second |
| Dragging cards in the web app, `/board` in the terminal interface | **Not tried** | |

## webhooks.md

| Statement | How | Result |
| --- | --- | --- |
| `service --webhooks`, `401` for an unknown webhook, an open address without TLS, a second service, `webhook add` without a terminal | Ran them | As written |
| Signature, age, repeats, new secrets, a crash, what an event cannot do, an agent, an idea, the table of answers | Read `incoming::only_a_right_signature_gets_in_and_the_rest_learn_nothing`, `incoming::an_event_is_taken_once_also_after_a_restart`, `incoming::what_was_saved_is_worked_on_once_after_a_crash`, `incoming::an_event_is_data_and_cannot_loosen_approve_or_choose`, `incoming::an_agent_gets_events_one_by_one_and_after_a_pause`, `incoming::an_event_can_be_an_idea_that_nobody_works_on`, `incoming::limits_hold_and_unwatched_auto_runs_need_a_sandbox`, `untrusted::an_event_of_a_webhook_marks_the_run` | As written |
| Limits | Read `webhooks.rs`, `incoming.rs` | 50 webhooks, 100 waiting, 4 runs, 50 kept, 10,000 remembered, 64 KiB, a day, 64 connections |
| `webhook add` at a terminal and what it prints, a real event of GitHub, a proxy | **Not tried** | |

## notifications.md

| Statement | How | Result |
| --- | --- | --- |
| `app`, `send-to` with and without `--allow-internal`, `test`, `kind`, `show`, `browsers`, `off`; the headers and the body; a notification for a call that waited | Ran them with a small receiver on this computer | As written. The kind `board` was missing on the page |
| Content, tries after a failure, `410`, once an hour, finished work, who may change the address, the hook | Read `longrun::a_webhook_says_who_and_what_kind_and_is_tried_again`, `longrun::a_receiver_that_is_gone_gets_nothing_more`, `longrun::failed_runs_and_limits_make_one_notification_an_hour`, `longrun::finished_work_that_is_no_news_makes_no_notification`, `longrun::many_that_finish_together_are_one_notification`, `longrun::only_the_user_says_where_notifications_go`, `longrun::a_notification_hook_runs_with_the_shared_fields` | As written |
| Times of the tries, Web Push limits | Read `notifications.rs`, `push.rs`, `webhook.rs` | As written |
| A real phone, the push services, steps on iPhone and Android, channels of plugins | **Not tried** | |

## artifacts.md

| Statement | How | Result |
| --- | --- | --- |
| `list`, `get`, `publish`, `--public`, `unpublish`, `delete`; the headers of a page; `404` afterwards | Ran them with a scripted model and the service on this computer | As written |
| Only you publish; a version stays as published; links; the same address as the web app is refused | Read `longrun::artifacts_are_shared_by_id_and_published_one_version_at_a_time`, `cli::published_pages_never_share_the_web_apps_address` | As written |
| Limits | Read `artifacts.rs` | 8 MiB, 50, 2,000 |
| A proxy, the web app's list of artifacts | **Not tried** | |

## replay.md

| Statement | How | Result |
| --- | --- | --- |
| `--preview`, a replay, the report, `--mode dangerous`, a model that is not there | Ran them with a scripted model | Output as shown |
| Nothing leaves the copy; from the record alone; limits | Read `replay::a_replay_runs_in_a_copy_and_reaches_nothing`, `replay::from_the_record_alone_nothing_runs`, `replay::it_says_what_it_may_cost_and_stops_there` | As written |
| What starts from where, untrusted content | Compared line by line with `replay.rs` and `session_replay` in `dispatch.rs`, on 30 December 2026 | As written, after one correction: what is confined to the copy is allowed only for a recording in manual or dangerous mode |
| Real models, the web app's pages | **Not tried** | |

## evaluation.md

| Statement | How | Result |
| --- | --- | --- |
| `--dry-run`, `run`, `-o`, `--min-pass`, `compare`, `from-session`, a folder that is not trusted, end codes 0 and 1 | Ran them with a scripted model | Output as shown |
| Worse results, changed tasks; what the agent cannot see or change; nobody is asked | Read `eval::a_worse_result_fails_and_a_changed_task_is_not_compared`, `eval::an_agent_cannot_see_or_change_what_it_is_checked_with`, `eval::nobody_answers_for_a_person` | As written |
| Limits | Read `evaluation.rs`, `evaluation/service.rs` | 5 suggested checks, 5% |
| End code 2, `suite.toml`, the web app's pages, real models | **Not tried** | |

## desktop.md

| Statement | How | Result |
| --- | --- | --- |
| Programs, folders and variables it looks for, menus and keys, what a page may ask for, unsigned build | Read `desktop/src/app.rs`, `desktop/src/local.rs`, `desktop/bundle.sh`, `desktop/Cargo.toml` | As written |
| Commands only for the app's own page, the camera and the microphone, downloads, your own service only | Read `app::only_the_apps_own_page_can_use_commands`, `app::a_page_gets_no_camera_or_place_and_never_the_microphone_unasked`, `app::a_download_never_replaces_a_file`, `local::only_the_users_own_service_is_used` | As written |
| The app itself | **Not built and not started** for this check, on no system | |

## remote.md

| Statement | How | Result |
| --- | --- | --- |
| `web login`, `connect` with a piped link, `--remote sessions`, `run`, `review`, `disconnect`, `web devices`, wrong addresses, a command that does not work there | Ran them with two test homes on one computer | As written |
| The list of commands | Read `real_main` in the command line's `main.rs` | It was too short on the page |
| A lost link, a lost answer, a restart, certificates, safe addresses, the file with the sign-in | Read `remote::a_lost_link_loses_and_repeats_nothing`, `remote::a_message_whose_answer_was_lost_is_not_run_twice`, `remote::a_restarted_service_goes_on_with_the_turn_and_its_question`, `remote::certificates_are_checked`, `remote::only_safe_addresses`, `remote::signs_in_with_a_code_and_works_there_until_revoked` | As written |
| Two real computers, a tunnel | **Not tried** | |

## attachments.md

| Statement | How | Result |
| --- | --- | --- |
| A picture, a PDF, an SVG, a text file, `[attachments.models]`, `allow`; a comment in a picture is not in what is stored | Ran them with files made for this and a scripted model | As written |
| Types and sizes, models, untrusted content, masking, who reads a file | Read `attachments::the_content_says_what_a_file_is_and_how_large_it_can_be`, `attachments::a_model_that_takes_no_pictures_is_not_sent_one`, `attachments::a_pdf_is_untrusted_and_a_picture_only_if_the_user_wants`, `attachments::masking_sees_the_text_of_a_pdf_and_says_that_it_does_not_see_pictures`, `attachments::only_who_sees_the_session_reads_its_files`, `attachments::attachments_can_be_forbidden` | As written |
| Limits | Read `attachments.rs`, `pdf.rs` | As written |
| The clipboard, dropping a file, real models, external agents | **Not tried** | |

## dictation.md

| Statement | How | Result |
| --- | --- | --- |
| `dictation`, `test`, `forget`; a program that is missing; `args` without `{file}`; a file that is no recording | Ran them with a stand-in program | Output as shown |
| The sandbox, the recorder, what stays behind, consent for one place, projects, redirects | Read `dictation::the_program_is_held_by_the_sandbox`, `dictation::a_recorder_is_one_that_is_installed_and_never_of_the_project`, `dictation::a_recorder_ends_with_its_guard`, `dictation::nothing_that_was_said_stays_behind`, `dictation::sound_goes_only_where_the_person_agreed`, `dictation::a_project_has_no_say`, `speech::nobody_is_sent_on_to_another_address` | As written |
| Limits | Read `dictation.rs` | 120 s, 600 s, two at once, 2 s |
| A microphone, whisper.cpp, a real server, the browser | **Not tried** | |

## themes.md

| Statement | How | Result |
| --- | --- | --- |
| `theme`, `check`, choosing, a theme with a weak colour, `import`, a theme that is gone | Ran them; the example on the page can be used as it is | Output as shown |
| Each colour is in the table | `themes::the_documentation_is_right` compares the page with the source | As written |
| High contrast, colour vision, links | Read `themes::a_high_contrast_theme_is_held_to_more`, `themes::color_vision_stays_above_a_theme`, `themes::a_link_leads_out_of_no_folder` | As written |
| Limits | Read `themes.rs` | 16 KiB, 100 files, 40 characters |
| The themes in a browser and in the desktop app | **Not tried** | |

## standards.md

| Statement | How | Result |
| --- | --- | --- |
| Versions and revisions | Compared with the constants in `revision.rs`, `mcp_server.rs`, `acp.rs`, `a2a_card.rs`, `ag_ui.rs` | As written |
| The kits that run and what they are expected to fail | Read `scripts/conformance.py` and the job `conformance` in `ci.yml` | As written. **Not run again**: the numbers are those of 29 December 2026 |
| Tries and numbers of push updates, algorithms of agent cards, questions of a server, options of `acp` and `service` | Read `a2a_push.rs`, `a2a_card.rs`, `client.rs` of `stewpot-mcp`, and the help | As written |
| The lists of what differs from each specification | **Not compared** with the specifications for this check | |

## release-notes.md

| Statement | How | Result |
| --- | --- | --- |
| Features that it lists | Each has a page that was checked; what was not tried is in the rows of that page | As written |

## contributing.md

| Statement | How | Result |
| --- | --- | --- |
| Names of folders, commands, versions, what the check before a commit refuses, what `build.py --check` prints | Compared with the repository, `.githooks/pre-commit`, `xtask`, `package.json`; ran `build.py` | As written |
| `cargo test`, `cargo clippy`, `cargo xtask`, `npm test` | **Not run** for this check | |

## After the change of 30 December 2026

| What | How it was checked |
| --- | --- |
| `snapshots delete`, `memory forget`, `agents delete`, with and without `--yes` | Ran without a terminal in a test home: refused with "add --yes", then done |
| `artifacts delete`, `artifacts unpublish` | Ran without `--yes`: refused. With it: the test `cli::published_artifacts_are_served_sandboxed_until_taken_offline` |
| `max_cost_usd` for a model without a price | The test `guardrails::questions_have_a_limit_of_their_own` |
| `agent/update` is sent once | The test `what_makes_something_new_is_not_sent_twice` in the Rust SDK, and the lists of safe calls of the other two |
| `command-tools.md` | Written from the code and its tests. Its two settings examples were checked with `stewpot config check`, and the tool ran with both of them in a test home |

## Pages that did not have this check

`sdk-reference.md` is generated from the schema. For every other page, the rows with "Not tried", "Not run" or "Not checked" above say what is still open.
