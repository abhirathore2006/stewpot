// Compile-time checks of the generated method table: `npm run typecheck:tests`.
import { Stewpot, type Event, type SessionInfo } from "../../src/index.js";

export async function typed(client: Stewpot): Promise<void> {
  const info: SessionInfo = await client.request("session/create", { workspace: "/w" });
  void info.last_seq;
  // @ts-expect-error workspace is required
  await client.request("session/create", {});
  // @ts-expect-error unknown method
  await client.request("no/such/method", {});
  await client.request("flags/list"); // params optional when every field is
  const r = await client.request("turn/send", { session_id: info.session_id, text: "hi" });
  const turn: string = r.turn_id;
  void turn;
}

export function narrow(e: Event): string {
  switch (e.type) {
    case "model.delta":
      return e.text;
    case "turn.finished":
      return e.reason + (e.result ?? "");
    case "mode.changed":
      return `${e.from}->${e.to}`;
    default:
      return String(e.seq);
  }
}
