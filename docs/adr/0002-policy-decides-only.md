# 2. The policy crate decides and does nothing else

**Status:** accepted  
**Date:** 2026-12-24  
**Source:** commit b90d078, `crates/stewpot-policy/src/lib.rs`, docs/requirements.md

## Context

Whether a tool call may run is the decision that everything else depends on. It has to be small enough to test and check.

## Decision

Rules, modes, the order of decisions and the approval token are in `stewpot-policy`. It has no input or output, no async and no `unsafe`. The host resolves paths, parses commands, runs hooks and asks the reviewer, and hands it the results.

## Consequences

- Only this crate can make an approval token, and a tool does not run without one.
- What a hook or a reviewer says can only move a decision towards refusal.
- Whatever starts a program or connects somewhere is outside this crate, and goes through the sandbox and `stewpot-net`.

## Alternatives considered

None is recorded.
