# 3. The SDKs' types come from one schema

**Status:** accepted  
**Date:** 2026-12-24  
**Source:** commit 27af59b, docs/requirements.md

## Context

There are SDKs for TypeScript, Python and Rust, and one protocol.

## Decision

`stewpot-protocol` defines each method, event and type. The JSON Schema is made from it, and the types of the TypeScript and Python SDKs are made from the schema only.

## Consequences

- After a change to the protocol, `cargo xtask schema` and `cargo xtask sdk` have to run. CI refuses files that are out of date.
- The command line is built on the same client as the SDKs and uses no private call.

## Alternatives considered

None is recorded.
