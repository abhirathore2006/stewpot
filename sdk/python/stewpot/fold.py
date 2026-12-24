"""Fold streamed ``model.delta`` events into complete messages (SDK-6)."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any, Iterable, List, Mapping, Optional


@dataclass
class FoldedMessage:
    """A complete assistant message."""

    #: Answer text.
    text: str
    #: Reasoning text, when the model streamed any.
    thinking: str = ""
    #: The ``model.message`` content that closed it; ``None`` when the turn ended mid-stream.
    message: Optional[Mapping[str, Any]] = None
    stop_reason: Optional[str] = None
    model: Optional[str] = None
    turn_id: Optional[str] = None


class MessageFolder:
    """Feed it every event; it returns a message each time one completes.

    Text in the closing ``model.message`` wins over the deltas, which are
    ephemeral and may have been dropped.
    """

    def __init__(self) -> None:
        self._text: List[str] = []
        self._thinking: List[str] = []
        self._turn_id: Optional[str] = None

    @property
    def partial(self) -> str:
        """Answer text streamed so far for the message in progress."""
        return "".join(self._text)

    @property
    def partial_thinking(self) -> str:
        return "".join(self._thinking)

    def push(self, event: Mapping[str, Any]) -> Optional[FoldedMessage]:
        kind = event.get("type")
        if kind == "model.delta":
            (self._thinking if event.get("thinking") else self._text).append(str(event.get("text", "")))
            self._turn_id = event.get("turn_id") or self._turn_id
            return None
        if kind == "model.message":
            message = event.get("message") or {}
            blocks = message.get("content") or []
            text = "".join(b.get("text", "") for b in blocks if b.get("type") == "text")
            thinking = "".join(b.get("thinking", "") for b in blocks if b.get("type") == "thinking")
            out = FoldedMessage(
                text=text or self.partial,
                thinking=thinking or self.partial_thinking,
                message=message,
                stop_reason=event.get("stop_reason"),
                model=event.get("model"),
                turn_id=event.get("turn_id") or self._turn_id,
            )
            self._reset()
            return out
        if kind == "turn.finished":
            return self.flush()
        return None

    def flush(self) -> Optional[FoldedMessage]:
        """Return what was streamed without a closing message, if anything."""
        if not self._text and not self._thinking:
            return None
        out = FoldedMessage(text=self.partial, thinking=self.partial_thinking, turn_id=self._turn_id)
        self._reset()
        return out

    def _reset(self) -> None:
        self._text = []
        self._thinking = []
        self._turn_id = None


def fold_messages(events: Iterable[Mapping[str, Any]]) -> List[FoldedMessage]:
    """Fold a recorded event list into its assistant messages."""
    folder = MessageFolder()
    out = [m for m in (folder.push(e) for e in events) if m is not None]
    rest = folder.flush()
    if rest is not None:
        out.append(rest)
    return out
