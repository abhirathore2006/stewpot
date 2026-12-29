import { randomUUID } from "node:crypto";

import { EventRouter } from "./client.js";
import { StewpotError, TransportError } from "./errors.js";
import { METHOD_SCOPES, type Event, type InitializeResult, type MethodName } from "./generated.js";
import { RpcConnection, type Connection } from "./rpc.js";
import type { Transport } from "./transport.js";

/** Options for connections that repair themselves. */
export interface LinkOptions {
  /** How long to look for a lost server, and how long a call waits for it. Default: ten minutes. */
  giveUpMs?: number;
  /** Told when the connection is lost and when it is back. */
  onLink?: (state: "lost" | "back") => void;
}

const ANSWER_MS = 20_000;
const QUIET_MS = 10_000;
/** Without a sign of life for this long, the link is dead even if nothing said so. */
const SILENCE_MS = 30_000;
const SLOWEST_RETRY_MS = 10_000;
/** How long after a new connection a session may still be on its way back into a restarted service. */
const REOPENING_MS = 15_000;
const BEGUN_MS = 60_000;

const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));

/** Calls that may be sent twice: they change nothing, or a second one finds the work done. */
const REPEATABLE: ReadonlySet<string> = new Set<MethodName>([
  "session/resume", "session/close", "session/set_model", "session/set_reviewer", "turn/interrupt", "approval/respond", "question/respond", "mode/set",
  "tool/register", "tool/result", "hook/register", "hook/unregister", "hook/result", "program/serve", "inbox/seen", "agent/set_lead", "agent/set_limits", "agent/pause", "agent/resume", "agent/stop", "agent/pause_all", "artifact/unpublish",
]);

const unknownOutcome = () =>
  new StewpotError(
    "unavailable",
    "the connection dropped before the answer came, so this may or may not have happened. Check before you repeat it",
    { retryable: false },
  );

/** The call was lost with its connection. */
class Lost extends Error {
  /** @param sent false when it never left. */
  constructor(readonly sent: boolean) {
    super("lost");
  }
}

interface Sub {
  key: string;
  session: string;
  /** The last stored event passed on. */
  last: number;
}

interface Up {
  rpc: RpcConnection;
  router: EventRouter;
  since: number;
  first: boolean;
}

/**
 * A connection that makes itself anew when it is lost (CLD-8, CLD-19). Events go on after the
 * last one seen. A call whose answer was lost is sent again only when that cannot do anything
 * twice: it changes nothing, sets something to a value, or carries an idempotency key.
 */
export class LinkConnection implements Connection {
  /** What the server said when it was last connected. */
  info?: InitializeResult;
  private up?: Up;
  private closedWith?: Error;
  private closeRequested = false;
  private readonly closeListeners: Array<(e?: Error) => void> = [];
  private readonly waiting = new Set<() => void>();
  private readonly subs = new Map<string, Sub>();
  private nextSub = 1;
  /** Turns that are in the log for sure. */
  private readonly begun = new Set<string>();

  private constructor(
    private readonly dial: () => Promise<Transport>,
    private readonly hello: (rpc: Pick<Connection, "request">) => Promise<InitializeResult>,
    private readonly opts: LinkOptions,
    private readonly onNotification: (method: string, params: unknown) => void,
  ) {}

  /** Connect. A server that cannot be reached the first time is an error at once. */
  static async open(
    dial: () => Promise<Transport>,
    hello: (rpc: Pick<Connection, "request">) => Promise<InitializeResult>,
    opts: LinkOptions,
    onNotification: (method: string, params: unknown) => void,
  ): Promise<LinkConnection> {
    const link = new LinkConnection(dial, hello, opts, onNotification);
    await link.connect(true);
    return link;
  }

  get isClosed(): boolean {
    return this.closedWith !== undefined;
  }

  /** True while the server can be reached. */
  get connected(): boolean {
    return this.up !== undefined;
  }

  /** When the current connection was made, or undefined without one. */
  get since(): number | undefined {
    return this.up?.since;
  }

  /** Whether events may be about things that were settled while nobody was connected. */
  get reopening(): boolean {
    return this.up !== undefined && !this.up.first && Date.now() - this.up.since < REOPENING_MS;
  }

  onClose(fn: (e?: Error) => void): void {
    if (this.closedWith) fn(this.closeRequested ? undefined : this.closedWith);
    else this.closeListeners.push(fn);
  }

  async close(): Promise<void> {
    this.closeRequested = true;
    const up = this.up;
    this.closed(new TransportError("connection closed"));
    await up?.rpc.close();
  }

  /** Call a method, through lost connections and restarts of the service. */
  async request(method: string, params: unknown): Promise<unknown> {
    const p = { ...(params as Record<string, unknown> | undefined) };
    const until = Date.now() + this.giveUp;
    let sent = false;
    for (;;) {
      const up = await this.connection(until, sent);
      // An older service does not know the key, and would do it twice.
      const keyed = method === "turn/send" || method === "session/create" || !!this.info?.keyed_methods?.includes(method);
      const again = keyed || REPEATABLE.has(method) || method === "events/subscribe" || METHOD_SCOPES[method as MethodName] === "read_events";
      if (sent && !again) throw unknownOutcome();
      if (keyed && !p.idempotency_key) p.idempotency_key = randomUUID();
      try {
        if (method === "events/subscribe") return await this.subscribe(up, p);
        const v = await this.send(up, method, p);
        // Accepted is not begun: a service that dies in between forgets the turn. Then it is
        // sent again, with the same key.
        if (method === "turn/send" && !(await this.hasBegun(up, String(p.session_id), String((v as any).turn_id)))) continue;
        return v;
      } catch (e) {
        if (e instanceof Lost) {
          sent ||= e.sent;
          if (!e.sent) {
            await sleep(100);
            continue;
          }
          if (again) continue;
          throw unknownOutcome();
        }
        const wait = this.pause(method, e, until);
        if (wait === undefined) throw e;
        await sleep(wait);
      }
    }
  }

  /** Stop a subscription. */
  drop(key: string): void {
    this.subs.delete(key);
  }

  private get giveUp(): number {
    return this.opts.giveUpMs ?? 600_000;
  }

  /** How long to wait before a refused call is sent again, or undefined to pass the refusal on. */
  private pause(method: string, e: unknown, until: number): number | undefined {
    if (!(e instanceof StewpotError) || Date.now() > until) return undefined;
    // Not taken on at all.
    if (e.code === "rate_limited") return Math.min(Math.max(e.retryAfterMs ?? 500, 50), 5000);
    // The service is stopping, and will be back.
    if (e.code === "unavailable" && method === "turn/send") return 500;
    // A restarted service asks again after a moment, under the same ID.
    if (e.code === "not_found" && method.endsWith("/respond") && this.reopening) return 300;
    return undefined;
  }

  private changed(): void {
    for (const fn of [...this.waiting]) fn();
  }

  /** Until something changes, or the time comes. */
  private change(until: number): Promise<void> {
    return new Promise((resolve) => {
      const done = () => {
        clearTimeout(timer);
        this.waiting.delete(done);
        resolve();
      };
      const timer = setTimeout(done, Math.min(Math.max(until - Date.now(), 0), 2 ** 31 - 1));
      this.waiting.add(done);
    });
  }

  private async connection(until: number, sent: boolean): Promise<Up> {
    for (;;) {
      if (this.closedWith) throw this.closedWith;
      if (this.up) return this.up;
      if (Date.now() >= until) throw sent ? unknownOutcome() : new TransportError("not connected, so nothing was sent");
      await this.change(until);
    }
  }

  private async send(up: Up, method: string, params: unknown): Promise<unknown> {
    try {
      return await up.rpc.request(method, params);
    } catch (e) {
      // Still open: the socket is about to close, and took nothing.
      if (e instanceof TransportError) throw new Lost(up.rpc.isClosed);
      throw e;
    }
  }

  private async subscribe(up: Up, params: Record<string, unknown>): Promise<{ subscription: string }> {
    const session = String(params.session_id);
    const sub: Sub = { key: `link-${this.nextSub++}`, session, last: Number(params.from_seq ?? 1) - 1 };
    this.subs.set(sub.key, sub);
    try {
      await this.follow(up, sub);
    } catch (e) {
      if (!(e instanceof Lost)) {
        this.subs.delete(sub.key);
        throw e;
      }
      // The next connection renews it.
    }
    return { subscription: sub.key };
  }

  private async follow(up: Up, sub: Sub): Promise<void> {
    const r = (await this.send(up, "events/subscribe", { session_id: sub.session, from_seq: sub.last + 1 })) as { subscription: string };
    up.router.register(r.subscription, (e) => {
      // A connection that was given up may still have some to say.
      if (this.up === up) this.pass(sub, e);
    });
  }

  private pass(sub: Sub, event: Event): void {
    if (!this.subs.has(sub.key)) return;
    if (!event.ephemeral) {
      if (event.seq <= sub.last) return;
      sub.last = event.seq;
    }
    if (event.type === "session.closed") this.subs.delete(sub.key);
    this.onNotification("event", { subscription: sub.key, event });
    if (event.type === "turn.started" && event.turn_id) {
      this.begun.add(event.turn_id);
      if (this.begun.size > 64) this.begun.delete(this.begun.values().next().value!);
      this.changed();
    }
  }

  /** Wait until a turn is in the log. False when the connection was lost first. */
  private async hasBegun(up: Up, session: string, turn: string): Promise<boolean> {
    // A hook may take its time over the prompt.
    const until = Date.now() + BEGUN_MS;
    while (!this.closedWith && Date.now() < until) {
      if (this.begun.has(turn) || ![...this.subs.values()].some((s) => s.session === session)) return true;
      if (this.up !== up) return false;
      await this.change(until);
    }
    return true;
  }

  private async connect(first: boolean): Promise<void> {
    const transport = await this.dial();
    const router = new EventRouter();
    let heard = Date.now();
    const rpc = new RpcConnection(transport, (method, params) => {
      heard = Date.now();
      if (method === "event") router.dispatch(params);
      else if (method.startsWith("program.")) this.onNotification(method, params);
    });
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const late = new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new TransportError("the server does not answer")), ANSWER_MS);
      });
      this.info = await Promise.race([this.hello(rpc), late]);
    } catch (e) {
      void rpc.close().catch(() => undefined);
      throw e;
    } finally {
      clearTimeout(timer);
    }
    if (this.closeRequested) {
      await rpc.close();
      throw new TransportError("connection closed");
    }
    const up: Up = { rpc, router, since: Date.now(), first };
    this.up = up;
    // WebSockets in browsers and Node have no ping of their own, so ask for something when it is quiet.
    let asked = false;
    const beat = setInterval(() => {
      if (Date.now() - heard > SILENCE_MS) return this.lost(up);
      if (asked || Date.now() - heard < QUIET_MS) return;
      asked = true;
      const alive = () => {
        heard = Date.now();
        asked = false;
      };
      // Any answer will do, also that there is no such method.
      rpc.request("ping", {}).then(alive, () => {
        if (!rpc.isClosed) alive();
      });
    }, 1000);
    (beat as { unref?: () => void }).unref?.();
    rpc.onClose(() => {
      clearInterval(beat);
      this.lost(up);
    });
    for (const s of this.subs.values()) void this.renew(up, s);
    this.changed();
  }

  /** Go on with a subscription after its last event. */
  private async renew(up: Up, sub: Sub): Promise<void> {
    for (let i = 0; i < 15; i++) {
      try {
        return await this.follow(up, sub);
      } catch (e) {
        if (e instanceof Lost || this.up !== up || !this.subs.has(sub.key)) return;
        if (e instanceof StewpotError && (e.code === "not_found" || e.code === "forbidden")) break;
        // It may still be opening after a restart.
        await sleep(1000);
      }
    }
    this.subs.delete(sub.key);
    this.onNotification("subscription.failed", { subscription: sub.key });
    this.changed();
  }

  private lost(up: Up): void {
    if (this.up !== up || this.closedWith) return;
    this.up = undefined;
    void up.rpc.close().catch(() => undefined);
    this.changed();
    this.opts.onLink?.("lost");
    void this.keep();
  }

  private async keep(): Promise<void> {
    const start = Date.now();
    for (let pause = 250; !this.closedWith; pause = Math.min(pause * 2, SLOWEST_RETRY_MS)) {
      await sleep(pause);
      if (this.closedWith) return;
      try {
        await this.connect(false);
        this.opts.onLink?.("back");
        return;
      } catch (e) {
        const refused = e instanceof StewpotError && (e.code === "unauthenticated" || e.code === "version_mismatch");
        if (refused) this.closed(e);
        else if (Date.now() - start > this.giveUp) this.closed(new TransportError(`the server could not be reached again: ${e instanceof Error ? e.message : e}`));
      }
    }
  }

  private closed(error: Error): void {
    if (this.closedWith) return;
    this.closedWith = error;
    this.up = undefined;
    this.changed();
    for (const fn of this.closeListeners.splice(0)) fn(this.closeRequested ? undefined : error);
  }
}
