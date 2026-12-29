# 7. Large things may go to object storage, and logs never do

**Status:** accepted  
**Date:** 2026-12-26  
**Source:** commit 44792fe, `crates/stewpot-core/src/store/split.rs`

## Context

Artifacts and checkpoints can be large. Logs and locks need one writer, an order, and locks that end with their holder.

## Decision

The main store, files or Postgres, keeps logs, locks and small records. A large record becomes an object with a name of its own that is never written twice. The main store keeps a note of its place, length and hash.

## Consequences

- Replacing the note replaces the record. A reader sees the old bytes or the new ones, never half an upload.

## Alternatives considered

**Everything in object storage.** Not chosen: it does not promise one writer, order, or locks that end with their holder.
