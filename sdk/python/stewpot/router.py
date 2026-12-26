"""Hands events to the subscription they belong to."""

from __future__ import annotations

from typing import Any, Callable, Dict, List, Set, cast

from ._generated import EVENT_TYPES, Event

_KNOWN_EVENTS = frozenset(EVENT_TYPES)


class EventRouter:
    """Routes ``event`` notifications to subscriptions.

    Events for a subscription that is not registered yet are held until it is:
    the core may send events before the client has read the subscribe response.
    """

    MAX_EARLY = 10_000

    def __init__(self) -> None:
        self._sinks: Dict[str, Callable[[Event], None]] = {}
        self._early: Dict[str, List[Event]] = {}
        self._dropped: Set[str] = set()

    def register(self, subscription: str, sink: Callable[[Event], None]) -> None:
        self._sinks[subscription] = sink
        for e in self._early.pop(subscription, []):
            sink(e)

    def unregister(self, subscription: str) -> None:
        """Stop delivering; later events for the subscription are discarded."""
        self._sinks.pop(subscription, None)
        self._early.pop(subscription, None)
        self._dropped.add(subscription)

    def dispatch(self, params: Any) -> None:
        """Deliver one notification's params. Unknown event types are skipped (PROTO-4)."""
        if not isinstance(params, dict):
            return
        sub, event = params.get("subscription"), params.get("event")
        if not isinstance(sub, str) or not isinstance(event, dict) or event.get("type") not in _KNOWN_EVENTS:
            return
        sink = self._sinks.get(sub)
        if sink is not None:
            sink(cast(Event, event))
        elif sub not in self._dropped:
            held = self._early.setdefault(sub, [])
            if len(held) < self.MAX_EARLY:
                held.append(cast(Event, event))
