import { StewpotError, TransportError } from "./errors.js";
import type { Transport } from "./transport.js";

type Pending = { resolve(v: unknown): void; reject(e: Error): void };

/** Something requests can be sent over. */
export interface Connection {
  readonly isClosed: boolean;
  onClose(fn: (e?: Error) => void): void;
  request(method: string, params: unknown): Promise<unknown>;
  close(): Promise<void>;
}

/**
 * JSON-RPC 2.0 over a {@link Transport}: numbers requests, matches responses by
 * ID in any order, and hands notifications to `onNotification`.
 */
export class RpcConnection implements Connection {
  private nextId = 1;
  private readonly pending = new Map<number | string, Pending>();
  private closedWith: Error | undefined;
  private closeRequested = false;
  private readonly closeListeners: Array<(e?: Error) => void> = [];

  constructor(
    private readonly transport: Transport,
    private readonly onNotification: (method: string, params: unknown) => void,
  ) {
    transport.start({
      message: (text) => this.receive(text),
      close: (error) => this.closed(error ?? new TransportError("connection closed")),
    });
  }

  /** True once the connection has closed. */
  get isClosed(): boolean {
    return this.closedWith !== undefined;
  }

  /** `fn` runs once on close, with the error unless the close was asked for. */
  onClose(fn: (e?: Error) => void): void {
    if (this.closedWith) fn(this.closeRequested ? undefined : this.closedWith);
    else this.closeListeners.push(fn);
  }

  /** Send a request and wait for its result. Rejects with {@link StewpotError}. */
  request(method: string, params: unknown): Promise<unknown> {
    if (this.closedWith) return Promise.reject(this.closedWith);
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      try {
        this.transport.send(JSON.stringify({ jsonrpc: "2.0", id, method, params: params ?? {} }));
      } catch (e) {
        this.pending.delete(id);
        reject(e instanceof Error ? e : new TransportError(String(e)));
      }
    });
  }

  async close(): Promise<void> {
    this.closeRequested = true;
    await this.transport.close();
    this.closed(new TransportError("connection closed"));
  }

  private receive(text: string): void {
    let msg: any;
    try {
      msg = JSON.parse(text);
    } catch {
      return; // Not JSON: a stray line from the core. Ignore it.
    }
    if (msg === null || typeof msg !== "object" || Array.isArray(msg)) return;
    if (typeof msg.method === "string") {
      if (msg.id !== undefined && msg.id !== null) {
        // The protocol has no core-to-client requests; refuse any politely.
        this.trySend({
          jsonrpc: "2.0",
          id: msg.id,
          error: { code: -32601, message: `client has no method ${msg.method}` },
        });
        return;
      }
      this.onNotification(msg.method, msg.params);
      return;
    }
    const p = this.pending.get(msg.id);
    if (!p) return;
    this.pending.delete(msg.id);
    if (msg.error) p.reject(StewpotError.fromRpc(msg.error));
    else p.resolve(msg.result);
  }

  private trySend(msg: unknown): void {
    try {
      this.transport.send(JSON.stringify(msg));
    } catch {
      /* closing */
    }
  }

  private closed(error: Error): void {
    if (this.closedWith) return;
    this.closedWith = error;
    for (const p of this.pending.values()) p.reject(error);
    this.pending.clear();
    for (const fn of this.closeListeners.splice(0)) fn(this.closeRequested ? undefined : error);
  }
}
