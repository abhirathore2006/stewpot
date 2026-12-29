# 1. Build the harness from scratch, in Rust

**Status:** accepted  
**Date:** 2026-12-21  
**Source:** docs/requirements.md

## Context

Stewpot could start from an existing agent or from nothing. Rattle, a proof-carrying language published on 17 December 2026, was also looked at.

## Decision

The harness is built from scratch and not as a fork. It is written in Rust. Effort for verification goes into one small policy crate.

## Consequences

- The policy crate stays within a part of Rust that Rattle can express, so that this one crate can move later.
- Verification says nothing about models, the code for input and output, or the sandboxes. Those rely on tests and review.

## Alternatives considered

**Rattle for everything.** Not chosen: it targets x86-64 Linux only, its standard library cannot start a process, it has no package manager, and it is a research preview with known holes.

The record names no reason against a fork.
