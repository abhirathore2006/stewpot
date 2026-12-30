"""Transports: a message pipe to the core. Each message is one JSON-RPC object as text."""

from __future__ import annotations

import asyncio
import inspect
import ipaddress
import ntpath
import os
import ssl
import sys
from typing import Any, Callable, Dict, List, Optional, Protocol, Sequence
from urllib.parse import urlsplit

from .errors import StewpotError, TransportError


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


def program_path(name: str, path: str, is_file: Callable[[str], bool] = os.path.isfile) -> str:
    """Where a program named without a folder is.

    Windows looks in the current folder first, which may be a project that brings a ``stewpot.exe`` of its own, so there
    only the absolute folders of PATH count.
    """
    if any(c in name for c in "\\/:"):
        return name
    file = name if ntpath.splitext(name)[1] else f"{name}.exe"
    for folder in (f.replace('"', "") for f in path.split(";")):
        drive, rest = ntpath.splitdrive(folder)
        if drive and (rest[:1] in ("\\", "/") or drive.startswith("\\\\")) and is_file(ntpath.join(folder, file)):
            return ntpath.join(folder, file)
    raise TransportError(f"could not run the core: {file} is in no folder of PATH")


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
        program = program_path(binary, os.environ.get("PATH", "")) if sys.platform == "win32" else binary
        try:
            process = await asyncio.create_subprocess_exec(
                program,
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


async def _check_address(url: str) -> bool:
    """Whether ``url`` uses TLS. Refuses to send a token where others can read it:
    without TLS only to this computer."""
    try:
        parts = urlsplit(url)
        host = parts.hostname or ""
    except ValueError:
        parts, host = urlsplit(""), ""
    if parts.scheme not in ("ws", "wss") or not host:
        raise StewpotError("invalid_params", f"{url} is not an address like wss://pot.example.com:7341")
    if parts.scheme == "wss":
        return True
    if host in ("127.0.0.1", "::1"):
        return False
    if host == "localhost":  # It can be made to point elsewhere.
        found = await asyncio.get_running_loop().getaddrinfo(host, None)
        if found and all(ipaddress.ip_address(f[4][0]).is_loopback for f in found):
            return False
    raise StewpotError(
        "invalid_params",
        f"{url} is not encrypted, so others on the way could take the token. "
        "Use wss://, or forward the port with ssh and use 127.0.0.1",
    )


class WebSocketTransport:
    """A WebSocket connection to a running core (needs the ``websockets`` extra)."""

    def __init__(self, socket: Any) -> None:
        self._socket = socket
        self._pending: List[str] = []

    @classmethod
    async def open(cls, url: str, token: Optional[str] = None, *, ca: Optional[str] = None) -> "WebSocketTransport":
        """Connect, sending ``token`` as a bearer header.

        Without TLS it only connects to this computer. ``ca`` is a file with a PEM certificate
        to trust instead of the public authorities.
        """
        secure = await _check_address(url)
        try:
            from websockets.asyncio.client import connect  # type: ignore[import-not-found,unused-ignore]
        except ImportError as e:
            raise StewpotError(
                "invalid_request", "WebSocket support needs `websockets` 13.1 or newer: pip install stewpot[websockets]"
            ) from e

        class Direct(connect):  # type: ignore[misc,unused-ignore]
            def process_redirect(self, exc: Exception) -> Any:
                return exc  # The token is for this address only.

        options: Dict[str, Any] = {"max_size": MAX_LINE, "ping_interval": 10, "ping_timeout": 20}
        if secure:
            options["ssl"] = ssl.create_default_context(cafile=ca)
        elif "proxy" in inspect.signature(connect.__init__).parameters:
            options["proxy"] = None
        try:
            socket = await Direct(
                url, additional_headers={"Authorization": f"Bearer {token}"} if token else {}, **options
            )
        except Exception as e:
            status = getattr(getattr(e, "response", None), "status_code", None)
            if status == 401:
                raise StewpotError("unauthenticated", "the token is not valid, or not any more") from None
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
