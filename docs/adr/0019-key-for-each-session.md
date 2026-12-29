# 19. Encrypted sessions have a key each

**Status:** accepted  
**Date:** 2026-12-29  
**Source:** commit f6d3448, `crates/stewpot-core/src/store/sealed.rs`

## Context

A deleted session can live on in a backup of the database, in an old version in object storage, or in a block on the disk.

## Decision

With `encrypt = true`, each new session gets a key of its own. The keys are files on this computer and never go into the store. Deleting a session deletes its key.

## Consequences

- What is left of a deleted session is of no use to anybody.
- A session is encrypted from its first entry or never.
- It does not protect from somebody who can read the user's files, as the keys are there too.

## Alternatives considered

None is recorded.
