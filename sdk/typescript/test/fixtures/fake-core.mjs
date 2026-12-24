// A minimal stand-in for `stewpot serve --stdio`: records its argv and
// environment, then answers initialize and session/list.
import { writeFileSync } from "node:fs";
import { createInterface } from "node:readline";

if (process.env.FAKE_CORE_RECORD) {
  writeFileSync(process.env.FAKE_CORE_RECORD, JSON.stringify({ argv: process.argv.slice(2), env: process.env }));
}
process.stderr.write("fake core: logs go to stderr\n");
const rl = createInterface({ input: process.stdin });
rl.on("line", (line) => {
  const msg = JSON.parse(line);
  let result;
  if (msg.method === "initialize") {
    result = {
      protocol_version: msg.params.protocol_version,
      server: { name: "stewpot", version: "0.0.0", channel: "nightly" },
      scopes: ["administer"],
      flags: [],
      methods: ["initialize", "session/list"],
      client_id: "stdio",
    };
  } else if (msg.method === "session/list") {
    result = { sessions: [] };
  }
  const reply = result
    ? { jsonrpc: "2.0", id: msg.id, result }
    : { jsonrpc: "2.0", id: msg.id, error: { code: -32601, message: "no", data: { code: "method_not_found", retryable: false } } };
  // Split the write to exercise framing across chunks.
  const text = JSON.stringify(reply) + "\n";
  process.stdout.write(text.slice(0, 7));
  setTimeout(() => process.stdout.write(text.slice(7)), 2);
});
