# 5. A project's settings can mostly make things stricter

**Status:** accepted  
**Date:** 2026-12-24  
**Source:** docs/requirements.md, `Loader::load_file` in `crates/stewpot-core/src/config.rs`

## Context

A project's settings come from whoever wrote the project.

## Decision

They count only after the user trusts the folder. Then they can add deny rules and lower limits. They cannot choose the model or the reviewer, widen the sandbox, turn features on, or choose auto mode.

## Consequences

- `stewpot config show` lists what was left out, with the reason.
- A trusted project can still add allow rules, hooks and servers. The question about trust says so, and an administrator can lock these settings.

## Alternatives considered

None is recorded.
