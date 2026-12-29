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
| Exit codes and behaviour without a terminal | Ran; read `exit_for` in `run.rs` | As written |

## permissions.md and auto-mode.md

| Statement | How | Result |
| --- | --- | --- |
| Modes: manual asks for reading too, plan refuses changes | Ran each; read `in_mode` in `settle.rs` | As written |
| `explain`, `simulate` | Ran | Output as shown |
| A deny rule for `.env` holds for the file tool, `cat .e*` and `cat $(echo .env)` | Ran the three calls | All refused |
| Writing outside the project is refused | Ran | `write outside declared scope` |
| `[sandbox] write` | Ran both ways | Works only for writes that the command line does not show; the page says so |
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

## Pages that did not have this check

Their names of commands, options, settings, features and methods are checked at each build, and their links. **Their statements, defaults, messages and examples are not**: they come from the earlier
documentation. Most are not yet in the form of the others either: purpose, steps with results, limits, and what to do when something goes wrong.

| Group | Pages |
| --- | --- |
| Use Stewpot | desktop, remote, attachments, dictation, themes |
| Check and undo changes | review, copies, attempts, language-servers |
| Agents and automation | work-board, webhooks, notifications, artifacts, replay, evaluation |
| Extend and connect | mcp, external-agents, mcp-server, hooks, plugins, write-plugins |
| SDKs | sdks (its examples are compared with programs that tests run), repeating-calls. `sdk-reference` is generated |
| Security | threat-model |
| Administer | deploy, storage, approved, telemetry |
| Reference | standards (versions were compared with the source, the rest was not), release-notes, contributing |

