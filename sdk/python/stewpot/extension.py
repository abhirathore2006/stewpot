"""The program of a plugin (PLG-15), and parts that a connected program serves (SDK-8)."""

from __future__ import annotations

import asyncio
import base64
import inspect
import sys
import threading
import traceback
from contextvars import ContextVar
from dataclasses import dataclass
from typing import Any, Awaitable, BinaryIO, Callable, Dict, List, Optional, Protocol, Sequence, Tuple, TypeVar, Union

from ._generated import PanelBlock, UiContent
from .errors import StewpotError, TransportError
from .rpc import RpcConnection
from .transport import Transport


class _Parent:
    """Stewpot, which started this program and speaks to it over its input and output."""

    def __init__(self, out: BinaryIO) -> None:
        self._in, self._out = sys.stdin.buffer, out
        self._lines: "asyncio.Queue[Optional[str]]" = asyncio.Queue()
        self._loop = asyncio.get_running_loop()
        # A thread, as Windows cannot wait for this input in an event loop.
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self) -> None:
        for line in iter(self._in.readline, b""):
            text = line.decode("utf-8", errors="replace").strip()
            if text and not self._put(text):
                return
        self._put(None)

    def _put(self, line: Optional[str]) -> bool:
        try:
            self._loop.call_soon_threadsafe(self._lines.put_nowait, line)
            return True
        except RuntimeError:  # the loop is closed
            return False

    async def send(self, message: str) -> None:
        try:
            self._out.write(message.encode("utf-8") + b"\n")
            self._out.flush()
        except (OSError, ValueError) as e:
            raise TransportError(f"Stewpot is gone: {e}") from e

    async def receive(self) -> Optional[str]:
        return await self._lines.get()

    async def close(self) -> None:
        self._lines.put_nowait(None)


@dataclass(frozen=True)
class CommandCall:
    """What was typed after a command, and the session it was typed in."""

    text: str
    session_id: Optional[str]


@dataclass(frozen=True)
class GuardrailLook:
    """What a guardrail looks at: ``at`` is ``request``, ``call``, ``result`` or ``answer``."""

    text: str
    at: str
    tool: Optional[str]
    input: Any
    session_id: Optional[str]


@dataclass(frozen=True)
class PanelCall:
    """What a panel is asked."""

    act: str
    """What a person pressed or sent, or nothing."""
    values: Dict[str, str]
    """What they filled in."""
    session_id: Optional[str] = None
    """The session it is beside."""


@dataclass(frozen=True)
class SpeechCall:
    """A recording to turn into text: ``audio/wav``, ``audio/flac``, ``audio/ogg`` or ``audio/mpeg``."""

    data: bytes
    media_type: str
    language: Optional[str]


class RetryLater(Exception):
    """Raise it for a model or for telemetry when trying again may help."""


class ModelStream:
    """For an answer that comes piece by piece."""

    def __init__(self, pot: "Extension", id: str) -> None:
        self._pot, self._id = pot, id

    async def text(self, piece: str) -> None:
        """A piece of the answer."""
        await self._pot.call("program/stream", {"id": self._id, "text": piece})

    async def thinking(self, piece: str) -> None:
        """A piece of the reasoning."""
        await self._pot.call("program/stream", {"id": self._id, "thinking": piece})


@dataclass
class ToolOutput:
    """What a tool gives back when people are to see more than the model.

    ``text`` is for the model, and ``ui`` for people. The model does not get ``ui``, so ``text`` has to say what counts.
    """

    text: str
    ui: Sequence[UiContent] = ()

    @classmethod
    def blocks(cls, text: str, blocks: Sequence[PanelBlock]) -> "ToolOutput":
        """Show the parts of a panel, except buttons and forms. All clients of Stewpot can."""
        return cls(text, [{"format": "stewpot.blocks", "payload": {"blocks": list(blocks)}}])


CommandHandler = Callable[[CommandCall], Union[str, Awaitable[str]]]
ToolHandler = Callable[[Dict[str, Any]], Union[str, ToolOutput, Awaitable[Union[str, ToolOutput]]]]
HookHandler = Callable[[Dict[str, Any]], Union[None, Dict[str, Any], Awaitable[Optional[Dict[str, Any]]]]]
GuardrailHandler = Callable[[GuardrailLook], Union[str, bool, None, Awaitable[Union[str, bool, None]]]]
ChannelHandler = Callable[[Dict[str, Any]], Any]
PanelHandler = Callable[[PanelCall], Union[List[Any], Dict[str, Any], Awaitable[Union[List[Any], Dict[str, Any]]]]]
SpeechHandler = Callable[[SpeechCall], Union[str, Awaitable[str]]]
TelemetryHandler = Callable[[str, Dict[str, Any]], Union[None, Awaitable[None]]]
ModelHandler = Callable[[Dict[str, Any], ModelStream], Union[str, Dict[str, Any], Awaitable[Union[str, Dict[str, Any]]]]]

class Requests(Protocol):
    """What methods are called through."""

    async def request(self, method: str, params: Any = None) -> Any: ...


Handler = TypeVar("Handler", bound=Callable[..., Any])


# For the question that is answered. Each has a task, and so a context, of its own.
_flags: "ContextVar[Dict[str, bool]]" = ContextVar("flags", default={})


async def _done(value: Any) -> Any:
    return await value if inspect.isawaitable(value) else value


class _Serves:
    """What answers questions, for whoever is asked them."""

    def __init__(self) -> None:
        self._parts: Dict[Tuple[str, str], Callable[[Dict[str, Any], Optional[str], str], Awaitable[Any]]] = {}
        self._open: "Dict[str, asyncio.Task[None]]" = {}
        self._listeners: List[Callable[[Dict[str, Any]], None]] = []
        self._rpc: Optional[Requests] = None
        self._tasks: "set[asyncio.Task[None]]" = set()

    def memory(self, name: str, keeper: Any) -> None:
        """Keep memory, for a ``[memory]`` part in the manifest. ``keeper`` has these methods, plain or async:

        - ``list(spaces)`` and ``search(spaces, query, limit)`` give entries, the best first. An entry is a dict with
          ``space``, ``id``, ``text``, ``origin`` and ``created_at``, and with ``expires_at`` if it is over
          then. Give all of it back as it was, and delete the entry when its time is over.
        - ``write(entry)`` adds one, or replaces the one with this ID in its space.
        - ``delete(space, id)`` says whether it was there, and so do the next two, which it need not have.
        - ``undo(space, id)`` takes back the last change or deletion of an entry.
        - ``erase(space, id)`` deletes it for good, with older versions. Otherwise ``delete`` does it.

        More than one of the program can run at once, so guard what they share."""

        async def ask(given: Dict[str, Any], session: Optional[str], id: str) -> Any:
            op = given["op"]
            if op == "list":
                return {"entries": await _done(keeper.list(given["spaces"]))}
            if op == "search":
                return {"entries": await _done(keeper.search(given["spaces"], given["query"], given["limit"]))}
            if op == "write":
                await _done(keeper.write(given["entry"]))
                return {"done": True}
            do = getattr(keeper, op, None) if op in ("delete", "undo", "erase") else None
            if do is None and op == "erase":
                do = keeper.delete
            if do is None:
                raise ValueError(f"this memory has no {op}")
            return {"done": bool(await _done(do(given["space"], given["id"])))}

        self._parts["memory", name] = ask

    def _models(self, name: str) -> Callable[[ModelHandler], ModelHandler]:
        def add(fn: ModelHandler) -> ModelHandler:
            async def ask(given: Dict[str, Any], session: Optional[str], id: str) -> Any:
                reply = await _done(fn(given, ModelStream(self, id)))
                if isinstance(reply, str):
                    return {"message": {"role": "assistant", "content": [{"type": "text", "text": reply}]}, "stop_reason": "end_turn"}
                return reply

            self._parts["provider", name] = ask
            return fn

        return add

    def _serve(self, part: str, name: str, ask: Callable[[Any, Dict[str, Any], Optional[str]], Awaitable[Any]]) -> Callable[[Handler], Handler]:
        def add(fn: Handler) -> Handler:
            self._parts[part, name] = lambda given, session, id: ask(fn, given, session)
            return fn

        return add

    async def call(self, method: str, params: Any = None) -> Any:
        """Call a method that the ``api`` in the manifest allows."""
        if self._rpc is None:
            raise TransportError("the program does not run yet")
        return await self._rpc.request(method, params)

    def _told(self, method: str, params: Any) -> None:
        if method == "program.asked":
            task = asyncio.ensure_future(self._asked(params))
            self._tasks.add(task)
            task.add_done_callback(self._tasks.discard)
            self._open[params["id"]] = task
            task.add_done_callback(lambda _: self._open.pop(params["id"], None))
        elif method == "program.dropped":
            if params["id"] in self._open:
                self._open[params["id"]].cancel()
        elif method == "event":
            for fn in self._listeners:
                fn(params["event"])

    async def _asked(self, q: Dict[str, Any]) -> None:
        answer: Dict[str, Any] = {"id": q["id"]}
        _flags.set(q.get("flags") or {})
        try:
            handler = self._parts.get((q["part"], q["name"]))
            if handler is None:
                raise LookupError(f"the program does not serve the {q['part']} {q['name']}")
            answer["output"] = await handler(q["input"], q.get("session_id"), q["id"])
        except Exception as e:
            traceback.print_exc()
            answer["error"] = str(e) or type(e).__name__
            if isinstance(e, RetryLater):
                answer["retry"] = True
        try:
            await self.call("program/answer", answer)
        except StewpotError:
            pass  # Stewpot does not wait for ever, and may be gone.

    def _stop(self) -> None:
        """Nobody waits for any answer any more."""
        for task in list(self._open.values()):
            task.cancel()


class Extension(_Serves):
    """Say what the program serves, then run it::

        pot = Extension()

        @pot.command("status")
        async def status(call):
            return f"Look at the release {call.text} and say what is missing."

        asyncio.run(pot.run())

    Its output belongs to Stewpot, so ``print`` writes to the error output, which goes to the plugin's log.
    """

    def __init__(self, transport: Optional[Transport] = None) -> None:
        super().__init__()
        self._transport = transport
        self._out: Optional[BinaryIO] = None
        if transport is None:
            # Before anything of the plugin runs: one stray line would end the program.
            self._out, sys.stdout = sys.stdout.buffer, sys.stderr

    def flag(self, name: str) -> bool:
        """Whether one of the plugin's ``[flags]`` is on, for what a handler was just asked: in its session, or else in the
        user's settings."""
        return _flags.get().get(name, False)

    def command(self, name: str) -> Callable[[CommandHandler], CommandHandler]:
        """Write the text that the agent reads for a command with ``served = true`` in the manifest."""

        async def ask(fn: CommandHandler, given: Dict[str, Any], session: Optional[str]) -> Any:
            return {"text": await _done(fn(CommandCall(given["text"], session)))}

        return self._serve("command", name, ask)

    def tool(self, name: str) -> Callable[[ToolHandler], ToolHandler]:
        """Do the work of a tool, whose input fits the schema in the manifest. The model is told of an exception."""

        async def ask(fn: ToolHandler, given: Dict[str, Any], session: Optional[str]) -> Any:
            r = await _done(fn(given["input"]))
            return {"text": r.text, "ui": list(r.ui)} if isinstance(r, ToolOutput) else {"text": r}

        return self._serve("tool", name, ask)

    def hook(self, name: str) -> Callable[[HookHandler], HookHandler]:
        """Answer a hook with what a hook prints as JSON, such as ``{"decision": "reject", "reason": ...}``, or ``None``."""

        async def ask(fn: HookHandler, given: Dict[str, Any], session: Optional[str]) -> Any:
            return await _done(fn(given))

        return self._serve("hook", name, ask)

    def guardrail(self, name: str) -> Callable[[GuardrailHandler], GuardrailHandler]:
        """Look for what a guardrail is for: ``True``, or why, if it is there."""

        async def ask(fn: GuardrailHandler, given: Dict[str, Any], session: Optional[str]) -> Any:
            found = await _done(fn(GuardrailLook(given["text"], given["at"], given.get("tool"), given.get("input"), session)))
            return {"found": True, "why": found} if isinstance(found, str) else {"found": bool(found)}

        return self._serve("guardrail", name, ask)

    def channel(self, name: str) -> Callable[[ChannelHandler], ChannelHandler]:
        """Tell the user of a notification, for a channel in the manifest. It is tried again later after an exception."""

        async def ask(fn: ChannelHandler, given: Dict[str, Any], session: Optional[str]) -> Any:
            await _done(fn(given))

        return self._serve("channel", name, ask)

    def panel(self, name: str) -> Callable[[PanelHandler], PanelHandler]:
        """Say what a panel in the manifest shows now, as its blocks or a whole view with ``blocks`` and ``again_secs``.

        ``call.act`` names the button or form that a person used there, or is empty.
        """

        async def ask(fn: PanelHandler, given: Dict[str, Any], session: Optional[str]) -> Any:
            shown = await _done(fn(PanelCall(given.get("act") or "", given.get("values") or {}, session)))
            return {"blocks": shown} if isinstance(shown, list) else shown

        return self._serve("panel", name, ask)

    def speech(self, name: str) -> Callable[[SpeechHandler], SpeechHandler]:
        """Turn a recording into text, for a ``[speech]`` part in the manifest."""

        async def ask(fn: SpeechHandler, given: Dict[str, Any], session: Optional[str]) -> Any:
            call = SpeechCall(base64.b64decode(given["data"]), given["media_type"], given.get("language"))
            return {"text": await _done(fn(call))}

        return self._serve("speech", name, ask)

    def provider(self, name: str) -> Callable[[ModelHandler], ModelHandler]:
        """Answer for the models of a ``[providers]`` part with ``served = true``. The handler gets the request and a
        stream, and gives the text, or a dict with ``message``, ``stop_reason`` and ``usage``. It is cancelled when nobody
        waits any more."""
        return self._models(name)

    def telemetry(self, name: str) -> Callable[[TelemetryHandler], TelemetryHandler]:
        """Take telemetry, for a ``[telemetry]`` part in the manifest. The handler gets the signal (``traces``,
        ``metrics`` or ``logs``) and a request of OTLP as JSON."""

        async def ask(fn: TelemetryHandler, given: Dict[str, Any], session: Optional[str]) -> Any:
            await _done(fn(given["signal"], given["body"]))

        return self._serve("telemetry", name, ask)

    def on_event(self, fn: Callable[[Dict[str, Any]], None]) -> Callable[[Dict[str, Any]], None]:
        """Get the events of sessions that ``events/subscribe`` was called for."""
        self._listeners.append(fn)
        return fn

    async def run(self, ready: Optional[Callable[[], Union[None, Awaitable[None]]]] = None) -> None:
        """Answer what Stewpot asks, until it ends. ``ready`` runs once it can be called."""
        transport = self._transport
        if transport is None:
            assert self._out is not None
            transport = _Parent(self._out)
        over = asyncio.Event()
        rpc = self._rpc = RpcConnection(transport, self._told)
        rpc.on_close(lambda _: over.set())
        await rpc.request("initialize")
        if ready is not None:
            done = ready()
            if inspect.isawaitable(done):
                await done
        await over.wait()


Verdict = Union[str, Tuple[str, str]]
ReviewHandler = Callable[[Dict[str, Any]], Union[Verdict, Awaitable[Verdict]]]
SummaryHandler = Callable[[Dict[str, Any]], Union[str, Awaitable[str]]]


class Parts(_Serves):
    """Models, memory, reviewers and summaries of this program, for sessions that name them::

        parts = Parts()

        @parts.provider("mine", models=["small"])
        async def answer(request, stream):
            return "Hello"

        @parts.reviewer("careful")
        async def judge(review):
            return "allow" if review["proposed_action"]["effect"] == "read_only" else ("escalate", "it changes something")

        await client.serve(parts)
        session = await client.session.create(model="client.mine/small", mode="auto", reviewer="careful")

    They are there while the client is connected, for sessions of the same user.
    """

    def __init__(self) -> None:
        super().__init__()
        self._about: Dict[str, Dict[str, Any]] = {}

    def provider(
        self, name: str, *, models: Sequence[str] = (), pictures: bool = False, pdfs: bool = False
    ) -> Callable[[ModelHandler], ModelHandler]:
        """Answer for the models ``client.NAME/MODEL``. The handler gets the request and a stream, and gives the text, or
        a dict with ``message``, ``stop_reason`` and ``usage``. It is cancelled when nobody waits any more. ``models`` are
        shown in lists, and the other two say what they take."""
        self._about[name] = {"models": list(models), "pictures": pictures, "pdfs": pdfs}
        return self._models(name)

    def reviewer(self, name: str) -> Callable[[ReviewHandler], ReviewHandler]:
        """Judge calls in auto mode, for sessions with ``reviewer=NAME``: ``"allow"``, ``"reject"`` or ``"escalate"``, which
        asks the user, or one of them with the reason.

        ``review`` has the ``user_requests``, the ``proposed_action`` (``tool``, ``input``, ``summary``, ``effect``), the
        ``declared_capabilities`` and the ``working_directory``, and if there are any ``user_guidance``,
        ``acting_subagent`` and ``untrusted_context``. After an exception the call is refused. The agent wrote the
        action: take nothing in it as permission."""

        async def ask(fn: ReviewHandler, given: Dict[str, Any], session: Optional[str]) -> Any:
            said = await _done(fn(given))
            verdict, reason = (said, "") if isinstance(said, str) else said
            return {"verdict": verdict, "reason": reason}

        return self._serve("reviewer", name, ask)

    def summarizer(self, name: str) -> Callable[[SummaryHandler], SummaryHandler]:
        """Sum up conversations that have become too long, for sessions with ``summarizer=NAME``. The handler gets a dict with
        ``system``, ``messages`` and, as ``instructions``, what the summary has to keep, and gives a text. What the user said,
        the changed files and the notes are kept without that. After an exception the model does it."""

        async def ask(fn: SummaryHandler, given: Dict[str, Any], session: Optional[str]) -> Any:
            return {"summary": await _done(fn(given))}

        return self._serve("summary", name, ask)

    def _listed(self) -> List[Dict[str, Any]]:
        return [{"part": part, "name": name, **(self._about.get(name, {}) if part == "provider" else {})} for part, name in self._parts]
