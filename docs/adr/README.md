# Decisions

Each record is one decision about how Stewpot is built: what the question was, what was chosen, and what follows from it. They are for contributors. The
[docs](https://github.com/abhirathore2006/stewpot/tree/main/docs) say how to use Stewpot.

The records up to 22 were written afterwards, from the documents, the comments in the source and the history of the repository. Each names its source. Where no
alternative is written down there, the record says so. The date is that of the commit, or the one that the document gives.

| | Decision | Date |
| --- | --- | --- |
| 1 | [Build the harness from scratch, in Rust](0001-built-from-scratch.md) | 2026-12-21 |
| 2 | [The policy crate decides and does nothing else](0002-policy-decides-only.md) | 2026-12-24 |
| 3 | [The SDKs' types come from one schema](0003-sdks-from-the-schema.md) | 2026-12-24 |
| 4 | [A session of an SDK loads no settings that its caller did not name](0004-sdk-sessions-start-empty.md) | 2026-12-21 |
| 5 | [A project's settings can mostly make things stricter](0005-project-settings-only-stricter.md) | 2026-12-24 |
| 6 | [State goes through one interface, and files are the default](0006-store-interface.md) | 2026-12-26 |
| 7 | [Large things may go to object storage, and logs never do](0007-large-things-apart.md) | 2026-12-26 |
| 8 | [Every client uses the same protocol](0008-same-api-for-all-clients.md) | 2026-12-26 |
| 9 | [Commands use stored credentials without having them](0009-credential-proxy.md) | 2026-12-26 |
| 10 | [Own copies are not Git worktrees](0010-own-copies-not-worktrees.md) | 2026-12-27 |
| 11 | [Limits for commands are held by watching processes](0011-limits-by-watching.md) | 2026-12-27 |
| 12 | [The desktop app uses Tauri](0012-desktop-app-with-tauri.md) | 2026-12-27 |
| 13 | [Other agents work inside sessions of Stewpot](0013-external-agents-in-sessions.md) | 2026-12-27 |
| 14 | [Commits are made in a repository of Stewpot's own](0014-commits-in-an-own-repository.md) | 2026-12-27 |
| 15 | [Language servers are one tool, and each session has its own](0015-one-language-server-tool.md) | 2026-12-27 |
| 16 | [Stewpot reads the text of PDFs itself, with limits](0016-own-pdf-reader.md) | 2026-12-27 |
| 17 | [`~/.stewpot` stays the default, and XDG folders count for those who ask](0017-xdg-folders-for-those-who-ask.md) | 2026-12-28 |
| 18 | [Plugins are data, programs and pages, never code inside Stewpot](0018-plugins-are-other-programs.md) | 2026-12-28 |
| 19 | [Encrypted sessions have a key each](0019-key-for-each-session.md) | 2026-12-29 |
| 20 | [A container for each command, as a choice](0020-container-for-each-command.md) | 2026-12-29 |
| 21 | [The work board stops when too much waits for review](0021-work-board-limits-review.md) | 2026-12-29 |
| 22 | [Programs of plugins can be WebAssembly](0022-webassembly-for-plugins.md) | 2026-12-29 |

## Add a record

1. Copy the headings of an existing one into `NNNN-short-name.md`, with the next number.
2. Write down the alternatives that you looked at, and why you did not choose them.
3. Add a line to the table above.

A record is not rewritten when a decision changes. Write a new one, and set the status of the old one to `replaced by N`.
