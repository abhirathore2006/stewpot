# 15. Language servers are one tool, and each session has its own

**Status:** accepted  
**Date:** 2026-12-27  
**Source:** commit a785969, `crates/stewpot-core/src/lsp.rs`, docs/language-servers.md

## Context

Agents can use language servers to find errors and to look things up. The description of each tool goes with every request to a model.

## Decision

There is one tool with several actions. It is there only when a server counts. Each session has servers of its own, in the sandbox.

## Consequences

- A large project is read more than once when several sessions work in it.
- No server starts in a folder that is not trusted, because a server runs code of the project as soon as it reads it.

## Alternatives considered

- **A tool for each action.** Not chosen: each description is sent with every request.
- **Servers shared by sessions.** Not chosen: sessions differ in what they may read, and in what is open in them.
