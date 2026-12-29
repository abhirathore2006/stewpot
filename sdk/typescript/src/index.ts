/**
 * Stewpot SDK for TypeScript and JavaScript.
 *
 * ```ts
 * import { Stewpot } from "@stewpot/sdk";
 * const stewpot = await Stewpot.spawn();
 * const session = await stewpot.session.create({ workspace: process.cwd() });
 * session.onApproval((req) => (req.tool === "core.read" ? "allow_once" : "reject"));
 * const result = await session.run("Summarise README.md");
 * console.log(result.text);
 * await stewpot.close();
 * ```
 */
export {
  Stewpot,
  Sessions,
  EventRouter,
  SDK_VERSION,
  cleanEnv,
  type ApprovalAnswer,
  type ApprovalHandler,
  type ClientOptions,
  type ConnectOptions,
  type ParamsArgs,
  type SpawnOptions,
} from "./client.js";
export { StewpotError, TransportError } from "./errors.js";
export { Extension, Parts, RetryLater, type ChannelNotification, type CommandCall, type GuardrailLook, type KeptEntry, type LongConversation, type MemoryKeeper, type ModelHandler, type ModelReply, type ModelRequest, type ModelStream, type ModelsAbout, type PanelCall, type ReviewCall, type ReviewVerdict, type SpeechCall, type ToolCall } from "./extension.js";
export { ActivityFolder, foldActivity, type Activity, type FoldedCall, type FoldedModelCall, type FoldedTurn, type Waiting } from "./activity.js";
export { MessageFolder, foldMessages, type FoldedMessage } from "./fold.js";
export { LinkConnection, type LinkOptions } from "./link.js";
export { sandboxRequest } from "./sandbox.js";
export { RpcConnection, type Connection } from "./rpc.js";
export {
  Session,
  ToolOutput,
  attachment,
  type ClientToolDefinition,
  type HookAnswer,
  type HookDefinition,
  type RunOptions,
  type SendOptions,
  type ToolCallContext,
  type TurnResult,
} from "./session.js";
export { LineSplitter, StdioTransport, WebSocketTransport, type Transport } from "./transport.js";
export * from "./generated.js";
export * as api from "./api.js";
export * as testing from "./testing.js";
