# 16. Stewpot reads the text of PDFs itself, with limits

**Status:** accepted  
**Date:** 2026-12-27  
**Source:** commit 96acfe6, `crates/stewpot-media/src/pdf.rs`

## Context

A PDF from a stranger is hostile input, and only its words are needed.

## Decision

`stewpot-media` has a small reader without `unsafe`. It has a budget for bytes, values and text, and stops when one is used up. It reads the file from front to back and not by the table of contents of the file, which can be wrong or lie.

## Consequences

- It does less than a full reader, and says when it stopped.
- Where the table names another object than was read, that is said, because the model's own reader may go by it.

## Alternatives considered

None is recorded.
