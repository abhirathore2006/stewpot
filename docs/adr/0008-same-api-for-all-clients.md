# 8. Every client uses the same protocol

**Status:** accepted  
**Date:** 2026-12-26  
**Source:** commit fbec7cf, `crates/stewpot-server/src/web.rs`, docs/cloud-capabilities.md

## Context

Stewpot has a command line, a terminal interface, a web app, a desktop app and SDKs.

## Decision

All use the public protocol. The web app is part of the binary and talks over a WebSocket on its own address.

## Consequences

- What the web app can do, an SDK can do.
- Exceptions are on purpose and need a person: signing in, changing settings, making a commit and pushing it. No method of the protocol does these.
- Browsers send cookies along with requests of other sites. So each request is checked for its host, and the WebSocket and each POST for its origin.

## Alternatives considered

None is recorded.
