import assert from "node:assert/strict";
import { test } from "node:test";

import { EventRouter, LineSplitter, RpcConnection, StewpotError, TransportError } from "../dist/index.js";
import { memoryTransport } from "../dist/testing.js";
import { ev } from "./helpers.mjs";

test("line splitter handles partial chunks, CRLF and blank lines", () => {
  const s = new LineSplitter();
  assert.deepEqual(s.push('{"a":1}\n{"b"'), ['{"a":1}']);
  assert.deepEqual(s.push(':2}\r\n\n'), ['{"b":2}']);
  assert.deepEqual(s.push("{}"), []);
  assert.deepEqual(s.push("\n"), ["{}"]);
});

test("requests carry jsonrpc 2.0 framing and responses match by id in any order", async () => {
  const { transport, peer } = memoryTransport();
  const rpc = new RpcConnection(transport, () => {});
  const a = rpc.request("session/get", { session_id: "a" });
  const b = rpc.request("session/get", { session_id: "b" });
  assert.equal(peer.sent.length, 2);
  for (const m of peer.sent) assert.equal(m.jsonrpc, "2.0");
  assert.notEqual(peer.sent[0].id, peer.sent[1].id);
  peer.push({ jsonrpc: "2.0", id: peer.sent[1].id, result: "B" });
  peer.push({ jsonrpc: "2.0", id: peer.sent[0].id, result: "A" });
  assert.deepEqual(await Promise.all([a, b]), ["A", "B"]);
});

test("missing params are sent as an empty object", async () => {
  const { transport, peer } = memoryTransport();
  const rpc = new RpcConnection(transport, () => {});
  const p = rpc.request("flags/list", undefined);
  assert.deepEqual(peer.sent[0].params, {});
  peer.push({ jsonrpc: "2.0", id: peer.sent[0].id, result: {} });
  await p;
});

test("error responses become typed StewpotErrors with code and retryable", async () => {
  const { transport, peer } = memoryTransport();
  const rpc = new RpcConnection(transport, () => {});
  const p = rpc.request("turn/send", {});
  peer.push({
    jsonrpc: "2.0",
    id: peer.sent[0].id,
    error: { code: -32029, message: "slow down", data: { code: "rate_limited", retryable: true, retry_after_ms: 50 } },
  });
  await assert.rejects(p, (e) => {
    assert.ok(e instanceof StewpotError);
    assert.equal(e.code, "rate_limited");
    assert.equal(e.retryable, true);
    assert.equal(e.rpcCode, -32029);
    assert.equal(e.retryAfterMs, 50);
    return true;
  });
});

test("an error without data falls back to the numeric code", async () => {
  const { transport, peer } = memoryTransport();
  const rpc = new RpcConnection(transport, () => {});
  const p = rpc.request("nope", {});
  peer.push({ jsonrpc: "2.0", id: peer.sent[0].id, error: { code: -32601, message: "no method" } });
  await assert.rejects(p, (e) => e.code === "method_not_found" && e.retryable === false);
});

test("notifications go to the handler; junk lines are ignored; core requests are refused", async () => {
  const { transport, peer } = memoryTransport();
  const seen = [];
  new RpcConnection(transport, (method, params) => seen.push([method, params]));
  peer.push("this is not json");
  peer.push({ jsonrpc: "2.0", method: "event", params: { x: 1 } });
  peer.push({ jsonrpc: "2.0", id: 99, method: "client/do", params: {} });
  await new Promise((r) => setTimeout(r, 10));
  assert.deepEqual(seen, [["event", { x: 1 }]]);
  assert.equal(peer.sent.at(-1).id, 99);
  assert.equal(peer.sent.at(-1).error.code, -32601);
});

test("a dropped connection rejects pending requests with a retryable TransportError", async () => {
  const { transport, peer } = memoryTransport();
  const rpc = new RpcConnection(transport, () => {});
  const p = rpc.request("session/list", {});
  peer.disconnect();
  await assert.rejects(p, (e) => e instanceof TransportError && e.retryable && e.code === "unavailable");
  await assert.rejects(rpc.request("session/list", {}), TransportError);
});

test("router delivers by subscription, holds early events, skips unknown types", () => {
  const r = new EventRouter();
  const a = [];
  const b = [];
  r.register("a", (e) => a.push(e.seq));
  r.dispatch({ subscription: "a", event: ev({ type: "turn.started", text: "hi" }, { seq: 1 }) });
  r.dispatch({ subscription: "b", event: ev({ type: "turn.started", text: "early" }, { seq: 2 }) });
  r.dispatch({ subscription: "a", event: ev({ type: "from.the.future" }, { seq: 3 }) });
  r.dispatch({ subscription: "a" });
  r.dispatch(null);
  assert.deepEqual(a, [1]);
  r.register("b", (e) => b.push(e.seq));
  assert.deepEqual(b, [2]);
  r.unregister("b");
  r.dispatch({ subscription: "b", event: ev({ type: "session.closed" }, { seq: 4 }) });
  assert.deepEqual(b, [2]);
});
