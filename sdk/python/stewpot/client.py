"""The client: connect to the core, manage sessions, stream events."""

from __future__ import annotations

import asyncio
import inspect
import json
import logging
import os
from dataclasses import dataclass, field
from typing import (
    Any,
    Awaitable,
    Callable,
    Dict,
    List,
    Mapping,
    Optional,
    Sequence,
    Set,
    Union,
    cast,
)

from ._generated import (
    EVENT_TYPES,
    PROTOCOL_VERSION,
    ApprovalDecision,
    CapabilityDecl,
    Event,
    EventApprovalRequested,
    EventToolRequested,
    InitializeResult,
    Mode,
    SessionInfo,
    SessionListResult,
    TurnSendResult,
    TypedRequests,
)
from .errors import StewpotError, TransportError
from .fold import FoldedMessage, MessageFolder
from .rpc import RpcConnection
from .transport import StdioTransport, Transport, WebSocketTransport

#: SDK version, reported to the core in ``initialize``.
SDK_VERSION = "0.1.0"

#: Decides an approval request (POL-9); may be sync or async. Raising, or
#: returning anything but a valid decision, rejects.
#: Takes the request, and the session if it has a second parameter.
ApprovalHandler = Union[
    Callable[[EventApprovalRequested], Union[ApprovalDecision, Awaitable[ApprovalDecision]]],
    Callable[[EventApprovalRequested, "Session"], Union[ApprovalDecision, Awaitable[ApprovalDecision]]],
]

_KNOWN_EVENTS = frozenset(EVENT_TYPES)
_DECISIONS = ("allow_once", "allow_session", "reject")


def clean_env(extra: Optional[Mapping[str, str]] = None) -> Dict[str, str]:
    """PATH, HOME and the caller's variables, nothing else (CSEC-15)."""
    env = {k: os.environ[k] for k in ("PATH", "HOME") if k in os.environ}
    env.update(extra or {})
    return env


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


_END = object()


class EventStream:
    """An async iterator of events. ``async for e in stream`` until the session closes."""

    def __init__(self, on_close: Optional[Callable[[], None]] = None) -> None:
        self._queue: "asyncio.Queue[Any]" = asyncio.Queue()
        self._on_close = on_close
        self._done = False

    def push(self, event: Event) -> None:
        if not self._done:
            self._queue.put_nowait(event)

    def end(self, error: Optional[BaseException] = None) -> None:
        if self._done:
            return
        self._done = True
        self._queue.put_nowait(error if error is not None else _END)
        if self._on_close is not None:
            self._on_close()

    def __aiter__(self) -> "EventStream":
        return self

    async def __anext__(self) -> Event:
        item = await self._queue.get()
        if item is _END:
            self._queue.put_nowait(_END)
            raise StopAsyncIteration
        if isinstance(item, BaseException):
            self._queue.put_nowait(_END)
            raise item
        return cast(Event, item)

    async def aclose(self) -> None:
        """Stop the stream early."""
        while not self._queue.empty():
            self._queue.get_nowait()
        self.end()


_log = logging.getLogger("stewpot")


def _call_approval(handler: Any, request: Any, session: Any) -> Any:
    """Call an approval handler that takes ``(request)`` or ``(request, session)``."""
    try:
        inspect.signature(handler).bind(request, session)
    except TypeError:
        return handler(request)
    except ValueError:  # no signature to look at
        pass
    return handler(request, session)


@dataclass
class TurnResult:
    """The outcome of :meth:`Session.run`."""

    turn_id: str
    #: Why the turn ended: ``end_turn``, ``interrupted``, ``budget``, ``paused``, ``stuck``, ``error``.
    reason: str
    #: Final answer text.
    text: str
    #: Final answer parsed against the output schema, when one was given.
    structured: Any = None
    #: Assistant messages, folded from deltas.
    messages: List[FoldedMessage] = field(default_factory=list)
    #: Every event of the turn, in order.
    events: List[Event] = field(default_factory=list)


@dataclass
class ToolCall:
    """Context passed to a client-side tool handler."""

    session: "Session"
    call_id: str
    event: EventToolRequested


ToolHandler = Callable[[Any, ToolCall], Any]


@dataclass
class ClientTool:
    """A tool implemented in this process and called back by the core (SDK-4)."""

    name: str
    description: str
    input_schema: Any
    capabilities: CapabilityDecl
    handler: ToolHandler
    output_schema: Any = None

    def spec(self) -> Dict[str, Any]:
        spec: Dict[str, Any] = {
            "name": self.name,
            "description": self.description,
            "input_schema": self.input_schema,
            "capabilities": dict(self.capabilities),
            "kind": "client",
        }
        if self.output_schema is not None:
            spec["output_schema"] = self.output_schema
        return spec


def tool(
    *,
    name: str,
    description: Optional[str] = None,
    input_schema: Any = None,
    capabilities: CapabilityDecl,
    output_schema: Any = None,
) -> Callable[[ToolHandler], ClientTool]:
    """Declare a client-side tool: a function plus a schema and a capability declaration.

    The handler takes ``(input, call)`` and may be sync or async. A string result is
    sent as-is; anything else as JSON; raising reports an error to the model::

        @tool(name="app.add", input_schema={...}, capabilities={"effect": "read_only"})
        async def add(input, call):
            return {"sum": input["a"] + input["b"]}

        await session.register_tool(add)
    """

    def wrap(fn: ToolHandler) -> ClientTool:
        return ClientTool(
            name=name,
            description=description or inspect.getdoc(fn) or name,
            input_schema=input_schema if input_schema is not None else {"type": "object"},
            capabilities=capabilities,
            handler=fn,
            output_schema=output_schema,
        )

    return wrap


async def _maybe_await(value: Any) -> Any:
    return await value if inspect.isawaitable(value) else value


class Session:
    """A live session: send turns, stream events, answer approvals and tool calls."""

    def __init__(self, client: "Stewpot", info: SessionInfo) -> None:
        self._client = client
        #: Universal session ID (SID-1).
        self.id: str = info["session_id"]
        #: Latest description returned by the core.
        self.info: SessionInfo = info
        self._live: Optional["asyncio.Future[None]"] = None
        self._listeners: Set[EventStream] = set()
        self._tools: Dict[str, ClientTool] = {}
        self._approval: Optional[ApprovalHandler] = None
        self._answered: Set[str] = set()
        self._tasks: Set["asyncio.Task[Any]"] = set()
        self._ended = False

    async def send(
        self, text: str, *, output_schema: Any = None, idempotency_key: Optional[str] = None
    ) -> TurnSendResult:
        """Start a turn; follow it with :meth:`events`. ``output_schema`` is checked by the core (SDK-7)."""
        params: Dict[str, Any] = {"session_id": self.id, "text": text}
        if output_schema is not None:
            params["output_schema"] = output_schema
        if idempotency_key:
            params["idempotency_key"] = idempotency_key
        return cast(TurnSendResult, await self._client.request("turn/send", params))

    def events(self, from_seq: Optional[int] = None) -> EventStream:
        """Typed event stream (SDK-6).

        Without ``from_seq`` it follows the live stream from now on; with it, the core
        replays from that sequence number (PROTO-7). The stream ends when the session closes.
        """
        if from_seq is None:
            stream = self._attach()
            self._spawn(self._live_or_end(stream))
            return stream
        holder: Dict[str, str] = {}
        stream = EventStream(lambda: self._client._router.unregister(holder["sub"]) if "sub" in holder else None)

        async def subscribe() -> None:
            try:
                res = await self._client.request("events/subscribe", {"session_id": self.id, "from_seq": from_seq})
            except BaseException as e:
                stream.end(e)
                return
            holder["sub"] = res["subscription"]

            def sink(e: Event) -> None:
                stream.push(e)
                if e["type"] == "session.closed":
                    stream.end()

            self._client._router.register(res["subscription"], sink)

        self._spawn(subscribe())
        return stream

    async def run(self, text: str, *, output_schema: Any = None, on_event: Optional[Callable[[Event], Any]] = None) -> TurnResult:
        """Send a message and wait for the turn to finish, folding deltas into messages."""
        await self._ensure_live()
        stream = self._attach()
        try:
            sent = await self.send(text, output_schema=output_schema)
            turn_id = sent["turn_id"]
            folder = MessageFolder()
            events: List[Event] = []
            messages: List[FoldedMessage] = []
            async for e in stream:
                if e.get("turn_id") and e.get("turn_id") != turn_id:
                    continue
                if e["type"] == "session.closed":
                    raise StewpotError("conflict", "the session closed during the turn")
                events.append(e)
                if on_event is not None:
                    await _maybe_await(on_event(e))
                m = folder.push(e)
                if m is not None:
                    messages.append(m)
                if e["type"] == "turn.finished":
                    fin = cast(Dict[str, Any], e)
                    result = fin.get("result")
                    return TurnResult(
                        turn_id=turn_id,
                        reason=fin["reason"],
                        text=result if result is not None else (messages[-1].text if messages else ""),
                        structured=fin.get("structured"),
                        messages=messages,
                        events=events,
                    )
            raise TransportError("the event stream ended before the turn finished")
        finally:
            await stream.aclose()

    async def interrupt(self) -> None:
        """Stop the running turn (PROTO-6)."""
        await self._client.request("turn/interrupt", {"session_id": self.id})

    async def steer(self, text: str) -> None:
        """Queue a message for the next step boundary of the running turn (PROTO-6)."""
        await self._client.request("turn/steer", {"session_id": self.id, "text": text})

    async def set_mode(self, mode: Mode) -> SessionInfo:
        """Change the permission mode. Loosening needs the change_mode scope (CSEC-9)."""
        self.info = await self._client.request("mode/set", {"session_id": self.id, "mode": mode})
        return self.info

    def on_approval(self, handler: Optional[ApprovalHandler]) -> Optional[ApprovalHandler]:
        """Answer approval requests for this session with ``handler``. Usable as a decorator."""
        self._approval = handler
        self._refresh_handlers()
        return handler

    async def register_tool(self, tool: ClientTool) -> None:
        """Register a client-side tool and answer the core's calls to it (SDK-4)."""
        await self._ensure_live()
        await self._client.request("tool/register", {"session_id": self.id, "spec": tool.spec()})
        self._tools[tool.name] = tool

    async def close(self) -> None:
        """Close the session. Event streams end."""
        try:
            await self._client.request("session/close", {"session_id": self.id})
        finally:
            self._finish()

    # ---------------------------------------------------------------- internals

    def _refresh_handlers(self) -> None:
        if self._approval is not None or self._client._default_approval is not None:
            self._spawn(self._ensure_live_quiet())

    def _connection_closed(self, error: Optional[BaseException]) -> None:
        self._finish(error)

    def _spawn(self, coro: Awaitable[Any]) -> None:
        task = asyncio.ensure_future(coro)
        self._tasks.add(task)
        task.add_done_callback(self._tasks.discard)

    def _attach(self) -> EventStream:
        stream: EventStream = EventStream(lambda: self._listeners.discard(stream))
        if self._ended:
            stream.end()
        else:
            self._listeners.add(stream)
        return stream

    async def _live_or_end(self, stream: EventStream) -> None:
        try:
            await self._ensure_live()
        except BaseException as e:
            stream.end(e)

    async def _ensure_live_quiet(self) -> None:
        try:
            await self._ensure_live()
        except StewpotError:
            pass

    async def _ensure_live(self) -> None:
        """One subscription per session feeds every listener and the handlers."""
        if self._live is None:
            self._live = asyncio.ensure_future(self._subscribe_live())
        await asyncio.shield(self._live)

    async def _subscribe_live(self) -> None:
        res = await self._client.request(
            "events/subscribe", {"session_id": self.id, "from_seq": self.info["last_seq"] + 1}
        )
        self._client._router.register(res["subscription"], self._deliver)

    def _deliver(self, e: Event) -> None:
        if e["type"] == "approval.requested":
            self._spawn(self._answer_approval(cast(EventApprovalRequested, e)))
        elif e["type"] == "tool.requested" and e.get("client_side"):
            self._spawn(self._answer_tool(cast(EventToolRequested, e)))
        for s in list(self._listeners):
            s.push(e)
        if e["type"] == "session.closed":
            self._finish()

    async def _answer_approval(self, e: EventApprovalRequested) -> None:
        handler = self._approval or self._client._default_approval
        key = "approval:" + e["request_id"]
        if handler is None or key in self._answered:
            return
        self._answered.add(key)
        decision: ApprovalDecision = "reject"
        try:
            d = await _maybe_await(_call_approval(handler, e, self))
            if d in _DECISIONS:
                decision = d
            else:
                _log.error("approval handler returned %r, not one of %s; rejecting", d, ", ".join(sorted(_DECISIONS)))
        except Exception:
            _log.exception("approval handler failed; rejecting %s", e.get("tool"))
        try:
            await self._client.request(
                "approval/respond", {"session_id": self.id, "request_id": e["request_id"], "decision": decision}
            )
        except StewpotError:
            pass

    async def _answer_tool(self, e: EventToolRequested) -> None:
        t = self._tools.get(e["tool"])
        call_id = e.get("call_id")
        if t is None or not call_id or ("tool:" + call_id) in self._answered:
            return
        self._answered.add("tool:" + call_id)
        is_error = False
        try:
            r = await _maybe_await(t.handler(e.get("input"), ToolCall(self, call_id, e)))
            output = r if isinstance(r, str) else json.dumps(r)
        except Exception as err:
            output = str(err) or type(err).__name__
            is_error = True
        try:
            await self._client.request(
                "tool/result", {"session_id": self.id, "call_id": call_id, "output": output, "is_error": is_error}
            )
        except StewpotError:
            pass

    def _finish(self, error: Optional[BaseException] = None) -> None:
        if self._ended:
            return
        self._ended = True
        for s in list(self._listeners):
            s.end(error)
        self._listeners.clear()
        self._client._forget(self)


class _Sessions:
    """``client.session``: session lifecycle methods."""

    def __init__(self, client: "Stewpot") -> None:
        self._client = client

    async def create(self, params: Optional[Mapping[str, Any]] = None, **kwargs: Any) -> Session:
        """Create a session. ``workspace`` defaults to the current directory.

        Takes a ``SessionCreateParams`` mapping and/or keyword arguments.
        """
        p: Dict[str, Any] = {**(params or {}), **kwargs}
        p.setdefault("workspace", os.getcwd())
        return self._client.adopt(await self._client.request("session/create", p))

    async def resume(self, session_id: Optional[str] = None, *, name: Optional[str] = None, confirm_dangerous: bool = False) -> Session:
        """Resume (or attach to) a session by ID or name (SID-3, SID-4)."""
        p: Dict[str, Any] = {"confirm_dangerous": confirm_dangerous}
        if session_id is not None:
            p["session_id"] = session_id
        if name is not None:
            p["name"] = name
        return self._client.adopt(await self._client.request("session/resume", p))

    async def list(self, **filters: Any) -> SessionListResult:
        """List sessions this client may see."""
        return cast(SessionListResult, await self._client.request("session/list", filters))


class Stewpot(TypedRequests):
    """A connection to the Stewpot core.

    ``request(method, params)`` is typed per method by the generated overloads.
    """

    #: Protocol version this SDK speaks (SDK-10).
    protocol_version = PROTOCOL_VERSION

    def __init__(self, transport: Transport, *, on_approval: Optional[ApprovalHandler] = None) -> None:
        """Wrap a transport. Most callers want :meth:`spawn` or :meth:`connect`."""
        self._router = EventRouter()
        self._sessions: Set[Session] = set()
        self._default_approval = on_approval
        self._info: Optional[InitializeResult] = None
        self._rpc = RpcConnection(transport, self._notification)
        self._rpc.on_close(self._on_close)
        #: Session lifecycle methods.
        self.session = _Sessions(self)

    @classmethod
    async def spawn(
        cls,
        *,
        binary: Optional[str] = None,
        args: Sequence[str] = (),
        env: Optional[Mapping[str, str]] = None,
        fake_model: Optional[str] = None,
        data_dir: Optional[str] = None,
        cwd: Optional[str] = None,
        stderr: Optional[int] = None,
        client_name: Optional[str] = None,
        on_approval: Optional[ApprovalHandler] = None,
    ) -> "Stewpot":
        """Spawn the core as ``stewpot serve --stdio`` and connect over its pipes.

        The core gets a clean environment: PATH, HOME and ``env`` only (CSEC-15).
        Pass provider keys in ``env``. ``stderr`` takes ``subprocess.DEVNULL`` etc.
        """
        argv = ["serve", "--stdio"]
        if fake_model:
            argv += ["--fake-model", fake_model]
        if data_dir:
            argv += ["--data-dir", data_dir]
        argv += list(args)
        transport = await StdioTransport.spawn(binary or "stewpot", argv, clean_env(env), cwd=cwd, stderr=stderr)
        return await cls.open(transport, client_name=client_name, on_approval=on_approval)

    @classmethod
    async def connect(
        cls, url: str, token: str, *, client_name: Optional[str] = None, on_approval: Optional[ApprovalHandler] = None
    ) -> "Stewpot":
        """Connect to a running server over WebSocket; the token authenticates (PROTO-12)."""
        transport = await WebSocketTransport.open(url, token)
        return await cls.open(transport, client_name=client_name, on_approval=on_approval, token=token)

    @classmethod
    async def open(
        cls,
        transport: Transport,
        *,
        client_name: Optional[str] = None,
        on_approval: Optional[ApprovalHandler] = None,
        token: Optional[str] = None,
    ) -> "Stewpot":
        """Connect over an existing transport and run ``initialize``."""
        client = cls(transport, on_approval=on_approval)
        try:
            await client._initialize(client_name, token)
        except BaseException:
            await client.close()
            raise
        return client

    @property
    def info(self) -> InitializeResult:
        """The ``initialize`` result: negotiated version, scopes, flags and methods."""
        if self._info is None:
            raise StewpotError("invalid_request", "not initialised")
        return self._info

    async def _initialize(self, client_name: Optional[str], token: Optional[str]) -> None:
        params: Dict[str, Any] = {
            "protocol_version": PROTOCOL_VERSION,
            "client": {"name": client_name or "stewpot-python", "version": SDK_VERSION},
            "capabilities": {"approvals": True, "client_tools": True, "ui_formats": []},
        }
        if token:
            params["token"] = token
        result: InitializeResult = await self.request("initialize", params)
        if result["protocol_version"].split(".")[0] != PROTOCOL_VERSION.split(".")[0]:
            raise StewpotError(
                "version_mismatch", f"core speaks {result['protocol_version']}, SDK speaks {PROTOCOL_VERSION}"
            )
        self._info = result

    async def _request(self, method: str, params: Any) -> Any:
        return await self._rpc.request(method, params)

    def on_approval(self, handler: Optional[ApprovalHandler]) -> Optional[ApprovalHandler]:
        """Set the approval handler sessions use when they have none. Usable as a decorator."""
        self._default_approval = handler
        for s in list(self._sessions):
            s._refresh_handlers()
        return handler

    def adopt(self, info: SessionInfo) -> Session:
        """Wrap a session description in a :class:`Session`."""
        s = Session(self, info)
        self._sessions.add(s)
        s._refresh_handlers()
        return s

    def _forget(self, session: Session) -> None:
        self._sessions.discard(session)

    def _notification(self, method: str, params: Any) -> None:
        if method == "event":
            self._router.dispatch(params)

    def _on_close(self, error: Optional[BaseException]) -> None:
        for s in list(self._sessions):
            s._connection_closed(error)

    async def close(self) -> None:
        """Close the connection; a spawned core is stopped."""
        if not self._rpc.is_closed:
            await self._rpc.close()

    async def __aenter__(self) -> "Stewpot":
        return self

    async def __aexit__(self, *exc: Any) -> None:
        await self.close()
