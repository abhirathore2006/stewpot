"""What the web app shows of a session, worked out from its events."""

from __future__ import annotations

import re
from dataclasses import dataclass, field
from datetime import datetime, timezone
from typing import Any, Dict, Iterable, List, Mapping, Optional, Tuple


@dataclass
class FoldedTurn:
    """A turn, as the apps show it: what was asked, what was done, and the answer."""

    turn_id: str
    #: ``working``, or why it ended: ``end_turn``, ``interrupted``, ``budget``, ``error`` and so on.
    state: str
    #: What started it.
    asked: str
    started_at: str
    #: What the agent said last.
    answer: Optional[str] = None
    #: From its start to its end.
    ms: Optional[int] = None
    #: IDs of its calls, in order.
    calls: List[str] = field(default_factory=list)
    #: Files it changed, with the lines that were ``added`` and ``removed``.
    files: Dict[str, Dict[str, int]] = field(default_factory=dict)


@dataclass
class FoldedCall:
    """A tool call. What the log does not say is ``None``, and never made up."""

    call_id: str
    turn_id: Optional[str]
    tool: str
    input: Any
    #: ``asked``, ``running``, how it ended (``ok``, ``error``, ``rejected``, …), or ``unknown`` when the
    #: turn ended before it.
    state: str = "asked"
    started_at: Optional[str] = None
    #: How long it ran.
    ms: Optional[int] = None
    #: How long somebody took to allow or refuse it.
    waited_ms: Optional[int] = None
    #: Who or what decided on it last, and how: ``decision``, ``source``, ``rule`` and ``reason``.
    decided: Optional[Dict[str, Any]] = None
    added: int = 0
    removed: int = 0
    output: Optional[str] = None


@dataclass
class FoldedModelCall:
    """A call of a model."""

    turn_id: Optional[str]
    #: ``provider/model``.
    model: str
    #: ``turn``, or what else needed a model, such as ``review``.
    purpose: str
    started_at: str
    ms: int
    #: Tokens and cost of this call alone.
    usage: Mapping[str, Any]


@dataclass
class Waiting:
    """Something that waits for a person."""

    #: ``approval`` or ``question``.
    kind: str
    #: To answer with ``session.approvals.respond`` or ``session.questions.respond``.
    request_id: str
    call_id: Optional[str]
    #: What is asked, on one line.
    text: str
    since: str


@dataclass
class Activity:
    """What a session did, and whom it waits for."""

    turns: List[FoldedTurn] = field(default_factory=list)
    calls: List[FoldedCall] = field(default_factory=list)
    model_calls: List[FoldedModelCall] = field(default_factory=list)
    waiting: List[Waiting] = field(default_factory=list)
    #: All of the session so far.
    usage: Optional[Mapping[str, Any]] = None


class ActivityFolder:
    """Works out from the events of a session what the web app shows of it.

    That is turns, calls with their time, model calls with tokens and cost, and what waits for a person.
    Feed it every event of one session, in order.
    """

    def __init__(self) -> None:
        self.activity = Activity()
        self._turns: Dict[str, FoldedTurn] = {}
        self._calls: Dict[str, FoldedCall] = {}
        self._waits: Dict[str, str] = {}

    def push(self, event: Mapping[str, Any]) -> None:
        a, e, kind = self.activity, event, event.get("type")
        turn_id, call_id = e.get("turn_id"), e.get("call_id")
        turn = self._turns.get(turn_id) if turn_id else None
        call = self._calls.get(call_id) if call_id else None
        if kind == "turn.started":
            if turn_id:
                self._turns[turn_id] = FoldedTurn(turn_id, "working", e["text"], e["ts"])
                a.turns.append(self._turns[turn_id])
        elif kind == "turn.finished" and turn is not None:
            turn.state = e["reason"]
            turn.ms = _between(turn.started_at, e["ts"])
            # A call that was cut off has no end of its own, and nobody has to answer for it any more.
            for c in (self._calls[i] for i in turn.calls):
                if c.state in ("asked", "running"):
                    c.state = "unknown"
            a.waiting = [w for w in a.waiting if w.call_id is None or w.call_id not in turn.calls]
        elif kind == "model.message":
            text = "".join(b.get("text", "") for b in e["message"].get("content") or [] if b.get("type") == "text")
            if turn is not None and text.strip():
                turn.answer = text
        elif kind == "usage.updated":
            a.usage = e["total"]
            m = e.get("model_call")
            if m:
                a.model_calls.append(
                    FoldedModelCall(turn_id, f"{m['provider']}/{m['model']}", m["purpose"], m["started"], m["duration_ms"], e["call"])
                )
        elif kind == "tool.requested" and call_id and call is None:
            c = self._calls[call_id] = FoldedCall(call_id, turn_id, e["tool"], e.get("input"))
            a.calls.append(c)
            if turn is not None:
                turn.calls.append(call_id)
        elif kind == "tool.started" and call is not None:
            call.state, call.started_at = "running", e["ts"]
        elif kind == "tool.finished" and call is not None:
            call.state, call.output = e["outcome"], e["output"]
            # Without a start in the log, the time that was measured tells how long it was.
            if e["outcome"] != "rejected":
                call.ms = e["duration_ms"] or (_between(call.started_at, e["ts"]) if call.started_at else None)
        elif kind == "file.changed":
            added, removed = _count_diff(e["change"]["diff"])
            if call is not None:
                call.added, call.removed = call.added + added, call.removed + removed
            if turn is not None:
                f = turn.files.setdefault(e["change"]["path"], {"added": 0, "removed": 0})
                f["added"] += added
                f["removed"] += removed
        elif kind == "policy.decided" and call is not None:
            call.decided = {"decision": e["decision"], "source": e["source"], "rule": e.get("rule"), "reason": e["reason"]}
        elif kind == "approval.requested":
            self._wait("approval", e, e["summary"])
        elif kind == "question.requested":
            self._wait("question", e, e["question"])
        elif kind in ("approval.resolved", "question.resolved"):
            since = self._waits.get(e["request_id"])
            if call is not None and since and kind == "approval.resolved":
                call.waited_ms = _between(since, e["ts"])
            a.waiting = [w for w in a.waiting if w.request_id != e["request_id"]]

    def _wait(self, kind: str, e: Mapping[str, Any], text: str) -> None:
        # A restarted service asks again under the same ID.
        rid = e["request_id"]
        since = self._waits.setdefault(rid, e["ts"])
        self.activity.waiting = [w for w in self.activity.waiting if w.request_id != rid]
        self.activity.waiting.append(Waiting(kind, rid, e.get("call_id"), text, since))


def fold_activity(events: Iterable[Mapping[str, Any]]) -> Activity:
    """What the events of a session come to."""
    f = ActivityFolder()
    for e in events:
        f.push(e)
    return f.activity


def _time(ts: str) -> Optional[datetime]:
    # Python before 3.11 reads neither a `Z` nor any number of digits.
    m = re.match(r"^(\d{4}-\d\d-\d\d[Tt]\d\d:\d\d:\d\d)(?:\.(\d+))?([Zz]|[+-]\d\d:\d\d)$", ts)
    if m is None:
        return None
    zone = "+00:00" if m[3] in "Zz" else m[3]
    # Whole milliseconds, as in the other SDKs.
    return datetime.fromisoformat(f"{m[1].upper()}.{(m[2] or '0')[:3]:0<3}{zone}").astimezone(timezone.utc)


def _between(start: str, end: str) -> Optional[int]:
    a, b = _time(start), _time(end)
    return None if a is None or b is None else round((b - a).total_seconds() * 1000)


def _count_diff(diff: str) -> Tuple[int, int]:
    """Lines that a unified diff adds and removes."""
    added = removed = 0
    inside = False
    for line in diff.split("\n"):
        if line.startswith("@@"):
            inside = True
        elif inside and line.startswith("+"):
            added += 1
        elif inside and line.startswith("-"):
            removed += 1
    return added, removed
