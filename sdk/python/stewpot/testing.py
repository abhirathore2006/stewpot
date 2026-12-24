"""Test kit (SDK-9): a scripted fake model for the real core, an in-memory
transport, a fake core for unit tests, and recorded-session replay."""

from __future__ import annotations

import asyncio
import inspect
import json
import tempfile
from pathlib import Path
from typing import Any, AsyncIterable, Callable, Dict, List, Mapping, Optional, Sequence, Tuple, Union

from ._generated import PROTOCOL_VERSION, Event, SessionInfo
from .client import ApprovalHandler, Stewpot
from .errors import TransportError

# ---------------------------------------------------------------- fake model


def fake_model_script(steps: Sequence[Mapping[str, Any]], *, dir: Optional[Union[str, Path]] = None) -> str:
    """Write a fake-model script and return its path, for ``Stewpot.spawn(fake_model=path)``.

    Each step is one model response::

        {"text": "...", "thinking": "optional",
         "tool_calls": [{"id": "optional", "name": "core.read", "input": {"path": "README.md"}}],
         "stop_reason": "end_turn" | "tool_use"}
    """
    folder = Path(dir) if dir is not None else Path(tempfile.mkdtemp(prefix="stewpot-fake-model-"))
    path = folder / "fake-model.json"
    path.write_text(json.dumps({"steps": [dict(s) for s in steps]}, indent=2))
    return str(path)


# ---------------------------------------------------------------- in-memory transport


class MemoryTransport:
    """The client end of an in-memory pipe; the far end is a :class:`MemoryPeer`."""

    def __init__(self) -> None:
        self._inbox: "asyncio.Queue[Optional[str]]" = asyncio.Queue()
        self.peer = MemoryPeer(self)
        self.open = True

    async def send(self, message: str) -> None:
        if not self.open:
            raise TransportError("closed")
        msg = json.loads(message)
        self.peer.sent.append(msg)
        if self.peer.on_message is not None:
            asyncio.get_running_loop().call_soon(self.peer.on_message, msg)

    async def receive(self) -> Optional[str]:
        return await self._inbox.get()

    async def close(self) -> None:
        self.peer.disconnect()


class MemoryPeer:
    """What a fake core sees: messages the client sent, and a way to reply."""

    def __init__(self, transport: MemoryTransport) -> None:
        self._transport = transport
        #: Messages the client sent, parsed.
        self.sent: List[Dict[str, Any]] = []
        #: Called for each message the client sends.
        self.on_message: Optional[Callable[[Dict[str, Any]], None]] = None

    def push(self, message: Union[str, Mapping[str, Any]]) -> None:
        """Deliver a message to the client. Strings are sent verbatim."""
        self._transport._inbox.put_nowait(message if isinstance(message, str) else json.dumps(message))

    def disconnect(self) -> None:
        """Simulate the core going away."""
        if self._transport.open:
            self._transport.open = False
            self._transport._inbox.put_nowait(None)


# ---------------------------------------------------------------- fake core


class FakeRpcError(Exception):
    """Raise from a :class:`FakeCore` handler to answer with a JSON-RPC error."""

    def __init__(self, code: int, stable_code: str, message: str, retryable: bool = False) -> None:
        super().__init__(message)
        self.code = code
        self.stable_code = stable_code
        self.retryable = retryable


Handler = Callable[[Any], Any]


class FakeCore:
    """A scriptable stand-in for the core. Register handlers, then :meth:`emit` events.

    Construct it inside a running event loop.
    """

    def __init__(self) -> None:
        self.transport = MemoryTransport()
        self.peer = self.transport.peer
        self.peer.on_message = self._receive
        self._handlers: Dict[str, Handler] = {}
        self._next_sub = 1
        #: Subscriptions opened: ID to ``{"session_id", "from_seq"}``.
        self.subscriptions: Dict[str, Dict[str, Any]] = {}
        #: Every request received, in order, as ``(method, params)``.
        self.requests: List[Tuple[str, Any]] = []
        self._tasks: "set[asyncio.Task[Any]]" = set()
        self.on("initialize", lambda p: {
            "protocol_version": PROTOCOL_VERSION,
            "server": {"name": "stewpot", "version": "0.0.0-fake", "channel": "nightly"},
            "scopes": ["administer"],
            "flags": [],
            "methods": [],
            "client_id": "fake-client",
        })
        self.on("events/subscribe", self._subscribe)

    def on(self, method: str, handler: Handler) -> "FakeCore":
        """Answer ``method`` with ``handler(params)`` (sync or async), or its :class:`FakeRpcError`."""
        self._handlers[method] = handler
        return self

    async def connect(self, *, on_approval: Optional[ApprovalHandler] = None, client_name: Optional[str] = None) -> Stewpot:
        """Connect a client to this fake core."""
        return await Stewpot.open(self.transport, on_approval=on_approval, client_name=client_name)

    def emit(self, event: Mapping[str, Any], subscription: Optional[str] = None) -> None:
        """Send an event to every subscription of its session, or to one subscription."""
        subs = [subscription] if subscription else [
            sid for sid, s in self.subscriptions.items() if s["session_id"] == event.get("session_id")
        ]
        for sub in subs:
            self.peer.push({"jsonrpc": "2.0", "method": "event", "params": {"subscription": sub, "event": dict(event)}})

    def calls(self, method: str) -> List[Any]:
        """Params of every request received for ``method``."""
        return [p for m, p in self.requests if m == method]

    def _subscribe(self, p: Mapping[str, Any]) -> Dict[str, str]:
        sub = f"sub-{self._next_sub}"
        self._next_sub += 1
        self.subscriptions[sub] = {"session_id": p["session_id"], "from_seq": p.get("from_seq", 1)}
        return {"subscription": sub}

    def _receive(self, msg: Dict[str, Any]) -> None:
        task = asyncio.ensure_future(self._answer(msg))
        self._tasks.add(task)
        task.add_done_callback(self._tasks.discard)

    async def _answer(self, msg: Dict[str, Any]) -> None:
        self.requests.append((msg["method"], msg.get("params")))
        handler = self._handlers.get(msg["method"])
        if handler is None:
            self.peer.push({
                "jsonrpc": "2.0",
                "id": msg["id"],
                "error": {"code": -32601, "message": f"no method {msg['method']}",
                          "data": {"code": "method_not_found", "retryable": False}},
            })
            return
        try:
            result = handler(msg.get("params"))
            if inspect.isawaitable(result):
                result = await result
            self.peer.push({"jsonrpc": "2.0", "id": msg["id"], "result": {} if result is None else result})
        except FakeRpcError as e:
            self.peer.push({"jsonrpc": "2.0", "id": msg["id"], "error": {
                "code": e.code, "message": str(e), "data": {"code": e.stable_code, "retryable": e.retryable}}})
        except Exception as e:
            self.peer.push({"jsonrpc": "2.0", "id": msg["id"], "error": {
                "code": -32603, "message": str(e), "data": {"code": "internal", "retryable": True}}})


# ---------------------------------------------------------------- recordings and replay

#: A recorded session: ``{"session": SessionInfo, "events": [Event, ...]}``.
Recording = Dict[str, Any]


def save_recording(path: Union[str, Path], session: SessionInfo, events: Sequence[Event]) -> None:
    """Save a recording as JSON."""
    Path(path).write_text(json.dumps({"session": session, "events": list(events)}, indent=2))


def load_recording(path: Union[str, Path]) -> Recording:
    """Load a recording saved with :func:`save_recording`."""
    data: Recording = json.loads(Path(path).read_text())
    return data


async def collect(stream: AsyncIterable[Event], until: Callable[[Event], bool] = lambda e: e["type"] == "turn.finished") -> List[Event]:
    """Collect events until ``until`` returns true (inclusive)."""
    out: List[Event] = []
    async for e in stream:
        out.append(e)
        if until(e):
            break
    return out


def replay_core(recording: Recording) -> FakeCore:
    """A fake core that replays a recording deterministically.

    ``session/create`` and ``session/resume`` return the recorded session, and each
    ``turn/send`` emits the next recorded turn (``turn.started`` to ``turn.finished``).
    """
    core = FakeCore()
    turns: List[List[Event]] = []
    current: Optional[List[Event]] = None
    for e in recording["events"]:
        if e["type"] == "turn.started":
            current = []
        if current is not None:
            current.append(e)
        if e["type"] == "turn.finished" and current is not None:
            turns.append(current)
            current = None
    info = {**recording["session"], "last_seq": 0}
    state = {"next": 0}

    def send(_: Any) -> Dict[str, str]:
        if state["next"] >= len(turns):
            raise FakeRpcError(-32009, "conflict", "the recording has no more turns")
        turn = turns[state["next"]]
        state["next"] += 1
        loop = asyncio.get_running_loop()
        def replay() -> None:
            for e in turn:
                core.emit(e)

        loop.call_soon(replay)
        return {"turn_id": turn[0].get("turn_id") or f"turn-{state['next']}"}

    core.on("session/create", lambda p: info)
    core.on("session/resume", lambda p: info)
    core.on("session/close", lambda p: {})
    core.on("turn/send", send)
    return core
