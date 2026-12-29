# 14. Commits are made in a repository of Stewpot's own

**Status:** accepted  
**Date:** 2026-12-27  
**Source:** commits a759224 and e131469, `crates/stewpot-core/src/review/commit.rs`

## Context

Git runs programs that a repository names: hooks, filters, `core.fsmonitor`, credential helpers. An agent may have written them.

## Decision

Git never works in the project's repository when a person commits from a review. It gets a new one for each commit, with some plain settings, and borrows the objects. It runs in the sandbox without network.

## Consequences

- Hooks, such as `pre-commit`, do not run for such a commit, and it is not signed.
- Only a person can commit or push. No tool and no method of the protocol leads there.
- For a push, Git and `gh` need the user's sign-in. They run outside the sandbox, and are kept away from everything of the project but its objects.

## Alternatives considered

None is recorded.
