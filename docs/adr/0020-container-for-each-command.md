# 20. A container for each command, as a choice

**Status:** accepted  
**Date:** 2026-12-29  
**Source:** commit 94941d2, `crates/stewpot-sandbox/src/container.rs`

## Context

The sandbox of the system shares the kernel of the computer. With a runtime such as gVisor or Kata, the kernel that a command talks to is another one.

## Decision

`[sandbox.container]` runs each command in a container of its own, with Docker or Podman. The user can name the runtime.

## Consequences

- The command sees the files of the image, and the places it may use.
- It gets no network, or all of it. A container is not held to some hosts, so a command that may reach only some is not started.
- Stewpot does not load the image.

## Alternatives considered

None is recorded.
