import { SessionApi } from "./api.js";
import type { ApprovalHandler, Stewpot } from "./client.js";
import { StewpotError, TransportError } from "./errors.js";
import { MessageFolder, type FoldedMessage } from "./fold.js";
import type {
  ApprovalDecision,
  Attachment,
  AttachmentInput,
  CapabilityDecl,
  Event,
  EventApprovalRequested,
  EventHookRequested,
  EventToolRequested,
  HookDecision,
  HookMoment,
  HookResultParams,
  IdempotencyKey,
  Mode,
  PanelBlock,
  SessionForkParams,
  SessionInfo,
  TurnSendResult,
  UiContent,
} from "./generated.js";
import { AsyncQueue } from "./queue.js";

/** Options for {@link Session.send} and {@link Session.run}. */
export interface SendOptions {
  /** JSON Schema the final answer must match; the core validates and retries (SDK-7). */
  outputSchema?: unknown;
  /** Idempotency key (PROTO-12). */
  idempotencyKey?: string;
  /** Pictures and PDFs, made with {@link attachment} (ATT-1). */
  attachments?: AttachmentInput[];
}

/** A picture or a PDF for a message, from its content. The core finds out what it is. */
export function attachment(name: string, content: Uint8Array): AttachmentInput {
  let s = "";
  // In parts: a call takes only so many arguments.
  for (let i = 0; i < content.length; i += 0x8000) s += String.fromCharCode(...content.subarray(i, i + 0x8000));
  return { name, data: btoa(s) };
}

/** Options for {@link Session.run}. */
export interface RunOptions extends SendOptions {
  /** Called with each event of the turn as it arrives. */
  onEvent?: (event: Event) => void;
}

/** The outcome of {@link Session.run}. */
export interface TurnResult {
  turnId: string;
  /** Why the turn ended: `end_turn`, `interrupted`, `budget`, `paused`, `stuck`, `error`. */
  reason: string;
  /** Final answer text. */
  text: string;
  /** Final answer parsed against the output schema, when one was given. */
  structured?: unknown;
  /** Assistant messages, folded from deltas. */
  messages: FoldedMessage[];
  /**
   * Every event of the turn, in order. When the service restarted meanwhile, also those of the
   * turn that went on with it, and `turnId` is that one's.
   */
  events: Event[];
}

/**
 * What a tool gives back when people are to see more than the model: `text` is for the model, and `ui` for people. The model
 * does not get `ui`, so `text` has to say what counts.
 */
export class ToolOutput {
  constructor(
    readonly text: string,
    readonly ui: UiContent[] = [],
  ) {}

  /** Show the parts of a panel, except buttons and forms. All clients of Stewpot can. */
  static blocks(text: string, blocks: PanelBlock[]): ToolOutput {
    return new ToolOutput(text, [{ format: "stewpot.blocks", payload: { blocks } }]);
  }
}

/** Context passed to a client-side tool handler. */
export interface ToolCallContext {
  session: Session;
  callId: string;
  event: EventToolRequested;
}

/** A tool implemented in this process and called back by the core (SDK-4). */
export interface ClientToolDefinition<Input = any> {
  /** Name, such as `app.lookup_order`. */
  name: string;
  /** Description shown to the model. */
  description: string;
  /** JSON Schema for the input. */
  inputSchema: unknown;
  /** Capability declaration; the core enforces it. */
  capabilities: CapabilityDecl;
  /** JSON Schema for the output, if any. */
  outputSchema?: unknown;
  /** Runs the tool. A string is returned as-is, and so is a `ToolOutput`; anything else is sent as JSON. Throwing reports an error. */
  handler(input: Input, ctx: ToolCallContext): unknown | Promise<unknown>;
}

/** What a hook says to a call. Nothing, or `"continue"`: the policy decides as it would without the hook. */
export type HookAnswer =
  | void
  | undefined
  | HookDecision
  | { decision: HookDecision; reason?: string }
  /** The whole input the tool gets instead. It is checked like the first one, and the hook is asked once more. */
  | { decision?: "continue"; input: unknown };

/** Functions of this process around the tool calls of a session and its subagents (SDK-5). */
export interface HookDefinition {
  /** Name, for the log and for people. One with the same name takes the place of the first. */
  name: string;
  /** Which tools, as names with `*`. All when left out. */
  tools?: string[];
  /** How long `before` may take, in milliseconds: 60000 when left out, and at most 600000. The call is refused after that. */
  timeoutMs?: number;
  /** Asked before a call is decided on. It can only be stricter than the policy. Throwing refuses the call. */
  before?(call: EventHookRequested, session: Session): HookAnswer | Promise<HookAnswer>;
  /** Told after a call, with `outcome` and `output`. Not told of what ended while the connection was away. */
  after?(call: EventHookRequested, session: Session): unknown;
}

type Answer = { decision: ApprovalDecision; seen?: string; reason?: string };

/** How long a restarted service has to go on with a turn. */
const GOES_ON_MS = 30_000;

/** A live session: send turns, stream events, answer approvals and tool calls. */
export class Session extends SessionApi {

  private live?: Promise<void>;
  private readonly listeners = new Set<AsyncQueue<Event>>();
  private readonly handlers = new Map<string, ClientToolDefinition>();
  /** By registration: another program can have a hook of the same name. */
  private readonly hooks = new Map<string, HookDefinition>();
  private registering: Promise<unknown> = Promise.resolve();
  private approval?: ApprovalHandler;
  private subscription?: string;
  /** Approvals and tool calls taken on, with the answer once there is one. */
  private readonly answers = new Map<string, Promise<unknown>>();
  private ended = false;

  /** @internal Use `client.session.create()` or `client.adopt()`. */
  constructor(
    private readonly stewpot: Stewpot,
    /** Latest description returned by the core. */
    public info: SessionInfo,
  ) {
    super(stewpot, info.session_id);
  }

  /** Start a turn. Returns once the core has accepted it; follow it with {@link events}. */
  send(text: string, opts: SendOptions = {}): Promise<TurnSendResult> {
    return this.stewpot.request("turn/send", {
      session_id: this.id,
      text,
      ...(opts.outputSchema !== undefined ? { output_schema: opts.outputSchema } : {}),
      ...(opts.idempotencyKey ? { idempotency_key: opts.idempotencyKey } : {}),
      ...(opts.attachments?.length ? { attachments: opts.attachments } : {}),
    });
  }

  /**
   * Typed event stream (SDK-6). Without `fromSeq` it follows the session's live
   * stream from now on; with it, the core replays from that sequence number
   * (PROTO-7). The stream ends when the session closes.
   */
  events(opts: { fromSeq?: number } = {}): AsyncIterableIterator<Event> {
    if (opts.fromSeq === undefined) {
      const q = this.attach();
      this.ensureLive().catch((e) => q.end(e));
      return q;
    }
    let subscription: string | undefined;
    const q = new AsyncQueue<Event>(() => {
      if (subscription) this.stewpot.unsubscribe(subscription);
    });
    this.stewpot
      .request("events/subscribe", { session_id: this.id, from_seq: opts.fromSeq })
      .then(({ subscription: sub }) => {
        subscription = sub;
        this.stewpot.router.register(sub, (e) => {
          q.push(e);
          if (e.type === "session.closed") q.end();
        });
      })
      .catch((e) => q.end(e));
    return q;
  }

  /** Send a message and wait for the turn to finish, folding deltas into messages. */
  async run(text: string, opts: RunOptions = {}): Promise<TurnResult> {
    await this.ensureLive();
    const q = this.attach();
    try {
      let { turn_id } = await this.send(text, opts);
      // How the turn ended, when a restart of the service cut it short.
      let cut: Extract<Event, { type: "turn.finished" }> | undefined;
      let folder = new MessageFolder();
      const events: Event[] = [];
      const messages: FoldedMessage[] = [];
      const done = (e: Extract<Event, { type: "turn.finished" }>): TurnResult => ({
        turnId: turn_id,
        reason: e.reason,
        text: e.result ?? messages.at(-1)?.text ?? "",
        structured: e.structured ?? undefined,
        messages,
        events,
      });
      for (;;) {
        const next = cut ? await this.goesOn(q) : await q.next();
        // Nothing went on with it.
        if (next === undefined) return done(cut!);
        if (next.done) break;
        const e = next.value;
        if (cut && e.type === "turn.started" && e.cause?.startsWith("restart") && e.turn_id) {
          [turn_id, cut, folder] = [e.turn_id, undefined, new MessageFolder()];
        }
        // The service gave the turn up.
        if (cut && e.type === "error" && !e.turn_id) return done(cut);
        if (e.turn_id && e.turn_id !== turn_id) continue;
        if (e.type === "session.closed") throw new StewpotError("conflict", "the session closed during the turn");
        events.push(e);
        opts.onEvent?.(e);
        const m = folder.push(e);
        if (m) messages.push(m);
        if (e.type === "turn.finished") {
          const restart = e.reason === "shutdown" || (e.reason === "error" && e.result === "The turn was interrupted by a restart.");
          if (!this.stewpot.link || !restart) return done(e);
          cut = e;
        }
      }
      throw new TransportError("the event stream ended before the turn finished");
    } finally {
      await q.return();
    }
  }

  /** The next event, or undefined when a service that is back does not go on with the turn. */
  private async goesOn(q: AsyncQueue<Event>): Promise<IteratorResult<Event> | undefined> {
    const start = Date.now();
    let timer: ReturnType<typeof setInterval> | undefined;
    const late = new Promise<undefined>((resolve) => {
      timer = setInterval(() => {
        const since = this.stewpot.link?.since;
        if (since !== undefined && Date.now() - Math.max(start, since) > GOES_ON_MS) resolve(undefined);
      }, 500);
    });
    try {
      return await Promise.race([q.next(), late]);
    } finally {
      clearInterval(timer);
    }
  }

  /** Stop the running turn (PROTO-6). */
  async interrupt(): Promise<void> {
    await this.stewpot.request("turn/interrupt", { session_id: this.id });
  }

  /**
   * Queue a message for the next step boundary of the running turn (PROTO-6). If the turn ends
   * before it is read, it starts the next turn.
   */
  async steer(text: string, opts: Pick<SendOptions, "attachments"> = {}): Promise<void> {
    await this.stewpot.request("turn/steer", {
      session_id: this.id,
      text,
      ...(opts.attachments?.length ? { attachments: opts.attachments } : {}),
    });
  }

  /** Change the permission mode. Loosening needs the change_mode scope (CSEC-9). */
  async setMode(mode: Mode): Promise<SessionInfo> {
    this.info = await this.stewpot.request("mode/set", { session_id: this.id, mode });
    return this.info;
  }

  /** Use another model from the next request on. */
  async setModel(model: string): Promise<SessionInfo> {
    this.info = await this.stewpot.request("session/set_model", { session_id: this.id, model });
    return this.info;
  }

  /** Start a second session with what this one said, up to `from_seq` or its end. */
  fork(params: Omit<SessionForkParams, "session_id"> & IdempotencyKey = {}): Promise<Session> {
    return this.stewpot.sessions.fork({ ...params, session_id: this.id });
  }

  /** The content of a file that went with a message, and what is known of it (ATT-1). */
  async attachment(id: string): Promise<{ info: Attachment; content: Uint8Array }> {
    const r = await this.attachments.read(id);
    return { info: r.info, content: Uint8Array.from(atob(r.data), (c) => c.charCodeAt(0)) };
  }

  /** Answer approval requests for this session with `handler` (POL-9). */
  onApproval(handler: ApprovalHandler | undefined): void {
    this.approval = handler;
    this.refreshHandlers();
  }

  /** Register a client-side tool and answer the core's calls to it (SDK-4). */
  async registerTool<Input = any>(tool: ClientToolDefinition<Input>): Promise<void> {
    await this.ensureLive();
    await this.stewpot.request("tool/register", {
      session_id: this.id,
      spec: {
        name: tool.name,
        description: tool.description,
        input_schema: tool.inputSchema,
        capabilities: tool.capabilities,
        kind: "client",
        ...(tool.outputSchema !== undefined ? { output_schema: tool.outputSchema } : {}),
      },
    });
    this.handlers.set(tool.name, tool as ClientToolDefinition);
  }

  /**
   * Have functions of this process asked before the tool calls of this session, or told after them (SDK-5). The hook
   * stays with the session: calls are refused while no program answers for it. Add it again after `resume` or `fork`.
   */
  async addHook(hook: HookDefinition): Promise<void> {
    const at: HookMoment[] = [...(hook.before ? ["pre_tool" as const] : []), ...(hook.after ? ["post_tool" as const] : [])];
    await this.ensureLive();
    const one = this.stewpot
      .request("hook/register", {
        session_id: this.id,
        name: hook.name,
        at,
        ...(hook.tools ? { tools: hook.tools } : {}),
        ...(hook.timeoutMs !== undefined ? { timeout_ms: hook.timeoutMs } : {}),
      })
      .then(({ registration }) => {
        this.forgetHook(hook.name);
        this.hooks.set(registration, hook);
      });
    // A question can come before the answer to this.
    this.registering = Promise.allSettled([this.registering, one]);
    await one;
  }

  private forgetHook(name: string): void {
    for (const [id, h] of this.hooks) if (h.name === name) this.hooks.delete(id);
  }

  /** Take a hook away. */
  async removeHook(name: string): Promise<void> {
    await this.stewpot.request("hook/unregister", { session_id: this.id, name });
    this.forgetHook(name);
  }

  /** Close the session. Event streams end. */
  async close(): Promise<void> {
    try {
      await this.stewpot.request("session/close", { session_id: this.id });
    } finally {
      this.finish();
    }
  }

  /** Delete the session with its log and scratchpad. Event streams end. */
  async delete(): Promise<void> {
    await this.stewpot.request("session/delete", { session_id: this.id });
    this.finish();
  }

  /** @internal Start the live subscription when a handler needs it. */
  refreshHandlers(): void {
    if (this.approval ?? this.stewpot.defaultApproval) this.ensureLive().catch(() => undefined);
  }

  /** @internal */
  connectionClosed(error?: Error): void {
    this.finish(error);
  }

  private attach(): AsyncQueue<Event> {
    const q = new AsyncQueue<Event>(() => this.listeners.delete(q));
    if (this.ended) q.end();
    else this.listeners.add(q);
    return q;
  }

  /** One subscription per session feeds every listener and the handlers. */
  private ensureLive(): Promise<void> {
    this.live ??= this.stewpot
      .request("events/subscribe", { session_id: this.id, from_seq: this.info.last_seq + 1 })
      .then(({ subscription }) => {
        this.subscription = subscription;
        this.stewpot.router.register(subscription, (e) => this.deliver(e));
      });
    return this.live;
  }

  /** @internal The server is back but does not have the session any more. */
  subscriptionFailed(key: string): void {
    if (key === this.subscription) this.finish(new StewpotError("not_found", "the server cannot go on with this session"));
  }

  private deliver(e: Event): void {
    if (e.type === "approval.requested") void this.answerApproval(e);
    if (e.type === "tool.requested" && e.client_side) void this.answerTool(e);
    if (e.type === "hook.requested") void this.answerHook(e);
    for (const q of this.listeners) q.push(e);
    if (e.type === "session.closed") this.finish();
  }

  /** Whether something was settled while this client was not connected. */
  private async settled(e: Event, by: (later: Event) => boolean): Promise<boolean> {
    if (!this.stewpot.link?.reopening) return false;
    const r = await this.stewpot.request("events/read", { session_id: this.id, from_seq: e.seq + 1 }).catch(() => undefined);
    return r?.events.some(by) ?? false;
  }

  private async answerApproval(e: EventApprovalRequested): Promise<void> {
    const handler = this.approval ?? this.stewpot.defaultApproval;
    if (!handler) return;
    const key = `approval:${e.request_id}`;
    // A restarted service asks again under the same ID, and gets the same answer.
    let answer = this.answers.get(key) as Promise<Answer | undefined> | undefined;
    if (answer && !this.stewpot.link) return;
    if (!answer) {
      answer = this.decide(handler, e);
      this.answers.set(key, answer);
    }
    const given = await answer;
    if (!given) return;
    await this.stewpot
      .request("approval/respond", { session_id: this.id, request_id: e.request_id, ...given })
      .catch(() => undefined);
  }

  private async decide(handler: ApprovalHandler, e: EventApprovalRequested): Promise<Answer | undefined> {
    try {
      if (await this.settled(e, (l) => l.type === "approval.resolved" && l.request_id === e.request_id)) return undefined;
      const d = await handler(e, this);
      const given = typeof d === "object" && d !== null ? { decision: d.decision, ...(d.seen !== undefined ? { seen: d.seen } : {}), ...(d.reason !== undefined ? { reason: d.reason } : {}) } : { decision: d };
      if (["allow_once", "allow_session", "reject"].includes(given.decision)) return given;
      console.error(`stewpot: the approval handler returned ${String(given.decision)}; rejecting ${e.tool}`);
    } catch (err) {
      console.error(`stewpot: the approval handler failed; rejecting ${e.tool}:`, err);
    }
    return { decision: "reject" };
  }

  private async answerTool(e: EventToolRequested): Promise<void> {
    const tool = this.handlers.get(e.tool);
    const callId = e.call_id;
    if (!tool || !callId || this.answers.has(`tool:${callId}`)) return;
    this.answers.set(`tool:${callId}`, Promise.resolve());
    let output: string;
    let isError = false;
    let ui: UiContent[] = [];
    try {
      // Not for a call the core has given up on.
      if (await this.settled(e, (l) => l.type === "tool.finished" && l.call_id === callId)) return;
      const r = await tool.handler(e.input, { session: this, callId, event: e });
      if (r instanceof ToolOutput) ({ text: output, ui } = r);
      else output = typeof r === "string" ? r : JSON.stringify(r ?? null);
    } catch (err) {
      output = err instanceof Error ? err.message : String(err);
      isError = true;
    }
    await this.stewpot
      .request("tool/result", { session_id: this.id, call_id: callId, output, is_error: isError, ...(ui.length > 0 && { ui }) })
      .catch(() => undefined);
  }

  private async answerHook(e: EventHookRequested): Promise<void> {
    if (!this.hooks.has(e.registration)) await this.registering;
    const hook = this.hooks.get(e.registration);
    if (!hook || this.answers.has(`hook:${e.request_id}`)) return;
    this.answers.set(`hook:${e.request_id}`, Promise.resolve());
    let given: Pick<HookResultParams, "decision" | "reason" | "input">;
    try {
      if (e.at === "post_tool") return void (await hook.after?.(e, this));
      const r = (await hook.before?.(e, this)) ?? "continue";
      given = typeof r === "string" ? { decision: r } : { ...r, decision: r.decision ?? ("input" in r ? "continue" : ("" as HookDecision)) };
      if (!["continue", "reject", "ask"].includes(given.decision)) throw new TypeError(`it returned ${JSON.stringify(r)}`);
    } catch (err) {
      console.error(`stewpot: the hook ${e.hook} failed${e.at === "pre_tool" ? `; rejecting ${e.tool}` : ""}:`, err);
      if (e.at === "post_tool") return;
      given = { decision: "reject", reason: "the hook failed" };
    }
    const { decision, reason, input } = given;
    await this.stewpot
      .request("hook/result", {
        session_id: this.id,
        request_id: e.request_id,
        decision,
        ...(reason !== undefined ? { reason } : {}),
        ...(input !== undefined ? { input } : {}),
      })
      .catch(() => undefined);
  }

  private finish(error?: Error): void {
    if (this.ended) return;
    this.ended = true;
    for (const q of [...this.listeners]) q.end(error);
    this.listeners.clear();
    this.stewpot.forget(this);
  }
}
