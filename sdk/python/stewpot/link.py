"""A connection that makes itself anew when it is lost (CLD-8, CLD-19).

Events go on after the last one seen. A call whose answer was lost is sent again only
when that cannot do anything twice: it changes nothing, sets something to a value, or
carries an idempotency key.
"""

from __future__ import annotations

import asyncio
import time
import uuid
from collections import OrderedDict
from typing import Any, Awaitable, Callable, Dict, List, Optional, Set

from ._generated import METHODS, Event, InitializeResult
from .errors import StewpotError, TransportError
from .router import EventRouter
from .rpc import CloseHandler, NotificationHandler, RpcConnection
from .transport import Transport

ANSWER = 20.0
SLOWEST_RETRY = 10.0
#: How long after a new connection a session may still be on its way back into a restarted service.
REOPENING = 15.0
BEGUN = 60.0

#: Calls that may be sent twice: they change nothing, or a second one finds the work done.
REPEATABLE = frozenset([
    "session/resume", "session/close", "session/set_model", "session/set_reviewer", "turn/interrupt", "approval/respond",
    "question/respond", "mode/set", "tool/register", "tool/result", "hook/register", "hook/unregister", "hook/result", "program/serve", "inbox/seen",
    "agent/set_lead", "agent/set_limits",
    "agent/pause", "agent/resume", "agent/stop", "agent/pause_all", "artifact/unpublish",
])

Dial = Callable[[], Awaitable[Transport]]
Hello = Callable[[RpcConnection], Awaitable[InitializeResult]]
#: Told ``"lost"`` and ``"back"``.
LinkHandler = Callable[[str], None]


def _unknown_outcome() -> StewpotError:
    return StewpotError(
        "unavailable",
        "the connection dropped before the answer came, so this may or may not have happened. Check before you repeat it",
        retryable=False,
    )


class _Lost(Exception):
    """The call was lost with its connection. ``sent`` is false when it never left."""

    def __init__(self, sent: bool) -> None:
        super().__init__("lost")
        self.sent = sent


class _Sub:
    def __init__(self, key: str, session: str, last: int) -> None:
        self.key, self.session = key, session
        #: The last stored event passed on.
        self.last = last


class _Up:
    def __init__(self, rpc: RpcConnection, router: EventRouter, first: bool) -> None:
        self.rpc, self.router, self.first = rpc, router, first
        self.since = time.monotonic()


class LinkConnection:
    """Has the methods of :class:`RpcConnection`, over as many connections as it takes."""

    def __init__(self, dial: Dial, hello: Hello, on_notification: NotificationHandler, *,
                 give_up: float = 600.0, on_link: Optional[LinkHandler] = None) -> None:
        self._dial, self._hello, self._on_notification = dial, hello, on_notification
        self._give_up, self._on_link = give_up, on_link
        #: What the server said when it was last connected.
        self.info: Optional[InitializeResult] = None
        self._up: Optional[_Up] = None
        self._closed_with: Optional[BaseException] = None
        self._close_requested = False
        self._close_handlers: List[CloseHandler] = []
        self._waiting: Set["asyncio.Future[None]"] = set()
        self._subs: Dict[str, _Sub] = {}
        self._next_sub = 1
        # Turns that are in the log for sure.
        self._begun: "OrderedDict[str, None]" = OrderedDict()
        self._tasks: Set["asyncio.Task[Any]"] = set()

    async def open(self) -> None:
        """Connect. A server that cannot be reached the first time is an error at once."""
        await self._connect(first=True)

    @property
    def is_closed(self) -> bool:
        return self._closed_with is not None

    @property
    def connected(self) -> bool:
        """True while the server can be reached."""
        return self._up is not None

    @property
    def since(self) -> Optional[float]:
        """When the current connection was made (``time.monotonic``), or ``None`` without one."""
        return self._up.since if self._up is not None else None

    @property
    def reopening(self) -> bool:
        """Whether events may be about things that were settled while nobody was connected."""
        up = self._up
        return up is not None and not up.first and time.monotonic() - up.since < REOPENING

    def on_close(self, fn: CloseHandler) -> None:
        if self._closed_with is not None:
            fn(None if self._close_requested else self._closed_with)
        else:
            self._close_handlers.append(fn)

    async def close(self) -> None:
        self._close_requested = True
        up = self._up
        self._closed(TransportError("connection closed"))
        for t in self._tasks - {asyncio.current_task()}:
            t.cancel()
        if up is not None:
            await up.rpc.close()

    async def request(self, method: str, params: Any = None) -> Any:
        """Call a method, through lost connections and restarts of the service."""
        p: Dict[str, Any] = dict(params or {})
        until = time.monotonic() + self._give_up
        sent = False
        while True:
            up = await self._connection(until, sent)
            # An older service does not know the key, and would do it twice.
            info = self.info or {}
            keyed = method in ("turn/send", "session/create") or method in (info.get("keyed_methods") or ())
            again = keyed or method in REPEATABLE or (method in METHODS and METHODS[method].scope == "read_events")
            if sent and not again:
                raise _unknown_outcome()
            if keyed and not p.get("idempotency_key"):
                p["idempotency_key"] = str(uuid.uuid4())
            try:
                if method == "events/subscribe":
                    return await self._subscribe(up, p)
                v = await self._send(up, method, p)
                # Accepted is not begun: a service that dies in between forgets the turn. Then
                # it is sent again, with the same key.
                if method == "turn/send" and not await self._has_begun(up, p.get("session_id"), v["turn_id"]):
                    continue
                return v
            except _Lost as e:
                sent = sent or e.sent
                if not e.sent:
                    await asyncio.sleep(0.1)
                elif not again:
                    raise _unknown_outcome() from None
            except StewpotError as e:
                wait = self._pause(method, e, until)
                if wait is None:
                    raise
                await asyncio.sleep(wait)

    def drop(self, key: str) -> None:
        """Stop a subscription."""
        self._subs.pop(key, None)

    # ---------------------------------------------------------------- internals

    def _pause(self, method: str, e: StewpotError, until: float) -> Optional[float]:
        """How long to wait before a refused call is sent again, or ``None`` to pass the refusal on."""
        if time.monotonic() > until:
            return None
        # Not taken on at all.
        if e.code == "rate_limited":
            return min(max((e.retry_after_ms or 500) / 1000, 0.05), 5.0)
        # The service is stopping, and will be back.
        if e.code == "unavailable" and method == "turn/send" and self._closed_with is None:
            return 0.5
        # A restarted service asks again after a moment, under the same ID.
        if e.code == "not_found" and method.endswith("/respond") and self.reopening:
            return 0.3
        return None

    def _spawn(self, coro: Any) -> None:
        task = asyncio.ensure_future(coro)
        self._tasks.add(task)
        task.add_done_callback(self._tasks.discard)

    def _changed(self) -> None:
        waiting, self._waiting = self._waiting, set()
        for f in waiting:
            if not f.done():
                f.set_result(None)

    async def _change(self, until: float) -> None:
        """Until something changes, or the time comes."""
        f: "asyncio.Future[None]" = asyncio.get_running_loop().create_future()
        self._waiting.add(f)
        try:
            await asyncio.wait_for(f, max(until - time.monotonic(), 0))
        except asyncio.TimeoutError:
            pass
        finally:
            self._waiting.discard(f)

    async def _connection(self, until: float, sent: bool) -> _Up:
        while True:
            if self._closed_with is not None:
                raise self._closed_with
            if self._up is not None:
                return self._up
            if time.monotonic() >= until:
                raise _unknown_outcome() if sent else TransportError("not connected, so nothing was sent")
            await self._change(until)

    async def _send(self, up: _Up, method: str, params: Any) -> Any:
        try:
            return await up.rpc.request(method, params)
        except TransportError:
            # Still open: the socket is about to close, and took nothing.
            raise _Lost(up.rpc.is_closed) from None

    async def _subscribe(self, up: _Up, params: Dict[str, Any]) -> Dict[str, str]:
        sub = _Sub(f"link-{self._next_sub}", str(params.get("session_id")), int(params.get("from_seq", 1)) - 1)
        self._next_sub += 1
        self._subs[sub.key] = sub
        try:
            await self._follow(up, sub)
        except _Lost:
            pass  # The next connection renews it.
        except BaseException:
            self._subs.pop(sub.key, None)
            raise
        return {"subscription": sub.key}

    async def _follow(self, up: _Up, sub: _Sub) -> None:
        r = await self._send(up, "events/subscribe", {"session_id": sub.session, "from_seq": sub.last + 1})

        def sink(e: Event) -> None:
            # A connection that was given up may still have some to say.
            if self._up is up:
                self._pass(sub, e)

        up.router.register(r["subscription"], sink)

    def _pass(self, sub: _Sub, event: Event) -> None:
        if sub.key not in self._subs:
            return
        if not event.get("ephemeral"):
            if event["seq"] <= sub.last:
                return
            sub.last = event["seq"]
        if event["type"] == "session.closed":
            self._subs.pop(sub.key, None)
        self._on_notification("event", {"subscription": sub.key, "event": event})
        turn = event.get("turn_id")
        if event["type"] == "turn.started" and turn:
            self._begun[turn] = None
            if len(self._begun) > 64:
                self._begun.popitem(last=False)
            self._changed()

    async def _has_begun(self, up: _Up, session: Any, turn: str) -> bool:
        """Wait until a turn is in the log. False when the connection was lost first."""
        until = time.monotonic() + BEGUN  # A hook may take its time over the prompt.
        while self._closed_with is None and time.monotonic() < until:
            if turn in self._begun or not any(s.session == session for s in self._subs.values()):
                return True
            if self._up is not up:
                return False
            await self._change(until)
        return True

    async def _connect(self, *, first: bool) -> None:
        transport = await self._dial()
        router = EventRouter()

        def notified(method: str, params: Any) -> None:
            if method == "event":
                router.dispatch(params)
            elif method.startswith("program."):
                self._on_notification(method, params)

        rpc = RpcConnection(transport, notified)
        try:
            self.info = await asyncio.wait_for(self._hello(rpc), ANSWER)
        except asyncio.TimeoutError:
            await rpc.close()
            raise TransportError("the server does not answer") from None
        except BaseException:
            await rpc.close()
            raise
        if self._closed_with is not None:
            await rpc.close()
            raise self._closed_with
        up = self._up = _Up(rpc, router, first)
        rpc.on_close(lambda _: self._lost(up))
        for s in list(self._subs.values()):
            self._spawn(self._renew(up, s))
        self._changed()

    async def _renew(self, up: _Up, sub: _Sub) -> None:
        """Go on with a subscription after its last event."""
        for _ in range(15):
            try:
                return await self._follow(up, sub)
            except _Lost:
                return
            except StewpotError as e:
                if self._up is not up or sub.key not in self._subs:
                    return
                if e.code in ("not_found", "forbidden"):
                    break
                # It may still be opening after a restart.
                await asyncio.sleep(1)
        self._subs.pop(sub.key, None)
        self._on_notification("subscription.failed", {"subscription": sub.key})
        self._changed()

    def _lost(self, up: _Up) -> None:
        if self._up is not up or self._closed_with is not None:
            return
        self._up = None
        self._spawn(up.rpc.close())
        self._changed()
        self._tell("lost")
        self._spawn(self._keep())

    def _tell(self, state: str) -> None:
        if self._on_link is not None:
            self._on_link(state)

    async def _keep(self) -> None:
        start, pause = time.monotonic(), 0.25
        while self._closed_with is None:
            await asyncio.sleep(pause)
            pause = min(pause * 2, SLOWEST_RETRY)
            try:
                await self._connect(first=False)
            except StewpotError as e:
                if e.code in ("unauthenticated", "version_mismatch"):
                    self._closed(e)
                elif time.monotonic() - start > self._give_up:
                    self._closed(TransportError(f"the server could not be reached again: {e.message}"))
            else:
                self._tell("back")
                return

    def _closed(self, error: BaseException) -> None:
        if self._closed_with is not None:
            return
        self._closed_with = error
        self._up = None
        self._changed()
        handlers, self._close_handlers = self._close_handlers, []
        for fn in handlers:
            fn(None if self._close_requested else error)
