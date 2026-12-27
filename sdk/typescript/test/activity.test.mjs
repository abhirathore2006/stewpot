// What the web app shows of a session, worked out from its events, as in the other SDKs.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import { ActivityFolder, foldActivity } from "../dist/index.js";

const shared = JSON.parse(readFileSync(new URL("../../conformance/activity.json", import.meta.url), "utf8"));
/** With the names of the protocol, as the shared file has them. */
const snake = (v) => {
  if (v instanceof Map) return Object.fromEntries(v);
  if (Array.isArray(v)) return v.map(snake);
  return v && typeof v === "object" ? Object.fromEntries(Object.entries(v).map(([k, x]) => [k.replace(/[A-Z]/g, (c) => `_${c.toLowerCase()}`), snake(x)])) : v;
};

test("events come to the same as in the other SDKs", () => {
  const f = new ActivityFolder();
  shared.events.forEach((e, i) => {
    f.push(e);
    if (i + 1 === shared.open_after) assert.deepEqual(snake(f.activity.waiting), shared.waiting);
  });
  assert.deepEqual(snake(f.activity), shared.activity);
  assert.deepEqual(foldActivity(shared.events), f.activity);
});
