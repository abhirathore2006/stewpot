# 13. Other agents work inside sessions of Stewpot

**Status:** accepted  
**Date:** 2026-12-27  
**Source:** commits 788da35 and 7edc2f6, `crates/stewpot-core/src/external_agents.rs`

## Context

Other agents, such as Codex, should be able to do work for Stewpot.

## Decision

An external agent is a session whose model is `external/NAME`. The program does the work in place of a model, and speaks ACP or A2A. So it is started, stopped, limited and shown like each other session.

## Consequences

- What it asks for goes through the same rules as a tool call.
- What it does by itself nobody sees before it happens. For that there is the sandbox, and an own copy of the project unless the user says otherwise. Without a sandbox that holds it does not start, unless the user turned that off for this one agent.

## Alternatives considered

None is recorded.
