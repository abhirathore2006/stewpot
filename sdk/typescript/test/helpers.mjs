// Shared helpers for the unit tests.
export const SID = "0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";

let seq = 0;
/** An event with a valid envelope. */
export function ev(kind, extra = {}) {
  seq += 1;
  return { session_id: SID, seq, ts: "2026-12-24T10:00:00.000Z", provenance: "system", ...extra, ...kind };
}

export function sessionInfo(overrides = {}) {
  return {
    session_id: SID,
    workspace: "/tmp/ws",
    mode: "manual",
    model: "fake/model",
    state: "idle",
    created_at: "2026-12-24T10:00:00.000Z",
    last_seq: 1,
    ...overrides,
  };
}

/** Wait until `cond()` is truthy. */
export async function until(cond, ms = 2000) {
  const start = Date.now();
  while (!cond()) {
    if (Date.now() - start > ms) throw new Error("timed out waiting");
    await new Promise((r) => setTimeout(r, 5));
  }
}
