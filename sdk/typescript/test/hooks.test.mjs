// Hooks that run in this program, against the real engine with the fake model (SDK-5). Python and Rust run the same.
import assert from "node:assert/strict";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { until } from "./helpers.mjs";
import { binary, Pot } from "./pot.mjs";

const skip = !existsSync(binary) && `no core binary at ${binary}`;
const given = JSON.parse(readFileSync(new URL("../../conformance/hooks.json", import.meta.url), "utf8"));

test("functions of a program decide before calls and are told after them", { skip, timeout: 60_000 }, async (t) => {
  const pot = await Pot.start(t, given.model);
  const client = await pot.connect();
  for (const [name, text] of Object.entries(given.files)) writeFileSync(join(pot.ws, name), text);
  const session = await client.sessions.create({ workspace: pot.ws, acknowledge_no_sandbox: true, allow: given.allow, deny: given.deny });
  const reasons = [];
  session.onApproval((r) => (reasons.push(r.reason), "reject"));
  const [asked, told] = [[], []];
  await session.addHook({
    name: "guard",
    tools: ["core.r*"],
    timeoutMs: 20_000,
    async before(call, s) {
      assert.equal(s, session);
      asked.push(call.input.path);
      const { fail, stay_away, ...says } = given.says[call.input.path];
      if (fail) throw new Error("a secret of this program");
      if (stay_away) {
        pot.relay.cut();
        await until(() => pot.links.includes("lost"));
        return;
      }
      return says;
    },
    after(call) {
      told.push([call.input.path, call.outcome, call.output]);
      throw new Error("nobody minds");
    },
  });
  const r = await session.run("read them");
  assert.equal(r.text, "Done.");
  const ended = r.events.filter((e) => e.type === "tool.finished");
  assert.deepEqual(ended.map((e) => e.outcome), given.outcomes.map((o) => o[0]));
  given.outcomes.forEach(([, text], i) => assert.ok(ended[i].output.includes(text), `${i}: ${ended[i].output}`));
  assert.ok(!JSON.stringify(r.events).includes("a secret of this program"));
  assert.deepEqual(asked, given.asked);
  assert.ok(reasons.length === 1 && reasons[0].includes("look twice"), reasons.join());
  await until(() => told.length >= given.told.length);
  // The first may have ended while the connection was away.
  assert.deepEqual(told.at(-1).slice(0, 2), given.told.at(-1).slice(0, 2));
  assert.ok(told.at(-1)[2].includes(given.told.at(-1)[2]));

  await session.removeHook("guard");
  const free = await session.run("again");
  assert.ok(free.events.some((e) => e.type === "tool.finished" && e.outcome === "ok"));
  assert.equal(asked.length, given.asked.length);
});

test("an answer that is none, and a hook without its program, refuse the call", { skip, timeout: 60_000 }, async (t) => {
  const read = { tool_calls: [{ id: "c1", name: "core.read", input: { path: "a.txt" } }] };
  const pot = await Pot.start(t, [read, { text: "one" }, { ...read, tool_calls: [{ ...read.tool_calls[0], id: "c2" }] }, { text: "two" }, { ...read, tool_calls: [{ ...read.tool_calls[0], id: "c3" }] }, { text: "three" }]);
  const client = await pot.connect();
  writeFileSync(join(pot.ws, "a.txt"), "a");
  const session = await client.sessions.create({ workspace: pot.ws, acknowledge_no_sandbox: true, allow: given.allow });
  await session.addHook({ name: "guard", timeoutMs: 500, before: () => "yes" });
  await assert.rejects(session.addHook({ name: "guard" }), { code: "invalid_params" });
  const outcome = async () => (await session.run("go")).events.find((e) => e.type === "tool.finished").outcome;
  assert.equal(await outcome(), "rejected");
  // Another program has the session now, and does not know of the hook.
  await session.close();
  const again = await client.sessions.resume({ session_id: session.id });
  const r = await again.run("go");
  assert.equal(r.events.find((e) => e.type === "tool.finished").outcome, "rejected");
  assert.ok(r.events.some((e) => e.type === "hook.ran" && e.outcome === "failed" && e.message.includes("no answer")));
  // Two programs with a hook of the same name: only the later one is asked.
  let asked = 0;
  await again.addHook({ name: "guard", before: () => (asked++, "continue") });
  const second = await pot.connect();
  t.after(() => client.close());
  const theirs = await second.sessions.resume({ session_id: session.id });
  await theirs.addHook({ name: "guard", before: () => new Promise((done) => setTimeout(done, 200, { decision: "reject", reason: "the later one" })) });
  const last = (await again.run("go")).events.find((e) => e.type === "tool.finished");
  assert.ok(last.outcome === "rejected" && last.output.includes("the later one"), last.output);
  assert.equal(asked, 0);
});
