# 6. State goes through one interface, and files are the default

**Status:** accepted  
**Date:** 2026-12-26  
**Source:** commit 2568e9c, `crates/stewpot-core/src/store/mod.rs`

## Context

State was in files under the data folder. Other storage was wanted, without each part of the engine knowing about it.

## Decision

Session logs, records, timers, schedules, checkpoints and locks go through `Store`. It keeps bytes and knows no more. Numbers of events and the chain of hashes are made above it.

## Consequences

- A log means the same in every store, and can move from one to another unchanged.
- One set of tests holds for all stores.
- Settings, skills, plugins, memory, tokens and scratchpads are not in the store. They are files.

## Alternatives considered

None is recorded.
