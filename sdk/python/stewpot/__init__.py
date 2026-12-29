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
from .activity import Activity, ActivityFolder, FoldedCall, FoldedModelCall, FoldedTurn, Waiting, fold_activity
from .client import (
    SDK_VERSION,
    ApprovalAnswer,
    ApprovalHandler,
    ClientTool,
    HookAnswer,
    EventStream,
    Session,
    Sessions,
    Stewpot,
    ToolCall,
    TurnResult,
    attachment,
    clean_env,
    tool,
)
from .errors import StewpotError, TransportError
from .extension import CommandCall, Extension, GuardrailLook, ModelStream, PanelCall, Parts, RetryLater, SpeechCall, ToolOutput
from .fold import FoldedMessage, MessageFolder, fold_messages
from .link import LinkConnection
from .sandbox import sandbox_request
from .router import EventRouter
from .rpc import RpcConnection
from .transport import StdioTransport, Transport, WebSocketTransport

__all__ = [
    "Activity",
    "ActivityFolder",
    "ApprovalAnswer",
    "ApprovalHandler",
    "ClientTool",
    "CommandCall",
    "Extension",
    "GuardrailLook",
    "HookAnswer",
    "EVENT_TYPES",
    "EventRouter",
    "EventStream",
    "FoldedCall",
    "FoldedMessage",
    "FoldedModelCall",
    "FoldedTurn",
    "LinkConnection",
    "METHODS",
    "MessageFolder",
    "PROTOCOL_VERSION",
    "RpcConnection",
    "SDK_VERSION",
    "Session",
    "Sessions",
    "StdioTransport",
    "Stewpot",
    "StewpotError",
    "ToolCall",
    "ToolOutput",
    "Transport",
    "TransportError",
    "TurnResult",
    "Waiting",
    "WebSocketTransport",
    "attachment",
    "clean_env",
    "fold_activity",
    "fold_messages",
    "sandbox_request",
    "testing",
    "tool",
]
