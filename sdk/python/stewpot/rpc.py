"""JSON-RPC 2.0 over a transport: numbered requests, responses matched by ID in
any order, notifications handed to a callback."""

from __future__ import annotations

import asyncio
import json
from typing import Any, Callable, Dict, List, Optional

from .errors import StewpotError, TransportError
from .transport import Transport

NotificationHandler = Callable[[str, Any], None]
CloseHandler = Callable[[Optional[BaseException]], None]


class RpcConnection:
    """A JSON-RPC client. Construct inside a running event loop."""

    def __init__(self, transport: Transport, on_notification: NotificationHandler) -> None:
        self._transport = transport
        self._on_notification = on_notification
        self._next_id = 1
        self._pending: Dict[Any, "asyncio.Future[Any]"] = {}
        self._closed_with: Optional[BaseException] = None
        self._close_requested = False
        self._close_handlers: List[CloseHandler] = []
        self._reader = asyncio.ensure_future(self._read_loop())

    @property
    def is_closed(self) -> bool:
        return self._closed_with is not None

    def on_close(self, fn: CloseHandler) -> None:
        """Run ``fn`` once on close, with the error unless the close was asked for."""
        if self._closed_with is not None:
            fn(None if self._close_requested else self._closed_with)
        else:
            self._close_handlers.append(fn)

    async def request(self, method: str, params: Any = None) -> Any:
        """Send a request and wait for its result. Raises :class:`StewpotError`."""
        if self._closed_with is not None:
            raise self._closed_with
        rid = self._next_id
        self._next_id += 1
        fut: "asyncio.Future[Any]" = asyncio.get_running_loop().create_future()
        self._pending[rid] = fut
        message = {"jsonrpc": "2.0", "id": rid, "method": method, "params": {} if params is None else params}
        try:
            await self._transport.send(json.dumps(message, separators=(",", ":")))
        except BaseException:
            self._pending.pop(rid, None)
            raise
        return await fut

    async def close(self) -> None:
        self._close_requested = True
        try:
            await self._transport.close()
        finally:
            self._closed(TransportError("connection closed"))
            if not self._reader.done():
                self._reader.cancel()

    async def _read_loop(self) -> None:
        error: BaseException = TransportError("connection closed")
        try:
            while True:
                text = await self._transport.receive()
                if text is None:
                    break
                await self._receive(text)
        except asyncio.CancelledError:
            pass
        except StewpotError as e:
            error = e
        except Exception as e:  # a broken transport
            error = TransportError(str(e))
        self._closed(error)

    async def _receive(self, text: str) -> None:
        try:
            msg = json.loads(text)
        except ValueError:
            return  # Not JSON: a stray line from the core. Ignore it.
        if not isinstance(msg, dict):
            return
        method = msg.get("method")
        if isinstance(method, str):
            if msg.get("id") is not None:
                # The protocol has no core-to-client requests; refuse any politely.
                reply = {"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32601, "message": f"client has no method {method}"}}
                try:
                    await self._transport.send(json.dumps(reply))
                except StewpotError:
                    pass
                return
            self._on_notification(method, msg.get("params"))
            return
        fut = self._pending.pop(msg.get("id"), None)
        if fut is None or fut.done():
            return
        if msg.get("error") is not None:
            err = msg["error"]
            fut.set_exception(StewpotError.from_rpc(err if isinstance(err, dict) else {}))
        else:
            fut.set_result(msg.get("result"))

    def _closed(self, error: BaseException) -> None:
        if self._closed_with is not None:
            return
        self._closed_with = error
        for fut in self._pending.values():
            if not fut.done():
                fut.set_exception(error)
        self._pending.clear()
        handlers, self._close_handlers = self._close_handlers, []
        for fn in handlers:
            fn(None if self._close_requested else error)
