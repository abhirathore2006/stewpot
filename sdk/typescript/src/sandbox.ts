import type { SandboxRequest } from "./generated.js";

/**
 * For a program of yours that confines the commands of agents: what Stewpot asks it to run, and what that may touch.
 * The program runs `command` in `cwd` with `env` as all of its environment, so that it can do no more, and ends as
 * the command does.
 */
export function sandboxRequest(env: Record<string, string | undefined> = process.env): SandboxRequest {
  const text = env.STEWPOT_SANDBOX_REQUEST;
  if (text === undefined) throw new Error("STEWPOT_SANDBOX_REQUEST is not set: Stewpot starts this program");
  const request = JSON.parse(text) as SandboxRequest;
  // What a newer one leaves out or adds could matter.
  if (request.version !== 1) throw new Error(`this SDK knows version 1 of a sandbox request, not ${request.version}`);
  return request;
}
