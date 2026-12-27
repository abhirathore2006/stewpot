// A real service, and a relay in between that can cut the connection or lose what the service says.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { Stewpot, WebSocketTransport } from "../dist/index.js";
import { until } from "./helpers.mjs";
import { Pot, binary } from "./pot.mjs";

const skip = !existsSync(binary) && `no core binary at ${binary}`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const edit = { tool_calls: [{ id: "c1", name: "core.edit", input: { path: "new.txt", new_string: "once" } }] };

/** The stored events a client was given are all of them from the first on, in order. */
function complete(seen, stored) {
  const seqs = seen.filter((e) => !e.ephemeral).map((e) => e.seq);
  assert.deepEqual(seqs, stored.map((e) => e.seq).filter((s) => s >= seqs[0] && s <= seqs.at(-1)));
}

test("an approval is answered over a new connection, and no event is lost", { skip, timeout: 60_000 }, async (t) => {
  const p = await Pot.start(t, [edit, { text: "written" }]);
  const client = await p.connect();
  const session = await client.session.create({ workspace: p.ws });
  let asked = 0;
  session.onApproval(async () => {
    asked++;
    p.relay.cut();
    await until(() => !client.connected);
    return "allow_once";
  });
  const r = await session.run("write it");
  assert.deepEqual([r.reason, r.text, asked], ["end_turn", "written", 1]);
  assert.equal(readFileSync(join(p.ws, "new.txt"), "utf8"), "once");
  complete(r.events, await p.stored(session));
  assert.deepEqual(p.links, ["lost", "back"]);
});

test("a rejection still means no after the connection was lost", { skip, timeout: 60_000 }, async (t) => {
  const p = await Pot.start(t, [edit, { text: "fine" }]);
  const session = await (await p.connect()).session.create({ workspace: p.ws });
  session.onApproval(() => {
    // The answer goes nowhere, and is given again.
    p.relay.deaf = true;
    setTimeout(() => ((p.relay.deaf = false), p.relay.cut()), 300);
    return "reject";
  });
  assert.equal((await session.run("write it")).text, "fine");
  assert.ok(!existsSync(join(p.ws, "new.txt")));
});

test("a turn whose acceptance was lost is not started twice", { skip, timeout: 60_000 }, async (t) => {
  const p = await Pot.start(t, [{ text: "one" }, { text: "two" }]);
  const session = await (await p.connect()).session.create({ workspace: p.ws });
  await session.run("first");
  p.relay.deaf = true;
  const second = session.run("second");
  await sleep(500);
  p.relay.deaf = false;
  p.relay.cut();
  assert.equal((await second).text, "two");
  const started = (await p.stored(session)).filter((e) => e.type === "turn.started").map((e) => e.text);
  assert.deepEqual(started, ["first", "second"]);
});

test("a changing call whose answer was lost happens once", { skip, timeout: 60_000 }, async (t) => {
  const p = await Pot.start(t, [{ text: "one" }]);
  const client = await p.connect();
  const session = await client.session.create({ workspace: p.ws });
  p.relay.deaf = true;
  const fork = client.request("session/fork", { session_id: session.id });
  setTimeout(() => ((p.relay.deaf = false), p.relay.cut()), 300);
  const copy = await fork;
  const all = (await client.session.list()).sessions.map((s) => s.session_id);
  assert.deepEqual(all.sort(), [session.id, copy.session_id].sort());
  // A key of one's own works too, and stands for one thing only.
  const again = { session_id: session.id, idempotency_key: "mine" };
  const own = await client.request("session/fork", again);
  assert.equal((await client.request("session/fork", again)).session_id, own.session_id);
  await assert.rejects(client.request("session/fork", { ...again, session_id: own.session_id }), (e) => e.code === "conflict");
});

test("a call that is not safe to repeat says that its outcome is unknown", { skip, timeout: 60_000 }, async (t) => {
  const p = await Pot.start(t, [{ text: "one" }]);
  const client = await p.connect();
  const session = await client.session.create({ workspace: p.ws });
  p.relay.deaf = true;
  // As with a service from before the keys.
  client.info.keyed_methods = [];
  const fork = client.request("session/fork", { session_id: session.id });
  const list = client.session.list();
  setTimeout(() => ((p.relay.deaf = false), p.relay.cut()), 300);
  await assert.rejects(fork, (e) => /may or may not have happened/.test(e.message) && !e.retryable);
  // It did, once. Reading is safe to repeat, so that call just took longer.
  assert.ok((await list).sessions.length >= 1);
  assert.equal((await client.session.list()).sessions.length, 2);
});

test("a killed service asks again, and the turn goes on to its end", { skip, timeout: 90_000 }, async (t) => {
  const p = await Pot.start(t, [edit]);
  const session = await (await p.connect()).session.create({ workspace: p.ws });
  let asked = 0;
  let restarted;
  session.onApproval(async () => {
    asked++;
    restarted ??= p.serve([{ text: "after the restart" }]);
    await restarted;
    return "allow_once";
  });
  const r = await session.run("write it");
  assert.deepEqual([r.reason, r.text, asked], ["end_turn", "after the restart", 1]);
  assert.equal(readFileSync(join(p.ws, "new.txt"), "utf8"), "once");
  const stored = await p.stored(session);
  complete(r.events, stored);
  assert.equal(stored.filter((e) => e.type === "tool.started").length, 1);
});

test("a tool of this program runs once, and not for a call that is over", { skip, timeout: 90_000 }, async (t) => {
  const call = (id) => ({ tool_calls: [{ id, name: "app.pay", input: {} }] });
  const p = await Pot.start(t, [call("c1"), { text: "paid" }, call("c2")]);
  const client = await p.connect();
  const session = await client.session.create({ workspace: p.ws, allow: [{ id: "pay", match: "tool", tool: "app.pay", after_untrusted: true }] });
  let paid = 0;
  await session.registerTool({
    name: "app.pay",
    description: "Pay",
    inputSchema: { type: "object" },
    capabilities: { effect: "mutating" },
    handler: async () => {
      paid++;
      p.relay.cut();
      await until(() => !client.connected);
      return "ok";
    },
  });
  assert.equal((await session.run("pay")).text, "paid");
  assert.equal(paid, 1);
  // Asked for while nobody was connected, by a service that then died: that call is over.
  p.relay.refuse = true;
  const events = session.events();
  const other = await Stewpot.connect(`ws://127.0.0.1:${p.port}`, p.token);
  await until(() => client.connected);
  p.relay.cut();
  await until(() => !client.connected);
  await (await other.session.resume(session.id)).send("pay again");
  await sleep(700);
  await other.close();
  await p.serve([{ text: "gave up" }]);
  p.relay.refuse = false;
  for await (const e of events) if (e.type === "turn.finished" && e.result === "gave up") break;
  await sleep(300);
  assert.equal(paid, 1);
});

test("a revoked token ends it for good", { skip, timeout: 60_000 }, async (t) => {
  const p = await Pot.start(t, [{ text: "one" }]);
  const client = await p.connect();
  const session = await client.session.create({ workspace: p.ws });
  const events = session.events();
  p.run("token", "revoke", p.run("token", "list").match(/tok_\w+/)[0]);
  await assert.rejects(async () => {
    for await (const _ of events);
  }, (e) => e.code === "unauthenticated");
  await assert.rejects(client.session.list(), (e) => e.code === "unauthenticated");
});

test("without reconnect, a lost connection is an error", { skip, timeout: 60_000 }, async (t) => {
  const p = await Pot.start(t, [{ text: "one" }]);
  const client = await p.connect({ reconnect: false });
  p.relay.cut();
  await until(() => !client.connected);
  await assert.rejects(client.session.list(), (e) => e.code === "unavailable");
});

test("a server that stays away is given up on", { skip, timeout: 60_000 }, async (t) => {
  const p = await Pot.start(t, [{ text: "one" }]);
  const client = await p.connect({ giveUpMs: 1000 });
  p.relay.refuse = true;
  p.relay.cut();
  await until(() => !client.connected);
  await assert.rejects(client.session.list(), (e) => e.code === "unavailable");
});

test("tokens only go over safe connections", { skip, timeout: 60_000 }, async (t) => {
  for (const url of ["ws://pot.example.com:7341", "ws://127.0.0.1.example.com", "ws://192.168.1.5:7341", "http://127.0.0.1:1", "pot"]) {
    await assert.rejects(WebSocketTransport.open(url, "secret"), (e) => e.code === "invalid_params" && !e.message.includes("secret"), url);
  }
  const dir = mkdtempSync(join(tmpdir(), "stewpot-tls-"));
  const [cert, key] = [join(dir, "cert.pem"), join(dir, "key.pem")];
  try {
    const ext = ["-addext", "subjectAltName=DNS:localhost", "-addext", "basicConstraints=critical,CA:FALSE"];
    execFileSync("openssl", ["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-days", "2", "-subj", "/CN=localhost", ...ext, "-keyout", key, "-out", cert], { stdio: "ignore" });
  } catch {
    return t.diagnostic("no openssl, so TLS was not tried");
  }
  const p = await Pot.start(t, [{ text: "one" }], ["--tls-cert", cert, "--tls-key", key]);
  const url = `wss://localhost:${p.port}`;
  await assert.rejects(Stewpot.connect(url, p.token), (e) => e.code === "unavailable");
  p.client = await Stewpot.connect(url, p.token, { ca: readFileSync(cert, "utf8") });
  assert.equal((await p.client.session.list()).sessions.length, 0);
});
