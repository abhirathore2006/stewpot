"""Shared helpers: puts the package on sys.path and builds valid events."""

import asyncio
import os
import sys
import time

sys.path.insert(0, os.path.abspath(os.path.join(os.path.dirname(__file__), "..")))

SID = "0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b"
_seq = [0]


def ev(kind, **extra):
    """An event with a valid envelope."""
    _seq[0] += 1
    e = {"session_id": SID, "seq": _seq[0], "ts": "2026-12-24T10:00:00.000Z", "provenance": "system"}
    e.update(extra)
    e.update(kind)
    return e


def session_info(**overrides):
    info = {
        "session_id": SID,
        "workspace": "/tmp/ws",
        "mode": "manual",
        "model": "fake/model",
        "state": "idle",
        "created_at": "2026-12-24T10:00:00.000Z",
        "last_seq": 1,
    }
    info.update(overrides)
    return info


async def until(cond, timeout=2.0):
    start = time.monotonic()
    while not cond():
        if time.monotonic() - start > timeout:
            raise AssertionError("timed out waiting")
        await asyncio.sleep(0.005)
