import assert from "node:assert/strict";
import { test } from "node:test";

import { PROTOCOL_VERSION, Stewpot, StewpotError, ToolOutput, attachment, foldMessages } from "../dist/index.js";
import { FakeCore, FakeRpcError, collect, replayCore } from "../dist/testing.js";
import { SID, ev, sessionInfo, until } from "./helpers.mjs";

function core() {
  const c = new FakeCore();
  c.on("session/create", () => sessionInfo());
  c.on("session/close", () => ({}));
  c.on("tool/register", () => ({}));
  c.on("approval/respond", () => ({}));
  c.on("tool/result", () => ({}));
  return c;
}

test("connect sends initialize with the protocol version and client capabilities", async () => {
  const c = core();
  const client = await c.connect({ clientName: "test-client" });
  const [init] = c.calls("initialize");
  assert.equal(init.protocol_version, PROTOCOL_VERSION);
  assert.equal(init.client.name, "test-client");
  assert.deepEqual(init.capabilities, { approvals: true, client_tools: true, ui_formats: [] });
  assert.deepEqual(client.info.scopes, ["administer"]);
  assert.equal(Stewpot.protocolVersion, PROTOCOL_VERSION);
  await client.close();
});

test("a major-version mismatch fails the connection", async () => {
  const c = core();
  c.on("initialize", () => ({ ...{ server: {}, scopes: [], flags: [], methods: [], client_id: "x" }, protocol_version: "9.0" }));
  await assert.rejects(c.connect(), (e) => e instanceof StewpotError && e.code === "version_mismatch");
});

test("session.create defaults the workspace and passes options", async () => {
  const c = core();
  const client = await c.connect();
  const s = await client.session.create({ mode: "plan" });
  assert.equal(s.id, SID);
  assert.deepEqual(c.calls("session/create")[0], { mode: "plan", workspace: process.cwd() });
  await client.close();
});

test("run() subscribes before sending, folds deltas and returns at turn.finished", async () => {
  const c = core();
  c.on("turn/send", (p) => {
    assert.equal(c.subscriptions.size, 1, "subscribed before the turn was sent");
    const [sub] = c.subscriptions.values();
    assert.equal(sub.from_seq, 2);
    assert.deepEqual(p.output_schema, { type: "object" });
    setTimeout(() => {
      const t = { turn_id: "t1" };
      c.emit(ev({ type: "turn.started", text: p.text }, t));
      c.emit(ev({ type: "model.delta", text: "noise from another turn" }, { turn_id: "t0" }));
      c.emit(ev({ type: "model.delta", text: "{\"ok\":" }, t));
      c.emit(ev({ type: "model.delta", text: "true}" }, t));
      c.emit(ev({ type: "model.message", message: { role: "assistant", content: [] }, stop_reason: "end_turn", model: "m" }, t));
      c.emit(ev({ type: "turn.finished", reason: "end_turn", result: "{\"ok\":true}", structured: { ok: true } }, t));
    }, 0);
    return { turn_id: "t1" };
  });
  const client = await c.connect();
  const s = await client.session.create();
  const seen = [];
  const r = await s.run("go", { outputSchema: { type: "object" }, onEvent: (e) => seen.push(e.type) });
  assert.equal(r.turnId, "t1");
  assert.equal(r.reason, "end_turn");
  assert.equal(r.text, "{\"ok\":true}");
  assert.deepEqual(r.structured, { ok: true });
  assert.deepEqual(r.messages.map((m) => m.text), ["{\"ok\":true}"]);
  assert.deepEqual(seen, ["turn.started", "model.delta", "model.delta", "model.message", "turn.finished"]);
  await client.close();
});

test("events() streams the live session and ends when the session closes", async () => {
  const c = core();
  const client = await c.connect();
  const s = await client.session.create();
  const stream = s.events();
  await until(() => c.subscriptions.size === 1);
  c.emit(ev({ type: "input.added", text: "a" }));
  c.emit(ev({ type: "from.the.future", text: "skipped" }));
  c.emit(ev({ type: "session.closed" }));
  const got = [];
  for await (const e of stream) got.push(e.type);
  assert.deepEqual(got, ["input.added", "session.closed"]);
  await client.close();
});

test("events({fromSeq}) opens its own replaying subscription", async () => {
  const c = core();
  const client = await c.connect();
  const s = await client.session.create();
  const stream = s.events({ fromSeq: 1 });
  await until(() => c.subscriptions.size === 1);
  const [[subId, sub]] = [...c.subscriptions];
  assert.equal(sub.from_seq, 1);
  c.emit(ev({ type: "turn.started", text: "old" }), subId);
  c.emit(ev({ type: "turn.finished", reason: "end_turn" }), subId);
  const events = await collect(stream);
  assert.deepEqual(events.map((e) => e.type), ["turn.started", "turn.finished"]);
  await client.close();
});

test("the approval handler answers approval.requested once; failures reject", async () => {
  const c = core();
  const client = await c.connect();
  const s = await client.session.create();
  s.onApproval((req) => {
    if (req.tool === "core.shell") throw new Error("handler bug");
    if (req.tool === "core.list") return { decision: "reject", reason: "not here" };
    return req.tool === "core.read" ? "allow_once" : "maybe";
  });
  await until(() => c.subscriptions.size === 1);
  const req = (id, tool) =>
    ev({ type: "approval.requested", request_id: id, tool, summary: "", input: {}, reason: "", timeout_ms: 1000 });
  c.emit(req("r1", "core.read"));
  c.emit(req("r1", "core.read"));
  c.emit(req("r2", "core.edit"));
  c.emit(req("r3", "core.shell"));
  await until(() => c.calls("approval/respond").length === 3);
  await new Promise((r) => setTimeout(r, 20));
  assert.deepEqual(
    c.calls("approval/respond").map((p) => [p.request_id, p.decision, p.session_id]).sort(),
    [
      ["r1", "allow_once", SID],
      ["r2", "reject", SID],
      ["r3", "reject", SID],
    ],
  );
  c.emit(req("r4", "core.list"));
  await until(() => c.calls("approval/respond").length === 4);
  assert.equal(c.calls("approval/respond")[3].reason, "not here");
  await client.close();
});

test("a client-level approval handler applies to sessions", async () => {
  const c = core();
  const client = await c.connect({ onApproval: () => "allow_session" });
  await client.session.create();
  await until(() => c.subscriptions.size === 1);
  c.emit(ev({ type: "approval.requested", request_id: "r", tool: "x", summary: "", input: {}, reason: "", timeout_ms: 1 }));
  await until(() => c.calls("approval/respond").length === 1);
  assert.equal(c.calls("approval/respond")[0].decision, "allow_session");
  await client.close();
});

test("client-side tools register and answer tool.requested with tool/result", async () => {
  const c = core();
  const client = await c.connect();
  const s = await client.session.create();
  await s.registerTool({
    name: "app.add",
    description: "Add two numbers",
    inputSchema: { type: "object", properties: { a: { type: "number" }, b: { type: "number" } } },
    capabilities: { effect: "read_only" },
    handler: ({ a, b }, ctx) => {
      assert.equal(ctx.callId, "c1");
      return { sum: a + b };
    },
  });
  await s.registerTool({
    name: "app.fail",
    description: "Always fails",
    inputSchema: {},
    capabilities: { effect: "read_only" },
    handler: () => {
      throw new Error("nope");
    },
  });
  await s.registerTool({ name: "app.show", description: "Shows", inputSchema: {}, capabilities: { effect: "read_only" }, handler: () => ToolOutput.blocks("two", [{ type: "heading", text: "Two" }]) });
  const [reg] = c.calls("tool/register");
  assert.equal(reg.session_id, SID);
  assert.equal(reg.spec.kind, "client");
  assert.equal(reg.spec.name, "app.add");
  assert.deepEqual(reg.spec.capabilities, { effect: "read_only" });
  c.emit(ev({ type: "tool.requested", tool: "app.add", input: { a: 2, b: 3 }, client_side: true }, { call_id: "c1" }));
  c.emit(ev({ type: "tool.requested", tool: "app.add", input: { a: 2, b: 3 } }, { call_id: "c-builtin" }));
  c.emit(ev({ type: "tool.requested", tool: "app.fail", input: {}, client_side: true }, { call_id: "c2" }));
  c.emit(ev({ type: "tool.requested", tool: "app.show", input: {}, client_side: true }, { call_id: "c3" }));
  await until(() => c.calls("tool/result").length === 3);
  const results = c.calls("tool/result").sort((x, y) => x.call_id.localeCompare(y.call_id));
  assert.deepEqual(results[0], { session_id: SID, call_id: "c1", output: '{"sum":5}', is_error: false });
  assert.deepEqual(results[1], { session_id: SID, call_id: "c2", output: "nope", is_error: true });
  assert.deepEqual(results[2], { session_id: SID, call_id: "c3", output: "two", is_error: false, ui: [{ format: "stewpot.blocks", payload: { blocks: [{ type: "heading", text: "Two" }] } }] });
  await client.close();
});

test("interrupt, steer, setMode and close send the right calls", async () => {
  const c = core();
  c.on("turn/interrupt", () => ({}));
  c.on("turn/steer", () => ({}));
  c.on("mode/set", (p) => sessionInfo({ mode: p.mode }));
  const client = await c.connect();
  const s = await client.session.create();
  await s.interrupt();
  await s.steer("focus on tests");
  await s.steer("see", { attachments: [attachment("a.png", new Uint8Array([1, 2, 255]))] });
  const info = await s.setMode("plan");
  assert.equal(info.mode, "plan");
  assert.equal(s.info.mode, "plan");
  await s.close();
  assert.deepEqual(c.calls("turn/interrupt"), [{ session_id: SID }]);
  assert.deepEqual(c.calls("turn/steer"), [
    { session_id: SID, text: "focus on tests" },
    { session_id: SID, text: "see", attachments: [{ name: "a.png", data: "AQL/" }] },
  ]);
  assert.deepEqual(c.calls("session/close"), [{ session_id: SID }]);
  await client.close();
});

test("errors from the core surface with code and retryable", async () => {
  const c = core();
  c.on("turn/send", () => {
    throw new FakeRpcError(-32052, "policy_rejected", "denied");
  });
  const client = await c.connect();
  const s = await client.session.create();
  await assert.rejects(s.send("x"), (e) => e instanceof StewpotError && e.code === "policy_rejected" && !e.retryable);
  await assert.rejects(client.request("schedule/list"), (e) => e.code === "method_not_found");
  await client.close();
});

test("event streams end with an error when the connection drops", async () => {
  const c = core();
  const client = await c.connect();
  const s = await client.session.create();
  const stream = s.events();
  await until(() => c.subscriptions.size === 1);
  c.peer.disconnect(new Error("boom"));
  await assert.rejects(stream.next(), /boom/);
});

test("replayCore replays a recording deterministically", async () => {
  const t = { turn_id: "rt1" };
  const recording = {
    session: sessionInfo(),
    events: [
      ev({ type: "session.started" }),
      ev({ type: "turn.started", text: "hi" }, t),
      ev({ type: "model.delta", text: "hel" }, t),
      ev({ type: "model.delta", text: "lo" }, t),
      ev({ type: "turn.finished", reason: "end_turn", result: "hello" }, t),
    ],
  };
  for (let i = 0; i < 2; i++) {
    const client = await replayCore(recording).connect();
    const s = await client.session.create();
    const r = await s.run("hi");
    assert.equal(r.text, "hello");
    assert.deepEqual(foldMessages(r.events).map((m) => m.text), ["hello"]);
    await assert.rejects(s.send("again"), (e) => e.code === "conflict");
    await client.close();
  }
});
