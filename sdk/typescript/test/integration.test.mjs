// Runs against the real core when it has been built (`cargo build -p stewpot-server`
// or whichever crate provides the `stewpot` binary); skipped otherwise.
import assert from "node:assert/strict";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { Stewpot } from "../dist/index.js";
import { fakeModelScript } from "../dist/testing.js";

const binary = fileURLToPath(new URL("../../../target/debug/stewpot", import.meta.url));
const skip = !existsSync(binary) && `no core binary at ${binary}`;

test("a scripted turn runs end to end against the real core", { skip, timeout: 60_000 }, async () => {
  const dir = mkdtempSync(join(tmpdir(), "stewpot-it-"));
  const workspace = join(dir, "ws");
  const { mkdirSync } = await import("node:fs");
  mkdirSync(workspace);
  writeFileSync(join(workspace, "README.md"), "# Hello from the integration test\n");
  const fakeModel = fakeModelScript(
    [
      { tool_calls: [{ id: "call-1", name: "core.read", input: { path: "README.md" } }], stop_reason: "tool_use" },
      { text: "The README says hello.", stop_reason: "end_turn" },
    ],
    { dir },
  );
  const client = await Stewpot.spawn({ binary, fakeModel, dataDir: join(dir, "data"), args: ["--scratch-dir", join(dir, "scratch"), "--copies-dir", join(dir, "copies")], stderr: "ignore" });
  try {
    assert.ok(client.info.methods.includes("session/create"));
    const session = await client.session.create({ workspace, acknowledge_no_sandbox: true });
    session.onApproval(() => "allow_once");
    const result = await session.run("What does the README say?");
    assert.equal(result.reason, "end_turn");
    assert.match(result.text, /hello/i);
    assert.ok(result.events.some((e) => e.type === "tool.finished" && e.tool === "core.read"));
    await session.close();
  } finally {
    await client.close();
  }
});
