import type { Event, EventModelMessage, Message, StopReason } from "./generated.js";

/** A complete assistant message, folded from `model.delta` events (SDK-6). */
export interface FoldedMessage {
  /** Answer text. */
  text: string;
  /** Reasoning text, when the model streamed any. */
  thinking: string;
  /** The `model.message` that closed it; absent when the turn ended mid-stream. */
  message?: Message;
  stopReason?: StopReason;
  model?: string;
  /** Turn it belongs to. */
  turnId?: string;
}

/**
 * Folds streamed deltas into complete messages. Feed it every event; it returns a
 * message each time one completes. Text in the closing `model.message` wins over
 * the deltas, which may have been dropped (they are ephemeral).
 */
export class MessageFolder {
  private text = "";
  private thinking = "";
  private turnId: string | undefined;

  /** Text streamed so far for the message in progress. */
  get partial(): { text: string; thinking: string } {
    return { text: this.text, thinking: this.thinking };
  }

  push(event: Event): FoldedMessage | undefined {
    switch (event.type) {
      case "model.delta":
        if (event.thinking) this.thinking += event.text;
        else this.text += event.text;
        this.turnId = event.turn_id ?? this.turnId;
        return undefined;
      case "model.message":
        return this.complete(event);
      case "turn.finished":
        return this.flush();
      default:
        return undefined;
    }
  }

  /** Return what was streamed without a closing message, if anything. */
  flush(): FoldedMessage | undefined {
    if (!this.text && !this.thinking) return undefined;
    const out: FoldedMessage = { text: this.text, thinking: this.thinking, turnId: this.turnId };
    this.reset();
    return out;
  }

  private complete(event: EventModelMessage): FoldedMessage {
    const blocks = event.message.content;
    const text = blocks.flatMap((b) => (b.type === "text" ? [b.text] : [])).join("");
    const thinking = blocks.flatMap((b) => (b.type === "thinking" ? [b.thinking] : [])).join("");
    const out: FoldedMessage = {
      text: text || this.text,
      thinking: thinking || this.thinking,
      message: event.message,
      stopReason: event.stop_reason,
      model: event.model,
      turnId: event.turn_id ?? this.turnId,
    };
    this.reset();
    return out;
  }

  private reset(): void {
    this.text = "";
    this.thinking = "";
    this.turnId = undefined;
  }
}

/** Fold a recorded event list into its assistant messages. */
export function foldMessages(events: Iterable<Event>): FoldedMessage[] {
  const folder = new MessageFolder();
  const out: FoldedMessage[] = [];
  for (const e of events) {
    const m = folder.push(e);
    if (m) out.push(m);
  }
  const rest = folder.flush();
  if (rest) out.push(rest);
  return out;
}
