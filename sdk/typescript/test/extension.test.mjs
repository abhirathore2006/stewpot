// The program of a plugin (PLG-15): what it answers, and the same as a real plugin of the real core.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, mkdtempSync, realpathSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { Extension, RetryLater, Stewpot } from "../dist/index.js";
import { fakeModelScript, memoryTransport } from "../dist/testing.js";
import { ev, until } from "./helpers.mjs";
import { binary } from "./pot.mjs";

const asked = (id, name, text) => ({ jsonrpc: "2.0", method: "program.asked", params: { id, part: "command", name, input: { text }, session_id: "s1" } });

test("a program hears which flags are on for each question", async () => {
  const { transport, peer } = memoryTransport();
  const said = {};
  peer.onMessage = (m) => {
    if (m.method === "program/answer") said[m.params.id] = m.params.output.text;
    peer.push({ jsonrpc: "2.0", id: m.id, result: {} });
  };
  const pot = new Extension(transport);
  pot.command("status", async () => {
    const before = pot.flag("fast");
    await new Promise((done) => setTimeout(done, 20));
    return `${before} ${pot.flag("fast")} ${pot.flag("constructor")}`;
  });
  let ready = false;
  const over = pot.run(() => void (ready = true));
  await until(() => ready);
  [{ fast: true }, { fast: false }, undefined].forEach((flags, i) => {
    const q = asked(`${i}`, "status", "");
    peer.push({ ...q, params: { ...q.params, flags } });
  });
  await until(() => Object.keys(said).length === 3);
  assert.deepEqual(said, { 0: "true true false", 1: "false false false", 2: "false false false" });
  assert.equal(pot.flag("fast"), false);
  peer.disconnect();
  await over;
});

test("a program answers what it is asked, and says why when it cannot", async (t) => {
  const { error } = console;
  t.after(() => Object.assign(console, { error }));
  console.error = () => {};
  const { transport, peer } = memoryTransport();
  peer.onMessage = (m) => peer.push({ jsonrpc: "2.0", id: m.id, result: { sessions: [] } });
  const events = [];
  const pot = new Extension(transport).onEvent((e) => events.push(e.type));
  pot.command("status", async ({ text, sessionId }) => `Report on ${text} in ${sessionId}`);
  pot.command("broken", () => { throw new Error("no soup"); });
  pot.tool("page", ({ url }, { callId, sessionId }) => `${url} for ${callId} in ${sessionId}`);
  pot.hook("careful", (e) => (e.tool === "core.shell" ? { decision: "reject", reason: "no" } : undefined));
  pot.guardrail("words", ({ text, at }) => text.includes("secret") && `a secret in the ${at}`);
  const paged = [];
  pot.channel("pager", async (n) => void paged.push(`${n.message} ${n.url}`));
  pot.channel("mute", () => { throw new Error("nobody is on duty"); });
  pot.speech("scribe", ({ data, mediaType, language }) => `${data.length} of ${mediaType} in ${language}`);
  pot.panel("status", ({ act, values, sessionId }) => [{ type: "text", text: `${act} ${JSON.stringify(values)} ${sessionId}` }]);
  await assert.rejects(pot.call("session/list", {}), /does not run yet/);
  let ready;
  const over = pot.run(async () => void (ready = await pot.call("session/list", {})));
  await until(() => ready);
  peer.push(asked("a", "status", "soup"));
  peer.push(asked("b", "broken", ""));
  peer.push(asked("c", "other", ""));
  peer.push({ jsonrpc: "2.0", method: "event", params: { event: ev({ type: "turn.started" }) } });
  const more = (id, part, name, input) => peer.push({ jsonrpc: "2.0", method: "program.asked", params: { id, part, name, input, session_id: "s1" } });
  more("d", "tool", "page", { call_id: "c1", input: { url: "soup" } });
  more("e", "hook", "careful", { tool: "core.shell" });
  more("f", "hook", "careful", { tool: "core.read" });
  more("g", "guardrail", "words", { text: "a secret", at: "request" });
  more("h", "guardrail", "words", { text: "hello", at: "request" });
  more("i", "channel", "pager", { message: "A session finished", url: "http://x/" });
  more("j", "channel", "mute", { message: "A session finished" });
  more("k", "speech", "scribe", { data: "UklGRg==", media_type: "audio/wav", language: null });
  more("l", "panel", "status", {});
  more("m", "panel", "status", { act: "go", values: { a: "1" } });
  const answers = () => peer.sent.filter((m) => m.method === "program/answer").map((m) => m.params);
  await until(() => answers().length === 13 && events.length === 1);
  const by = Object.fromEntries(answers().map((a) => [a.id, a]));
  assert.deepEqual(by.a, { id: "a", output: { text: "Report on soup in s1" } });
  assert.equal(by.b.error, "no soup");
  assert.match(by.l.output.blocks[0].text, /^ {} /);
  assert.match(by.m.output.blocks[0].text, /^go {"a":"1"} /);
  assert.match(by.c.error, /does not serve the command other/);
  assert.deepEqual(by.d.output, { text: "soup for c1 in s1" });
  assert.deepEqual([by.e.output, by.f.output], [{ decision: "reject", reason: "no" }, null]);
  assert.deepEqual([by.g.output, by.h.output], [{ found: true, why: "a secret in the request" }, { found: false }]);
  assert.deepEqual([paged, by.i, by.j], [["A session finished http://x/"], { id: "i", output: null }, { id: "j", error: "nobody is on duty" }]);
  assert.equal(by.k.output.text, "4 of audio/wav in undefined");
  assert.deepEqual(events, ["turn.started"]);
  peer.disconnect();
  await over;
});

test("a program answers for a model piece by piece, and ends when nobody waits", async (t) => {
  const { error } = console;
  t.after(() => Object.assign(console, { error }));
  console.error = () => {};
  const { transport, peer } = memoryTransport();
  peer.onMessage = (m) => peer.push({ jsonrpc: "2.0", id: m.id, result: {} });
  const pot = new Extension(transport);
  let left = false;
  pot.provider("own", async ({ model }, { text, thinking, signal }) => {
    if (model === "busy") throw new RetryLater("too many");
    if (model === "slow") return new Promise((_, no) => signal.addEventListener("abort", () => { left = true; no(new Error("gone")); }));
    thinking("hm");
    text("hel");
    return "hello";
  });
  const over = pot.run();
  const ask = (id, model) => peer.push({ jsonrpc: "2.0", method: "program.asked", params: { id, part: "provider", name: "own", input: { model } } });
  ask("a", "m");
  ask("b", "busy");
  ask("c", "slow");
  const sent = (method) => peer.sent.filter((m) => m.method === method).map((m) => m.params);
  await until(() => sent("program/answer").length === 2);
  peer.push({ jsonrpc: "2.0", method: "program.dropped", params: { id: "c" } });
  await until(() => left);
  assert.deepEqual(sent("program/stream"), [{ id: "a", thinking: "hm" }, { id: "a", text: "hel" }]);
  const by = Object.fromEntries(sent("program/answer").map((a) => [a.id, a]));
  assert.deepEqual(by.a.output, { message: { role: "assistant", content: [{ type: "text", text: "hello" }] }, stop_reason: "end_turn" });
  assert.deepEqual(by.b, { id: "b", error: "too many", retry: true });
  peer.disconnect();
  await over;
  assert.equal(by.c, undefined);
});

test("a program keeps memory and takes telemetry", async (t) => {
  const { error } = console;
  t.after(() => Object.assign(console, { error }));
  console.error = () => {};
  const { transport, peer } = memoryTransport();
  peer.onMessage = (m) => peer.push({ jsonrpc: "2.0", id: m.id, result: {} });
  const pot = new Extension(transport);
  const kept = [{ space: "user", id: "a", text: "tea", origin: "agent", created_at: "" }];
  const plain = {
    list: (spaces) => kept.filter((e) => spaces.includes(e.space)),
    search: async (_, query, limit) => kept.filter((e) => e.text.includes(query)).slice(0, limit),
    write: (e) => kept.push(e),
    delete: (space, id) => id === "a",
  };
  pot.memory("plain", plain).memory("full", { ...plain, undo: () => true, erase: () => false });
  const got = [];
  pot.telemetry("tap", (signal, body) => {
    if (signal === "logs") throw new RetryLater("full");
    got.push([signal, body]);
  });
  const over = pot.run();
  const asks = [
    ["plain", { op: "list", spaces: ["user"] }], ["plain", { op: "search", spaces: ["user"], query: "te", limit: 0 }],
    ["plain", { op: "write", entry: { ...kept[0], id: "b" } }], ["plain", { op: "delete", space: "user", id: "a" }],
    ["plain", { op: "erase", space: "user", id: "a" }], ["plain", { op: "undo", space: "user", id: "a" }],
    ["full", { op: "undo", space: "user", id: "a" }], ["full", { op: "erase", space: "user", id: "a" }],
  ];
  asks.forEach(([name, input], i) => peer.push({ jsonrpc: "2.0", method: "program.asked", params: { id: `${i}`, part: "memory", name, input } }));
  ["traces", "logs"].forEach((signal) => peer.push({ jsonrpc: "2.0", method: "program.asked", params: { id: signal, part: "telemetry", name: "tap", input: { signal, body: {} } } }));
  const answers = () => peer.sent.filter((m) => m.method === "program/answer").map((m) => m.params);
  await until(() => answers().length === 10);
  const by = Object.fromEntries(answers().map((a) => [a.id, a]));
  assert.deepEqual([by[0].output.entries[0].text, by[1].output.entries, kept.length], ["tea", [], 2]);
  assert.deepEqual([2, 3, 4, 6, 7].map((i) => by[i].output.done), [true, true, true, true, false]);
  assert.match(by[5].error, /has no undo/);
  assert.deepEqual([got, by.traces.output, by.logs], [[["traces", {}]], null, { id: "logs", error: "full", retry: true }]);
  peer.disconnect();
  await over;
});

const skip = (process.platform === "win32" && "programs of plugins need the sandbox") || (!existsSync(binary) && `no core binary at ${binary}`);

test("a program written with this SDK runs as a plugin", { skip, timeout: 60_000 }, async () => {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "stewpot-ext-")));
  const at = (p) => join(dir, p);
  mkdirSync(at("ws"));
  mkdirSync(at("kit"));
  cpSync(fileURLToPath(new URL("../dist", import.meta.url)), at("kit/sdk"), { recursive: true });
  writeFileSync(at("kit/package.json"), '{"type": "module"}');
  writeFileSync(at("kit/main.js"), `import { Extension } from "./sdk/index.js";
const pot = new Extension();
console.log("this goes to the log");
pot.command("status", async ({ text, sessionId }) => {
  console.log("and this");
  const { sessions } = await pot.call("session/list", {});
  return "Report on " + text + ", " + sessions.length + " session, " + (sessions[0].session_id === sessionId);
});
await pot.run();
`);
  writeFileSync(at("kit/stewpot-plugin.toml"), `api_version = 2
name = "acme"
version = "1"
[program]
command = "node"
args = ["\${PLUGIN_ROOT}/main.js"]
api = ["sessions.read"]
[commands.status]
served = true
description = "Shows the state"
`);
  const places = ["--scratch-dir", at("scratch"), "--copies-dir", at("copies")];
  execFileSync(binary, ["--data-dir", at("data"), ...places, "plugin", "install", "--yes", at("kit")], { stdio: "pipe" });
  const fakeModel = fakeModelScript([{ text: "done" }], { dir });
  const client = await Stewpot.spawn({ binary, fakeModel, dataDir: at("data"), args: places, stderr: "ignore" });
  try {
    const session = await client.sessions.create({ workspace: at("ws"), config_sources: [{ kind: "plugin", name: "acme" }] });
    await client.sessions.send({ session_id: session.id, command: "acme.status", text: "soup" });
    let log = "";
    for (let i = 0; i < 400 && !log.includes("turn.finished"); i++) {
      await new Promise((r) => setTimeout(r, 50));
      log = JSON.stringify((await session.readEvents()).events);
    }
    assert.match(log, /Report on soup, 1 session, true/);
  } finally {
    await client.close();
  }
});
