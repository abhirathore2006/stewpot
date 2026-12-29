# 4. A session of an SDK loads no settings that its caller did not name

**Status:** accepted  
**Date:** 2026-12-21  
**Source:** docs/requirements.md

## Context

A program that uses an SDK runs on computers whose users have settings, instructions and plugins of their own.

## Decision

A session of an SDK loads no settings from its surroundings unless the caller names a source, such as a folder.

## Consequences

- Definitions of servers, credentials and paths that the caller did not supply are not returned to it.
- What the administrator forbids holds all the same.
- Plugins, instructions and tools of the user are there only when the caller names them.

## Alternatives considered

None is recorded.
