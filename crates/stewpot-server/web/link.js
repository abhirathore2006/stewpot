'use strict';
// The connection to Stewpot, and what is kept of its sessions and events.

let socket, ready, nextId = 1, retry = 0, scopes = [], methods = new Set();
/** The model of sessions that name none. Null when none is set up, undefined before anyone said. */
let usualModel;
const waiting = new Map();
/** Whether this client may do something, and whether this Stewpot knows how. */
const may = (scope) => scopes.includes(scope) || scopes.includes('administer');
const knows = (method) => methods.has(method);

function connect() {
  ready = new Promise((resolve) => {
    PageKey.proof(true).then((proof) => { if (proof) link(proof, resolve); else location.replace('/'); }, again);
  });
}

function again() {
  $('offline').hidden = false;
  setTimeout(connect, Math.min(15000, 1000 * 2 ** retry++));
}

function link(proof, resolve) {
  const s = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/ws`, ['stewpot.v1', `stewpot.page.${proof}`]);
  socket = s;
  s.onopen = async () => {
    try {
      const hello = await raw('initialize', { protocol_version: '0.1', client: { name: 'stewpot-web', version: '1' } });
      scopes = hello.scopes;
      methods = new Set(hello.methods);
      usualModel = hello.default_model || null;
    } catch { s.close(); return; }
    retry = 0;
    watching = null;
    shown = '';
    $('offline').hidden = true;
    resolve();
    opened();
  };
  s.onmessage = (m) => {
    const r = JSON.parse(m.data);
    if (r.method === 'event') { onEvent(r.params.event); return; }
    const w = waiting.get(r.id);
    if (!w) return;
    waiting.delete(r.id);
    if (r.error) w.reject(Object.assign(new Error(r.error.message), { code: r.error.data?.code })); else w.resolve(r.result);
  };
  s.onclose = () => {
    for (const w of waiting.values()) w.reject(new Error('The connection was lost. Try again.'));
    waiting.clear();
    for (const l of logs.values()) l.live = false;
    again();
  };
}

function raw(method, params) {
  return new Promise((resolve, reject) => {
    if (socket.readyState !== WebSocket.OPEN) { reject(new Error('Not connected. Trying again shortly.')); return; }
    const id = nextId++;
    waiting.set(id, { resolve, reject });
    socket.send(JSON.stringify({ jsonrpc: '2.0', id, method, params }));
  });
}
const call = async (method, params) => { await ready; return raw(method, params || {}); };

async function post(path, body) {
  const r = await PageKey.ask(path, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
  const answer = await r.json();
  if (!r.ok) throw Object.assign(new Error(answer.error), answer);
  return answer;
}

/** Loads what takes the computer some work when the screen opens, after a change made here, and else once in half a minute, or `every` so many milliseconds. */
function seldom(load, every = () => 30000) {
  let kept = null, at = 0, of = -1;
  return (force) => {
    if (force || of !== round || Date.now() - at > every()) {
      [at, of] = [Date.now(), round];
      kept = load();
      kept.catch(() => { at = 0; });
    }
    return kept;
  };
}
/** For calls that must not happen twice when the connection goes in the middle of one. */
const onceKey = () => `web-${Date.now()}-${Math.random().toString(36).slice(2)}`;

// ------------------------------------------------------------------ sessions
let sessionsNow = [];
const sessionOf = (id) => sessionsNow.find((s) => s.session_id === id);
/** The sessions that work here or below it: a subagent's changes and calls belong to its session too. */
function belowOf(id) {
  const out = [], add = (of) => { for (const s of sessionsNow) if (Logic.isSub(s) && s.parent.session_id === of && !out.includes(s)) { out.push(s); add(s.session_id); } };
  add(id);
  return out;
}
async function places() {
  const [{ sessions }, { agents }] = await Promise.all([call('session/list'), call('agent/list')]);
  sessionsNow = sessions;
  const newest = [...sessions].sort((a, b) => Logic.lastUsed(b).localeCompare(Logic.lastUsed(a)));
  return { sessions: newest, agents, workspaces: [...new Set(newest.map((s) => s.workspace))] };
}

// ------------------------------------------------------------------ the logs of sessions
const logs = new Map(); // session -> { events, last, live, from }
/** Who wants to know of events: the conversation and the panel. */
const ears = new Set();
const RECENT = 1500;

function logOf(id) {
  if (!logs.has(id)) logs.set(id, { events: [], last: 0, live: false, from: 0, read: false });
  return logs.get(id);
}

function onEvent(e) {
  const l = logOf(e.session_id);
  if (!e.ephemeral) {
    if (e.seq <= l.last) return;
    l.last = e.seq;
    l.events.push(e);
    if (e.type === 'session.closed') l.live = false;
  }
  for (const f of ears) f(e);
  if (/^(approval|question)\./.test(e.type)) tick();
}

/** The events of a session from the log: the newest ones, or all of them. */
async function readLog(id, all) {
  const l = logOf(id);
  if (l.read && !(all && l.from > 0)) return l;
  const info = await call('session/get', { session_id: id });
  const from = all ? 0 : Math.max(0, info.last_seq - RECENT);
  const { events } = await call('events/read', { session_id: id, from_seq: from });
  // What arrived meanwhile is newer, and stays.
  const got = events.filter((e) => !e.ephemeral), last = got.at(-1)?.seq || 0;
  l.events = [...got, ...l.events.filter((e) => e.seq > last)];
  l.last = Math.max(last, l.last);
  l.from = from;
  l.read = true;
  return l;
}
/** What came since, for a session that nobody listens to. */
async function catchUp(id) {
  const l = logOf(id);
  if (l.live || !l.read) return;
  const { events } = await call('events/read', { session_id: id, from_seq: l.last + 1 });
  events.forEach(onEvent);
}

/** Get events as they happen. Opens the session here, so it is only done when it is in use. */
async function listen(id) {
  const l = logOf(id);
  if (l.live) return;
  l.live = true;
  try { await call('events/subscribe', { session_id: id, from_seq: l.last + 1 }); } catch (e) { l.live = false; throw e; }
}

// ------------------------------------------------------------------ models and external agents
let modelsOnce = null, modelsAt = 0;
function models(again) {
  if (!modelsOnce || again || Date.now() - modelsAt > 600000) {
    modelsAt = Date.now();
    modelsOnce = knows('model/list') ? call('model/list') : Promise.resolve({ models: [], unlisted: [] });
    modelsOnce.catch(() => { modelsOnce = null; });
  }
  return modelsOnce;
}
const EXTERNAL_MODEL = 'external/';
/** The external agents that can work here. None on a Stewpot that does not know them, or for a client that may not ask. */
const externalAgents = async () => (await call('external_agent/list').catch(() => ({ agents: [] }))).agents.filter((a) => a.enabled && !a.problem);
/** What holds an external agent, in words. */
const heldBy = (o) => (o.protocol === 'a2a' ? 'It is on another computer and can do nothing here. It gets only the words that your rules let through.' : o.sandboxed ? 'What it asks for goes through your rules. What it does by itself is not seen before it happens, and only the sandbox holds it.' : 'It runs without a sandbox: only what it asks for goes through your rules, and nothing holds what it does by itself.');
