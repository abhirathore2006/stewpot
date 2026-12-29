import { resolve } from "node:path";
import { ClientApi, SessionsBase, type ParamsArgs } from "./api.js";
import { StewpotError, TransportError } from "./errors.js";
import {
  EVENT_TYPES,
  PROTOCOL_VERSION,
  type ApprovalDecision,
  type Event,
  type EventApprovalRequested,
  type EventNotification,
  type IdempotencyKey,
  type InitializeResult,
  type MethodName,
  type Methods,
  type SessionCreateParams,
  type SessionForkParams,
  type SessionInfo,
  type ProgramAsked,
  type SessionResumeParams,
} from "./generated.js";
import type { Parts } from "./extension.js";
import { LinkConnection, type LinkOptions } from "./link.js";
import { RpcConnection, type Connection } from "./rpc.js";
import { Session } from "./session.js";
import { StdioTransport, WebSocketTransport, type Transport } from "./transport.js";

/** SDK version, reported to the core in `initialize`. */
export const SDK_VERSION = "0.1.0";

export type { ParamsArgs };

/**
 * An answer to an approval request. With `seen`, the `state` that `session.approvals.preview` gave, a yes only
 * counts while the file is still as it was shown. With a `reject`, the agent reads the `reason`.
 */
export type ApprovalAnswer = ApprovalDecision | { decision: ApprovalDecision; seen?: string; reason?: string };

/** Decides an approval request (POL-9). Throwing or returning anything else rejects. */
export type ApprovalHandler = (request: EventApprovalRequested, session: Session) => ApprovalAnswer | Promise<ApprovalAnswer>;

/** Options shared by every way of connecting. */
export interface ClientOptions {
  /** Client name reported in `initialize`. */
  clientName?: string;
  /** Default approval handler for every session of this client. */
  onApproval?: ApprovalHandler;
}

/** Options for {@link Stewpot.connect}. */
export interface ConnectOptions extends ClientOptions, LinkOptions {
  /** Whether to connect again by itself when the connection is lost. Default: true. */
  reconnect?: boolean;
  /** A PEM certificate to trust instead of the public authorities. Needs the `ws` package. */
  ca?: string;
}

/** Options for {@link Stewpot.spawn}. */
export interface SpawnOptions extends ClientOptions {
  /** Path to the `stewpot` binary. Defaults to `stewpot` on PATH. */
  binary?: string;
  /** Extra arguments after `serve --stdio`. */
  args?: string[];
  /**
   * Environment variables for the core. The core gets only PATH, HOME and these;
   * nothing else from this process leaks in (CSEC-15). Pass provider keys here.
   */
  env?: Record<string, string>;
  /** A fake-model script (see `testing.fakeModelScript`): passed as `--fake-model`. */
  fakeModel?: string;
  /** State directory: passed as `--data-dir`. */
  dataDir?: string;
  /** A program that confines the commands of agents, with its whole path: passed as `--sandbox-program`. See `sandboxRequest`. */
  sandboxProgram?: string;
  /** A container image that each command of an agent runs in, with Docker or Podman. */
  sandboxContainer?: string;
  /** Working directory of the core. */
  cwd?: string;
  /** Where the core's log output goes. Defaults to this process's stderr. */
  stderr?: "inherit" | "ignore" | "pipe";
}

type EventSink = (event: Event) => void;

/**
 * Routes `event` notifications to subscriptions. Events for a subscription that
 * is not registered yet are held until it is: the core may send events before
 * the client has read the `events/subscribe` response.
 */
export class EventRouter {
  private readonly sinks = new Map<string, EventSink>();
  private readonly early = new Map<string, Event[]>();
  private readonly dropped = new Set<string>();
  static readonly MAX_EARLY = 10_000;
  private static readonly KNOWN: ReadonlySet<string> = new Set(EVENT_TYPES);

  register(subscription: string, sink: EventSink): void {
    this.sinks.set(subscription, sink);
    const held = this.early.get(subscription);
    this.early.delete(subscription);
    for (const e of held ?? []) sink(e);
  }

  /** Stop delivering; later events for the subscription are discarded. */
  unregister(subscription: string): void {
    this.sinks.delete(subscription);
    this.early.delete(subscription);
    this.dropped.add(subscription);
  }

  /** Deliver one notification's params. Unknown event types are skipped (PROTO-4). */
  dispatch(params: unknown): void {
    const p = params as Partial<EventNotification> | undefined;
    if (!p || typeof p.subscription !== "string" || !p.event || typeof p.event !== "object") return;
    if (!EventRouter.KNOWN.has((p.event as { type?: string }).type ?? "")) return;
    const sink = this.sinks.get(p.subscription);
    if (sink) return sink(p.event);
    if (this.dropped.has(p.subscription)) return;
    const held = this.early.get(p.subscription) ?? [];
    if (held.length < EventRouter.MAX_EARLY) held.push(p.event);
    this.early.set(p.subscription, held);
  }
}

/** `client.sessions`. What starts or goes on with a session gives a {@link Session} to work with. */
export class Sessions extends SessionsBase {
  constructor(private readonly stewpot: Stewpot) {
    super(stewpot);
  }

  /** Start a session. `workspace` defaults to the current directory. */
  async create(params: Omit<SessionCreateParams, "workspace"> & { workspace?: string } = {}): Promise<Session> {
    return this.stewpot.adopt(await this.client.request("session/create", { ...params, workspace: params.workspace ?? process.cwd() }));
  }

  /** Go on with a session, or attach to it, by ID or name (SID-3, SID-4). */
  async resume(params: SessionResumeParams | string): Promise<Session> {
    return this.stewpot.adopt(await this.client.request("session/resume", typeof params === "string" ? { session_id: params } : params));
  }

  /** Start a second session with what the first one said, up to a point. */
  async fork(params: (SessionForkParams & IdempotencyKey) | string): Promise<Session> {
    return this.stewpot.adopt(await this.client.request("session/fork", typeof params === "string" ? { session_id: params } : params));
  }
}

/** A connection to the Stewpot core. */
export class Stewpot extends ClientApi {
  private readonly rpc: Connection;
  /** @internal */
  readonly link?: LinkConnection;
  /** @internal */
  readonly router = new EventRouter();
  private initResult?: InitializeResult;
  private readonly live = new Set<Session>();
  /** What this program serves, and what it has offered and has no answer about yet. */
  private parts?: Parts;
  private offered?: Parts;
  private serving: Promise<unknown> = Promise.resolve();
  /** @internal */
  defaultApproval?: ApprovalHandler;

  /** Sessions: start, find and go on with them. */
  readonly sessions: Sessions = new Sessions(this);
  /** The same as {@link sessions}. */
  readonly session: Sessions = this.sessions;

  /** Build a client on any transport. Most callers want {@link spawn} or {@link connect}. */
  constructor(transport: Transport | LinkConnection, opts: ClientOptions = {}) {
    super();
    this.defaultApproval = opts.onApproval;
    if (transport instanceof LinkConnection) {
      this.rpc = this.link = transport;
    } else {
      this.rpc = new RpcConnection(transport, (method, params) => this.notified(method, params));
    }
    this.rpc.onClose((err) => {
      this.stopParts();
      for (const s of this.live) s.connectionClosed(err);
    });
  }

  /** Spawn the core as `stewpot serve --stdio` with a clean environment and connect over its pipes. */
  static async spawn(opts: SpawnOptions = {}): Promise<Stewpot> {
    const args = ["serve", "--stdio"];
    if (opts.fakeModel) args.push("--fake-model", opts.fakeModel);
    if (opts.dataDir) args.push("--data-dir", opts.dataDir);
    if (opts.sandboxProgram) args.push("--sandbox-program", resolve(opts.sandboxProgram));
    if (opts.sandboxContainer) args.push("--sandbox-container", opts.sandboxContainer);
    args.push(...(opts.args ?? []));
    const transport = StdioTransport.spawn({
      binary: opts.binary ?? "stewpot",
      args,
      env: cleanEnv(opts.env),
      cwd: opts.cwd,
      stderr: opts.stderr,
    });
    return Stewpot.open(transport, opts);
  }

  /**
   * Connect to a running server over WebSocket. The token authenticates (PROTO-12), so without
   * TLS this only connects to this computer.
   *
   * A lost connection is made again by itself: events go on after the last one seen, approvals
   * stay answerable, and no turn is started twice. A call that is not safe to repeat fails with
   * "may or may not have happened" when its answer was lost.
   */
  static async connect(url: string, token: string, opts: ConnectOptions = {}): Promise<Stewpot> {
    const dial = () => WebSocketTransport.open(url, token, { ca: opts.ca });
    if (opts.reconnect === false) return Stewpot.open(await dial(), opts, token);
    let client: Stewpot | undefined;
    const link = await LinkConnection.open(dial, async (rpc) => {
      const info = await hello(rpc, opts.clientName, token);
      // What was asked over the last connection is over. Sessions that go on want these at once.
      client?.stopParts();
      if (client?.parts) {
        await rpc.request("program/serve", { parts: client.parts.listed() });
      }
      return info;
    }, opts, (m, p) => client?.notified(m, p));
    client = new Stewpot(link, opts);
    return client;
  }

  /** Connect over an existing transport and run `initialize`. */
  static async open(transport: Transport, opts: ClientOptions = {}, token?: string): Promise<Stewpot> {
    const client = new Stewpot(transport, opts);
    try {
      await client.initialize(opts.clientName, token);
    } catch (e) {
      await client.close().catch(() => undefined);
      throw e;
    }
    return client;
  }

  /** The `initialize` result: negotiated version, scopes, flags and methods. */
  get info(): InitializeResult {
    const info = this.link?.info ?? this.initResult;
    if (!info) throw new StewpotError("invalid_request", "not initialised");
    return info;
  }

  /** False while a lost connection is being made again, and after the connection has closed. */
  get connected(): boolean {
    return this.link ? this.link.connected : !this.rpc.isClosed;
  }

  /**
   * Serve models, memory, reviewers and summaries of this program while this client is connected (SDK-8). This is all that it
   * serves from now on. Needs the `administer` scope.
   */
  serve(parts: Parts): Promise<void> {
    const done = this.serving.then(async () => {
      parts.through(this.rpc);
      this.offered = parts;
      try {
        await this.request("program/serve", { parts: parts.listed() });
        this.parts = parts;
      } finally {
        this.offered = undefined;
        if (this.parts !== parts) parts.release();
      }
    });
    this.serving = done.catch(() => {});
    return done;
  }

  private stopParts(): void {
    this.parts?.stop();
    this.offered?.stop();
  }

  private askParts(method: string, params: unknown): void {
    const asked = method === "program.asked";
    const isNew = asked && this.offered?.has(params as ProgramAsked);
    if (isNew || !asked) this.offered?.told(method, params);
    if (!isNew) this.parts?.told(method, params);
  }

  private notified(method: string, params: unknown): void {
    if (method === "event") this.router.dispatch(params);
    if (method.startsWith("program.")) this.askParts(method, params);
    if (method === "subscription.failed") {
      const key = (params as { subscription: string }).subscription;
      for (const s of this.live) s.subscriptionFailed(key);
    }
  }

  /** @internal */
  unsubscribe(subscription: string): void {
    this.router.unregister(subscription);
    this.link?.drop(subscription);
  }

  /** Protocol version this SDK speaks (SDK-10). */
  static readonly protocolVersion = PROTOCOL_VERSION;

  private async initialize(clientName?: string, token?: string): Promise<InitializeResult> {
    this.initResult = await hello(this.rpc, clientName, token);
    return this.initResult;
  }

  /** Call a protocol method with typed parameters and result. */
  request<M extends MethodName>(method: M, ...args: ParamsArgs<M>): Promise<Methods[M]["result"]> {
    return this.rpc.request(method, args[0] ?? {}) as Promise<Methods[M]["result"]>;
  }

  /** Set the approval handler sessions use when they have none of their own. */
  onApproval(handler: ApprovalHandler | undefined): void {
    this.defaultApproval = handler;
    for (const s of this.live) s.refreshHandlers();
  }

  /** Wrap a session description in a {@link Session}. */
  adopt(info: SessionInfo): Session {
    const s = new Session(this, info);
    this.live.add(s);
    s.refreshHandlers();
    return s;
  }

  /** @internal */
  forget(session: Session): void {
    this.live.delete(session);
  }

  /** Close the connection; a spawned core is stopped. */
  async close(): Promise<void> {
    if (!this.rpc.isClosed) await this.rpc.close();
  }
}

async function hello(rpc: Pick<Connection, "request">, clientName?: string, token?: string): Promise<InitializeResult> {
  const result = (await rpc.request("initialize", {
    protocol_version: PROTOCOL_VERSION,
    client: { name: clientName ?? "@stewpot/sdk", version: SDK_VERSION },
    capabilities: { approvals: true, client_tools: true, ui_formats: [] },
    ...(token ? { token } : {}),
  })) as InitializeResult;
  if (result.protocol_version.split(".")[0] !== PROTOCOL_VERSION.split(".")[0]) {
    throw new StewpotError("version_mismatch", `core speaks ${result.protocol_version}, SDK speaks ${PROTOCOL_VERSION}`);
  }
  return result;
}

/**
 * PATH, HOME, where the user keeps Stewpot's folders, and the caller's variables, nothing else (CSEC-15). Without the
 * folders the core would not know which ones to close, nor the user's deny rules.
 */
export function cleanEnv(extra: Record<string, string> = {}): Record<string, string> {
  const env: Record<string, string> = {};
  for (const k of ["PATH", "HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME"]) {
    const v = process.env[k];
    if (v !== undefined) env[k] = v;
  }
  return { ...env, ...extra };
}

export { TransportError };
