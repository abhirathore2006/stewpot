import assert from "node:assert/strict";
import { chmodSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { Stewpot, TransportError, cleanEnv, sandboxRequest } from "../dist/index.js";
import { fakeModelScript } from "../dist/testing.js";

const fixture = fileURLToPath(new URL("./fixtures/fake-core.mjs", import.meta.url));

function fakeBinary(dir) {
  const bin = join(dir, "stewpot");
  writeFileSync(bin, `#!/bin/sh\nexec "${process.execPath}" "${fixture}" "$@"\n`);
  chmodSync(bin, 0o755);
  return bin;
}

test("a sandbox request has a version", () => {
  const ask = (version) => ({ STEWPOT_SANDBOX_REQUEST: JSON.stringify({ version, command: ["ls"] }) });
  assert.deepEqual(sandboxRequest(ask(1)).command, ["ls"]);
  assert.throws(() => sandboxRequest(ask(2)), /not 2/);
  assert.throws(() => sandboxRequest({}), /not set/);
});

test("spawn runs `serve --stdio` with flags and a clean environment (CSEC-15)", async () => {
  const dir = mkdtempSync(join(tmpdir(), "stewpot-spawn-"));
  const record = join(dir, "record.json");
  const script = fakeModelScript([{ text: "hi" }], { dir });
  process.env.STEWPOT_TEST_SECRET = "must-not-leak";
  try {
    const client = await Stewpot.spawn({
      binary: fakeBinary(dir),
      fakeModel: script,
      dataDir: join(dir, "data"),
      sandboxProgram: "/opt/box",
      sandboxContainer: "debian",
      args: ["--verbose"],
      env: { FAKE_CORE_RECORD: record, ANTHROPIC_API_KEY: "sk-test" },
      stderr: "ignore",
    });
    assert.equal(client.info.client_id, "stdio");
    assert.deepEqual(await client.request("session/list"), { sessions: [] });
    await client.close();
  } finally {
    delete process.env.STEWPOT_TEST_SECRET;
  }
  const { argv, env } = JSON.parse(readFileSync(record, "utf8"));
  assert.deepEqual(argv, ["serve", "--stdio", "--fake-model", script, "--data-dir", join(dir, "data"), "--sandbox-program", "/opt/box", "--sandbox-container", "debian", "--verbose"]);
  assert.equal(env.STEWPOT_TEST_SECRET, undefined);
  assert.equal(env.ANTHROPIC_API_KEY, "sk-test");
  assert.equal(env.PATH, process.env.PATH);
  assert.equal(env.HOME, process.env.HOME);
  const allowed = new Set(["PATH", "HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME", "FAKE_CORE_RECORD", "ANTHROPIC_API_KEY"]);
  // The shell and the OS add a few of their own (PWD, SHLVL, _, macOS's
  // __CF_USER_TEXT_ENCODING); nothing else from this process may appear.
  const osAdded = ["PWD", "SHLVL", "_", "OLDPWD", "__CF_USER_TEXT_ENCODING"];
  const leaked = Object.keys(env).filter((k) => !allowed.has(k) && process.env[k] !== undefined && !osAdded.includes(k));
  assert.deepEqual(leaked, []);
  const script_ = JSON.parse(readFileSync(script, "utf8"));
  assert.deepEqual(script_, { steps: [{ text: "hi" }] });
});

test("cleanEnv keeps only PATH, HOME, the user's folders and the caller's variables", () => {
  process.env.XDG_STATE_HOME ??= "/state";
  const env = cleanEnv({ A: "1" });
  assert.equal(env.XDG_STATE_HOME, process.env.XDG_STATE_HOME);
  assert.deepEqual(Object.keys(env).sort(), ["A", "HOME", "PATH", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"].filter((k) => k === "A" || process.env[k] !== undefined).sort());
});

test("a missing binary fails with a TransportError", async () => {
  await assert.rejects(
    Stewpot.spawn({ binary: "/nonexistent/stewpot-binary" }),
    (e) => e instanceof TransportError && e.retryable,
  );
});

test("on Windows the core never comes from the current folder", async () => {
  const { programPath } = await import("../dist/transport.js");
  const there = (...files) => (p) => files.includes(p);
  const path = '.;;bin;\\tools;C:relative;"C:\\Program Files\\Stewpot";D:\\bin';
  assert.equal(programPath("stewpot", path, there(".\\stewpot.exe", "stewpot.exe", "bin\\stewpot.exe", "\\tools\\stewpot.exe", "C:relative\\stewpot.exe", "D:\\bin\\stewpot.exe")), "D:\\bin\\stewpot.exe");
  assert.equal(programPath("stewpot.exe", path, () => true), "C:\\Program Files\\Stewpot\\stewpot.exe");
  assert.equal(programPath("C:\\here\\stewpot.exe", path, () => false), "C:\\here\\stewpot.exe");
  assert.throws(() => programPath("stewpot", path, () => false), TransportError);
});
