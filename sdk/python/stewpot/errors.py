"""Typed errors (PROTO-11): every error has a stable ``code`` and ``retryable``."""

from __future__ import annotations

from typing import Any, Dict, Mapping, Optional

from ._generated import ErrorCode

_NUMERIC_CODES: Dict[int, ErrorCode] = {
    -32700: "parse_error",
    -32600: "invalid_request",
    -32601: "method_not_found",
    -32602: "invalid_params",
    -32603: "internal",
    -32001: "unauthenticated",
    -32003: "forbidden",
    -32004: "not_found",
    -32009: "conflict",
    -32029: "rate_limited",
    -32008: "timeout",
    -32010: "version_mismatch",
    -32050: "unavailable",
    -32051: "budget_exceeded",
    -32052: "policy_rejected",
}

_RETRYABLE = frozenset(["internal", "rate_limited", "timeout", "unavailable"])


class StewpotError(Exception):
    """An error from the core or the connection to it."""

    def __init__(
        self,
        code: ErrorCode,
        message: str,
        *,
        retryable: Optional[bool] = None,
        rpc_code: Optional[int] = None,
        retry_after_ms: Optional[int] = None,
    ) -> None:
        super().__init__(message)
        self.code: ErrorCode = code
        self.message = message
        self.retryable: bool = code in _RETRYABLE if retryable is None else retryable
        self.rpc_code = rpc_code
        self.retry_after_ms = retry_after_ms

    @classmethod
    def from_rpc(cls, err: Mapping[str, Any]) -> "StewpotError":
        """Build from the ``error`` member of a JSON-RPC response."""
        data = err.get("data") if isinstance(err.get("data"), Mapping) else {}
        assert isinstance(data, Mapping)
        rpc_code = err.get("code") if isinstance(err.get("code"), int) else None
        code: ErrorCode = data.get("code") or _NUMERIC_CODES.get(rpc_code or 0, "internal")
        retryable = data.get("retryable")
        return cls(
            code,
            str(err.get("message", "unknown error")),
            retryable=retryable if isinstance(retryable, bool) else None,
            rpc_code=rpc_code,
            retry_after_ms=data.get("retry_after_ms"),
        )

    def __repr__(self) -> str:
        return f"{type(self).__name__}(code={self.code!r}, retryable={self.retryable}, message={self.message!r})"


class TransportError(StewpotError):
    """The transport failed or closed: the core exited or the socket dropped."""

    def __init__(self, message: str) -> None:
        super().__init__("unavailable", message, retryable=True)
