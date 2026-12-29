// Models, memory, a reviewer and summaries of this program, against the real engine (SDK-8, CTX-2). Python and Rust run the same.
import assert from "node:assert/strict";
import { existsSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { Parts } from "../dist/index.js";
import { binary, Pot } from "./pot.mjs";

const skip = !existsSync(binary) && `no core binary at ${binary}`;

const list = (spaces) => spaces.filter((s) => s.endsWith("/user")).map((space) => ({ space, id: "m1", text: "likes plums", origin: "", created_at: "" }));
const shelf = {
  list,
  search: (spaces, _query, limit) => list(spaces).slice(0, limit),
  write() {
    throw new Error("the shelf is full");
  },
  delete: async () => false,
};

test("a session uses the models, memory and reviewer of a program", { skip, timeout: 60_000 }, async (t) => {
  const pot = await Pot.start(t, []);
  const client = await pot.connect();
  const [seen, judged] = [[], []];
  const parts = new Parts()
    .provider(
      "mine",
      async (request, stream) => {
        seen.push(request);
        if (seen.length === 1) {
          // Its answer is lost. It is asked again when the client is back.
          pot.relay.cut();
          await new Promise((done) => stream.signal.addEventListener("abort", done));
        }
        if (request.messages.length === 1) {
          const call = { type: "tool_use", id: "c1", name: "core__shell", input: { command: "echo soup > made" } };
          return { message: { role: "assistant", content: [call] }, stop_reason: "tool_use" };
        }
        stream.text("Done.");
        return "Done.";
      },
      { models: ["small"], pictures: true },
    )
    .reviewer("careful", (call) => {
      judged.push([call.user_requests, call.proposed_action.tool]);
      return { verdict: "reject", reason: "not in my kitchen" };
    })
    .memory("shelf", shelf)
    .summarizer("short", (c) => `IN MY WORDS, ${c.messages.length}`);
  await client.serve(parts);
  assert.ok((await client.models.list()).models.some((m) => m.model === "client.mine/small"));
  const session = await client.sessions.create({ workspace: pot.ws, acknowledge_no_sandbox: true, mode: "auto", model: "client.mine/small", memory: "shelf", reviewer: "careful" });
  const r = await session.run("cook");
  assert.equal(r.text, "Done.");
  assert.deepEqual(judged, [[["cook"], "core.shell"]]);
  assert.ok(JSON.stringify(seen[0]).includes("likes plums"));
  const ended = r.events.filter((e) => e.type === "tool.finished");
  assert.ok(ended.length === 1 && ended[0].outcome === "rejected" && ended[0].output.includes("not in my kitchen"), JSON.stringify(ended));
  assert.ok(!existsSync(join(pot.ws, "made")));
  // They belong to one client, and what is refused changes nothing.
  const other = await pot.connect();
  await assert.rejects(other.serve(parts), /another client/);
  await other.close();
  pot.client = client;
  const bad = new Parts().memory("a/b", shelf);
  await assert.rejects(client.serve(bad), { code: "invalid_params" });
  // What was refused or has a closed client can go to another one.
  const second = await pot.connect();
  await assert.rejects(second.serve(bad), { code: "invalid_params" });
  const good = new Parts().memory("spare", shelf);
  await second.serve(good);
  await assert.rejects(client.serve(good), /another client/);
  await second.close();
  const third = await pot.connect();
  await third.serve(good);
  await third.close();
  pot.client = client;
  assert.equal((await session.run("more")).text, "Done.");
  // A conversation that is too long goes on with the summary of the program.
  writeFileSync(join(pot.dir, "data", "config.toml"), "compact_at = 20000\n");
  const long = await client.sessions.create({ workspace: pot.ws, acknowledge_no_sandbox: true, mode: "dangerous", model: "client.mine/small", summarizer: "short", config_sources: [{ kind: "user" }] });
  const compacted = (await long.run("plum ".repeat(20_000))).events.find((e) => e.type === "context.compacted");
  assert.ok(compacted.by === "short" && compacted.summary.startsWith("IN MY WORDS, 3"), JSON.stringify(compacted));
  assert.ok(JSON.stringify(seen.at(-1)).includes("IN MY WORDS"));
  await client.serve(new Parts());
  await assert.rejects(client.sessions.create({ workspace: pot.ws, model: "client.mine/small" }), /no connected program/);
});
