"""Stewpot SDK for Python (asyncio, standard library only).

::

    import asyncio
    from stewpot import Stewpot

    async def main():
        async with await Stewpot.spawn() as client:
            session = await client.session.create(workspace=".")
            session.on_approval(lambda req, s: "allow_once" if req["tool"] == "core.read" else "reject")
            result = await session.run("Summarise README.md")
            print(result.text)

    asyncio.run(main())
"""

from . import testing
from ._generated import EVENT_TYPES, METHODS, PROTOCOL_VERSION
from .client import (
    SDK_VERSION,
    ApprovalHandler,
    ClientTool,
    EventStream,
    Session,
    Stewpot,
    ToolCall,
    TurnResult,
    attachment,
    clean_env,
    tool,
)
from .errors import StewpotError, TransportError
from .fold import FoldedMessage, MessageFolder, fold_messages
from .link import LinkConnection
from .router import EventRouter
from .rpc import RpcConnection
from .transport import StdioTransport, Transport, WebSocketTransport

__all__ = [
    "EVENT_TYPES",
    "METHODS",
    "PROTOCOL_VERSION",
    "SDK_VERSION",
    "ApprovalHandler",
    "ClientTool",
    "EventRouter",
    "EventStream",
    "FoldedMessage",
    "LinkConnection",
    "MessageFolder",
    "RpcConnection",
    "Session",
    "StdioTransport",
    "Stewpot",
    "StewpotError",
    "ToolCall",
    "Transport",
    "TransportError",
    "TurnResult",
    "WebSocketTransport",
    "attachment",
    "clean_env",
    "fold_messages",
    "testing",
    "tool",
]
