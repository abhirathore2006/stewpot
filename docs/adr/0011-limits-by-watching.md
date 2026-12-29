# 11. Limits for commands are held by watching processes

**Status:** accepted  
**Date:** 2026-12-27  
**Source:** commit cc96292, `crates/stewpot-core/src/limits.rs`

## Context

A command and all that it starts should have a limit for memory, processor time and processes. No system has such a limit that works everywhere without administrator rights.

## Decision

Stewpot looks at the processes itself, some times each second, and ends all of them once they are over a limit.

## Consequences

- A command that takes gigabytes between two looks gets further than its limit. On Linux the kernel is told to end commands before Stewpot when memory runs out.

## Alternatives considered

- **`RLIMIT_AS` and `RLIMIT_DATA`.** macOS refuses them. On Linux they count address space, which Node, Java and browsers reserve by the terabyte.
- **Cgroups.** They count the right thing. Making one takes a systemd user session, which containers, many servers and WSL do not have.
- **`RLIMIT_NPROC`.** It counts everything that the user runs.
