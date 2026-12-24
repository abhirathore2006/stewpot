"""Transports: a message pipe to the core. Each message is one JSON-RPC object as text."""

from __future__ import annotations

import asyncio
from typing import Any, Dict, List, Optional, Protocol, Sequence

from .errors import TransportError


#: Longest line accepted from the core's stdout.
MAX_LINE = 64 * 1024 * 1024


class Transport(Protocol):
    """What the JSON-RPC layer needs from a transport."""

    async def send(self, message: str) -> None:
        """Send one message."""

    async def receive(self) -> Optional[str]:
        """Return the next message, or ``None`` once the transport has closed."""

    async def close(self) -> None:
        """Close the transport and release its resources."""


class StdioTransport:
    """The core as a child process speaking newline-delimited JSON-RPC on stdio."""

    def __init__(self, process: "asyncio.subprocess.Process") -> None:
        self.process = process
        self._closing = False

    @classmethod
    async def spawn(
        cls,
        binary: str,
        args: Sequence[str],
        env: Dict[str, str],
        *,
        cwd: Optional[str] = None,
        stderr: Optional[int] = None,
    ) -> "StdioTransport":
        """Start the core over a private pipe. ``env`` is its complete environment (CSEC-15)."""
        try:
            process = await asyncio.create_subprocess_exec(
                binary,
                *args,
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE,
                stderr=stderr,
                env=env,
                cwd=cwd,
                limit=MAX_LINE,
            )
        except OSError as e:
            raise TransportError(f"could not run the core: {e}") from e
        return cls(process)

    async def send(self, message: str) -> None:
        stdin = self.process.stdin
        if self._closing or stdin is None or stdin.is_closing():
            raise TransportError("the core is not running")
        try:
            stdin.write(message.encode("utf-8") + b"\n")
            await stdin.drain()
        except (BrokenPipeError, ConnectionResetError) as e:
            raise TransportError(f"the core is not running: {e}") from e

    async def receive(self) -> Optional[str]:
        stdout = self.process.stdout
        assert stdout is not None
        while True:
            try:
                line = await stdout.readline()
            except (ValueError, asyncio.LimitOverrunError) as e:
                raise TransportError(f"message from the core is too long: {e}") from e
            if not line:
                return None
            text = line.decode("utf-8", errors="replace").strip()
            if text:
                return text

    async def close(self) -> None:
        if self._closing:
            return
        self._closing = True
        p = self.process
        if p.returncode is not None:
            return
        if p.stdin is not None and not p.stdin.is_closing():
            p.stdin.close()
        for action, wait in ((None, 2.0), (p.terminate, 3.0), (p.kill, 5.0)):
            if action is not None:
                try:
                    action()
                except ProcessLookupError:
                    return
            try:
                await asyncio.wait_for(p.wait(), wait)
                return
            except asyncio.TimeoutError:
                continue


class WebSocketTransport:
    """A WebSocket connection to a running core (needs the ``websockets`` extra)."""

    def __init__(self, socket: Any) -> None:
        self._socket = socket
        self._pending: List[str] = []

    @classmethod
    async def open(cls, url: str, token: Optional[str] = None) -> "WebSocketTransport":
        """Connect, sending ``token`` as a bearer header."""
        headers = {"Authorization": f"Bearer {token}"} if token else {}
        try:
            try:
                from websockets.asyncio.client import connect  # type: ignore[import-not-found,unused-ignore]

                socket = await connect(url, additional_headers=headers, max_size=MAX_LINE)
            except ImportError:
                import websockets  # type: ignore[import-not-found,unused-ignore]  # older releases

                socket = await websockets.connect(url, extra_headers=headers, max_size=MAX_LINE)
        except ImportError as e:
            raise TransportError("WebSocket support needs the `websockets` package: pip install stewpot[websockets]") from e
        except OSError as e:
            raise TransportError(f"could not connect to {url}: {e}") from e
        return cls(socket)

    async def send(self, message: str) -> None:
        try:
            await self._socket.send(message)
        except Exception as e:  # websockets raises ConnectionClosed subclasses
            raise TransportError(f"the connection is not open: {e}") from e

    async def receive(self) -> Optional[str]:
        while not self._pending:
            try:
                data = await self._socket.recv()
            except Exception:
                return None
            text = data.decode("utf-8") if isinstance(data, bytes) else str(data)
            self._pending.extend(line for line in text.split("\n") if line.strip())
        return self._pending.pop(0)

    async def close(self) -> None:
        await self._socket.close()
