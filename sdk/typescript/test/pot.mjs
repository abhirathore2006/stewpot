// A real service, and a relay in between that can cut the connection or lose what the service says.
import { execFileSync, spawn } from "node:child_process";
import { mkdirSync, mkdtempSync, realpathSync } from "node:fs";
import net from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import { Stewpot } from "../dist/index.js";
import { fakeModelScript } from "../dist/testing.js";
import { until } from "./helpers.mjs";

export const binary = fileURLToPath(new URL("../../../target/debug/stewpot", import.meta.url));
const freePort = () =>
  new Promise((resolve) => {
    const s = net.createServer().listen(0, "127.0.0.1", () => {
      const { port } = s.address();
      s.close(() => resolve(port));
    });
  });

class Relay {
  open = new Set();
  deaf = false;
  refuse = false;
  static async start(target) {
    const r = new Relay();
    r.server = net.createServer((c) => {
      if (r.refuse) return c.destroy();
      const s = net.connect(target, "127.0.0.1");
      for (const [from, to] of [[c, s], [s, c]]) {
        r.open.add(from);
        // The service only answers to its own address.
        if (from === c) from.once("data", (b) => to.write(b.toString("latin1").replace(`127.0.0.1:${r.port}`, `127.0.0.1:${target}`), "latin1") && from.on("data", (b) => to.write(b)));
        else from.on("data", (b) => r.deaf || to.write(b));
        from.on("error", () => {});
        from.on("close", () => (to.destroy(), r.open.delete(from)));
      }
    });
    await new Promise((ok) => r.server.listen(0, "127.0.0.1", ok));
    r.port = r.server.address().port;
    return r;
  }
  cut() {
    for (const s of this.open) s.destroy();
  }
}

export class Pot {
  static async start(t, steps, args = []) {
    const p = new Pot();
    p.dir = realpathSync(mkdtempSync(join(tmpdir(), "stewpot-re-")));
    p.ws = join(p.dir, "ws");
    mkdirSync(p.ws);
    p.args = args;
    p.port = await freePort();
    await p.serve(steps);
    p.relay = await Relay.start(p.port);
    p.token = p.run("token", "issue", "--preset", "admin").match(/\S{30,}/)[0];
    t.after(async () => {
      await p.client?.close();
      p.child.kill("SIGKILL");
      p.relay.server.close();
      p.relay.cut();
    });
    return p;
  }
  base = () => ["--data-dir", join(this.dir, "data"), "--scratch-dir", join(this.dir, "scratch"), "--copies-dir", join(this.dir, "copies")];
  run(...args) {
    return execFileSync(binary, [...args, ...this.base()], { encoding: "utf8" });
  }
  async serve(steps) {
    if (this.child) {
      const gone = new Promise((r) => this.child.once("exit", r));
      this.child.kill("SIGKILL");
      await gone;
    }
    const script = fakeModelScript(steps, { dir: this.dir });
    this.child = spawn(binary, ["service", "--ws", `127.0.0.1:${this.port}`, "--fake-model", script, ...this.args, ...this.base()], { stdio: ["ignore", "ignore", "pipe"] });
    let log = "";
    this.child.stderr.on("data", (b) => (log += b));
    await until(() => log.includes("service running"), 15_000);
  }
  async connect(opts) {
    this.links = [];
    this.client = await Stewpot.connect(`ws://127.0.0.1:${this.relay.port}`, this.token, { onLink: (s) => this.links.push(s), ...opts });
    return this.client;
  }
  async stored(session) {
    return (await this.client.request("events/read", { session_id: session.id })).events;
  }
}

/** The smallest PDF with a word in it. */
export const PDF = Buffer.from(
  "%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n" +
    "3 0 obj\n<< /Type /Page /Contents 4 0 R /Resources << /Font << /F1 << /Subtype /Type1 >> >> >> >>\nendobj\n" +
    "4 0 obj\n<< /Length 25 >>\nstream\nBT /F1 9 Tf (plums) Tj ET\nendstream\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF",
);
