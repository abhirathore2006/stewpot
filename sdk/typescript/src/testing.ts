/**
 * Test kit (SDK-9): a scripted fake model for the real core, an in-memory
 * transport, a fake core for unit tests, and recorded-session replay.
 */
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { Stewpot, type ClientOptions } from "./client.js";
import {
  PROTOCOL_VERSION,
  type Event,
  type InitializeResult,
  type MethodName,
  type Methods,
  type SessionInfo,
} from "./generated.js";
import type { Transport } from "./transport.js";

// ------------------------------------------------------------------ fake model

/** One tool call in a fake-model step. */
export interface FakeToolCall {
  id?: string;
  name: string;
  input: unknown;
}

/** One model response in a fake-model script. */
export interface FakeModelStep {
  text?: string;
  thinking?: string;
  tool_calls?: FakeToolCall[];
  stop_reason?: "end_turn" | "tool_use";
}

/**
 * Write a fake-model script and return its path, for
 * `Stewpot.spawn({ fakeModel: path })`. Each step is one model response.
 */
export function fakeModelScript(steps: FakeModelStep[], opts: { dir?: string } = {}): string {
  const dir = opts.dir ?? mkdtempSync(join(tmpdir(), "stewpot-fake-model-"));
  const path = join(dir, "fake-model.json");
  writeFileSync(path, JSON.stringify({ steps }, null, 2));
  return path;
}

// ------------------------------------------------------------------ in-memory transport

/** The far end of a {@link memoryTransport}: what a fake core sees. */
export interface MemoryPeer {
  /** Messages the client sent, parsed. */
  readonly sent: any[];
  /** Deliver a message to the client. Strings are sent verbatim. */
  push(message: unknown): void;
  /** Called for each message the client sends. */
  onMessage?: (message: any) => void;
  /** Simulate the core going away. */
  disconnect(error?: Error): void;
}

/** A transport connected to an in-memory peer. */
export function memoryTransport(): { transport: Transport; peer: MemoryPeer } {
  let handlers: { message(text: string): void; close(error?: Error): void } | undefined;
  const backlog: string[] = [];
  let open = true;
  const peer: MemoryPeer = {
    sent: [],
    push(message) {
      const text = typeof message === "string" ? message : JSON.stringify(message);
      // Deliver asynchronously, like a real pipe.
      queueMicrotask(() => (handlers ? handlers.message(text) : backlog.push(text)));
    },
    disconnect(error) {
      open = false;
      queueMicrotask(() => handlers?.close(error));
    },
  };
  const transport: Transport = {
    start(h) {
      handlers = h;
      for (const t of backlog.splice(0)) h.message(t);
    },
    send(text) {
      if (!open) throw new Error("closed");
      const msg = JSON.parse(text);
      peer.sent.push(msg);
      queueMicrotask(() => peer.onMessage?.(msg));
    },
    async close() {
      if (open) peer.disconnect();
    },
  };
  return { transport, peer };
}

// ------------------------------------------------------------------ fake core

type Handler = (params: any, core: FakeCore) => unknown | Promise<unknown>;

/** Thrown from a {@link FakeCore} handler to answer with a JSON-RPC error. */
export class FakeRpcError extends Error {
  constructor(
    readonly code: number,
    readonly stableCode: string,
    message: string,
    readonly retryable = false,
  ) {
    super(message);
  }
}

/**
 * A scriptable stand-in for the core over a {@link memoryTransport}. Register
 * method handlers, then push events with {@link emit}.
 */
export class FakeCore {
  readonly transport: Transport;
  readonly peer: MemoryPeer;
  private readonly handlers = new Map<string, Handler>();
  private nextSub = 1;
  /** Subscriptions opened, by ID, with their session. */
  readonly subscriptions = new Map<string, { session_id: string; from_seq: number }>();
  /** Every request received, in order. */
  readonly requests: Array<{ method: string; params: any }> = [];

  constructor() {
    const { transport, peer } = memoryTransport();
    this.transport = transport;
    this.peer = peer;
    peer.onMessage = (msg) => void this.receive(msg);
    this.on("initialize", (): InitializeResult => ({
      protocol_version: PROTOCOL_VERSION,
      server: { name: "stewpot", version: "0.0.0-fake", channel: "nightly" },
      scopes: ["administer"],
      flags: [],
      methods: [],
      client_id: "fake-client",
    }));
    this.on("events/subscribe", (p) => {
      const subscription = `sub-${this.nextSub++}`;
      this.subscriptions.set(subscription, { session_id: p.session_id, from_seq: p.from_seq ?? 1 });
      return { subscription };
    });
  }

  /** Answer `method` with `handler`'s return value (or thrown {@link FakeRpcError}). */
  on<M extends MethodName>(
    method: M,
    handler: (params: Methods[M]["params"], core: FakeCore) => Methods[M]["result"] | Promise<Methods[M]["result"]>,
  ): this;
  on(method: string, handler: Handler): this;
  on(method: string, handler: Handler): this {
    this.handlers.set(method, handler);
    return this;
  }

  /** Connect a client to this fake core. */
  connect(opts: ClientOptions = {}): Promise<Stewpot> {
    return Stewpot.open(this.transport, opts);
  }

  /** Send an event to every subscription of its session, or to one subscription. */
  emit(event: Event, subscription?: string): void {
    const subs = subscription
      ? [subscription]
      : [...this.subscriptions].filter(([, s]) => s.session_id === event.session_id).map(([id]) => id);
    for (const sub of subs) this.peer.push({ jsonrpc: "2.0", method: "event", params: { subscription: sub, event } });
  }

  /** Requests received for `method`. */
  calls(method: string): any[] {
    return this.requests.filter((r) => r.method === method).map((r) => r.params);
  }

  private async receive(msg: any): Promise<void> {
    this.requests.push({ method: msg.method, params: msg.params });
    const handler = this.handlers.get(msg.method);
    if (!handler) {
      this.peer.push({
        jsonrpc: "2.0",
        id: msg.id,
        error: {
          code: -32601,
          message: `no method ${msg.method}`,
          data: { code: "method_not_found", retryable: false },
        },
      });
      return;
    }
    try {
      const result = await handler(msg.params, this);
      this.peer.push({ jsonrpc: "2.0", id: msg.id, result: result ?? {} });
    } catch (e) {
      const err =
        e instanceof FakeRpcError ? e : new FakeRpcError(-32603, "internal", e instanceof Error ? e.message : String(e));
      this.peer.push({
        jsonrpc: "2.0",
        id: msg.id,
        error: { code: err.code, message: err.message, data: { code: err.stableCode, retryable: err.retryable } },
      });
    }
  }
}

// ------------------------------------------------------------------ recordings and replay

/** A recorded session: its description and every event, in order. */
export interface Recording {
  session: SessionInfo;
  events: Event[];
}

/** Save a recording as JSON. */
export function saveRecording(path: string, recording: Recording): void {
  writeFileSync(path, JSON.stringify(recording, null, 2));
}

/** Load a recording saved with {@link saveRecording}. */
export function loadRecording(path: string): Recording {
  return JSON.parse(readFileSync(path, "utf8")) as Recording;
}

/** Collect events from an async stream until `until` returns true (inclusive). */
export async function collect(
  stream: AsyncIterable<Event>,
  until: (e: Event) => boolean = (e) => e.type === "turn.finished",
): Promise<Event[]> {
  const out: Event[] = [];
  for await (const e of stream) {
    out.push(e);
    if (until(e)) break;
  }
  return out;
}

/**
 * A fake core that replays a recording deterministically: `session/create` and
 * `session/resume` return the recorded session, and each `turn/send` emits the
 * next recorded turn's events (from its `turn.started` to its `turn.finished`).
 */
export function replayCore(recording: Recording): FakeCore {
  const core = new FakeCore();
  const turns: Event[][] = [];
  let current: Event[] | undefined;
  for (const e of recording.events) {
    if (e.type === "turn.started") current = [];
    if (current) current.push(e);
    if (e.type === "turn.finished" && current) {
      turns.push(current);
      current = undefined;
    }
  }
  let next = 0;
  const info = { ...recording.session, last_seq: 0 };
  core.on("session/create", () => info);
  core.on("session/resume", () => info);
  core.on("session/close", () => ({}));
  core.on("turn/send", () => {
    const turn = turns[next++];
    if (!turn) throw new FakeRpcError(-32009, "conflict", "the recording has no more turns");
    const turnId = turn[0]?.turn_id ?? `turn-${next}`;
    setTimeout(() => turn.forEach((e) => core.emit(e)), 0);
    return { turn_id: turnId };
  });
  return core;
}
