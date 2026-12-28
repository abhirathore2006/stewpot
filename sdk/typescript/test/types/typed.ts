// Compile-time checks of the generated method table: `npm run typecheck:tests`.
import { Stewpot, type Event, type HookInput, type HookOutput, type OwnHookInput, type OwnHookOutput, type SessionInfo } from "../../src/index.js";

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

/** A program for a command hook reads and answers with the types of the protocol (HOOK-6). */
export function hook(input: HookInput | OwnHookInput): HookOutput | OwnHookOutput {
  if ("event" in input) {
    // @ts-expect-error a hook of Stewpot's own events cannot have the user asked
    const wrong: OwnHookOutput = { decision: "ask" };
    void wrong;
    return input.event === "pre_tool" && input.tool === "core.shell" ? { decision: "reject", reason: input.summary } : {};
  }
  switch (input.hook_event_name) {
    case "PreToolUse":
      return { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: input.tool_name } };
    case "SessionStart":
      return { hookSpecificOutput: { additionalContext: input.source } };
    case "Stop":
      return input.stop_hook_active ? {} : { decision: "block", reason: "run the tests" };
    // @ts-expect-error no such event
    case "FileChanged":
      return {};
    default:
      return { continue: true, systemMessage: input.cwd };
  }
}
