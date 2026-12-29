# 12. The desktop app uses Tauri

**Status:** accepted  
**Date:** 2026-12-27  
**Source:** commit 58f897b, docs/desktop.md in earlier versions

## Context

The desktop app shows the web app in a window, and adds what a browser tab cannot do.

## Decision

It is built with Tauri 2, which is written in Rust and uses the web view of the system. It is a workspace of its own, so that ordinary builds stay as they were.

## Consequences

- The app is about 16 MB, and brings no browser whose security fixes Stewpot would have to ship.
- Commands of the app are refused unless a window and an address may use them. The window with a Stewpot may use none.
- Pages are drawn by WebKit, in the version that the system has.

## Alternatives considered

An app that brings its own browser. Not chosen: its size, and its security fixes.
