# 10. Own copies are not Git worktrees

**Status:** accepted  
**Date:** 2026-12-27  
**Source:** commit 96422fa, docs/copies.md, `crates/stewpot-core/src/copies.rs`

## Context

Sessions and subagents work in the project folder itself unless the user says otherwise. For some work, nothing should reach the project before somebody brings it back.

## Decision

A session can work in a copy of the project: a folder elsewhere, with changes that are not committed, and a Git repository of its own. It is made without running anything of the project, Git included.

## Consequences

- It works for folders without Git too.
- On disks where files can share their space, a copy takes hardly any. On others it takes as much as the files.
- Bringing changes back is a step of its own, which names conflicts.

## Alternatives considered

**A worktree of the user's repository.** Not chosen: agents would need to write into the folder of that repository.
