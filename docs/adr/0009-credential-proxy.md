# 9. Commands use stored credentials without having them

**Status:** accepted  
**Date:** 2026-12-26  
**Source:** commit a98f6df, `crates/stewpot-core/src/credentials.rs`

## Context

A command that has a key can print it, store it or send it anywhere.

## Decision

The user stores a credential for exact hosts. Each command gets a proxy of its own, which ends TLS for these hosts with an authority made for this one command, checks the request, and sends a new one with the value in it.

## Consequences

- The first use in a session asks the user. Each use is recorded, without the value.
- No trust store of the system or the user is changed.
- A program that has a trust store of its own, such as one in Java, does not accept the authority and cannot use a credential this way.

## Alternatives considered

**A plain `http://` address at the proxy, which turns it into TLS.** It needs no certificates. Not chosen: a wrong setting there sends a request unencrypted. With a certificate, a program that does not take part fails.
