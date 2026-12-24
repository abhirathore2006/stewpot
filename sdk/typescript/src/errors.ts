import type { ErrorCode, RpcError } from "./generated.js";

/** JSON-RPC numeric codes, used when an error arrives without typed `data`. */
const NUMERIC_CODES: Record<number, ErrorCode> = {
  [-32700]: "parse_error",
  [-32600]: "invalid_request",
  [-32601]: "method_not_found",
  [-32602]: "invalid_params",
  [-32603]: "internal",
  [-32001]: "unauthenticated",
  [-32003]: "forbidden",
  [-32004]: "not_found",
  [-32009]: "conflict",
  [-32029]: "rate_limited",
  [-32008]: "timeout",
  [-32010]: "version_mismatch",
  [-32050]: "unavailable",
  [-32051]: "budget_exceeded",
  [-32052]: "policy_rejected",
};

const RETRYABLE: ReadonlySet<ErrorCode> = new Set<ErrorCode>(["internal", "rate_limited", "timeout", "unavailable"]);

/**
 * An error from the core or the connection to it (PROTO-11). `code` is the
 * stable string code and `retryable` says whether the same call can succeed later.
 */
export class StewpotError extends Error {
  readonly code: ErrorCode;
  readonly retryable: boolean;
  /** JSON-RPC numeric code, when the error came from the core. */
  readonly rpcCode: number | undefined;
  /** Suggested wait before retrying, in milliseconds. */
  readonly retryAfterMs: number | undefined;

  constructor(
    code: ErrorCode,
    message: string,
    opts: { retryable?: boolean; rpcCode?: number; retryAfterMs?: number } = {},
  ) {
    super(message);
    this.name = "StewpotError";
    this.code = code;
    this.retryable = opts.retryable ?? RETRYABLE.has(code);
    this.rpcCode = opts.rpcCode;
    this.retryAfterMs = opts.retryAfterMs;
  }

  /** Build from the `error` member of a JSON-RPC response. */
  static fromRpc(err: Partial<RpcError> & { code?: number; message?: string }): StewpotError {
    const data = err.data;
    const code: ErrorCode = data?.code ?? NUMERIC_CODES[err.code ?? 0] ?? "internal";
    return new StewpotError(code, err.message ?? "unknown error", {
      retryable: data?.retryable ?? RETRYABLE.has(code),
      rpcCode: err.code,
      retryAfterMs: data?.retry_after_ms ?? undefined,
    });
  }
}

/** The transport failed or closed: the core exited or the socket dropped. */
export class TransportError extends StewpotError {
  constructor(message: string) {
    super("unavailable", message, { retryable: true });
    this.name = "TransportError";
  }
}
