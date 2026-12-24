import assert from "node:assert/strict";
import { test } from "node:test";

import { MessageFolder, foldMessages } from "../dist/index.js";
import { ev } from "./helpers.mjs";

const delta = (text, thinking = false) => ev({ type: "model.delta", text, ...(thinking ? { thinking } : {}) }, { ephemeral: true });
const message = (text) =>
  ev({
    type: "model.message",
    message: { role: "assistant", content: [{ type: "text", text }] },
    stop_reason: "end_turn",
    model: "fake/model",
  });

test("deltas fold into the partial text and complete at model.message", () => {
  const f = new MessageFolder();
  assert.equal(f.push(delta("Hel")), undefined);
  assert.equal(f.push(delta("pondering", true)), undefined);
  assert.equal(f.push(delta("lo")), undefined);
  assert.deepEqual(f.partial, { text: "Hello", thinking: "pondering" });
  const m = f.push(message("Hello"));
  assert.equal(m.text, "Hello");
  assert.equal(m.thinking, "pondering");
  assert.equal(m.stopReason, "end_turn");
  assert.equal(m.model, "fake/model");
  assert.deepEqual(f.partial, { text: "", thinking: "" });
});

test("the closing message's text wins over dropped deltas", () => {
  const f = new MessageFolder();
  f.push(delta("Hel"));
  assert.equal(f.push(message("Hello world")).text, "Hello world");
});

test("a turn that ends mid-stream flushes what was streamed", () => {
  const msgs = foldMessages([
    delta("one"),
    message("one"),
    delta("tw"),
    ev({ type: "turn.finished", reason: "interrupted" }),
  ]);
  assert.deepEqual(
    msgs.map((m) => [m.text, m.message !== undefined]),
    [
      ["one", true],
      ["tw", false],
    ],
  );
});

test("non-model events are ignored", () => {
  assert.deepEqual(foldMessages([ev({ type: "tool.started", tool: "core.read" })]), []);
});
