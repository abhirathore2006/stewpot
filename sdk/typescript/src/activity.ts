import type { DecisionKind, DecisionSource, Event, ModelCallPurpose, Usage } from "./generated.js";

/** A turn, as the apps show it: what was asked, what was done, and the answer. */
export interface FoldedTurn {
  turnId: string;
  /** `working`, or why it ended: `end_turn`, `interrupted`, `budget`, `error` and so on. */
  state: string;
  /** What started it. */
  asked: string;
  /** What the agent said last. */
  answer: string | null;
  startedAt: string;
  /** From its start to its end. */
  ms: number | null;
  /** IDs of its calls, in order. */
  calls: string[];
  /** Files it changed, with the lines that were added and removed. */
  files: Map<string, { added: number; removed: number }>;
}

/** A tool call. What the log does not say is `null`, and never made up. */
export interface FoldedCall {
  callId: string;
  turnId: string | null;
  tool: string;
  input: unknown;
  /** `asked`, `running`, how it ended (`ok`, `error`, `rejected`, …), or `unknown` when the turn ended before it. */
  state: string;
  startedAt: string | null;
  /** How long it ran. */
  ms: number | null;
  /** How long somebody took to allow or refuse it. */
  waitedMs: number | null;
  /** Who or what decided on it last, and how. */
  decided: { decision: DecisionKind; source: DecisionSource; rule: string | null; reason: string } | null;
  added: number;
  removed: number;
  output: string | null;
}

/** A call of a model. */
export interface FoldedModelCall {
  turnId: string | null;
  /** `provider/model`. */
  model: string;
  /** `turn`, or what else needed a model, such as `review`. */
  purpose: ModelCallPurpose;
  startedAt: string;
  ms: number;
  /** Tokens and cost of this call alone. */
  usage: Usage;
}

/** Something that waits for a person. */
export interface Waiting {
  kind: "approval" | "question";
  /** To answer with `session.approvals.respond` or `session.questions.respond`. */
  requestId: string;
  callId: string | null;
  /** What is asked, on one line. */
  text: string;
  since: string;
}

/** What a session did, and whom it waits for. */
export interface Activity {
  turns: FoldedTurn[];
  calls: FoldedCall[];
  modelCalls: FoldedModelCall[];
  waiting: Waiting[];
  /** All of the session so far. */
  usage: Usage | null;
}

/**
 * Works out from the events of a session what the web app shows of it: turns, calls with their time, model
 * calls with tokens and cost, and what waits for a person. Feed it every event of one session, in order.
 */
export class ActivityFolder {
  readonly activity: Activity = { turns: [], calls: [], modelCalls: [], waiting: [], usage: null };
  private readonly turns = new Map<string, FoldedTurn>();
  private readonly calls = new Map<string, FoldedCall>();
  private readonly waits = new Map<string, string>();

  push(e: Event): void {
    const a = this.activity;
    const turn = e.turn_id ? this.turns.get(e.turn_id) : undefined;
    const call = e.call_id ? this.calls.get(e.call_id) : undefined;
    switch (e.type) {
      case "turn.started":
        if (!e.turn_id) break;
        this.turns.set(e.turn_id, { turnId: e.turn_id, state: "working", asked: e.text, answer: null, startedAt: e.ts, ms: null, calls: [], files: new Map() });
        a.turns.push(this.turns.get(e.turn_id)!);
        break;
      case "turn.finished":
        if (!turn) break;
        turn.state = e.reason;
        turn.ms = between(turn.startedAt, e.ts);
        // A call that was cut off has no end of its own, and nobody has to answer for it any more.
        for (const id of turn.calls) {
          const c = this.calls.get(id)!;
          if (c.state === "asked" || c.state === "running") c.state = "unknown";
        }
        a.waiting = a.waiting.filter((w) => !w.callId || !turn.calls.includes(w.callId));
        break;
      case "model.message": {
        const text = e.message.content.map((b) => (b.type === "text" ? b.text : "")).join("");
        if (turn && text.trim()) turn.answer = text;
        break;
      }
      case "usage.updated":
        a.usage = e.total;
        if (e.model_call) {
          const m = e.model_call;
          a.modelCalls.push({ turnId: e.turn_id ?? null, model: `${m.provider}/${m.model}`, purpose: m.purpose, startedAt: m.started, ms: m.duration_ms, usage: e.call });
        }
        break;
      case "tool.requested": {
        if (!e.call_id || call) break;
        const c: FoldedCall = { callId: e.call_id, turnId: e.turn_id ?? null, tool: e.tool, input: e.input, state: "asked", startedAt: null, ms: null, waitedMs: null, decided: null, added: 0, removed: 0, output: null };
        this.calls.set(c.callId, c);
        a.calls.push(c);
        turn?.calls.push(c.callId);
        break;
      }
      case "tool.started":
        if (call) [call.state, call.startedAt] = ["running", e.ts];
        break;
      case "tool.finished":
        if (!call) break;
        call.state = e.outcome;
        call.output = e.output;
        // Without a start in the log, the time that was measured tells how long it was.
        if (e.outcome !== "rejected") call.ms = e.duration_ms || (call.startedAt ? between(call.startedAt, e.ts) : null);
        break;
      case "file.changed": {
        const n = countDiff(e.change.diff);
        if (call) [call.added, call.removed] = [call.added + n.added, call.removed + n.removed];
        if (turn) {
          const f = turn.files.get(e.change.path) ?? { added: 0, removed: 0 };
          turn.files.set(e.change.path, { added: f.added + n.added, removed: f.removed + n.removed });
        }
        break;
      }
      case "policy.decided":
        if (call) call.decided = { decision: e.decision, source: e.source, rule: e.rule ?? null, reason: e.reason };
        break;
      case "approval.requested":
        this.wait("approval", e.request_id, e, e.summary);
        break;
      case "question.requested":
        this.wait("question", e.request_id, e, e.question);
        break;
      case "approval.resolved":
      case "question.resolved": {
        const since = this.waits.get(e.request_id);
        if (call && since && e.type === "approval.resolved") call.waitedMs = between(since, e.ts);
        a.waiting = a.waiting.filter((w) => w.requestId !== e.request_id);
        break;
      }
      default:
    }
  }

  private wait(kind: Waiting["kind"], requestId: string, e: Event, text: string): void {
    // A restarted service asks again under the same ID.
    if (!this.waits.has(requestId)) this.waits.set(requestId, e.ts);
    this.activity.waiting = this.activity.waiting.filter((w) => w.requestId !== requestId);
    this.activity.waiting.push({ kind, requestId, callId: e.call_id ?? null, text, since: this.waits.get(requestId)! });
  }
}

/** What the events of a session come to. */
export function foldActivity(events: Iterable<Event>): Activity {
  const f = new ActivityFolder();
  for (const e of events) f.push(e);
  return f.activity;
}

function between(from: string, to: string): number | null {
  const ms = Date.parse(to) - Date.parse(from);
  return Number.isNaN(ms) ? null : ms;
}

/** Lines that a unified diff adds and removes. */
function countDiff(diff: string): { added: number; removed: number } {
  let [added, removed, inside] = [0, 0, false];
  for (const l of diff.split("\n")) {
    if (l.startsWith("@@")) inside = true;
    else if (inside && l[0] === "+") added++;
    else if (inside && l[0] === "-") removed++;
  }
  return { added, removed };
}
