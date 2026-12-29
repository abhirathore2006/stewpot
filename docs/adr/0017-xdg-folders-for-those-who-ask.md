# 17. `~/.stewpot` stays the default, and XDG folders count for those who ask

**Status:** accepted  
**Date:** 2026-12-28  
**Source:** commit 1fd6e8e, `crates/stewpot-protocol/src/folders.rs`

## Context

Some users want programs to follow the XDG convention. Others have a `~/.stewpot` already.

## Decision

`~/.stewpot` counts when it exists. Without it, the XDG folders count when one of the variables is set or a `stewpot` folder is in them.

## Consequences

- Nothing changes for somebody who has the folder.
- Settings in two places are an error, because deny rules could otherwise be left out without a word.
- All these folders are closed to agents, also those that do not count. An agent that could write into one could make it count.

## Alternatives considered

None is recorded.
