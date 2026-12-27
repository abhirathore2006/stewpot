// The shared scenarios of `sdk/conformance`, against the real core with the fake model (SDK-14).
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { Session, Stewpot, StewpotError, api } from "../dist/index.js";
import { fakeModelScript } from "../dist/testing.js";
import { groups } from "../examples/dist/groups.js";
import { PDF, Pot, binary } from "./pot.mjs";

const root = new URL("../../../", import.meta.url);
const read = (path) => JSON.parse(readFileSync(new URL(path, root), "utf8"));
const { scenarios } = read("sdk/conformance/scenarios.json");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const camel = (s) => s.replace(/_(.)/g, (_, c) => c.toUpperCase());

/** A function by its path in snake case, with the object it belongs to. */
function find(from, path) {
  const names = path.split(".").map(camel);
  const last = names.pop();
  const on = names.reduce((o, n) => o?.[n], from);
  return (...args) => on[last](...args);
}

function fill(v, kept) {
  if (Array.isArray(v)) return v.map((x) => fill(x, kept));
  if (v && typeof v === "object") return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, fill(x, kept)]));
  if (typeof v !== "string" || !v.startsWith("$")) return v;
  assert.ok(v.slice(1) in kept, `nothing is kept as ${v}`);
  return kept[v.slice(1)];
}

/** Whether what is wanted is in what came. */
function fits(want, got) {
  if (Array.isArray(want)) return Array.isArray(got) && (want.length > 0 || got.length === 0) && want.every((w) => got.some((g) => fits(w, g)));
  if (want && typeof want === "object") return !!got && typeof got === "object" && Object.entries(want).every(([k, w]) => fits(w, got[k]));
  if (typeof want === "string" && want.startsWith("~")) return typeof got === "string" && got.includes(want.slice(1));
  return want === (got ?? null);
}

test("every method has a function", () => {
  const { methods } = read("schema/stewpot.schema.json");
  assert.deepEqual(Object.keys(methods).sort(), [...Object.keys(api.FUNCTIONS), ...Object.keys(api.LEFT_OUT)].sort());
  const client = new Stewpot({ start() {}, send() {}, async close() {} });
  const session = new Session(client, { session_id: "s", last_seq: 0 });
  const has = (on, path) => typeof path.split(".").reduce((o, n) => o?.[n], on) === "function";
  for (const [method, f] of Object.entries(api.FUNCTIONS)) {
    assert.ok(has(client, f.client), `client.${f.client} for ${method}`);
    if (f.session) assert.ok(has(session, f.session), `session.${f.session} for ${method}`);
  }
});

test("the scenarios use every function", () => {
  const used = new Set(scenarios.flatMap((s) => s.steps.map((x) => camel(x.do ?? ""))));
  const every = Object.values(api.FUNCTIONS).flatMap((f) => [`client.${f.client}`, ...(f.session ? [`session.${f.session}`] : [])]);
  assert.deepEqual(every.filter((f) => !used.has(f)), []);
});

test("the examples of the reference run", { skip: !existsSync(binary) && `no core binary at ${binary}`, timeout: 60_000 }, async (t) => {
  const { files, model } = read("sdk/conformance/examples.json");
  const pot = await Pot.start(t, model);
  for (const [name, text] of Object.entries(files)) writeFileSync(join(pot.ws, name), text);
  const log = t.mock.method(console, "log", () => {});
  const asked = [];
  const client = await pot.connect();
  await groups(client, pot.ws, async (what) => asked.push(what) > 0);
  const said = log.mock.calls.map((c) => c.arguments.join(" ")).join("\n");
  // What an edit would do was shown, and what each group gave was printed.
  assert.match(asked[0], /\+good morning/);
  for (const part of ["Hello.", "app.price: ok", "+good morning", "look again", "Greeting <h1>good morning</h1>", "gardener: idle", "nightly", "attempt 2 with fake/fake-model: 0 files changed", "[REDACTED email]"]) assert.ok(said.includes(part), `${part} is missing in:\n${said}`);
  assert.deepEqual((await client.sessions.list({ workspace: pot.ws })).sessions.filter((s) => s.name === "greeting"), []);
});

for (const s of scenarios) {
  test(s.name, { skip: !existsSync(binary) && `no core binary at ${binary}`, timeout: 60_000 }, async (t) => {
    let client, ws;
    if (s.service) {
      const pot = await Pot.start(t, s.model);
      [client, ws] = [await pot.connect(), pot.ws];
    } else {
      const dir = realpathSync(mkdtempSync(join(tmpdir(), "stewpot-conf-")));
      ws = join(dir, "ws");
      mkdirSync(ws);
      const args = ["--scratch-dir", join(dir, "scratch"), "--copies-dir", join(dir, "copies")];
      client = await Stewpot.spawn({ binary, fakeModel: fakeModelScript(s.model, { dir }), dataDir: join(dir, "data"), args, stderr: "ignore" });
      t.after(() => client.close());
    }
    for (const [name, text] of Object.entries(s.files)) writeFileSync(join(ws, name), text);
    const kept = { workspace: ws, pdf: PDF.toString("base64") };
    let session;
    let seen = 0;
    for (const step of s.steps) {
      const why = JSON.stringify(step);
      let got;
      if (step.wait) {
        for (let i = 0; i < 1500 && !got; i++) {
          got = (await session.readEvents({ from_seq: seen + 1 })).events.find((e) => e.type === step.wait);
          if (!got) await sleep(20);
        }
        assert.ok(got, why);
        seen = got.seq;
      } else {
        const [where, path] = [step.do.slice(0, step.do.indexOf(".")), step.do.slice(step.do.indexOf(".") + 1)];
        const call = find(where === "client" ? client : session, path);
        const run = async () => call(...("with" in step ? [fill(step.with, kept)] : []));
        if (step.fails) {
          await assert.rejects(run, (e) => e instanceof StewpotError && e.code === step.fails, why);
          continue;
        }
        got = (await run()) ?? null;
        if (got instanceof Session) {
          if (where === "client" && path !== "sessions.fork") session = got;
          got = got.info;
        }
      }
      if ("get" in step) assert.ok(fits(fill(step.get, kept), got), `${why}\n${JSON.stringify(got)?.slice(0, 2000)}`);
      for (const [name, path] of Object.entries(step.keep ?? {})) kept[name] = path.split(".").reduce((o, k) => o[k], got);
    }
  });
}
