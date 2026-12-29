# 21. The work board stops when too much waits for review

**Status:** accepted  
**Date:** 2026-12-29  
**Source:** commit a98b867, docs/work-board.md

## Context

A queue lets agents make more than people can review. Results then pile up, or are approved without a look.

## Decision

The board has a limit for tasks in review. When it is full, nothing new starts. The state of a card comes from its session, and a card gets to Done when a person accepts the work.

## Consequences

- Nobody moves a card to say how it stands, so cards do not get stale.
- Agents can suggest tasks. Only a person puts one in the queue.
- Each task has an own copy, a budget for a day holds, and three failures in a row pause the queue.

## Alternatives considered

Points, sprints, assignees and a sync with GitHub, Linear or Jira are left out. A team that has a tracker keeps it, and a webhook or a plugin can bring its issues in.
