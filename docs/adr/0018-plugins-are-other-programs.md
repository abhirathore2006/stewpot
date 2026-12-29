# 18. Plugins are data, programs and pages, never code inside Stewpot

**Status:** accepted  
**Date:** 2026-12-28  
**Source:** commit 1ef6e68, docs/extensions.md

## Context

Plugins should be able to extend nearly everything, whoever wrote them.

## Decision

A plugin is a folder with a manifest. Its parts are text that Stewpot reads, programs that run in the sandbox, or pages in a frame of their own. No code of a plugin runs inside Stewpot.

## Consequences

- A plugin can make things stricter, never looser. It cannot allow a call or answer an approval.
- What it may do is declared, shown at the install, and enforced. An approval is for exact content.
- The reviewer, the storage, the sandbox, the policy and the log stay closed to plugins, because they are what holds plugins.
- Who wants code inside Stewpot builds a program with the Rust SDK.

## Alternatives considered

Permissions for `artifacts` and `schedules` were planned for programs and left out: a panel shows what a plugin has to show, and a program that goes on running has a clock of its own.
