import assert from "node:assert/strict";
import { test } from "node:test";

import { Stewpot } from "../dist/index.js";

let ws;
try {
  ws = await import("ws");
} catch {
  ws = undefined;
}

test("connect() authenticates with a bearer token over WebSocket", { skip: !ws && "ws not installed" }, async () => {
  const server = new ws.WebSocketServer({ port: 0, host: "127.0.0.1" });
  await new Promise((r) => server.on("listening", r));
  const seen = { auth: undefined, init: undefined };
  server.on("connection", (socket, req) => {
    seen.auth = req.headers.authorization;
    socket.on("message", (data) => {
      const msg = JSON.parse(String(data));
      if (msg.method === "initialize") {
        seen.init = msg.params;
        socket.send(
          JSON.stringify({
            jsonrpc: "2.0",
            id: msg.id,
            result: {
              protocol_version: "0.1",
              server: { name: "stewpot", version: "0", channel: "nightly" },
              scopes: ["read_events"],
              flags: [],
              methods: [],
              client_id: "ws-1",
            },
          }),
        );
      } else {
        socket.send(
          JSON.stringify({ jsonrpc: "2.0", id: msg.id, error: { code: -32003, message: "no", data: { code: "forbidden", retryable: false } } }),
        );
      }
    });
  });
  const { port } = server.address();
  const hadGlobal = globalThis.WebSocket;
  // Force the `ws` path so the header can be checked even where a global WebSocket exists.
  globalThis.WebSocket = undefined;
  try {
    const client = await Stewpot.connect(`ws://127.0.0.1:${port}`, "tok-123");
    assert.equal(client.info.client_id, "ws-1");
    assert.equal(seen.auth, "Bearer tok-123");
    assert.equal(seen.init.token, "tok-123");
    await assert.rejects(client.request("session/create", { workspace: "/x" }), (e) => e.code === "forbidden");
    await client.close();
  } finally {
    globalThis.WebSocket = hadGlobal;
    server.close();
  }
});
