# 22. Programs of plugins can be WebAssembly

**Status:** accepted  
**Date:** 2026-12-29  
**Source:** commit 49fe8c6, `crates/stewpot-core/src/wasm.rs`, `crates/stewpot-wasm/src/lib.rs`

## Context

A program of a plugin is held by the sandbox of the system alone.

## Decision

Stewpot itself runs a command whose file ends in `.wasm`, in a process of its own that is in the sandbox too. The program has only what it was given.

## Consequences

- A mistake in one of the two walls opens nothing.
- Such a program has no network and cannot start other programs.
- Modules for WASI 0.1 and components for WASI 0.2 work.

## Alternatives considered

None is recorded.
