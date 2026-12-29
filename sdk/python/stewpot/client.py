"""The client: connect to the core, manage sessions, stream events."""

from __future__ import annotations

import asyncio
import base64
import inspect
import json
import logging
import os
import time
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
    Tuple,
    Union,
    cast,
)

from ._api import ClientApi, SessionApi, SessionsBase
from ._generated import (
    PROTOCOL_VERSION,
    ApprovalDecision,
    Attachment,
    AttachmentInput,
    CapabilityDecl,
    Event,
    EventApprovalRequested,
    EventHookRequested,
    EventToolRequested,
    InitializeResult,
    Mode,
    SessionInfo,
    TurnSendResult,
    TypedRequests,
)
from .errors import StewpotError, TransportError
from .extension import Parts, ToolOutput
from .fold import FoldedMessage, MessageFolder
from .link import LinkConnection, LinkHandler
from .router import EventRouter
from .rpc import RpcConnection
from .transport import StdioTransport, Transport, WebSocketTransport

#: SDK version, reported to the core in ``initialize``.
SDK_VERSION = "0.1.0"

#: An answer to an approval request: a decision, or ``{"decision": ..., "seen": ...}``. With ``seen``, the
#: ``state`` that ``session.approvals.preview`` gave, a yes only counts while the file is still as it was shown.
#: With a ``reject``, the agent reads the ``reason``.
ApprovalAnswer = Union[ApprovalDecision, Mapping[str, str]]

#: Decides an approval request (POL-9); may be sync or async. Raising, or
#: returning anything but a valid decision, rejects.
#: Takes the request, and the session if it has a second parameter.
ApprovalHandler = Union[
    Callable[[EventApprovalRequested], Union[ApprovalAnswer, Awaitable[ApprovalAnswer]]],
    Callable[[EventApprovalRequested, "Session"], Union[ApprovalAnswer, Awaitable[ApprovalAnswer]]],
]

#: How long a restarted service has to go on with a turn, in seconds.
_GOES_ON = 30.0
_DECISIONS = ("allow_once", "allow_session", "reject")


def clean_env(extra: Optional[Mapping[str, str]] = None) -> Dict[str, str]:
    """PATH, HOME, where the user keeps Stewpot's folders, and the caller's variables, nothing else (CSEC-15).

    Without the folders the core would not know which ones to close, nor the user's deny rules.
    """
    env = {k: os.environ[k] for k in ("PATH", "HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME") if k in os.environ}
    env.update(extra or {})
    return env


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


#: What a hook says to a call: ``None`` or ``"continue"`` for nothing against it, ``"reject"``, ``"ask"``, or a mapping
#: with ``decision`` and ``reason``. ``{"input": ...}`` gives the tool that whole input instead: it is checked like the
#: first one, and the hook is asked once more.
HookAnswer = Union[None, str, Mapping[str, Any]]
#: Takes the call, and the session if it has a second parameter; may be sync or async.
HookHandler = Callable[..., Any]


@dataclass
class _Hook:
    name: str
    before: Optional[HookHandler]
    after: Optional[HookHandler]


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
    #: Every event of the turn, in order. When the service restarted meanwhile, also those of
    #: the turn that went on with it, and ``turn_id`` is that one's.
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
    sent as-is, and so is a :class:`ToolOutput`; anything else as JSON; raising reports an error to the model::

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


def attachment(name: str, content: bytes) -> AttachmentInput:
    """A picture or a PDF for a message, from its content (ATT-1). The core finds out what it is."""
    return {"name": name, "data": base64.b64encode(content).decode("ascii")}


class Session(SessionApi):
    """A live session: send turns, stream events, answer approvals and tool calls."""

    def __init__(self, client: "Stewpot", info: SessionInfo) -> None:
        self._stewpot = client
        self._client = client
        #: Universal session ID (SID-1).
        self.id: str = info["session_id"]
        self._id = self.id
        self._groups(client, self.id)
        #: Latest description returned by the core.
        self.info: SessionInfo = info
        self._live: Optional["asyncio.Future[None]"] = None
        self._listeners: Set[EventStream] = set()
        self._handlers: Dict[str, ClientTool] = {}
        # By registration: another program can have a hook of the same name.
        self._hooks: Dict[str, _Hook] = {}
        self._registering = asyncio.Lock()
        self._approval: Optional[ApprovalHandler] = None
        self._subscription: Optional[str] = None
        # Approvals and tool calls taken on, with the answer once there is one.
        self._answers: Dict[str, "asyncio.Future[Optional[Dict[str, str]]]"] = {}
        self._answered: Set[str] = set()
        self._tasks: Set["asyncio.Task[Any]"] = set()
        self._ended = False

    async def send(
        self, text: str, *, output_schema: Any = None, idempotency_key: Optional[str] = None,
        attachments: Optional[Sequence[AttachmentInput]] = None, command: Optional[str] = None,
    ) -> TurnSendResult:
        """Start a turn; follow it with :meth:`events`. ``output_schema`` is checked by the core (SDK-7).

        ``attachments`` are pictures and PDFs, made with :func:`attachment` (ATT-1). ``command`` is the name of a
        command of the session; ``text`` is then what goes after it (PLG-13).
        """
        params: Dict[str, Any] = {"session_id": self.id, "text": text}
        if output_schema is not None:
            params["output_schema"] = output_schema
        if idempotency_key:
            params["idempotency_key"] = idempotency_key
        if attachments:
            params["attachments"] = list(attachments)
        if command:
            params["command"] = command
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
        stream = EventStream(lambda: self._stewpot._unsubscribe(holder["sub"]) if "sub" in holder else None)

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

            self._stewpot._router.register(res["subscription"], sink)

        self._spawn(subscribe())
        return stream

    async def run(
        self, text: str, *, output_schema: Any = None, on_event: Optional[Callable[[Event], Any]] = None,
        attachments: Optional[Sequence[AttachmentInput]] = None,
    ) -> TurnResult:
        """Send a message and wait for the turn to finish, folding deltas into messages."""
        await self._ensure_live()
        stream = self._attach()
        try:
            sent = await self.send(text, output_schema=output_schema, attachments=attachments)
            turn_id = sent["turn_id"]
            folder = MessageFolder()
            events: List[Event] = []
            messages: List[FoldedMessage] = []
            # How the turn ended, when a restart of the service cut it short.
            cut: Optional[Dict[str, Any]] = None

            def done(fin: Dict[str, Any]) -> TurnResult:
                result = fin.get("result")
                return TurnResult(
                    turn_id=turn_id,
                    reason=fin["reason"],
                    text=result if result is not None else (messages[-1].text if messages else ""),
                    structured=fin.get("structured"),
                    messages=messages,
                    events=events,
                )

            while True:
                try:
                    nxt = await stream.__anext__() if cut is None else await self._goes_on(stream)
                except StopAsyncIteration:
                    break
                if nxt is None:  # Nothing went on with it.
                    return done(cast(Dict[str, Any], cut))
                e = nxt
                if cut is not None:
                    if e["type"] == "turn.started" and (e.get("cause") or "").startswith("restart") and e.get("turn_id"):
                        turn_id, cut, folder = cast(str, e.get("turn_id")), None, MessageFolder()
                    elif e["type"] == "error" and not e.get("turn_id"):  # The service gave the turn up.
                        return done(cut)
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
                    restart = fin["reason"] == "shutdown" or (
                        fin["reason"] == "error" and fin.get("result") == "The turn was interrupted by a restart."
                    )
                    if self._stewpot._link is None or not restart:
                        return done(fin)
                    cut = fin
            raise TransportError("the event stream ended before the turn finished")
        finally:
            await stream.aclose()

    async def _goes_on(self, stream: EventStream) -> Optional[Event]:
        """The next event, or ``None`` when a service that is back does not go on with the turn."""
        start = time.monotonic()
        task = asyncio.ensure_future(stream.__anext__())
        try:
            while True:
                await asyncio.wait([task], timeout=0.5)
                if task.done():
                    return task.result()
                since = self._stewpot._link.since if self._stewpot._link is not None else start
                if since is not None and time.monotonic() - max(start, since) > _GOES_ON:
                    return None
        finally:
            task.cancel()

    async def interrupt(self) -> None:
        """Stop the running turn (PROTO-6)."""
        await self._client.request("turn/interrupt", {"session_id": self.id})

    async def steer(self, text: str, *, attachments: Optional[Sequence[AttachmentInput]] = None) -> None:
        """Queue a message for the next step boundary of the running turn (PROTO-6).

        If the turn ends before it is read, it starts the next turn.
        """
        params: Dict[str, Any] = {"session_id": self.id, "text": text}
        if attachments:
            params["attachments"] = list(attachments)
        await self._client.request("turn/steer", params)

    async def set_mode(self, mode: Mode) -> SessionInfo:
        """Change the permission mode. Loosening needs the change_mode scope (CSEC-9)."""
        self.info = await self._client.request("mode/set", {"session_id": self.id, "mode": mode})
        return self.info

    async def set_model(self, model: str) -> SessionInfo:
        """Use another model from the next request on."""
        self.info = cast(SessionInfo, await self._stewpot.request("session/set_model", {"session_id": self.id, "model": model}))
        return self.info

    async def fork(
        self, *, from_seq: Optional[int] = None, own_copy: bool = False, salvage: bool = False,
        shared_scratch: Sequence[str] = (), idempotency_key: Optional[str] = None
    ) -> "Session":
        """Start a second session with what this one said, up to ``from_seq`` or its end."""
        return await self._stewpot.sessions.fork(
            self.id, from_seq=from_seq, own_copy=own_copy, salvage=salvage, shared_scratch=shared_scratch, idempotency_key=idempotency_key
        )

    async def attachment(self, id: str) -> Tuple[Attachment, bytes]:
        """What is known of a file that went with a message, and its content (ATT-1)."""
        r = await self.attachments.read(id)
        return r["info"], base64.b64decode(r["data"])

    def on_approval(self, handler: Optional[ApprovalHandler]) -> Optional[ApprovalHandler]:
        """Answer approval requests for this session with ``handler``. Usable as a decorator."""
        self._approval = handler
        self._refresh_handlers()
        return handler

    async def register_tool(self, tool: ClientTool) -> None:
        """Register a client-side tool and answer the core's calls to it (SDK-4)."""
        await self._ensure_live()
        await self._client.request("tool/register", {"session_id": self.id, "spec": tool.spec()})
        self._handlers[tool.name] = tool

    async def add_hook(
        self, name: str, *, before: Optional[HookHandler] = None, after: Optional[HookHandler] = None,
        tools: Optional[Sequence[str]] = None, timeout_ms: Optional[int] = None,
    ) -> None:
        """Have functions asked before the tool calls of this session and its subagents, or told after them (SDK-5).

        ``before`` returns a :data:`HookAnswer`. It can only be stricter than the policy, and raising refuses the call.
        So does taking longer than ``timeout_ms``: 60000 when left out, and at most 600000. ``after`` gets ``outcome``
        and ``output`` too; it is not told of what ended while the connection was away. ``tools`` are names with ``*``.

        The hook stays with the session: calls are refused while no program answers for it. Add it again after
        ``resume`` or ``fork``.
        """
        at = (["pre_tool"] if before is not None else []) + (["post_tool"] if after is not None else [])
        await self._ensure_live()
        params: Dict[str, Any] = {"session_id": self.id, "name": name, "at": at}
        if tools is not None:
            params["tools"] = list(tools)
        if timeout_ms is not None:
            params["timeout_ms"] = timeout_ms
        # A question can come before the answer to this, and waits for it.
        async with self._registering:
            made = await self._client.request("hook/register", cast(Any, params))
            self._forget_hook(name)
            self._hooks[made["registration"]] = _Hook(name, before, after)

    def _forget_hook(self, name: str) -> None:
        self._hooks = {i: h for i, h in self._hooks.items() if h.name != name}

    async def remove_hook(self, name: str) -> None:
        """Take a hook away."""
        await self._client.request("hook/unregister", {"session_id": self.id, "name": name})
        self._forget_hook(name)

    async def close(self) -> None:
        """Close the session. Event streams end."""
        try:
            await self._client.request("session/close", {"session_id": self.id})
        finally:
            self._finish()

    async def delete(self) -> None:
        """Delete the session with its log and scratchpad. Event streams end."""
        await self._stewpot.request("session/delete", {"session_id": self.id})
        self._finish()

    # ---------------------------------------------------------------- internals

    def _refresh_handlers(self) -> None:
        if self._approval is not None or self._stewpot._default_approval is not None:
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
        self._subscription = res["subscription"]
        self._stewpot._router.register(res["subscription"], self._deliver)

    def _subscription_failed(self, key: str) -> None:
        """The server is back but does not have the session any more."""
        if key == self._subscription:
            self._finish(StewpotError("not_found", "the server cannot go on with this session"))

    async def _settled(self, e: Mapping[str, Any], kind: str, key: str) -> bool:
        """Whether something was settled while this client was not connected."""
        link = self._stewpot._link
        if link is None or not link.reopening:
            return False
        try:
            r = await self._client.request("events/read", {"session_id": self.id, "from_seq": e["seq"] + 1})
        except StewpotError:
            return False
        return any(cast(Any, x)["type"] == kind and cast(Any, x).get(key) == e.get(key) for x in r["events"])

    def _deliver(self, e: Event) -> None:
        if e["type"] == "approval.requested":
            self._spawn(self._answer_approval(cast(EventApprovalRequested, e)))
        elif e["type"] == "tool.requested" and e.get("client_side"):
            self._spawn(self._answer_tool(cast(EventToolRequested, e)))
        elif e["type"] == "hook.requested":
            self._spawn(self._answer_hook(e))
        for s in list(self._listeners):
            s.push(e)
        if e["type"] == "session.closed":
            self._finish()

    async def _answer_approval(self, e: EventApprovalRequested) -> None:
        handler = self._approval or self._stewpot._default_approval
        key = "approval:" + e["request_id"]
        if handler is None or (key in self._answers and self._stewpot._link is None):
            return
        # A restarted service asks again under the same ID, and gets the same answer.
        if key not in self._answers:
            self._answers[key] = asyncio.ensure_future(self._decide(handler, e))
        given = await self._answers[key]
        if given is None:
            return
        try:
            await self._client.request(
                "approval/respond", cast(Any, {"session_id": self.id, "request_id": e["request_id"], **given})
            )
        except StewpotError:
            pass

    async def _decide(self, handler: ApprovalHandler, e: EventApprovalRequested) -> Optional[Dict[str, str]]:
        try:
            if await self._settled(cast(Any, e), "approval.resolved", "request_id"):
                return None
            d = await _maybe_await(_call_approval(handler, e, self))
            given = {k: v for k, v in d.items() if k in ("decision", "seen", "reason") and v is not None} if isinstance(d, Mapping) else {"decision": d}
            if given.get("decision") in _DECISIONS:
                return given
            _log.error("approval handler returned %r, not one of %s; rejecting", d, ", ".join(sorted(_DECISIONS)))
        except Exception:
            _log.exception("approval handler failed; rejecting %s", e.get("tool"))
        return {"decision": "reject"}

    async def _answer_hook(self, e: EventHookRequested) -> None:
        if e["registration"] not in self._hooks:
            async with self._registering:
                pass
        hook = self._hooks.get(e["registration"])
        if hook is None or ("hook:" + e["request_id"]) in self._answered:
            return
        self._answered.add("hook:" + e["request_id"])
        if e["at"] == "post_tool":
            if hook.after is not None:
                try:
                    await _maybe_await(_call_approval(hook.after, e, self))
                except Exception:
                    _log.exception("hook %s failed after %s", e["hook"], e["tool"])
            return
        try:
            r = await _maybe_await(_call_approval(hook.before, e, self)) if hook.before is not None else None
            given: Dict[str, Any] = dict(r) if isinstance(r, Mapping) else {"decision": "continue" if r is None else r}
            if "input" in given:
                given.setdefault("decision", "continue")
            if given.get("decision") not in ("continue", "reject", "ask"):
                raise TypeError(f"it returned {r!r}")
        except Exception:
            _log.exception("hook %s failed; rejecting %s", e["hook"], e["tool"])
            given = {"decision": "reject", "reason": "the hook failed"}
        answer = {k: v for k, v in given.items() if k in ("decision", "reason", "input") and v is not None}
        try:
            await self._client.request("hook/result", cast(Any, {"session_id": self.id, "request_id": e["request_id"], **answer}))
        except StewpotError:
            pass

    async def _answer_tool(self, e: EventToolRequested) -> None:
        t = self._handlers.get(e["tool"])
        call_id = e.get("call_id")
        if t is None or not call_id or ("tool:" + call_id) in self._answered:
            return
        self._answered.add("tool:" + call_id)
        # Not for a call the core has given up on.
        if await self._settled(cast(Any, e), "tool.finished", "call_id"):
            return
        is_error = False
        more: Dict[str, Any] = {}
        try:
            r = await _maybe_await(t.handler(e.get("input"), ToolCall(self, call_id, e)))
            if isinstance(r, ToolOutput):
                output = r.text
                if r.ui:
                    more["ui"] = list(r.ui)
            else:
                output = r if isinstance(r, str) else json.dumps(r)
        except Exception as err:
            output = str(err) or type(err).__name__
            is_error = True
        try:
            await self._client.request(
                "tool/result", {"session_id": self.id, "call_id": call_id, "output": output, "is_error": is_error, **more}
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
        self._stewpot._forget(self)


async def _hello(
    rpc: Union[RpcConnection, LinkConnection], client_name: Optional[str], token: Optional[str]
) -> InitializeResult:
    params: Dict[str, Any] = {
        "protocol_version": PROTOCOL_VERSION,
        "client": {"name": client_name or "stewpot-python", "version": SDK_VERSION},
        "capabilities": {"approvals": True, "client_tools": True, "ui_formats": []},
    }
    if token:
        params["token"] = token
    result = cast(InitializeResult, await rpc.request("initialize", params))
    if result["protocol_version"].split(".")[0] != PROTOCOL_VERSION.split(".")[0]:
        raise StewpotError(
            "version_mismatch", f"core speaks {result['protocol_version']}, SDK speaks {PROTOCOL_VERSION}"
        )
    return result


class Sessions(SessionsBase):
    """``client.sessions``. What starts or goes on with a session gives a :class:`Session` to work with."""

    def __init__(self, client: "Stewpot") -> None:
        super().__init__(client)
        self._stewpot = client

    async def create(self, params: Optional[Mapping[str, Any]] = None, **kwargs: Any) -> Session:
        """Start a session. ``workspace`` defaults to the current directory.

        Takes a ``SessionCreateParams`` mapping and/or keyword arguments.
        """
        p: Dict[str, Any] = {**(params or {}), **kwargs}
        p.setdefault("workspace", os.getcwd())
        return self._stewpot.adopt(await self._stewpot.request("session/create", cast(Any, p)))

    async def resume(self, session_id: Optional[str] = None, *, name: Optional[str] = None, confirm_dangerous: bool = False) -> Session:
        """Go on with a session, or attach to it, by ID or name (SID-3, SID-4)."""
        p: Dict[str, Any] = {"confirm_dangerous": confirm_dangerous}
        if session_id is not None:
            p["session_id"] = session_id
        if name is not None:
            p["name"] = name
        return self._stewpot.adopt(await self._stewpot.request("session/resume", cast(Any, p)))

    async def fork(
        self, session_id: str, *, from_seq: Optional[int] = None, own_copy: bool = False, salvage: bool = False,
        shared_scratch: Sequence[str] = (), idempotency_key: Optional[str] = None
    ) -> Session:
        """Start a second session with what the first one said, up to a point."""
        p: Dict[str, Any] = {"session_id": session_id, "own_copy": own_copy, "salvage": salvage}
        if shared_scratch:
            p["shared_scratch"] = list(shared_scratch)
        if from_seq is not None:
            p["from_seq"] = from_seq
        if idempotency_key is not None:
            p["idempotency_key"] = idempotency_key
        return self._stewpot.adopt(await self._stewpot.request("session/fork", cast(Any, p)))


class Stewpot(TypedRequests, ClientApi):
    """A connection to the Stewpot core.

    ``request(method, params)`` is typed per method by the generated overloads.
    """

    #: Protocol version this SDK speaks (SDK-10).
    protocol_version = PROTOCOL_VERSION

    def __init__(
        self, transport: Union[Transport, LinkConnection], *, on_approval: Optional[ApprovalHandler] = None
    ) -> None:
        """Wrap a transport. Most callers want :meth:`spawn` or :meth:`connect`."""
        self._router = EventRouter()
        self._open: Set[Session] = set()
        self._default_approval = on_approval
        self._info: Optional[InitializeResult] = None
        #: What this program serves, and what it has offered and has no answer about yet.
        self._parts: Optional[Parts] = None
        self._offered: Optional[Parts] = None
        self._serving = asyncio.Lock()
        self._link = transport if isinstance(transport, LinkConnection) else None
        self._rpc: Union[RpcConnection, LinkConnection] = (
            transport if isinstance(transport, LinkConnection) else RpcConnection(transport, self._notification)
        )
        self._rpc.on_close(self._on_close)
        self._groups(self)
        #: Sessions: start, find and go on with them.
        self.sessions = Sessions(self)
        #: The same as ``sessions``.
        self.session = self.sessions

    @classmethod
    async def spawn(
        cls,
        *,
        binary: Optional[str] = None,
        args: Sequence[str] = (),
        env: Optional[Mapping[str, str]] = None,
        fake_model: Optional[str] = None,
        data_dir: Optional[str] = None,
        sandbox_program: Optional[str] = None,
        sandbox_container: Optional[str] = None,
        cwd: Optional[str] = None,
        stderr: Optional[int] = None,
        client_name: Optional[str] = None,
        on_approval: Optional[ApprovalHandler] = None,
    ) -> "Stewpot":
        """Spawn the core as ``stewpot serve --stdio`` and connect over its pipes.

        The core gets a clean environment: PATH, HOME and ``env`` only (CSEC-15).
        Pass provider keys in ``env``. ``sandbox_program`` is a program that confines the
        commands of agents (see :func:`stewpot.sandbox_request`), and
        ``sandbox_container`` an image that each of them runs in instead. ``stderr`` takes ``subprocess.DEVNULL`` etc.
        """
        argv = ["serve", "--stdio"]
        if fake_model:
            argv += ["--fake-model", fake_model]
        if data_dir:
            argv += ["--data-dir", data_dir]
        if sandbox_program:
            argv += ["--sandbox-program", os.path.abspath(sandbox_program)]
        if sandbox_container:
            argv += ["--sandbox-container", sandbox_container]
        argv += list(args)
        transport = await StdioTransport.spawn(binary or "stewpot", argv, clean_env(env), cwd=cwd, stderr=stderr)
        return await cls.open(transport, client_name=client_name, on_approval=on_approval)

    @classmethod
    async def connect(
        cls,
        url: str,
        token: str,
        *,
        client_name: Optional[str] = None,
        on_approval: Optional[ApprovalHandler] = None,
        reconnect: bool = True,
        give_up: float = 600.0,
        on_link: Optional[LinkHandler] = None,
        ca: Optional[str] = None,
    ) -> "Stewpot":
        """Connect to a running server over WebSocket.

        The token authenticates (PROTO-12), so without TLS this only connects to this computer.
        ``ca`` is a file with a PEM certificate to trust instead of the public authorities.

        A lost connection is made again by itself, for up to ``give_up`` seconds: events go on
        after the last one seen, approvals stay answerable, and no turn is started twice. A call
        that is not safe to repeat fails with "may or may not have happened" when its answer was
        lost. ``on_link`` is told ``"lost"`` and ``"back"``. ``reconnect=False`` turns this off.
        """

        async def dial() -> Transport:
            return await WebSocketTransport.open(url, token, ca=ca)

        if not reconnect:
            return await cls.open(await dial(), client_name=client_name, on_approval=on_approval, token=token)
        client: Optional["Stewpot"] = None

        def notified(method: str, params: Any) -> None:
            if client is not None:
                client._notification(method, params)

        async def hello(rpc: RpcConnection) -> InitializeResult:
            info = await _hello(rpc, client_name, token)
            if client is not None:
                # What was asked over the last connection is over. Sessions that go on want these at once.
                client._stop_parts()
                if client._parts is not None:
                    await rpc.request("program/serve", {"parts": client._parts._listed()})
            return info

        link = LinkConnection(dial, hello, notified, give_up=give_up, on_link=on_link)
        await link.open()
        client = cls(link, on_approval=on_approval)
        return client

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
        info = self._link.info if self._link is not None else self._info
        if info is None:
            raise StewpotError("invalid_request", "not initialised")
        return info

    @property
    def connected(self) -> bool:
        """False while a lost connection is being made again, and after the connection has closed."""
        return self._link.connected if self._link is not None else not self._rpc.is_closed

    async def _initialize(self, client_name: Optional[str], token: Optional[str]) -> None:
        self._info = await _hello(self._rpc, client_name, token)

    async def _request(self, method: str, params: Any) -> Any:
        return await self._rpc.request(method, params)

    def on_approval(self, handler: Optional[ApprovalHandler]) -> Optional[ApprovalHandler]:
        """Set the approval handler sessions use when they have none. Usable as a decorator."""
        self._default_approval = handler
        for s in list(self._open):
            s._refresh_handlers()
        return handler

    async def serve(self, parts: Parts) -> None:
        """Serve models, memory, reviewers and summaries of this program while this client is connected (SDK-8). This is all that it
        serves from now on. Needs the ``administer`` scope."""
        async with self._serving:
            by = cast("Union[RpcConnection, LinkConnection, None]", parts._rpc)
            if by is not None and by is not self._rpc and not by.is_closed:
                raise ValueError("these parts are served by another client already")
            self._offered, parts._rpc = parts, self._rpc
            try:
                await self.request("program/serve", cast(Any, {"parts": parts._listed()}))
                self._parts = parts
            finally:
                self._offered = None
                if self._parts is not parts:
                    parts._rpc = None

    def _stop_parts(self) -> None:
        for parts in (self._parts, self._offered):
            if parts is not None:
                parts._stop()

    def _ask_parts(self, method: str, params: Any) -> None:
        new = self._offered
        if new is not None and (method == "program.dropped" or (params["part"], params["name"]) in new._parts):
            new._told(method, params)
            if method == "program.asked":
                return
        if self._parts is not None:
            self._parts._told(method, params)

    def adopt(self, info: SessionInfo) -> Session:
        """Wrap a session description in a :class:`Session`."""
        s = Session(self, info)
        self._open.add(s)
        s._refresh_handlers()
        return s

    def _forget(self, session: Session) -> None:
        self._open.discard(session)

    def _notification(self, method: str, params: Any) -> None:
        if method == "event":
            self._router.dispatch(params)
        elif method.startswith("program."):
            self._ask_parts(method, params)
        elif method == "subscription.failed":
            for s in list(self._open):
                s._subscription_failed(params["subscription"])

    def _unsubscribe(self, subscription: str) -> None:
        self._router.unregister(subscription)
        if self._link is not None:
            self._link.drop(subscription)

    def _on_close(self, error: Optional[BaseException]) -> None:
        self._stop_parts()
        for s in list(self._open):
            s._connection_closed(error)

    async def close(self) -> None:
        """Close the connection; a spawned core is stopped."""
        if not self._rpc.is_closed:
            await self._rpc.close()

    async def __aenter__(self) -> "Stewpot":
        return self

    async def __aexit__(self, *exc: Any) -> None:
        await self.close()
