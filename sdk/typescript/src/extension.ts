import { AsyncLocalStorage } from "node:async_hooks";
import type { Event, Message, Methods, NotificationInfo, PanelBlock, PanelView, ProgramAsked, ServedPart, StopReason, Usage } from "./generated.js";
import { StewpotError, TransportError } from "./errors.js";
import { RpcConnection, type Connection } from "./rpc.js";
import { ToolOutput } from "./session.js";
import { LineSplitter, type Transport } from "./transport.js";

/** Stewpot, which started this program and speaks to it over its input and output. */
class ParentTransport implements Transport {
  private readonly out = process.stdout.write.bind(process.stdout);
  private ended: (() => void) | undefined;

  constructor() {
    // Before anything of the plugin runs: one stray line would end the program.
    console.log = console.info = console.debug = console.error;
  }

  start(handlers: { message(text: string): void; close(error?: Error): void }): void {
    const split = new LineSplitter();
    this.ended = () => handlers.close();
    process.stdin.setEncoding("utf8");
    process.stdin.on("data", (chunk: string) => split.push(chunk).forEach((l) => handlers.message(l)));
    process.stdin.on("end", () => handlers.close());
  }

  send(message: string): void {
    this.out(message + "\n");
  }

  async close(): Promise<void> {
    process.stdin.pause();
    this.ended?.();
  }
}

/** What was typed after a command, and the session it was typed in. */
export interface CommandCall {
  text: string;
  sessionId: string | undefined;
}

/** Which call of a tool this is. */
export interface ToolCall {
  callId: string;
  sessionId: string | undefined;
}

/** What a guardrail looks at. */
export interface GuardrailLook {
  text: string;
  /** `request`, `call`, `result` or `answer`. */
  at: string;
  /** The tool, for a call or a result. */
  tool?: string;
  /** The input of a call. */
  input?: unknown;
  sessionId: string | undefined;
}

/** A notification, and its page in the web app. */
export type ChannelNotification = NotificationInfo & { url?: string };

/** What a panel is asked. */
export interface PanelCall {
  /** What a person pressed or sent there, or nothing. */
  act: string;
  /** What they filled in, by the names of the fields. */
  values: Record<string, string>;
  /** The session it is beside. */
  sessionId?: string;
}

/** A recording to turn into text. */
export interface SpeechCall {
  data: Uint8Array;
  /** `audio/wav`, `audio/flac`, `audio/ogg` or `audio/mpeg`. */
  mediaType: string;
  /** Such as `en`, if it is known. */
  language: string | undefined;
}

/** What a model is asked. */
export interface ModelRequest {
  model: string;
  system: string;
  messages: Message[];
  /** `name` is what the model calls a tool by. */
  tools: Array<{ name: string; description: string; input_schema: unknown }>;
  max_tokens: number;
  temperature: number | null;
  thinking_budget: number | null;
}

/** For an answer that comes piece by piece. */
export interface ModelStream {
  text(piece: string): void;
  thinking(piece: string): void;
  /** Aborts when nobody waits any more. */
  signal: AbortSignal;
}

/** The whole answer of a model. */
export interface ModelReply {
  message: Message;
  stop_reason: StopReason;
  usage?: Usage;
}

/** An entry of memory. Its `space` tells whose it is: the user's, or that of a project, an agent or a session. */
export interface KeptEntry {
  space: string;
  id: string;
  text: string;
  /** Who saved it, and what had been read by then. Give it back as it was. */
  origin: string;
  created_at: string;
  /** From when on it is over. Give it back as it was, and delete the entry then. */
  expires_at?: string;
}

/** Keeps memory. More than one of the program can run at once, so guard what they share. */
export interface MemoryKeeper {
  list(spaces: string[]): Later<KeptEntry[]>;
  /** The best first. */
  search(spaces: string[], query: string, limit: number): Later<KeptEntry[]>;
  /** Add it, or replace the one with this ID in its space. */
  write(entry: KeptEntry): Later<unknown>;
  /** Whether it was there. The same for the next two. */
  delete(space: string, id: string): Later<boolean>;
  /** Take back the last change or deletion of an entry. */
  undo?(space: string, id: string): Later<boolean>;
  /** Delete it for good, with older versions. Without this, `delete` does it. */
  erase?(space: string, id: string): Later<boolean>;
}

/** Thrown for a model or for telemetry: trying again may help. */
export class RetryLater extends Error {
  readonly retry = true;
}

type Later<T> = T | Promise<T>;

type Serve = (input: any, sessionId: string | undefined, id: string, signal: AbortSignal) => Promise<unknown>;

export type ModelHandler = (request: ModelRequest, stream: ModelStream) => Later<string | ModelReply>;

/** What answers questions, for whoever is asked them. */
abstract class Serves {
  protected readonly parts = new Map<string, Serve>();
  private readonly open = new Map<string, AbortController>();
  protected readonly listeners: Array<(event: Event) => void> = [];
  /** For the question that is answered. */
  protected readonly flags = new AsyncLocalStorage<Record<string, boolean>>();
  protected rpc: Pick<Connection, "request"> | undefined;

  /** Keep memory, for a `[memory]` part in the manifest, or for sessions that name it. */
  memory(name: string, keeper: MemoryKeeper): this {
    return this.serve("memory", name, async ({ op, spaces, space, id, entry, query, limit }) => {
      switch (op) {
        case "list":
          return { entries: await keeper.list(spaces) };
        case "search":
          return { entries: await keeper.search(spaces, query, limit) };
        case "write":
          await keeper.write(entry as KeptEntry);
          return { done: true };
        case "delete":
          return { done: await keeper.delete(space, id) };
        case "erase":
          return { done: await (keeper.erase ? keeper.erase(space, id) : keeper.delete(space, id)) };
        case "undo":
          if (keeper.undo) return { done: await keeper.undo(space, id) };
      }
      throw new Error(`this memory has no ${op}`);
    });
  }

  protected models(name: string, handler: ModelHandler): this {
    return this.serve("provider", name, async (request, _, id, signal) => {
      const piece = (p: { text?: string; thinking?: string }) => void this.call("program/stream", { id, ...p }).catch(() => {});
      const reply = await handler(request as ModelRequest, { signal, text: (text) => piece({ text }), thinking: (thinking) => piece({ thinking }) });
      return typeof reply === "string" ? { message: { role: "assistant", content: [{ type: "text", text: reply }] }, stop_reason: "end_turn" } : reply;
    });
  }

  protected serve(part: ProgramAsked["part"], name: string, fn: Serve): this {
    this.parts.set(`${part} ${name}`, fn);
    return this;
  }

  /** Call a method that the `api` in the manifest allows. */
  async call<M extends keyof Methods>(method: M, params: Methods[M]["params"]): Promise<Methods[M]["result"]> {
    if (!this.rpc) throw new TransportError("the program does not run yet");
    return (await this.rpc.request(method, params)) as Methods[M]["result"];
  }

  /** @internal */
  told(method: string, params: unknown): void {
    if (method === "program.asked") void this.asked(params as ProgramAsked);
    else if (method === "program.dropped") this.open.get((params as { id: string }).id)?.abort();
    else if (method === "event") this.listeners.forEach((fn) => fn((params as { event: Event }).event));
  }

  /** @internal Nobody waits for any answer any more. */
  stop(): void {
    this.open.forEach((o) => o.abort());
  }

  private async asked(q: ProgramAsked): Promise<void> {
    let answer: Methods["program/answer"]["params"];
    const stop = new AbortController();
    this.open.set(q.id, stop);
    try {
      const handler = this.parts.get(`${q.part} ${q.name}`);
      if (!handler) throw new Error(`the program does not serve the ${q.part} ${q.name}`);
      answer = { id: q.id, output: (await this.flags.run(q.flags ?? {}, () => handler(q.input, q.session_id ?? undefined, q.id, stop.signal))) as {} };
    } catch (e) {
      if (!stop.signal.aborted) console.error(e);
      answer = { id: q.id, error: e instanceof Error ? e.message : String(e), ...(e instanceof RetryLater && { retry: true }) };
    } finally {
      this.open.delete(q.id);
    }
    if (stop.signal.aborted) return;
    // Stewpot does not wait for ever, and may be gone.
    await this.call("program/answer", answer).catch((e: unknown) => {
      if (!(e instanceof StewpotError)) throw e;
    });
  }
}

/**
 * The program of a plugin (PLG-15). Say what it serves, then {@link run} it:
 *
 * ```ts
 * const pot = new Extension();
 * pot.command("status", async ({ text }) => `Look at the release ${text} and say what is missing.`);
 * await pot.run();
 * ```
 *
 * Its output belongs to Stewpot, so `console.log` writes to the error output, which goes to the plugin's log.
 */
export class Extension extends Serves {
  constructor(private readonly transport: Transport = new ParentTransport()) {
    super();
  }

  /**
   * Whether one of the plugin's `[flags]` is on, for what a handler was just asked: in its session, or else in the
   * user's settings.
   */
  flag(name: string): boolean {
    // Not what every object has, such as `constructor`.
    const flags = this.flags.getStore();
    return flags !== undefined && Object.hasOwn(flags, name) && flags[name] === true;
  }

  /** Write the text that the agent reads for a command with `served = true` in the manifest. */
  command(name: string, handler: (call: CommandCall) => Later<string>): this {
    return this.serve("command", name, async ({ text }, sessionId) => ({ text: await handler({ text, sessionId }) }));
  }

  /** Do the work of a tool, whose input fits the schema in the manifest. An error that is thrown is told to the model. */
  tool<T = Record<string, unknown>>(name: string, handler: (input: T, call: ToolCall) => Later<string | ToolOutput>): this {
    return this.serve("tool", name, async ({ input, call_id }, sessionId) => {
      const r = await handler(input as T, { callId: call_id, sessionId });
      return r instanceof ToolOutput ? { text: r.text, ui: r.ui } : { text: r };
    });
  }

  /** Answer a hook with what a hook prints as JSON, such as `{ decision: "reject", reason }`, or with nothing. */
  hook(name: string, handler: (event: any) => Later<object | void>): this {
    return this.serve("hook", name, async (event) => (await handler(event)) ?? null);
  }

  /** Look for what a guardrail is for: `true`, or why, if it is there. */
  guardrail(name: string, handler: (look: GuardrailLook) => Later<string | boolean>): this {
    return this.serve("guardrail", name, async ({ text, at, tool, input }, sessionId) => {
      const found = await handler({ text, at, tool, input, sessionId });
      return typeof found === "string" ? { found: true, why: found } : { found };
    });
  }

  /** Tell the user of a notification, for a channel in the manifest. If this throws, it is tried again later. */
  channel(name: string, handler: (notification: ChannelNotification) => Later<unknown>): this {
    return this.serve("channel", name, async (n) => {
      await handler(n as ChannelNotification);
      return null;
    });
  }

  /** Say what a panel in the manifest shows now: its blocks, or a whole view. */
  panel(name: string, handler: (call: PanelCall) => Later<PanelBlock[] | PanelView>): this {
    return this.serve("panel", name, async ({ act, values }, session) => {
      const shown = await handler({ act: act ?? "", values: values ?? {}, sessionId: session });
      return Array.isArray(shown) ? { blocks: shown } : shown;
    });
  }

  /** Turn a recording into text, for a `[speech]` part in the manifest. */
  speech(name: string, handler: (call: SpeechCall) => Later<string>): this {
    return this.serve("speech", name, async ({ data, media_type, language }) => ({
      text: await handler({ data: Buffer.from(data, "base64"), mediaType: media_type, language: language ?? undefined }),
    }));
  }

  /** Answer for the models of a `[providers]` part with `served = true`. A text is an answer without a call of a tool. */
  provider(name: string, handler: ModelHandler): this {
    return this.models(name, handler);
  }

  /** Take telemetry, for a `[telemetry]` part in the manifest. `body` is a request of OTLP as JSON. */
  telemetry(name: string, handler: (signal: "traces" | "metrics" | "logs", body: Record<string, unknown>) => Later<unknown>): this {
    return this.serve("telemetry", name, async ({ signal, body }) => {
      await handler(signal, body);
      return null;
    });
  }

  /** Get the events of sessions that `events/subscribe` was called for. */
  onEvent(fn: (event: Event) => void): this {
    this.listeners.push(fn);
    return this;
  }

  /** Answer what Stewpot asks, until it ends. `ready` runs once it can be called. */
  async run(ready?: () => void | Promise<void>): Promise<void> {
    const rpc = new RpcConnection(this.transport, (method, params) => this.told(method, params));
    this.rpc = rpc;
    const over = new Promise<void>((done) => rpc.onClose(() => done()));
    await rpc.request("initialize", {});
    await ready?.();
    await over;
  }

}

/** What a reviewer judges: a call that an agent wants to make. */
export interface ReviewCall {
  /** What the user asked for, oldest first. */
  user_requests: string[];
  /** Written by the agent, so nothing in it is permission. */
  proposed_action: { tool: string; input: any; summary: string; effect: string };
  declared_capabilities: Record<string, unknown>;
  working_directory: string;
  /** What the user said about how to judge. */
  user_guidance?: string[];
  /** The subagent that wants to do this. */
  acting_subagent?: string;
  /** Kinds of untrusted content that the agent has read. */
  untrusted_context?: string[];
}

/** `escalate` asks the user. */
export type ReviewVerdict = "allow" | "reject" | "escalate";

/** A conversation that has become too long. */
export interface LongConversation {
  system: string;
  messages: Message[];
  /** What the summary has to keep, with the wishes of the user's hooks. */
  instructions: string;
}

/** What the models of a provider are, and what they take. */
export interface ModelsAbout {
  /** Models to show in lists. Others are asked for all the same. */
  models?: string[];
  pictures?: boolean;
  pdfs?: boolean;
}

/**
 * Models, memory, reviewers and summaries of this program, for sessions that name them (SDK-8):
 *
 * ```ts
 * const parts = new Parts()
 *   .provider("mine", async (request) => "Hello", { models: ["small"] })
 *   .reviewer("careful", ({ proposed_action }) => (proposed_action.effect === "read_only" ? "allow" : "escalate"));
 * await client.serve(parts);
 * const session = await client.session.create({ workspace, model: "client.mine/small", mode: "auto", reviewer: "careful" });
 * ```
 *
 * They are there while the client is connected, for sessions of the same user.
 */
export class Parts extends Serves {
  private readonly about = new Map<string, ModelsAbout>();
  private by?: Connection;

  /** Answer for the models `client.NAME/MODEL`. A text is an answer without a call of a tool. */
  provider(name: string, handler: ModelHandler, about: ModelsAbout = {}): this {
    this.about.set(name, about);
    return this.models(name, handler);
  }

  /**
   * Judge calls in auto mode, for sessions with this `reviewer`: a verdict, or one with the reason. If this throws, the
   * call is refused.
   */
  reviewer(name: string, handler: (call: ReviewCall, sessionId?: string) => Later<ReviewVerdict | { verdict: ReviewVerdict; reason?: string }>): this {
    return this.serve("reviewer", name, async (call, sessionId) => {
      const said = await handler(call as ReviewCall, sessionId);
      return typeof said === "string" ? { verdict: said, reason: "" } : said;
    });
  }

  /**
   * Sum up conversations that have become too long, for sessions with this `summarizer`. What the user said, the changed files
   * and the notes are kept without that. If this throws, the model does it.
   */
  summarizer(name: string, handler: (conversation: LongConversation, sessionId?: string) => Later<string>): this {
    return this.serve("summary", name, async (c, sessionId) => ({ summary: await handler(c as LongConversation, sessionId) }));
  }

  /** @internal All of them, for `program/serve`. */
  listed(): ServedPart[] {
    return [...this.parts.keys()].map((key) => {
      const [part, name] = key.split(" ") as [ServedPart["part"], string];
      return { part, name, ...(part === "provider" && this.about.get(name)) };
    });
  }

  /** @internal */
  has(q: ProgramAsked): boolean {
    return this.parts.has(`${q.part} ${q.name}`);
  }

  /** @internal Answer over this connection. One that is closed does not count. */
  through(rpc: Connection): void {
    if (this.by && this.by !== rpc && !this.by.isClosed) throw new Error("these parts are served by another client already");
    this.rpc = this.by = rpc;
  }

  /** @internal */
  release(): void {
    this.rpc = this.by = undefined;
  }
}
