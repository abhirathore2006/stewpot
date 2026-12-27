'use strict';
// Everything on screen comes from models, tools and agents, so it is only ever added as text.

// ------------------------------------------------------------------ building the page
const $ = (id) => document.getElementById(id);
// Control and direction characters could make a command look like another one.
const clean = (s) => String(s ?? '').replace(/[\u0000-\u0008\u000b-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/g, '\ufffd');

function fill(node, children) {
  for (const c of children.flat(Infinity)) {
    if (c === null || c === undefined || c === false || c === '') continue;
    node.append(c instanceof Node ? c : clean(c));
  }
  return node;
}

function el(tag, props, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k === 'on') for (const [event, f] of Object.entries(v)) node.addEventListener(event, f);
    else if (k === 'class') node.className = v;
    else if (k in node && k !== 'list') node[k] = v;
    else node.setAttribute(k, v === true ? '' : v);
  }
  return fill(node, children);
}

const SVG = 'http://www.w3.org/2000/svg';
function pot(look, label) {
  const s = (tag, attrs, ...kids) => {
    const n = document.createElementNS(SVG, tag);
    for (const [k, v] of Object.entries(attrs)) n.setAttribute(k, v);
    n.append(...kids);
    return n;
  };
  const rect = (x, y, width, height, rx) => s('rect', { x, y, width, height, rx });
  return s('svg', { viewBox: '0 0 120 120', class: `pot ${look}`, role: 'img', 'aria-label': label },
    s('g', { class: 'lid' }, rect(52, 16, 16, 11, 5.5), rect(22, 30, 76, 11, 5.5)),
    s('g', { class: 'body' }, rect(6, 54, 15, 12, 6), rect(99, 54, 15, 12, 6), s('path', { d: 'M26 48H94V80A22 22 0 0 1 72 102H48A22 22 0 0 1 26 80Z' })),
    s('polyline', { class: 'ink', points: '45,62 56,72 45,82' }),
    s('line', { class: 'ink', x1: 63, y1: 84, x2: 78, y2: 84 }));
}

/** Text with the few marks models use, built as nodes. Links stay plain text. */
function rich(text) {
  const inline = (line) => line.split(/(`[^`]+`|\*\*[^*]+\*\*)/).map((p) => {
    if (/^`[^`]+`$/.test(p)) return el('code', null, p.slice(1, -1));
    if (/^\*\*[^*]+\*\*$/.test(p)) return el('strong', null, p.slice(2, -2));
    return p;
  });
  const out = [];
  let para = [], items = null, code = null, lang = '';
  const flush = () => {
    if (para.length) out.push(el('p', { class: 'text' }, para.flatMap((l, i) => (i ? ['\n', ...inline(l)] : inline(l)))));
    if (items) out.push(el('ul', null, items.map((i) => el('li', { class: 'wrap' }, inline(i)))));
    para = []; items = null;
  };
  for (const line of String(text ?? '').split('\n')) {
    if (code) {
      if (/^\s*```/.test(line)) { out.push(Code.block(code.join('\n'), { lang })); code = null; } else code.push(line);
      continue;
    }
    const bullet = line.match(/^\s*[-*] +(.*)/), heading = line.match(/^#{1,6} +(.*)/);
    if (/^\s*```/.test(line)) { flush(); code = []; lang = line.match(/^\s*`+\s*([^\s`{]*)/)[1]; }
    else if (heading) { flush(); out.push(el('h3', null, inline(heading[1]))); }
    else if (bullet) { if (!items) { flush(); items = []; } items.push(bullet[1]); }
    else if (!line.trim()) flush();
    else { if (items) flush(); para.push(line); }
  }
  flush();
  if (code) out.push(Code.block(code.join('\n'), { lang }));
  return out;
}

const HERE = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
const moment = (at) => new Date(at).toLocaleString([], { weekday: 'short', day: 'numeric', month: 'short', ...(new Date(at).getFullYear() !== new Date().getFullYear() && { year: 'numeric' }), hour: 'numeric', minute: '2-digit' });
const plural = (n, one, many) => `${n} ${n === 1 ? one : many || one + 's'}`;
function ago(at) {
  const s = Math.max(0, (Date.now() - (typeof at === 'number' ? at * 1000 : Date.parse(at))) / 1000);
  if (Number.isNaN(s)) return '';
  if (s < 90) return 'just now';
  if (s < 5400) return `${Math.round(s / 60)} min ago`;
  if (s < 129600) return plural(Math.round(s / 3600), 'hour') + ' ago';
  return plural(Math.round(s / 86400), 'day') + ' ago';
}
/** " for 5 min", or nothing when it has just begun. */
const lasting = (at) => { const t = at ? ago(at) : ''; return t && t !== 'just now' ? ` for ${t.replace(' ago', '')}` : ''; };
function cost(u) {
  if (!u) return '';
  if (u.cost_usd !== undefined && u.cost_usd !== null) return `$${u.cost_usd.toFixed(2)}`;
  return tokens(allTokens(u));
}
const allTokens = (u) => u.input_tokens + u.output_tokens + u.cache_read_tokens + u.cache_write_tokens;
const tokens = (n) => `${n >= 1e6 ? (n / 1e6).toFixed(1).replace(/\.0$/, '') + 'M' : n >= 1000 ? Math.round(n / 1000) + 'k' : n} tokens`;
const size = (n) => (n >= 1048576 ? `${(n / 1048576).toFixed(1)} MB` : n >= 1024 ? `${Math.round(n / 1024)} KB` : `${n} bytes`);
const folder = (path) => String(path).split(/[\\/]/).filter(Boolean).pop() || path;
const short = (path) => String(path).replace(/^\/(Users|home)\/[^/]+(?=\/|$)/, '~');
const EXTERNAL_TOOLS = { 'external.permission': 'its own tool', 'external.reported': 'did by itself:', 'external.read': 'read', 'external.write': 'edit', 'external.send': 'send words' };
const toolName = (t) => EXTERNAL_TOOLS[t] || String(t).replace(/^core\./, '');
/** What an external agent says that it did: its own words, and the files that are not in them. */
const externalCall = (i) => i.title && [i.title, ...(Array.isArray(i.paths) ? i.paths : []).filter((p) => !String(i.title).includes(folder(p))).map(short)].join(' ');
const firstLine = (s) => String(s ?? '').split('\n')[0];

let toastTimer;
function toast(text) {
  $('toast').textContent = clean(text);
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { $('toast').textContent = ''; }, 5000);
}

/** A question in a dialog. Resolves to the form's values, or null. With `work`, the dialog stays open
 *  until that went well, so nobody has to fill it in twice. */
function ask({ title, body, action, danger, fields, work }) {
  const d = $('ask');
  return new Promise((done) => {
    let answer = null;
    const problem = el('p', { class: 'problem', role: 'alert' });
    const submit = async (e) => {
      e.preventDefault();
      const values = Object.fromEntries(new FormData(form)), b = form.querySelector('button[type=submit]');
      if (work) {
        b.disabled = true;
        problem.textContent = '';
        try { await work(values); } catch (err) { problem.textContent = clean(err.message); b.disabled = false; return; }
      }
      answer = values;
      if (form.isConnected) d.close();
    };
    const form = el('form', { class: 'stack', on: { submit } },
      el('h2', null, title), body, fields, problem,
      el('div', { class: 'row' },
        el('button', { type: 'submit', class: danger ? 'danger' : 'main' }, action),
        el('button', { type: 'button', on: { click: () => d.close() } }, 'Cancel')));
    d.replaceChildren(form);
    d.onclose = () => { d.replaceChildren(); done(answer); };
    d.showModal();
  });
}

/** Run what a button does: once at a time, and say what went wrong. */
const press = (work) => async (e) => {
  const b = e.currentTarget;
  b.disabled = true;
  try { await work(); } catch (err) { toast(err.message); }
  b.disabled = false;
};
const button = (label, work, cls, key) => el('button', { type: 'button', class: cls, 'data-key': key || label, on: { click: press(work) } }, label);

// ------------------------------------------------------------------ connection
let socket, ready, nextId = 1, retry = 0, scopes = [];
/** The model of sessions that name none. Null when none is set up, undefined before anyone said. */
let usualModel;
const waiting = new Map();

function connect() {
  ready = new Promise((resolve) => {
    const s = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/ws`);
    socket = s;
    s.onopen = async () => {
      try {
        const hello = await raw('initialize', { protocol_version: '0.1', client: { name: 'stewpot-web', version: '1' } });
        scopes = hello.scopes;
        usualModel = hello.default_model || null;
      } catch { s.close(); return; }
      retry = 0;
      watching = null;
      shown = '';
      $('offline').hidden = true;
      resolve();
      refresh();
    };
    s.onmessage = (m) => {
      const r = JSON.parse(m.data);
      if (r.method === 'event') { onEvent(r.params.event); return; }
      const w = waiting.get(r.id);
      if (!w) return;
      waiting.delete(r.id);
      if (r.error) w.reject(new Error(r.error.message)); else w.resolve(r.result);
    };
    s.onclose = async () => {
      for (const w of waiting.values()) w.reject(new Error('The connection was lost. Try again.'));
      waiting.clear();
      for (const l of logs.values()) l.live = false;
      const r = await fetch('/auth/devices').catch(() => null);
      if (r && r.status === 401) { location.replace('/'); return; }
      $('offline').hidden = false;
      setTimeout(connect, Math.min(15000, 1000 * 2 ** retry++));
    };
  });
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
  const r = await fetch(path, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
  const answer = await r.json();
  if (!r.ok) throw Object.assign(new Error(answer.error), answer);
  return answer;
}

/** Loads what takes the computer some work when the screen opens, after a change made here, and else once in half a minute. */
function seldom(load) {
  let kept = null, at = 0, of = -1;
  return (force) => {
    if (force || of !== round || Date.now() - at > 30000) {
      [at, of] = [Date.now(), round];
      kept = load();
      kept.catch(() => { at = 0; });
    }
    return kept;
  };
}
/** For calls that must not happen twice when the connection goes in the middle of one. */
const onceKey = () => `web-${Date.now()}-${Math.random().toString(36).slice(2)}`;

// ------------------------------------------------------------------ before the first session
const noModel = () => usualModel === null && el('section', { class: 'setup' },
  el('h2', null, 'Set up a model first'),
  el('p', null, 'Agents cannot answer without one. In a terminal on the computer that runs Stewpot, run the line for what you have:'),
  el('dl', null,
    [['A key from Anthropic', 'stewpot login anthropic'], ['A key from OpenAI', 'stewpot login openai'], ['A ChatGPT plan', 'stewpot login chatgpt']]
      .map(([what, line]) => el('div', null, el('dt', null, what), el('dd', null, el('pre', null, line))))),
  el('p', null, 'Then restart Stewpot, so that it finds the model:'),
  el('pre', null, 'stewpot service restart'),
  el('p', { class: 'small quiet' }, 'If you started it another way, for example in a container, stop it and start it again there. This page goes on by itself.'));

// ------------------------------------------------------------------ requests that wait for the owner
const asked = new Map(); // session -> { seq, questions }

async function openRequests() {
  const [{ approvals }, { sessions }] = await Promise.all([call('approval/list'), call('session/list')]);
  const questions = [];
  for (const s of sessions.filter((s) => s.state === 'waiting')) {
    let known = asked.get(s.session_id);
    if (!known || known.seq !== s.last_seq) {
      const { events } = await call('events/read', { session_id: s.session_id, from_seq: Math.max(0, s.last_seq - 200) });
      const open = new Map();
      for (const e of events) {
        if (e.type === 'question.requested') open.set(e.request_id, { ...e, agent: s.agent });
        if (e.type === 'question.resolved') open.delete(e.request_id);
      }
      known = { seq: s.last_seq, questions: [...open.values()] };
      asked.set(s.session_id, known);
    }
    questions.push(...known.questions);
  }
  return { approvals, questions };
}

/** Where untrusted content came from, in words. */
const UNTRUSTED = {
  command: (n) => `a command (${n})`, mcp_server: (n) => `the MCP server ${n}`, client_tool: (n) => `the tool ${n}`, tool: (n) => `the tool ${n}`,
  event: (n) => `an event (${n})`, message: (n) => `a message from ${n}`, input: (n) => `turns written by ${n}`, skill: (n) => `the skill ${n}`,
  memory: (n) => `memory ${n}, saved after untrusted content was read`, file: (n) => `the file ${n}, changed after untrusted content was read`, session: (n) => `session ${n}, which had read some`,
  schedule: (n) => `the schedule ${n}, set up after untrusted content was read`, agent: (n) => `the external agent ${n}`,
};
/** How the project's checks ended, in the words that the terminal uses too. */
function checksText(e) {
  const told = (r) => {
    const took = `${r.duration_ms < 1000 ? 'under 1 s' : r.duration_ms < 120000 ? `${Math.floor(r.duration_ms / 1000)} s` : `${Math.floor(r.duration_ms / 60000)} min`}${r.failed_before ? ', as before the changes' : ''}`;
    return `${r.name} ${{ passed: `passed (${took})`, failed: `failed (${took})`, timeout: `did not end in time (${took})`, refused: `not run: ${r.note || 'a rule closes it'}`, cancelled: 'interrupted' }[r.outcome] || `could not run${r.note ? `: ${r.note}` : ''}`}`;
  };
  const files = e.definitions || [];
  return [
    e.results.length && `${{ edit: 'After a change', before: 'Before the first change' }[e.when] || 'Checked'}: ${e.results.map(told).join(', ')}`,
    e.not_checked && (e.results.length ? e.not_checked : `Not checked: ${e.not_checked}`),
    e.results.length && files.length && `This session changed what decides about the checks: ${files.slice(0, 5).join(', ')}${files.length > 5 ? ` and ${files.length - 5} more` : ''}`,
    e.going_on && 'The agent goes on',
  ].filter(Boolean).join('. ');
}
/** How the commands that prepare a copy ended, with the end of what a failed one printed. */
function setupText(e) {
  const told = (r) => {
    const took = `(${r.duration_ms < 1000 ? 'under 1 s' : r.duration_ms < 120000 ? `${Math.floor(r.duration_ms / 1000)} s` : `${Math.floor(r.duration_ms / 60000)} min`})`;
    const why = r.note ? `: ${r.note}` : '';
    return `${r.name} ${{ succeeded: `succeeded ${took}`, failed: `failed ${took}${why}`, timeout: `did not end in time ${took}${why}`, refused: `not run${why || ': a rule closes it'}`, cancelled: `interrupted${why}` }[r.outcome] || `could not run${why}`}`;
  };
  const cut = e.results.some((r) => r.outcome === 'cancelled');
  const goesOn = !cut && e.results.some((r) => r.outcome !== 'succeeded') ? '. The agent starts all the same, and was told' : '';
  const printed = e.results.filter((r) => r.output).map((r) => `\n${r.output.split('\n').slice(-10).join('\n')}`);
  const changed = e.changed || [], more = changed.length - 5 + (e.changed_more || 0);
  const files = changed.length ? `. It changed files of the project in the copy: ${changed.slice(0, 5).map((f) => (/^[\w./@+-]+$/.test(f) ? f : JSON.stringify(f))).join(', ')}${more > 0 ? ` and ${more} more` : ''}` : '';
  return `Setup of the copy: ${e.results.map(told).join(', ')}${files}${goesOn}${printed.join('')}`;
}
/** What a language server says about files that changed, in the words that the terminal uses too. */
function lspText(e) {
  const [first] = e.errors, n = e.errors.length + (e.more || 0);
  if (!first) return e.note ? `Language server ${e.server}: ${e.note}` : '';
  const what = n === 1 ? (e.unsure ? '1 error, perhaps not new' : '1 new error') : e.unsure ? `${n} errors, perhaps not all new` : `${n} new errors`;
  return `Language server ${e.server}: ${what}: ${first.path}:${first.line} ${firstLine(first.message).slice(0, 120)}${n > 1 ? ', and more' : ''}`;
}
const untrustedText = (s) => (UNTRUSTED[s.kind] || ((n) => n))(s.name);

// ------------------------------------------------------------------ agents of other makers
const EXTERNAL_MODEL = 'external/';
/** The external agents that can work here. None on a Stewpot that does not know them, or for a client that may not ask. */
const externalAgents = async () => (await call('external_agent/list').catch(() => ({ agents: [] }))).agents.filter((a) => a.enabled && !a.problem);
/** What holds an external agent, in words. */
const heldBy = (o) => (o.protocol === 'a2a' ? 'It is on another computer and can do nothing here. It gets only the words that your rules let through.' : o.sandboxed ? 'What it asks for goes through your rules. What it does by itself is not seen before it happens, and only the sandbox holds it.' : 'It runs without a sandbox: only what it asks for goes through your rules, and nothing holds what it does by itself.');

/** Who asks a question: at the beginning of a sentence, and short. */
const asker = (q) => {
  const n = q.server || '';
  if (n.startsWith(EXTERNAL_MODEL)) return [`The external agent ${n.slice(EXTERNAL_MODEL.length)}`, n.slice(EXTERNAL_MODEL.length)];
  return [`The MCP server ${n}`, n || 'the server'];
};

const who = (r) => el('a', { href: `#/session/${r.session_id}` }, r.agent || 'A session');

/** Tickets of open requests. Kept, so that drawing the page again does not move what somebody reads. */
const approvalNodes = new Map();

function approvalTicket(a, done) {
  // After a restart the same request can come again with another input.
  const key = a.request_id, kept = approvalNodes.get(key), of = JSON.stringify([a.reason, a.summary, a.input]);
  const when = a.requested_at ? `Asked ${ago(a.requested_at)}` : '';
  if (kept?.of === of) { kept.done = done; kept.when.textContent = when; Code.keepPlace(kept.node); return kept.node; }
  const mine = { of, done, when: el('p', { class: 'small quiet' }, when) };
  // A change of a file is shown as one. The answer names what was shown, and counts for nothing else.
  const change = Code.approval(a);
  const answer = (decision, said) => async () => {
    try { await call('approval/respond', { session_id: a.session_id, request_id: key, decision, seen: change?.seen() }); } catch (e) { await change?.again(); throw e; }
    approvalNodes.delete(key);
    toast(said);
    mine.done();
  };
  const allow = [button('Allow once', answer('allow_once', 'Allowed once'), 'main', `o${key}`), button('Allow for this session', answer('allow_session', 'Allowed for this session'), 'plain', `s${key}`)];
  if (change) { for (const b of allow) b.disabled = true; change.ready.then(() => { for (const b of allow) b.disabled = false; }); }
  mine.node = el('article', { class: change ? 'ticket change-ticket' : 'ticket' },
    el('h2', null, who(a), ` wants to use ${toolName(a.tool)}`),
    el('pre', null, a.summary),
    a.reason && el('p', null, el('strong', null, 'Why you are asked: '), a.reason),
    a.lead && el('p', { class: 'small quiet' }, `${a.lead}, its lead agent, was asked too. The first answer counts.`),
    // A command is all in its summary. Anything else is not.
    change ? change.node : Code.sent(a.input, `d${key}`, a.tool !== 'core.shell'),
    mine.when,
    el('div', { class: 'row' }, allow[0], button('Reject', answer('reject', 'Rejected'), 'danger', `r${key}`), allow[1]));
  approvalNodes.set(key, mine);
  if (approvalNodes.size > 50) approvalNodes.delete(approvalNodes.keys().next().value);
  return mine.node;
}

const NAMES_ODD = 'This name is written with unusual letters. It can look like another one.';

/** Where one value of a form is filled in. Returns the node, and how to read it: undefined when left empty. */
function formField(f, key) {
  const name = f.title || f.name, start = f.default;
  const title = [name, !f.required && el('span', { class: 'quiet small' }, ' may be left empty')];
  const about = f.description && el('span', { class: 'small quiet text' }, f.description);
  const optionName = (o) => (o.title && o.title !== o.value ? `${o.title} (${o.value})` : o.value);
  if (f.kind === 'choices') {
    const boxes = f.options.map((o, i) => el('input', { type: 'checkbox', checked: (start || []).includes(o.value), 'data-key': `${key}-${i}` }));
    return {
      node: el('fieldset', null, el('legend', null, title), about, f.options.map((o, i) => el('label', { class: 'check' }, boxes[i], el('span', null, optionName(o))))),
      read: () => { const on = f.options.filter((o, i) => boxes[i].checked).map((o) => o.value); return on.length || f.required ? on : undefined; },
    };
  }
  if (f.kind === 'choice' || f.kind === 'boolean') {
    const all = f.kind === 'boolean' ? [{ name: 'Yes', value: true }, { name: 'No', value: false }] : f.options.map((o) => ({ name: optionName(o), value: o.value }));
    const s = el('select', { 'data-key': key, required: !!f.required }, el('option', { value: '' }, f.required ? 'Choose' : 'Leave it empty'), all.map((o, i) => el('option', { value: String(i) }, o.name)));
    const at = all.findIndex((o) => o.value === start);
    s.value = at < 0 ? '' : String(at);
    return { node: el('label', null, title, about, s), read: () => (s.value === '' ? undefined : all[Number(s.value)].value) };
  }
  const number = f.kind === 'number' || f.kind === 'integer';
  const type = number ? 'number' : { email: 'email', uri: 'url', date: 'date' }[f.format] || 'text';
  const input = el('input', { type, 'data-key': key, required: !!f.required, autocomplete: 'off', placeholder: f.format === 'date-time' ? '2026-12-31T18:00:00Z' : null });
  if (number) input.step = f.kind === 'integer' ? '1' : 'any';
  for (const [k, v] of Object.entries(number ? { min: f.min, max: f.max } : { minlength: f.min, maxlength: f.max })) if (v !== undefined) input.setAttribute(k, v);
  if (start !== undefined) input.value = start;
  return { node: el('label', null, title, about, input), read: () => (input.value.trim() === '' ? undefined : number ? Number(input.value) : input.value.trim()) };
}

/** Tickets of open questions. Kept, so that drawing the page again does not empty a form. */
const questionNodes = new Map();

/** A question of an MCP server. Everything in it is the server's words. */
function questionTicket(q, done) {
  const kept = questionNodes.get(q.request_id);
  if (kept) return kept;
  const key = q.request_id;
  const send = async (action, said, content) => {
    await call('question/respond', { session_id: q.session_id, request_id: key, action, content });
    toast(said);
    done();
  };
  const fields = (q.fields || []).map((f, i) => ({ name: f.name, ...formField(f, `f${i}${key}`) }));
  const typed = (q.fields || []).some((f) => ['text', 'number', 'integer'].includes(f.kind));
  const no = [button('Decline', () => send('decline', 'Declined'), 'danger', `n${key}`), button('Close', () => send('cancel', 'Question closed'), 'plain', `x${key}`)];
  let answer;
  if (q.url) {
    let u = null;
    try { u = new URL(q.url); } catch { /* cannot be opened */ }
    if (u && !/^https?:$/.test(u.protocol)) u = null;
    answer = [
      el('p', null, 'It wants you to open a page at ', el('strong', null, u ? u.host : 'an address that cannot be read')),
      u && /(^|\.)xn--/.test(u.hostname) && el('p', { class: 'problem' }, NAMES_ODD),
      el('pre', { class: 'address' }, q.url),
      el('div', { class: 'row' },
        // The browser opens it because of this click, and tells the page nothing about this one.
        u && el('a', { class: 'button main', href: u.href, target: '_blank', rel: 'noopener noreferrer', 'data-key': `o${key}`, on: { click: () => send('accept', 'Page opened').catch((e) => toast(e.message)) } }, 'Open this page'), no),
    ];
  } else {
    const submit = async (e) => {
      e.preventDefault();
      const b = e.submitter;
      if (b) b.disabled = true;
      const content = {};
      for (const f of fields) { const v = f.read(); if (v !== undefined) content[f.name] = v; }
      try { await send('accept', 'Answer sent', content); } catch (err) { toast(err.message); }
      if (b) b.disabled = false;
    };
    answer = el('form', { class: 'stack', on: { submit } }, fields.map((f) => f.node),
      typed && el('p', { class: 'small quiet' }, 'Do not type passwords, keys or codes here.'),
      el('div', { class: 'row' }, el('button', { type: 'submit', class: 'main', 'data-key': `y${key}` }, fields.length ? `Send to ${asker(q)[1]}` : 'Yes'), no));
  }
  const node = el('article', { class: 'ticket' },
    el('h2', null, `${asker(q)[0]} asks you`),
    el('p', { class: 'small quiet' }, 'In a call of ', who(q)),
    el('p', { class: 'text' }, q.question),
    answer);
  questionNodes.set(key, node);
  return node;
}

const requests = {
  title: 'Requests',
  load: openRequests,
  draw: ({ approvals, questions }) => [
    head('Requests'),
    approvals.length + questions.length
      ? el('div', { class: 'tickets' }, questions.map((q) => questionTicket(q, refresh)), approvals.map((a) => approvalTicket(a, refresh)))
      : el('div', { class: 'empty' }, el('h2', null, 'Nothing needs you'), el('p', null, 'When an agent of this service needs permission or an answer, it shows up here and waits.')),
  ],
};

// ------------------------------------------------------------------ forms for work that goes on by itself
const folderField = (workspaces, value) => [
  el('label', null, 'Folder on the computer that runs Stewpot', el('input', { name: 'workspace', required: true, value: value || workspaces[0] || '', list: 'folders', autocomplete: 'off' })),
  el('datalist', { id: 'folders' }, workspaces.map((w) => el('option', { value: w })))];
const pickField = (label, name, value, options, on) => el('label', null, label, el('select', { name, on }, options.map(([v, t]) => el('option', { value: v, selected: v === value }, t))));
const MODES = [['manual', 'Ask before it changes anything'], ['plan', 'Only read and plan'], ['auto', 'Decide by itself, checked by a second model']];
const modeField = (value) => pickField('What it may do', 'mode', value, MODES.some(([m]) => m === value) ? MODES : [...MODES, [value, 'Anything, without asking']]);
const modelField = (value, external = []) => el('label', null, 'Model ', el('span', { class: 'small quiet' }, 'empty for the usual one'), el('input', { name: 'model', value: value || '', placeholder: 'provider/model', autocomplete: 'off', ...(external.length && { list: 'external-agents' }) }),
  external.length > 0 && el('datalist', { id: 'external-agents' }, external.map((a) => el('option', { value: EXTERNAL_MODEL + a.name }, a.description))));
const numberOr = (v) => (v === '' || v === undefined ? undefined : Number(v));

// ------------------------------------------------------------------ team
const head = (title, ...actions) => el('div', { class: 'head' }, el('h1', { class: 'wrap' }, title), el('div', { class: 'row' }, actions));

function agentState(m) {
  if (m.state !== 'active') return { look: 'resting', text: m.state === 'paused' ? 'Paused' : 'Stopped' };
  if (m.activity === 'working') return { look: 'working', text: 'Working' };
  if (m.activity === 'waiting') return { look: 'waiting', text: m.waiting_for ? `Waiting for ${m.waiting_for}` : 'Waiting', hot: true };
  return { look: 'resting', text: 'Idle' };
}

/** The fields for limits per day. */
const limitFields = (daily) => {
  const midnight = new Date().setUTCHours(24, 0, 0, 0);
  return [
    el('label', null, 'Most US dollars a day', el('input', { type: 'number', name: 'cost', min: '0.01', step: '0.01', value: daily?.max_cost_usd ?? '' })),
    el('label', null, 'Most tokens a day', el('input', { type: 'number', name: 'tokens', min: '1', step: '1', value: daily?.max_tokens ?? '' })),
    el('p', { class: 'small quiet' }, `Leave empty for no limit. Its subagents count too, and the count starts again at ${new Date(midnight).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })} (${HERE}). For a model without a known price, use tokens: with a dollar limit it stops at once.`),
  ];
};
const limitsOf = (f) => { const d = { max_cost_usd: numberOr(f.cost), max_tokens: numberOr(f.tokens) }; return d.max_cost_usd || d.max_tokens ? d : undefined; };

async function newAgent() {
  const external = await externalAgents();
  const { workspaces } = await places();
  await ask({
    title: 'New agent', action: 'Create agent',
    fields: [
      el('label', null, 'Name', el('input', { name: 'name', required: true, pattern: '[A-Za-z0-9_\\-]{1,64}', title: 'Letters, digits, - and _', autocomplete: 'off' })),
      el('label', null, 'What is it for?', el('textarea', { name: 'description', rows: 3 }), el('span', { class: 'small quiet' }, 'The agent reads this too.')),
      folderField(workspaces),
      modeField('manual'),
      el('details', null, el('summary', null, 'Model and daily limits'), el('div', { class: 'stack' }, el('span'), modelField('', external), limitFields())),
    ],
    work: async (f) => {
      await call('agent/create', {
        name: f.name, description: f.description, daily: limitsOf(f),
        session: { workspace: f.workspace, mode: f.mode, model: f.model.trim() || undefined, config_sources: [{ kind: 'user' }, { kind: 'project' }] },
      });
      toast(`Created ${f.name}. Open it to give it work.`);
    },
  });
  refresh(true);
}

const setLimits = (name) => async () => {
  const { spec } = await call('agent/get', { name });
  await ask({
    title: `Daily limits of ${name}`, action: 'Save limits', fields: limitFields(spec.daily),
    // The call replaces both settings, so the other one goes along.
    work: async (f) => { await call('agent/set_limits', { name, daily: limitsOf(f), peers: spec.peers }); toast(limitsOf(f) ? 'Limits saved' : 'Limits lifted'); },
  });
  refresh(true);
};

const team = {
  title: 'Team',
  load: async () => {
    const [{ members }, { agents }] = await Promise.all([call('agent/team'), call('agent/list')]);
    const models = agents.map((a) => [a.spec.name, a.spec.session.model || '']);
    return { members, daily: Object.fromEntries(agents.map((a) => [a.spec.name, a.spec.daily || {}])), external: Object.fromEntries(models.filter(([, m]) => m.startsWith(EXTERNAL_MODEL)).map(([n, m]) => [n, m.slice(EXTERNAL_MODEL.length)])) };
  },
  draw: ({ members, daily, external }) => {
    const limit = (m) => {
      const d = daily[m.name] || {};
      const parts = [d.max_cost_usd && `$${d.max_cost_usd.toFixed(2)}`, d.max_tokens && cost({ input_tokens: d.max_tokens, output_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0 })].filter(Boolean);
      return parts.length > 0 && el('span', { class: 'quiet' }, `limit ${parts.join(' or ')} a day`);
    };
    const set = (m, method, withTeam) => async () => {
      await call(method, { name: m.name, team: withTeam });
      const done = method === 'agent/pause' ? 'Paused' : 'Resumed';
      toast(withTeam ? `${done} ${m.name} and everyone it leads` : `${done} ${m.name}`);
      refresh();
    };
    const row = (m, depth) => {
      const s = agentState(m);
      const leads = members.some((x) => x.lead === m.name);
      const step = m.state === 'paused' || m.state === 'stopped' ? ['Resume', 'agent/resume'] : ['Pause', 'agent/pause'];
      const li = el('li', null, el('div', { class: 'agent' },
        pot(s.look, s.text),
        el('div', { class: 'wrap' },
          el('h2', null, el('a', { href: `#/session/${m.session_id}`, 'data-key': `a${m.name}` }, m.name), depth > 0 && el('small', { class: 'quiet' }, ` led by ${m.lead}`), external[m.name] && el('small', { class: 'quiet' }, `, the external agent ${external[m.name]}`)),
          el('p', null, el('span', { class: s.hot ? 'hot' : 'quiet' }, s.text), m.state === 'active' && el('span', { class: 'quiet' }, lasting(m.since))),
          m.detail && m.state === 'active' && el('p', { class: 'small' }, firstLine(m.detail)),
          m.tasks.map((t) => el('p', { class: 'small' }, `Task ${t}`)),
          m.subagents.length > 0 && el('p', { class: 'small quiet' }, `${plural(m.subagents.length, 'subagent')}: ${m.subagents.map((s) => s.name).join(', ')}`)),
        el('div', { class: 'cost small' }, external[m.name] && !allTokens(m.usage) && !m.usage.cost_usd ? el('span', { class: 'quiet' }, 'use not known') : [el('strong', null, `${cost(m.today)} today`), ' ', el('span', { class: 'quiet' }, `${cost(m.usage)} in all`)], ' ', limit(m)),
        el('div', { class: 'row' },
          button('Limits', setLimits(m.name), 'plain', `l${m.name}`),
          button(step[0], set(m, step[1], false), '', `p${m.name}`),
          leads && button(`${step[0]} team`, set(m, step[1], true), '', `t${m.name}`))));
      li.firstChild.style.setProperty('--depth', Math.min(depth, 4));
      return li;
    };
    const rows = [], seen = new Set();
    const add = (m, depth) => {
      if (seen.has(m.name)) return;
      seen.add(m.name);
      rows.push(row(m, depth));
      members.filter((x) => x.lead === m.name).forEach((x) => add(x, depth + 1));
    };
    members.filter((m) => !members.some((x) => x.name === m.lead)).forEach((m) => add(m, 0));
    members.forEach((m) => add(m, 0)); // lead agents in a circle
    const active = members.filter((m) => m.state === 'active');
    const pauseAll = async () => {
      await call('agent/pause_all');
      toast('Paused every agent');
      refresh();
    };
    if (!members.length) {
      return [head('Team'), noModel(), el('div', { class: 'empty' }, el('h2', null, 'No agents yet'), el('p', null, 'An agent has a name, a job and its own session. It keeps what it learns, and others can write to it.'), usualModel !== null && el('div', { class: 'row' }, button('New agent', newAgent, 'main')))];
    }
    const count = (a) => active.filter((m) => m.activity === a).length;
    return [
      head('Team', active.length > 0 && button('Pause all', pauseAll), usualModel !== null && button('New agent', newAgent, 'main')),
      noModel(),
      el('p', { class: 'quiet' }, `${count('working')} working, ${count('waiting')} waiting, ${count('idle')} idle, ${members.length - active.length} paused or stopped`),
      el('br'),
      el('ul', { class: 'list' }, rows),
    ];
  },
};

// ------------------------------------------------------------------ sessions
async function places() {
  const [{ sessions }, { agents }] = await Promise.all([call('session/list'), call('agent/list')]);
  const newest = [...sessions].sort((a, b) => b.created_at.localeCompare(a.created_at));
  return { sessions: newest, agents, workspaces: [...new Set(newest.map((s) => s.workspace))] };
}

const STATE = { idle: 'Ready', running: 'Working', waiting: 'Waiting for you', closed: 'Closed' };

const sessions = {
  title: 'Sessions',
  load: places,
  draw: ({ sessions: all, workspaces }) => {
    const start = async () => {
      let made = null;
      const external = await externalAgents();
      const first = el('textarea', { name: 'text', rows: 4 }), files = Attach.tray().use(first);
      const f = await ask({
        title: 'Start a session', action: 'Start session',
        fields: [
          folderField(workspaces),
          el('label', null, 'What should it do?', first),
          el('div', null, files.node, files.button, files.input),
          external.length > 0 && el('label', null, 'Who does it', el('select', { name: 'by' }, el('option', { value: '' }, 'Stewpot'), external.map((a) => el('option', { value: a.name }, `${a.name}: ${a.description}${a.protocol === 'a2a' ? ' (on another computer)' : a.sandboxed ? '' : ' (without a sandbox)'}`)))),
          external.length > 0 && el('p', { class: 'small quiet' }, 'Other agents work in their own copy unless your settings say otherwise. What they do by themselves is held by the sandbox only.'),
          el('label', { class: 'check' }, el('input', { type: 'checkbox', name: 'own' }), el('span', null, 'Work in its own copy of the folder', el('span', { class: 'small quiet' }, 'The folder stays as it is until you bring the changes back.'))),
          el('p', { class: 'small quiet' }, 'It asks you before it changes anything your settings do not already allow.'),
        ],
        work: async (v) => {
          const attachments = await files.files();
          if (!v.text.trim() && !attachments.length) throw new Error('Write what it should do.');
          // Not ticked leaves it to the user's settings, which can ask for a copy every time.
          made = await call('session/create', { workspace: v.workspace, mode: 'manual', model: v.by ? EXTERNAL_MODEL + v.by : undefined, own_copy: v.own ? true : undefined, config_sources: [{ kind: 'user' }, { kind: 'project' }] });
          // A file that is refused must not leave an empty session behind, nor take the words with it.
          try { await call('turn/send', { session_id: made.session_id, text: v.text, attachments }); } catch (e) { await call('session/delete', { session_id: made.session_id }).catch(() => {}); throw e; }
        },
      });
      files.clear();
      if (f) location.hash = `#/session/${made.session_id}`;
    };
    const about = (s) => [`${short(s.workspace)}, started ${ago(s.created_at)}`, s.parent?.kind === 'replay' && 'a second run of another session', s.external_agent && `by the external agent ${s.external_agent.name}`, s.copy && 'in its own copy'].filter(Boolean).join(', ');
    const main = all.filter((s) => !(s.parent && s.parent.kind === 'subagent'));
    return [
      head('Sessions', usualModel !== null && button('Start a session', start, 'main')),
      noModel(),
      main.length
        ? el('ul', { class: 'list' }, main.slice(0, 200).map((s) => el('li', null, el('a', { class: 'open entry', href: `#/session/${s.session_id}`, 'data-key': s.session_id },
          el('div', { class: 'wrap' }, el('h3', null, s.agent || s.name || folder(s.workspace)), el('p', { class: 'small quiet' }, about(s))),
          el('span', { class: s.state === 'waiting' || s.state === 'running' ? 'small hot' : 'small quiet' }, STATE[s.state])))))
        : el('div', { class: 'empty' }, el('h2', null, 'No sessions yet'), el('p', null, 'Start one here, or run stewpot on the computer. Both show up in this list.')),
    ];
  },
};

// ------------------------------------------------------------------ one session
const logs = new Map(); // session -> { events, last, live, from }
let view = null;
const RECENT = 1500;

function logOf(id) {
  if (!logs.has(id)) logs.set(id, { events: [], last: 0, live: false, from: 0 });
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
  if (view && view.id === e.session_id) view.add(e);
  if (/^(approval|question)\./.test(e.type)) badge();
}

/** Get events as they happen. Opens the session here, so it is only done when it is in use. */
async function listen(id) {
  const l = logOf(id);
  if (l.live) return;
  l.live = true;
  try { await call('events/subscribe', { session_id: id, from_seq: l.last + 1 }); } catch (e) { l.live = false; throw e; }
}

function sessionScreen(id) {
  const log = el('div', { class: 'log', 'aria-live': 'polite' });
  const open = el('div', { class: 'log' });
  const status = el('p', { class: 'quiet wrap' });
  const facts = el('p', { class: 'small wrap', hidden: true });
  const need = el('p', { class: 'problem', hidden: true }, 'No model is set up, so nothing answers here. ', el('a', { href: '#/sessions' }, 'How to set one up'));
  const box = el('textarea', { rows: 1, 'aria-label': 'Message', placeholder: 'Write a message' });
  const files = Attach.tray().use(box);
  const stop = button('Stop', () => call('turn/interrupt', { session_id: id }));
  const title = el('h1', { class: 'wrap' }, 'Session');
  const steps = new Map(), pending = new Map();
  let info = null, busy = false, failed = false, streaming = null, loading = true;

  const atEnd = () => window.innerHeight + window.scrollY >= document.documentElement.scrollHeight - 160;
  const toEnd = () => window.scrollTo(0, document.documentElement.scrollHeight);
  const say = (...nodes) => log.append(...nodes);
  const mine = (e) => say(el('div', { class: 'you' }, e.text && el('div', { class: 'text' }, e.text), Attach.shown(id, e.attachments)));
  const note = (text, bad) => say(el('p', { class: bad ? 'note bad text' : 'note text' }, text));

  function drawStatus() {
    if (!info) return;
    const state = info.state === 'closed' ? 'Closed' : pending.size && busy ? 'Waiting for you' : busy ? 'Working' : 'Ready';
    status.replaceChildren(clean(`${state} in ${short(info.workspace)}, ${info.mode} mode, ${info.model}`));
    stop.hidden = !busy;
    need.hidden = usualModel !== null;
    drawFacts();
    const tickets = busy ? [...pending.values()].map((e) => (e.type === 'approval.requested' ? approvalTicket : questionTicket)({ ...e, requested_at: e.ts, agent: info.agent }, () => {})) : [];
    // Putting the same form back would take the keyboard away from it.
    if (tickets.length !== open.children.length || tickets.some((t, i) => t !== open.children[i])) open.replaceChildren(...tickets);
  }

  /** What is special about this session. Only drawn again when it changed, to leave the keyboard where it is. */
  let factsOf = '';
  function drawFacts() {
    const now = JSON.stringify([info.copy, info.parent, info.untrusted, info.external_agent]);
    if (now === factsOf) return;
    factsOf = now;
    const said = [
      info.parent?.kind === 'replay' && ['A second run of ', el('a', { href: `#/session/${info.parent.session_id}` }, 'this session'), '.'],
      info.copy && ['Works in ', el('a', { href: `#/copy/${info.copy.copy_id}` }, 'its own copy'), ' of the project.'],
      info.external_agent && [`The external agent ${info.external_agent.name} works here. ${heldBy(info.external_agent)}`],
      info.untrusted?.length > 0 && [button('Has read untrusted content', () => untrustedDialog(info.untrusted), 'plain')],
    ].filter(Boolean);
    facts.replaceChildren(...said.flatMap((x, i) => (i ? [' ', ...x] : x)));
    facts.hidden = !said.length;
  }

  const SHOW = {
    'turn.started': (e) => {
      busy = true;
      failed = false;
      // The message itself was shown when it arrived.
      if (e.cause?.startsWith('message:')) return;
      if (e.provenance === 'user' && !e.cause) mine(e); else note(e.text);
    },
    'input.added': (e) => {
      if (e.provenance === 'user') mine(e); else if (e.provenance !== 'other_session') note(e.text);
    },
    'turn.finished': (e) => {
      busy = false;
      pending.clear();
      if (e.reason !== 'end_turn' && !failed) note(e.result || `Ended: ${e.reason}`, e.reason === 'error');
    },
    'session.closed': () => { busy = false; info.state = 'closed'; note('Session closed'); },
    error: (e) => { failed = true; note(e.message, true); },
    'model.delta': (e) => {
      if (e.thinking) return;
      if (!streaming) { streaming = el('div', { class: 'text' }); say(streaming); }
      streaming.append(clean(e.text));
    },
    'model.message': (e) => {
      streaming?.remove();
      streaming = null;
      const text = e.message.content.filter((b) => b.type === 'text').map((b) => b.text).join('');
      if (text.trim()) say(el('div', { class: 'says' }, rich(text)));
    },
    'tool.requested': (e) => {
      const input = e.input && typeof e.input === 'object' ? e.input : {};
      const about = input.command || input.path || input.pattern || input.query || input.url || externalCall(input) || input.action || '';
      const result = el('span', { class: 'quiet' });
      const step = Code.step(e), show = () => { if (node.open) step.draw(); };
      const node = el('details', { class: 'step', on: { toggle: show } }, el('summary', null, el('strong', null, toolName(e.tool)), ' ', firstLine(about), ' ', step.total, result), step.node);
      steps.set(e.call_id, { result, step, show });
      say(node);
    },
    'tool.finished': (e) => {
      const s = steps.get(e.call_id);
      if (!s) return;
      const word = { ok: 'done', error: 'failed', timeout: 'took too long', rejected: 'not allowed', cancelled: 'stopped', unknown: 'interrupted', task: 'runs in the background' }[e.outcome] || e.outcome;
      s.result.textContent = clean(s.by ? `${word}, ${s.by}` : word);
      if (e.outcome === 'error' || e.outcome === 'rejected') s.result.className = 'bad';
      s.step.done(e.output, e.outcome === 'ok');
      s.show();
    },
    'file.changed': (e) => { const s = steps.get(e.call_id); s?.step.changed(e.change); s?.show(); },
    'policy.decided': (e) => {
      if (e.source === 'reviewer') note(`Reviewer ${{ approved: 'allowed it', rejected: 'blocked it', needs_user: 'asked you' }[e.decision] || e.decision}: ${e.reason}`, e.decision === 'rejected');
      else if (e.decision === 'rejected') note(`Blocked: ${e.reason}`, true);
    },
    'approval.requested': (e) => pending.set(e.request_id, e),
    'question.requested': (e) => { pending.set(e.request_id, e); note(`${e.server ? asker(e)[1] : 'A tool'} asked you: ${e.question}`); },
    'approval.resolved': (e) => {
      pending.delete(e.request_id);
      approvalNodes.delete(e.request_id);
      const by = e.timed_out ? 'Nobody answered in time' : e.decision === 'reject' ? `${e.by || 'You'} rejected it` : `${e.by || 'You'} allowed it${e.decision === 'allow_session' ? ' for this session' : ''}`;
      const s = steps.get(e.call_id);
      if (s && !e.reason && !e.timed_out) s.by = by.replace(/^(.*?) (allowed|rejected) it/, (_, name, did) => `${did} by ${name === 'You' ? 'you' : name}`); else note(e.reason ? `${by}: ${e.reason}` : by);
    },
    'question.resolved': (e) => {
      pending.delete(e.request_id);
      questionNodes.delete(e.request_id);
      note({ accepted: 'You answered', declined: 'You declined', cancelled: 'The question was closed' }[e.answer] || 'Nobody answered the question');
    },
    'message.received': (e) => note(`Message from ${e.from}: ${e.text}`),
    'subagent.started': (e) => note(`Started subagent ${e.name}: ${firstLine(e.task)}`),
    'subagent.finished': (e) => note(`Subagent ${e.ok ? 'finished' : 'failed'}: ${firstLine(e.summary)}`, !e.ok),
    'mode.changed': (e) => { info.mode = e.to; note(`Mode changed from ${e.from} to ${e.to}`); },
    'lsp.diagnostics': (e) => { const text = lspText(e); if (text) note(text, e.errors.length > 0); },
    'checks.started': (e) => note(`Checking: ${e.names.join(', ')}`),
    'checks.finished': (e) => {
      const bad = e.results.some((r) => r.outcome !== 'passed');
      if (e.when === 'done' || bad) note(checksText(e), bad);
    },
    'setup.started': (e) => note(`Setup of the copy: ${e.names.join(', ')}`),
    'setup.finished': (e) => note(setupText(e), e.results.some((r) => r.outcome !== 'succeeded')),
    'context.untrusted': (e) => {
      if (!(info.untrusted || []).some((x) => x.kind === e.source.kind && x.name === e.source.name)) info.untrusted = [...(info.untrusted || []), e.source];
      note(`Read untrusted content: ${untrustedText(e.source)}.${{ review: ' Risky actions are checked more strictly now.', ask: ' You are asked about every risky action now.' }[e.after_untrusted] || ''}`);
    },
    'session.started': (e) => { if (e.telemetry) note(`The administrator of this computer has telemetry${e.telemetry.content ? ' with prompts, answers and what tools read and write' : ', without prompts or answers,'} sent to ${e.telemetry.host}.`); },
    'network.refused': (e) => note(`A command could not reach ${e.host}: closed by ${e.rule}.`),
    'checkpoint.created': (e) => { if (e.not_kept?.length) note(`Changed, but going back does not cover it: ${leftOutText(e.not_kept)}`); },
    'checkpoint.restored': (e) => note(`Went back. ${e.files.length ? `${plural(e.files.length, 'file')} put back to how they were` : 'No file was changed'}${e.conflicts?.length ? `, ${plural(e.conflicts.length, 'file')} left alone` : ''}.${e.undo ? ' You can undo that under Options, Go back.' : ''}`),
    'workspace.conflict': (e) => note(`${e.path}: ${e.detail}`, true),
    'copy.created': (e) => note(`Works in its own copy of ${short(e.source)}.${e.left_out?.length ? ` Not in it: ${leftOutText(e.left_out)}` : ''}`),
    'copy.applied': (e) => note(`${plural(e.files.length, 'file')} brought back into the project${e.conflicts?.length ? `, ${plural(e.conflicts.length, 'file')} left alone` : ''}`),
    'copy.discarded': (e) => note(e.unmerged ? 'The copy was discarded, with work that was not brought back' : 'The copy was discarded'),
    'replay.finished': (e) => say(replayReport(e.report, info)),
    'context.compacted': () => note('Earlier messages were summarised to make room'),
    'budget.exceeded': (e) => note(`Budget reached: ${e.budget}`, true),
    'timer.fired': (e) => note(`Timer: ${e.note}`),
  };

  function add(e) {
    if (loading) return;
    const follow = atEnd();
    SHOW[e.type]?.(e);
    drawStatus();
    if (follow) toEnd();
  }

  async function load(all) {
    const l = logOf(id);
    info = await call('session/get', { session_id: id });
    if (!l.events.length || all) {
      l.from = all ? 0 : Math.max(0, info.last_seq - RECENT);
      const { events } = await call('events/read', { session_id: id, from_seq: l.from });
      l.events = events.filter((e) => !e.ephemeral);
      l.last = l.events.at(-1)?.seq || 0;
    }
    if (!view || view.id !== id) return;
    log.replaceChildren();
    steps.clear();
    pending.clear();
    if (l.from > 0) say(button('Show everything before this', () => load(true)));
    title.textContent = clean(info.agent || info.name || folder(info.workspace));
    document.title = `${title.textContent} - Stewpot`;
    loading = false;
    for (const e of [...l.events]) SHOW[e.type]?.(e);
    // A turn that was cut off has no end in the log.
    busy = info.state === 'running' || info.state === 'waiting';
    if (!log.childElementCount) note('Nothing has happened here yet.');
    if (notPutBack.has(id)) note(`Not put back to how it was before the first run: ${leftOutText(notPutBack.get(id))}`);
    drawStatus();
    toEnd();
    if (busy) await listen(id);
  }

  async function poll() {
    if (loading) { await load(); return; }
    const l = logOf(id);
    if (l.live) return;
    const now = await call('session/get', { session_id: id });
    if (now.state === 'running' || now.state === 'waiting') { info = now; busy = true; await listen(id); drawStatus(); return; }
    const { events } = await call('events/read', { session_id: id, from_seq: l.last + 1 });
    events.forEach(onEvent);
  }

  async function send() {
    const text = box.value.trim(), attachments = await files.files();
    if (!text && !attachments.length) return;
    if (info?.state === 'closed') { info = await call('session/resume', { session_id: id }); }
    await listen(id);
    try {
      await call(busy ? 'turn/steer' : 'turn/send', { session_id: id, text, attachments });
    } catch (e) {
      if (busy || !/already running/.test(e.message)) throw e;
      await call('turn/steer', { session_id: id, text, attachments });
    }
    if (busy) toast('It will read this at its next step');
    box.value = '';
    files.clear();
    box.style.height = '';
    toEnd();
  }

  const submit = el('button', { type: 'submit', class: 'main' }, 'Send');
  const form = el('form', { on: { submit: async (e) => {
    e.preventDefault();
    submit.disabled = true;
    try { await send(); } catch (err) { toast(err.message); }
    submit.disabled = false;
  } } }, files.button, files.input, box, submit);
  box.addEventListener('input', () => { box.style.height = 'auto'; box.style.height = `${box.scrollHeight + 3}px`; });
  box.addEventListener('keydown', (e) => {
    // On a phone, Enter makes a new line.
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing && matchMedia('(hover: hover)').matches) { e.preventDefault(); form.requestSubmit(); }
  });

  stop.hidden = true;
  view = { id, add };
  $('screen').replaceChildren(el('div', { class: 'session' },
    el('div', { class: 'head' }, el('div', null, title, status, facts), el('div', { class: 'row' }, stop, el('a', { class: 'button', href: `#/review/${id}` }, 'Review'), button('Options', () => sessionOptions(info), '', 'options'))),
    el('div', { class: 'stack' }, log, open, need),
    el('div', { class: 'write' }, files.node, form)));
  return poll;
}

// ------------------------------------------------------------------ what to do with a session
/** Names and reasons of what is not covered, on one line. */
const leftOutText = (l) => l.slice(0, 5).map((x) => `${short(x.path)} (${x.why})`).join(', ') + (l.length > 5 ? ` and ${l.length - 5} more` : '');
/** Paths in a box that scrolls, so that a long list pushes no button off the screen. */
const pathList = (items, label) => el('ul', { class: 'paths', tabIndex: 0, 'aria-label': label }, items.slice(0, 1000).map((i) => el('li', null, i)), items.length > 1000 && el('li', null, `and ${items.length - 1000} more`));
const notCovered = (l) => l?.length > 0 && el('details', { class: 'small', 'data-key': 'left-out' }, el('summary', null, `Not covered: ${plural(l.length, 'file or folder', 'files and folders')}`), pathList(l.map((x) => `${x.path} (${x.why})`), 'Not covered'));

/** A dialog that only tells something. */
function tell(title, ...body) {
  const d = $('ask');
  d.replaceChildren(el('div', { class: 'stack' }, el('h2', null, title), body, el('div', { class: 'row' }, el('button', { type: 'button', class: 'main', on: { click: () => d.close() } }, 'Close'))));
  d.onclose = () => d.replaceChildren();
  d.showModal();
}

const untrustedDialog = (sources) => tell('Untrusted content',
  el('p', null, 'This session has read words that did not come from you. They could try to steer it, so risky actions are checked more strictly from then on, as your settings say.'),
  el('ul', { class: 'paths', tabIndex: 0, 'aria-label': 'Where it came from' }, sources.map((s) => el('li', null, untrustedText(s)))),
  el('p', { class: 'small quiet' }, 'The session keeps this mark. Files it changed since are marked too: ', el('a', { href: '#/untrusted', on: { click: () => $('ask').close() } }, 'see those files'), '.'));

function sessionOptions(info) {
  if (!info) return;
  const d = $('ask');
  // Once this dialog is gone: what comes next can open another one.
  const then = (work) => () => { d.onclose = () => { d.replaceChildren(); Promise.resolve(work()).catch((e) => toast(e.message)); }; d.close(); };
  const one = (label, about, work) => el('li', null, el('button', { type: 'button', class: 'plain', on: { click: then(work) } }, label), el('p', { class: 'small quiet' }, about));
  d.replaceChildren(el('div', { class: 'stack' }, el('h2', null, 'Options'),
    el('ul', { class: 'choices' },
      one('Go back', 'Put files and conversation back to before something the agent did.', () => { location.hash = `#/rewind/${info.session_id}`; }),
      one('Run it again', 'Give the same requests to another model or with other instructions, and compare the two runs.', () => runAgain(info)),
      info.copy && one('See its copy', 'What it changed there, and bring it back into the project.', () => { location.hash = `#/copy/${info.copy.copy_id}`; })),
    el('div', { class: 'row' }, el('button', { type: 'button', on: { click: () => d.close() } }, 'Close'))));
  d.onclose = () => d.replaceChildren();
  d.showModal();
}

// ------------------------------------------------------------------ going back
const DONE_BACK = [['replace', 'Gets its earlier content back'], ['create', 'Was deleted, and comes back'], ['remove', 'Was not there then, and is removed']];

const rewind = (id) => {
  const goBack = (info, checkpoint, undo) => async () => {
    const p = { session_id: id, checkpoint_id: checkpoint };
    const would = await call('session/rewind', { ...p, preview: true });
    const root = info.workspace.replace(/[\\/]$/, '');
    const inside = (path) => (path.startsWith(root) ? path.slice(root.length + 1) || path : path);
    const clear = would.changes.filter((c) => !c.conflict), held = would.changes.filter((c) => c.conflict);
    const boxes = held.map((c, i) => el('input', { type: 'checkbox', name: `over${i}` }));
    const key = onceKey();
    let r;
    const f = await ask({
      title: undo ? 'Undo going back?' : 'Go back to before this?', action: undo ? 'Undo it' : 'Go back', danger: would.changes.length > 0,
      body: [
        el('p', null, 'The conversation goes on in a new session from that moment. This one stays.'),
        would.changes.length === 0 && el('p', null, 'No file changes.'),
        DONE_BACK.map(([action, what]) => {
          const those = clear.filter((c) => c.action === action);
          return those.length > 0 && el('div', null, el('h3', null, `${what}: ${plural(those.length, 'file')}`), pathList(those.map((c) => inside(c.path)), what));
        }),
        would.changes.length > 0 && el('p', { class: 'small' }, 'What these files hold now goes. It is kept only for undoing this.'),
        notCovered(would.left_out),
      ],
      fields: held.length > 0 && el('fieldset', null,
        el('legend', null, `Left as it is, because someone else changed it: ${plural(held.length, 'file')}`),
        el('p', { class: 'small quiet' }, 'Tick a file to put it back all the same. The other change to it is then gone from the folder.'),
        el('div', { class: 'pick' }, held.map((c, i) => el('label', { class: 'check' }, boxes[i], el('span', { class: 'wrap' }, inside(c.path), el('span', { class: 'small quiet' }, c.conflict)))))),
      work: async () => { r = await call('session/rewind', { ...p, overwrite: held.filter((c, i) => boxes[i].checked).map((c) => c.path), idempotency_key: key }); },
    });
    if (!f) return;
    toast(r.files.length ? `Went back. ${plural(r.files.length, 'file')} changed.` : 'Went back. No file changed.');
    location.hash = `#/session/${r.session.session_id}`;
  };
  return {
    title: 'Go back',
    load: seldom(async () => {
      const [info, { events }] = await Promise.all([call('session/get', { session_id: id }), call('events/read', { session_id: id })]);
      const calls = new Map(), points = [];
      for (const e of events) {
        if (e.type === 'tool.requested') calls.set(e.call_id, e);
        if (e.type === 'checkpoint.created' && e.checkpoint_id) {
          const c = calls.get(e.call_id), input = c?.input && typeof c.input === 'object' ? c.input : {};
          points.push({ id: e.checkpoint_id, ts: e.ts, files: e.files, more: e.more || 0, tool: c?.tool, about: firstLine(input.command || input.path || '') });
        }
        if (e.type === 'checkpoint.restored' && e.undo) points.push({ id: e.undo, ts: e.ts, files: e.files, more: 0, undo: true });
      }
      return { info, points: points.reverse() };
    }),
    draw: ({ info, points }) => {
      const root = info.workspace;
      const names = (p) => {
        const some = p.files.slice(0, 3).map((f) => (f.startsWith(root) ? f.slice(root.length).replace(/^[\\/]/, '') : f));
        const rest = p.files.length + p.more - some.length;
        return some.join(', ') + (rest > 0 ? ` and ${rest} more` : '');
      };
      const row = (p) => el('li', { class: 'entry point' },
        el('div', { class: 'wrap' }, el('h3', null, p.undo ? 'You went back' : p.tool ? `${toolName(p.tool)} ${p.about}` : 'A change'),
          el('p', { class: 'small' }, p.undo ? `Changed ${names(p)}` : names(p)), el('p', { class: 'small quiet' }, ago(p.ts))),
        button(p.undo ? 'Undo' : 'Go back to before this', goBack(info, p.id, p.undo), '', p.id));
      return [
        head('Go back', el('a', { class: 'button', href: `#/session/${id}` }, 'Back to the session')),
        el('p', { class: 'wrap' }, `What ${info.agent || 'the agent'} changed in ${short(root)}, newest first. Going back undoes that change and all later ones of this session.`),
        el('br'),
        points.length ? [el('ul', { class: 'list' }, points.slice(0, 500).map(row)), points.length > 500 && el('p', { class: 'small quiet' }, `${points.length - 500} earlier ones are not shown. Use stewpot rewind for them.`)]
          : el('div', { class: 'empty' }, el('h2', null, 'Nothing to go back to'), el('p', null, 'This session has changed no files that Stewpot could keep.')),
      ];
    },
  };
};

// ------------------------------------------------------------------ running a session again
const notPutBack = new Map(); // session of a second run -> files that could not be put back
const dollars = (c) => (c === undefined || c === null ? 'cost not known' : `$${c > 0 && c < 0.1 ? c.toFixed(4) : c.toFixed(2)}`);

async function runAgain(info) {
  let params, plan;
  const first = await ask({
    title: 'Run it again', action: 'See what it may cost',
    body: el('p', null, 'The same requests go to a model once more, with what you change here. This session and your project stay as they are.'),
    fields: [
      el('label', null, 'Model ', el('span', { class: 'small quiet' }, `empty for the same one, ${info.model}`), el('input', { name: 'model', placeholder: 'provider/model', autocomplete: 'off' })),
      pickField('What it may do', 'mode', '', [['', 'The same as then'], ...MODES]),
      el('label', null, 'Add to its instructions', el('textarea', { name: 'instructions', rows: 2 })),
      el('details', null, el('summary', null, 'First request, files and limits'), el('div', { class: 'stack' }, el('span'),
        el('label', null, 'Another first request', el('textarea', { name: 'request', rows: 2 })),
        el('label', { class: 'check' }, el('input', { type: 'checkbox', name: 'record' }), el('span', null, 'Run nothing', el('span', { class: 'small quiet' }, 'Every call gets its answer from the first run. Else files and commands run again, in a copy and without network.'))),
        el('label', { class: 'check' }, el('input', { type: 'checkbox', name: 'current' }), el('span', null, 'Use the instructions, skills and memory of now')),
        el('label', null, 'Stop at this many US dollars', el('input', { type: 'number', name: 'cost', min: '0.01', step: '0.01', placeholder: '1' })),
        el('label', null, 'Stop at this many tokens', el('input', { type: 'number', name: 'tokens', min: '1', step: '1', placeholder: 'a million, or three times the first run' })))),
    ],
    work: async (f) => {
      params = {
        session_id: info.session_id, model: f.model.trim() || undefined, mode: f.mode || undefined, instructions: f.instructions.trim() || undefined, request: f.request.trim() || undefined,
        current_prompt: !!f.current, tools: f.record ? 'record' : 'copy', budgets: { max_cost_usd: numberOr(f.cost), max_tokens: numberOr(f.tokens) },
      };
      plan = await call('session/replay', { ...params, preview: true });
    },
  });
  if (!first) return;
  const { recorded: r, budgets: b } = plan, key = onceKey();
  let made;
  const f = await ask({
    title: 'Start this run?', action: 'Start the run',
    body: [
      el('dl', { class: 'facts' },
        el('div', null, el('dt', null, 'The first run took'), el('dd', { class: 'wrap' }, `${plural(r.turns, 'turn')}, ${tokens(allTokens(r.usage))}, ${dollars(r.usage.cost_usd)}, with ${r.model}`)),
        el('div', null, el('dt', null, 'This run stops at'), el('dd', { class: 'wrap' }, el('strong', null, `${dollars(b.max_cost_usd)} or ${tokens(b.max_tokens)}`), `, with ${params.model || info.model}`))),
      el('p', null, 'A call to the model that has begun is not cut off, so the run can go over by one call. The limit in dollars only holds if Stewpot knows the price of the model.'),
      el('p', { class: 'small quiet' }, 'Nobody is asked during the run. A call that would need you is refused and counted.'),
    ],
    work: async () => { made = await call('session/replay', { ...params, idempotency_key: key }); },
  });
  if (!f) return;
  if (made.left_out.length) notPutBack.set(made.session.session_id, made.left_out);
  location.hash = `#/session/${made.session.session_id}`;
}

const ENDED = { budget: 'a limit was reached', interrupted: 'it was stopped', error: 'of an error', rejected: 'a call was refused', paused: 'too many calls were refused', stuck: 'it went in circles' };

/** Both runs next to each other. Answers and calls are the words of models. */
function replayReport(r, info) {
  const time = (ms) => (ms < 60000 ? `${(ms / 1000).toFixed(1)} s` : `${Math.floor(ms / 60000)} min ${Math.round((ms % 60000) / 1000)} s`);
  const rows = [
    ['Model', (f) => f.model], ['Turns', (f) => f.turns], ['Steps', (f) => f.steps], ['Calls', (f) => f.calls], ['Refused', (f) => f.refused], ['Failed', (f) => f.failed],
    ['Tokens', (f) => tokens(allTokens(f.usage)).replace(' tokens', '')], ['Cost', (f) => dollars(f.usage.cost_usd).replace('cost ', '')], ['Time', (f) => time(f.duration_ms)],
  ];
  const both = (title, a, b, none) => el('div', { class: 'both' },
    [['First run', a], ['This run', b]].map(([name, text]) => el('div', null, el('h4', null, `${title}, ${name.toLowerCase()}`), text ? el('pre', { tabIndex: 0 }, text) : el('p', { class: 'quiet' }, none))));
  const callText = (c) => c && toolName(c).replace('|', ' ');
  const same = r.recorded.answer === r.replayed.answer, d = r.first_difference;
  return el('section', { class: 'report' },
    el('h2', null, 'The two runs'),
    r.reason !== 'finished' && el('p', { class: 'problem' }, `This run ended early, because ${ENDED[r.reason] || r.reason}.${r.turns_left ? ` ${plural(r.turns_left, 'request')} of the first run ${r.turns_left === 1 ? 'was' : 'were'} not sent.` : ''}`),
    el('table', null,
      el('thead', null, el('tr', null, el('td'), el('th', { scope: 'col' }, el('a', { href: `#/session/${r.of}` }, 'First run')), el('th', { scope: 'col' }, 'This run'))),
      el('tbody', null, rows.map(([name, of]) => el('tr', null, el('th', { scope: 'row' }, name), el('td', null, of(r.recorded)), el('td', null, of(r.replayed)))))),
    el('p', null, `${plural(r.same_calls, 'call is', 'calls are')} the same in both. In this run ${r.ran} ran and ${r.from_record} ${r.from_record === 1 ? 'was' : 'were'} answered from the first run.`),
    r.not_in_record.length > 0 && el('p', { class: 'wrap' }, `${plural(r.not_in_record.length, 'call was', 'calls were')} not made, because the first run has no answer to them: ${[...new Set(r.not_in_record)].map(toolName).join(', ')}.`),
    r.needed_person > 0 && el('p', null, `${plural(r.needed_person, 'call')} needed a person and ${r.needed_person === 1 ? 'was' : 'were'} refused.`),
    d && both(`Call ${d.call}, where they part`, callText(d.recorded), callText(d.replayed), 'No more calls.'),
    same ? el('p', null, 'The last answer is the same.') : both('Last answer', r.recorded.answer, r.replayed.answer, 'No answer.'),
    info.copy && el('p', null, el('a', { href: `#/copy/${info.copy.copy_id}` }, 'See how its files differ from the project')));
}

// ------------------------------------------------------------------ own copies
const COPY_DOES = { create: 'new', replace: 'changed', remove: 'removed' };
const holds = (c) => (c.problem ? 'Cannot be compared' : [c.changed > 0 && `${plural(c.changed, 'file')} to bring back`, c.commits && 'has commits'].filter(Boolean).join(', ') || (c.unmerged ? 'Parts cannot be looked into' : 'Nothing to bring back'));

const copies = {
  title: 'Copies',
  load: seldom(() => call('copy/list')),
  draw: ({ copies: all }) => [
    head('Copies'),
    all.length
      ? [el('p', null, 'Separate copies of a project in which sessions work. Nothing in them reaches the project until you bring it back.'), el('br'),
        el('ul', { class: 'list' }, [...all].reverse().map((c) => el('li', null, el('a', { class: 'open entry', href: `#/copy/${c.copy_id}`, 'data-key': c.copy_id },
          el('div', { class: 'wrap' }, el('h3', null, folder(c.source)), el('p', { class: 'small quiet' }, `A copy of ${short(c.source)}, made ${ago(c.created_at)}`)),
          el('span', { class: c.problem ? 'small bad' : c.unmerged ? 'small' : 'small quiet' }, holds(c))))))]
      : el('div', { class: 'empty' }, el('h2', null, 'No copies'), el('p', null, 'When you start a session, you can let it work in its own copy of the folder. The copy then shows up here, and you decide what comes back.')),
  ],
};

const copy = (id) => {
  const chosen = new Map(); // file -> whether to bring it back, once somebody said
  let result = null, most = 200;
  const picked = (c) => (chosen.has(c.path) ? chosen.get(c.path) : !c.conflict);
  const read = async () => {
    try { return await call('copy/diff', { copy_id: id }); } catch (e) {
      // It may still be there, but cannot be compared, for example because the project is gone.
      const { copies: all } = await call('copy/list');
      const c = all.find((x) => x.copy_id === id);
      if (!c) throw e;
      return { copy: c, changes: [], left_out: [], failed: e.message };
    }
  };
  /** What is there now. Something else than what is on the screen has to be looked at first. */
  const still = async (seen) => {
    const now = await read();
    if (JSON.stringify([now.changes, now.copy.commits]) === JSON.stringify([seen.changes, seen.copy.commits])) return now;
    await refresh(true);
    throw new Error('Something changed since this was shown. Look at it again first.');
  };
  const bringBack = (seen) => async () => {
    await still(seen);
    const take = seen.changes.filter(picked);
    const all = seen.changes.every((c) => picked(c) || c.conflict);
    const p = {
      copy_id: id, overwrite: take.filter((c) => c.conflict).map((c) => c.path),
      // Naming thousands of files takes long. Without names it is all of them, and conflicts stay as they are.
      files: all && take.length > 1000 ? [] : take.map((c) => c.path),
    };
    const would = (await call('copy/apply', { ...p, preview: true })).changes;
    const over = new Set(p.overwrite), go = would.filter((c) => !c.conflict);
    const group = (title, l) => l.length > 0 && el('div', null, el('h3', null, `${title}: ${plural(l.length, 'file')}`), pathList(l.map((c) => c.path), title));
    const stay = would.filter((c) => c.conflict && over.has(c.path));
    if (!go.length) { tell('None of these can come back', pathList(stay.map((c) => `${c.path} (${c.conflict})`), 'Files that stay as they are')); return; }
    const lost = go.filter((c) => over.has(c.path)), key = onceKey();
    const f = await ask({
      title: `Bring back ${plural(go.length, 'file')}?`, action: 'Bring back', danger: lost.length > 0,
      body: [
        el('p', { class: 'wrap' }, `Into ${short(seen.copy.source)}. What is there now is kept as long as this copy is.`),
        group('Created', go.filter((c) => c.action === 'create')),
        group('Replaced', go.filter((c) => c.action === 'replace' && !over.has(c.path))),
        group('Removed', go.filter((c) => c.action === 'remove' && !over.has(c.path))),
        group('Also changed by the setup of the copy, and that comes along', go.filter((c) => c.by_setup)),
        stay.length > 0 && el('div', null, el('h3', null, 'Stays as it is'), pathList(stay.map((c) => `${c.path} (${c.conflict})`), 'Stays as it is')),
        lost.length > 0 && el('div', null, el('h3', { class: 'bad' }, `Loses the changes made in the project: ${plural(lost.length, 'file')}`), pathList(lost.map((c) => c.path), 'Loses the changes made in the project')),
      ],
      fields: lost.length > 0 && el('label', { class: 'check' }, el('input', { type: 'checkbox', required: true }), el('span', null, 'Replace these changes with the version of the copy')),
      work: async () => { result = await call('copy/apply', { ...p, idempotency_key: key }); },
    });
    if (!f) return;
    chosen.clear();
    toast(`Brought back ${plural(result.files.length, 'file')}`);
    refresh(true);
  };
  const discard = (seen) => async () => {
    const now = seen.failed ? seen : await still(seen);
    const c = now.copy;
    const blind = now.failed || c.problem, lost = c.unmerged || blind, key = onceKey();
    const f = await ask({
      title: 'Discard this copy?', action: 'Discard copy', danger: true,
      body: lost ? [
        blind ? el('p', { class: 'wrap' }, `Everything that was done in it is gone for good. What that is cannot be told: ${blind}`) : el('p', null, 'This is gone for good, and nothing brings it back:'),
        now.changes.length > 0 && el('div', null, el('h3', null, `Changes in ${plural(now.changes.length, 'file')} that are not in the project`), pathList(now.changes.map((x) => `${x.path} (${COPY_DOES[x.action]})`), 'Files with changes')),
        c.commits && el('p', null, 'Commits that were made in the copy.'),
        now.left_out.length > 0 && el('div', null, el('h3', null, 'What the comparison does not cover'), pathList(now.left_out.map((x) => `${x.path} (${x.why})`), 'Not covered')),
      ] : el('p', null, 'It holds nothing that is not in the project.'),
      fields: lost && el('label', { class: 'check' }, el('input', { type: 'checkbox', required: true }), el('span', null, 'Throw this work away')),
      work: () => call('copy/discard', { copy_id: id, unmerged: !!lost, idempotency_key: key }),
    });
    if (!f) return;
    toast('Copy discarded');
    location.hash = '#/copies';
  };
  return {
    title: 'Copy',
    load: seldom(read),
    draw: (d) => {
      const c = d.copy, n = () => d.changes.filter(picked).length;
      const bring = button('', bringBack(d), 'main', 'bring');
      const count = () => { bring.textContent = n() ? `Bring back ${plural(n(), 'file')}` : 'Bring back'; bring.disabled = !n(); };
      count();
      const row = (x) => {
        const box = el('input', { type: 'checkbox', checked: picked(x), 'aria-label': `Bring back ${x.path}`, 'data-key': `b${x.path}`, on: { change: () => { chosen.set(x.path, box.checked); count(); } } });
        const inside = el('div');
        // Drawn when somebody looks: there can be thousands.
        const show = (e) => { if (e.currentTarget.open && !inside.childNodes.length) inside.append(Code.diff({ path: x.path, text: x.diff })); };
        return el('li', { class: 'change' }, box, el('details', { 'data-key': `f${x.path}`, on: { toggle: show } },
          el('summary', null, el('span', { class: 'wrap' }, x.path), ' ', el('span', { class: 'small quiet' }, COPY_DOES[x.action]), x.by_setup && el('span', { class: 'small bad wrap' }, ' The setup of the copy changed it too, and that comes along'), x.conflict && el('span', { class: 'small bad wrap' }, ` Conflict: ${x.conflict}`)), inside));
      };
      const held = d.changes.filter((x) => x.conflict).length;
      return [
        head(`Copy of ${folder(c.source)}`, d.changes.length > 0 && bring, button('Discard', discard(d), 'danger')),
        el('p', { class: 'wrap' }, `Made ${ago(c.created_at)} from ${short(c.source)} for `, el('a', { href: `#/session/${c.session_id}` }, 'this session'), '. ', el('span', { class: 'quiet' }, `It is in ${short(c.path)}.`)),
        el('br'),
        result?.replaced && [el('p', { class: 'wrap' }, `What was in the project before is kept in ${result.replaced}, as long as this copy is there.`), el('br')],
        (d.failed || c.problem) && [el('p', { class: 'problem wrap' }, `This copy cannot be compared with the project: ${d.failed || c.problem}`), el('br')],
        c.commits && [el('p', null, 'Commits were made in it. They are not brought back, only files are.'), el('br')],
        held > 0 && [el('p', null, `${plural(held, 'file was', 'files were')} changed in the project too, or cannot be written there. ${held === 1 ? 'It stays as it is' : 'They stay as they are'} unless you tick ${held === 1 ? 'it' : 'them'}. The two versions are not merged.`), el('br')],
        d.changes.length ? [el('ul', { class: 'list' }, d.changes.slice(0, most).map(row)),
          d.changes.length > most && [el('br'), button(`Show all ${d.changes.length} files`, () => { most = Infinity; shown = ''; return refresh(); }, '', 'all')]]
          : !d.failed && !c.problem && el('p', { class: 'quiet' }, 'No file differs from the project.'),
        el('br'),
        notCovered(d.left_out),
      ];
    },
  };
};

// ------------------------------------------------------------------ the changes of a session, and comments on them
const placeOf = (c) => (c.line ? `${c.path}, line ${c.line}${c.side === 'old' ? ' of the earlier text' : ''}` : c.path);

const review = (id) => {
  let most = 200;
  const chosen = new Set(); // files to commit
  const commit = async () => {
    const files = [...chosen], would = await post('/session/commit/preview', { session_id: id, files });
    const left = would.left_out.length > 0 && el('div', null, el('h3', null, 'Not in this commit'), pathList(would.left_out.map((x) => `${x.path} (${x.why})`), 'Not in this commit'));
    if (!would.files.length) { tell('None of these can be committed', left); return; }
    let done;
    const f = await ask({
      title: `Commit ${plural(would.files.length, 'file')}?`, action: 'Commit', danger: would.warnings.length > 0,
      body: [
        el('p', { class: 'wrap' }, 'On the branch ', el('strong', null, would.branch), `, by ${would.author}.${would.first ? ' This is the first commit of the branch.' : ''}`),
        el('p', { class: 'small quiet' }, 'Compared with the last commit. Hooks of the repository do not run, and the commit is not signed. Nothing leaves this computer.'),
        el('ul', { class: 'list' }, would.files.map((x) => {
          const inside = el('div');
          const show = (e) => { if (e.currentTarget.open && !inside.childNodes.length) inside.append(Code.diff({ path: x.path, text: x.diff })); };
          return el('li', null, el('details', { open: would.files.length < 4, on: { toggle: show } }, el('summary', null, el('span', { class: 'wrap' }, x.path), ' ', el('span', { class: 'small quiet' }, COPY_DOES[x.action]), x.note && el('span', { class: 'small bad wrap' }, ` Not only this session: ${x.note}`)), inside));
        })),
        left,
        would.warnings.length > 0 && el('ul', { class: 'lost' }, would.warnings.map((w) => el('li', { class: 'wrap' }, w))),
      ],
      fields: [
        el('label', null, 'Message', el('textarea', { name: 'message', rows: 3, required: true, maxLength: 10000, value: would.message })),
        would.warnings.length > 0 && el('label', { class: 'check' }, el('input', { type: 'checkbox', name: 'yes', required: true }), el('span', null, 'Commit it all the same')),
      ],
      work: async (v) => { done = await post('/session/commit', { session_id: id, files, message: v.message, state: would.state, confirmed: !!v.yes }); },
    });
    if (f) {
      chosen.clear();
      const text = `Committed ${done.commit.slice(0, 10)} on ${done.branch}`;
      if (done.problem || done.careful || done.commands.length) {
        tell(text, [
          done.problem && el('p', null, done.problem),
          done.careful && el('p', { class: 'wrap' }, done.careful),
          done.commands.length > 0 && [el('p', { class: 'wrap' }, `It is on this computer only. Stewpot does not push. To send it to ${done.to || 'origin'} yourself, run this in the project’s folder, with your own sign-in and hooks:`),
            done.commands.map((c) => Code.block(c, { lang: 'sh' }))],
        ]);
      } else toast(text);
    }
    await refresh(true);
  };
  const write = async (x, side, line, c) => {
    const key = onceKey();
    const f = await ask({
      title: c ? 'Change the comment' : 'Comment', action: c ? 'Save' : 'Add comment',
      body: el('p', { class: 'wrap' }, c ? placeOf(c) : line ? placeOf({ path: x.path, side, line }) : x.path),
      fields: [
        // From the button of a file, for whoever cannot or does not want to press a line number.
        !c && !line && [el('label', null, 'Line ', el('span', { class: 'small quiet' }, 'empty for the whole file'), el('input', { name: 'line', type: 'number', min: 1, step: 1 })),
          el('label', { class: 'check' }, el('input', { name: 'old', type: 'checkbox' }), el('span', null, 'The line is in the earlier text'))],
        el('label', null, 'Comment', el('textarea', { name: 'text', rows: 4, required: true, maxLength: 10000, value: c?.text || '' })),
      ],
      work: (v) => call('review/comment', c ? { session_id: id, comment_id: c.comment_id, text: v.text, idempotency_key: key }
        : { session_id: id, path: x.path, state: x.state, side: side || (v.old ? 'old' : 'new'), line: line || (v.line ? +v.line : undefined), text: v.text, idempotency_key: key }),
    });
    if (f) await refresh(true);
  };
  const send = (d) => async () => {
    const old = d.comments.filter((c) => c.outdated).length, key = onceKey();
    const f = await ask({
      title: `Send ${plural(d.comments.length, 'comment')}?`, action: 'Send',
      body: [el('p', null, 'The agent gets them together, as one message from you, with the file, the number and the text of each line.'),
        old > 0 && el('p', null, `${old === 1 ? 'The file of one of them' : `The files of ${old} of them`} changed since. The agent is told that the line is from before.`)],
      fields: el('label', null, 'Something to say first ', el('span', { class: 'small quiet' }, 'optional'), el('textarea', { name: 'text', rows: 3, maxLength: 10000 })),
      work: (v) => call('review/send', { session_id: id, text: v.text || undefined, idempotency_key: key }),
    });
    if (f) location.hash = `#/session/${id}`;
  };
  return {
    title: 'Review',
    load: seldom(async () => { const [info, d] = await Promise.all([call('session/get', { session_id: id }), call('review/get', { session_id: id })]); return { ...d, workspace: info.workspace }; }),
    draw: (d) => {
      const go = button('', commit, '', 'commit');
      const count = () => { go.textContent = chosen.size ? `Commit ${plural(chosen.size, 'file')}` : 'Commit'; go.disabled = !chosen.size; };
      for (const f of chosen) if (!d.files.some((x) => x.path === f)) chosen.delete(f);
      count();
      const row = (x) => {
        const box = !d.copy_id && el('input', { type: 'checkbox', checked: chosen.has(x.path), 'aria-label': `Commit ${x.path}`, 'data-key': `p${x.path}`, on: { change: () => { if (box.checked) chosen.add(x.path); else chosen.delete(x.path); count(); } } });
        const mine = d.comments.filter((c) => c.path === x.path);
        const talk = {
          on: (side, line) => { write(x, side, line).catch((e) => toast(e.message)); },
          // One on a file that changed since may belong to another line now, so it is only in the list.
          under: (side, line) => mine.filter((c) => !c.outdated && c.line === line && (c.side || 'new') === side).map((c) => el('div', { class: 'said-here' }, c.text)),
        };
        const inside = el('div');
        // Drawn when somebody looks: there can be thousands.
        const show = (e) => {
          if (!e.currentTarget.open || inside.childNodes.length) return;
          inside.append(el('div', { class: 'row' }, button('Comment', () => write(x), 'plain', `c${x.path}`)), Code.diff({ path: x.path, text: x.diff, talk }));
        };
        return el('li', { class: box && 'change' }, box, el('details', { 'data-key': `f${x.path}`, on: { toggle: show } },
          el('summary', null, el('span', { class: 'wrap' }, x.path), ' ', el('span', { class: 'small quiet' }, COPY_DOES[x.action]), mine.length > 0 && el('span', { class: 'small' }, ` ${plural(mine.length, 'comment')}`),
            x.note && el('span', { class: 'small bad wrap' }, ` Not only this session: ${x.note}`)),
          x.hidden && el('p', { class: 'small' }, 'Some values are hidden, with a mark in their place.'), inside));
      };
      const said = (c) => el('li', { class: 'entry' },
        el('div', { class: 'wrap' }, el('p', { class: 'small quiet wrap' }, placeOf(c)), c.quote !== undefined && el('p', { class: 'small wrap' }, el('code', null, c.quote)), el('p', { class: 'text' }, c.text),
          c.outdated && el('p', { class: 'small bad' }, 'The file changed since, so this line may be somewhere else now, or gone.')),
        el('div', { class: 'row' }, button('Edit', () => write(null, null, null, c), 'plain', `e${c.comment_id}`),
          button('Remove', async () => { await call('review/uncomment', { session_id: id, comment_id: c.comment_id }); await refresh(true); }, 'plain', `r${c.comment_id}`)));
      return [
        head('Review', d.comments.length > 0 && button(`Send ${plural(d.comments.length, 'comment')}`, send(d), 'main', 'send'), !d.copy_id && d.files.length > 0 && go, el('a', { class: 'button', href: `#/session/${id}` }, 'Back to the session')),
        d.copy_id ? el('p', { class: 'wrap' }, 'What the session changed in ', el('a', { href: `#/copy/${d.copy_id}` }, 'its own copy'), ', compared with the project as it is now.')
          : el('p', { class: 'wrap' }, `What the session changed in ${short(d.folder)}, from before its first change until now.`),
        d.files.length > 0 && el('p', { class: 'small quiet' }, 'Press a line number to comment on that line. Comments are kept until you send or remove them.'),
        el('br'),
        d.comments.length > 0 && el('section', { class: 'group' }, el('h2', null, 'Comments not sent yet'), el('ul', { class: 'list' }, d.comments.map(said)), el('br')),
        d.files.length ? [el('ul', { class: 'list' }, d.files.slice(0, most).map(row)),
          d.files.length > most && [el('br'), button(`Show all ${d.files.length} files`, () => { most = Infinity; shown = ''; return refresh(); }, '', 'all')]]
          : el('div', { class: 'empty' }, el('h2', null, 'No changes'), el('p', null, d.left_out.length ? 'Nothing that can be shown is changed. See below for what is not covered.' : 'No file differs from how it was before this session.')),
        el('br'),
        notCovered(d.left_out),
      ];
    },
  };
};

// ------------------------------------------------------------------ files with untrusted content
const untrusted = {
  title: 'Untrusted content',
  load: async () => { const [{ files }, { workspaces }] = await Promise.all([call('untrusted/list'), places()]); return { files, workspaces }; },
  draw: ({ files, workspaces }) => {
    const roots = [...workspaces].sort((a, b) => b.length - a.length);
    const rootOf = (f) => roots.find((w) => f === w || f.startsWith(w.replace(/[\\/]$/, '') + '/')) || '';
    const groups = new Map();
    for (const f of files) { const r = rootOf(f); if (!groups.has(r)) groups.set(r, []); groups.get(r).push(f); }
    const forget = (list, root) => async () => {
      const key = onceKey();
      let gone;
      const f = await ask({
        title: 'Forget these marks?', action: 'Forget', danger: true,
        body: [pathList(files.filter((x) => list.some((l) => x === l || x.startsWith(`${l}/`))), 'Files'),
          el('p', null, 'Do this when you have looked at what is in there. Sessions that read it later are then not checked more strictly because of it.'),
          el('p', { class: 'small quiet' }, 'The files do not change. Sessions that have read them already keep their own mark.')],
        // Full paths, so the folder only has to be one there is.
        work: async () => { ({ files: gone } = await call('untrusted/forget', { workspace: root || folderOf(list[0]), files: list, idempotency_key: key })); },
      });
      if (!f) return;
      toast(gone.length ? `Forgot ${plural(gone.length, 'mark')}` : 'These were not marked any more');
      refresh(true);
    };
    const part = (root, list) => el('section', { class: 'group' },
      el('div', { class: 'head' }, el('h2', { class: 'wrap', title: root }, root ? short(root) : 'Elsewhere'), list.length > 1 && button(`Forget all ${list.length}`, forget(list, root), '', `all${root}`)),
      el('ul', { class: 'list' }, list.slice(0, 500).map((f) => el('li', { class: 'entry' }, el('span', { class: 'wrap' }, root && f !== root ? f.slice(root.replace(/[\\/]$/, '').length + 1) : f), button('Forget', forget([f], root), 'plain', f)))),
      list.length > 500 && el('p', { class: 'small quiet' }, `and ${list.length - 500} more`));
    return [
      head('Untrusted content'),
      el('p', null, 'These files were changed by a session that had read untrusted content, such as a web page. What they hold may come from there, so a session that reads one is checked more strictly too.'),
      el('br'),
      files.length ? [...groups].map(([root, list]) => part(root, list))
        : el('div', { class: 'empty' }, el('h2', null, 'No files are marked'), el('p', null, 'When a session changes files after it read untrusted content, they show up here.')),
    ];
  },
};
const folderOf = (path) => path.replace(/[\\/][^\\/]*$/, '') || '/';

// ------------------------------------------------------------------ tasks
const tasks = {
  title: 'Tasks',
  load: async () => ({ ...(await call('shared_task/list')), ...(await places()) }),
  draw: ({ tasks: all, workspaces, agents }) => {
    const add = async () => {
      const f = await ask({
        title: 'Add a task', action: 'Add task',
        fields: [
          el('label', null, 'Task', el('input', { name: 'title', required: true, maxLength: 200 })),
          el('label', null, 'Details', el('textarea', { name: 'details', rows: 3 })),
          el('label', null, 'Folder', el('select', { name: 'workspace', required: true }, workspaces.map((w) => el('option', { value: w }, short(w))))),
          el('label', null, 'For', el('select', { name: 'assignee' }, el('option', { value: '' }, 'Any agent'), agents.map((a) => el('option', { value: a.spec.name }, a.spec.name)))),
        ],
      });
      if (!f) return;
      const t = await call('shared_task/add', { title: f.title, details: f.details, workspace: f.workspace, assignee: f.assignee || undefined });
      toast(`Added task ${t.id}`);
      refresh();
    };
    const row = (t) => {
      const waits = t.after.filter((id) => !all.some((x) => x.id === id && x.workspace === t.workspace && x.state === 'done'));
      const state = t.state === 'done' ? `Done by ${t.claimed_by || 'someone'}` : t.state === 'claimed' ? `${t.claimed_by} is on it` : waits.length ? `Waits for ${waits.join(', ')}` : t.assignee ? `Ready for ${t.assignee}` : 'Ready for anyone';
      const remove = async () => {
        if (!(await ask({ title: `Remove task ${t.id}?`, body: el('p', { class: 'wrap' }, t.title), action: 'Remove task', danger: true }))) return;
        await call('shared_task/remove', { id: t.id });
        toast(`Removed task ${t.id}`);
        refresh();
      };
      const release = async () => { await call('shared_task/release', { id: t.id }); toast(`Task ${t.id} is free again`); refresh(); };
      return el('li', { class: 'stack' },
        el('div', { class: 'entry' }, el('h3', { class: 'wrap' }, `${t.id}  ${t.title}`), el('span', { class: t.state === 'done' ? 'small good' : t.state === 'claimed' ? 'small hot' : 'small quiet' }, state)),
        t.details && el('p', { class: 'small text' }, t.details),
        t.result && el('details', { class: 'small', 'data-key': `t${t.id}` }, el('summary', null, 'Result'), el('div', { class: 'stack' }, rich(t.result))),
        el('div', { class: 'row' }, t.state === 'claimed' && button('Take back', release, '', `b${t.id}`), button('Remove', remove, 'plain', `x${t.id}`)));
    };
    const order = { claimed: 0, open: 1, done: 2 };
    const groups = [...new Set(all.map((t) => t.workspace))];
    return [
      head('Tasks', workspaces.length > 0 && button('Add a task', add, 'main')),
      groups.length
        ? groups.map((w) => el('section', { class: 'group' }, el('h2', { class: 'wrap', title: w }, folder(w)),
          el('ul', { class: 'list' }, all.filter((t) => t.workspace === w).sort((a, b) => order[a.state] - order[b.state]).map(row))))
        : el('div', { class: 'empty' }, el('h2', null, 'The list is empty'), el('p', null, 'Agents in one folder share this list. Add a task and one of them can take it.')),
    ];
  },
};

// ------------------------------------------------------------------ artifacts
const reach = (a) => (!a.published ? 'Private' : a.published.public ? `Version ${a.published.version} is public` : `Version ${a.published.version} is open to people with the link`);

const artifacts = {
  title: 'Artifacts',
  load: () => call('artifact/list'),
  draw: ({ artifacts: all }) => [
    head('Artifacts'),
    all.length
      ? el('ul', { class: 'list' }, all.map((a) => el('li', null, el('a', { class: 'open entry', href: `#/artifact/${a.id}`, 'data-key': a.id },
        el('div', { class: 'wrap' }, el('h3', null, a.title), el('p', { class: 'small quiet' }, `${a.name}, ${plural(a.versions.length, 'version')}, changed ${ago(a.updated_at)}`)),
        el('span', { class: a.published ? 'small hot' : 'small quiet' }, a.published ? 'Published' : 'Private')))))
      : el('div', { class: 'empty' }, el('h2', null, 'No artifacts yet'), el('p', null, 'Ask an agent to make a page, report or picture and save it as an artifact.')),
  ],
};

let blobs = [];
const artifact = (id) => {
  let at = null;
  return {
    title: 'Artifact',
    load: () => call('artifact/read', { id, version: at || undefined }),
    draw: ({ info: a, version, content }) => {
      blobs.forEach(URL.revokeObjectURL);
      const bytes = Uint8Array.from(atob(content), (c) => c.charCodeAt(0));
      const url = URL.createObjectURL(new Blob([bytes], { type: a.media_type.startsWith('image/') ? a.media_type : 'application/octet-stream' }));
      blobs = [url];
      const latest = a.versions.at(-1).version;
      const made = a.versions.find((v) => v.version === version);
      const publish = async () => {
        const f = await ask({
          title: `Publish version ${version} of "${a.title}"?`,
          body: el('p', null, 'Anyone who has the link can see it. Versions made later stay private until you publish them.'),
          fields: el('label', { class: 'check' }, el('input', { type: 'checkbox', name: 'public' }), el('span', null, 'Also list it on the public front page')),
          action: 'Publish',
        });
        if (!f) return;
        await call('artifact/publish', { id, version, public: f.public === 'on' });
        toast('Published');
        refresh();
      };
      const unpublish = async () => {
        const f = await ask({ title: `Unpublish "${a.title}"?`, body: el('p', null, 'It goes offline at once, and its link never works again, even if you publish it later.'), action: 'Unpublish', danger: true });
        if (!f) return;
        await call('artifact/unpublish', { id });
        toast('Unpublished');
        refresh();
      };
      const link = a.published && /^https?:\/\//.test(a.published.url || '') ? a.published.url : null;
      const text = /^text\/|json|xml|javascript/.test(a.media_type) && !a.media_type.startsWith('image/');
      return el('div', { class: 'artifact stack' },
        el('p', null, el('a', { href: '#/artifacts' }, 'All artifacts')),
        head(a.title,
          a.published?.version !== version && button('Publish', publish, 'main'),
          a.published && button('Unpublish', unpublish, 'danger'),
          el('a', { class: 'button', href: url, download: a.name }, 'Download')),
        el('p', { class: a.published ? 'hot' : 'quiet' }, reach(a)),
        link && el('p', null, el('a', { class: 'wrap', href: link, target: '_blank', rel: 'noopener noreferrer' }, link)),
        a.published && !link && el('p', { class: 'small' }, 'The published address is not running. Start the service with --artifacts to serve it.'),
        el('label', null, 'Version', el('select', { 'data-key': 'version', on: { change: (e) => { at = Number(e.target.value); refresh(true); } } },
          [...a.versions].reverse().map((v) => el('option', { value: v.version, selected: v.version === version }, `${v.version}${v.version === latest ? ' (latest)' : ''}, ${size(v.size)}, ${v.agent ? `by ${v.agent}, ` : ''}${ago(v.created_at)}`)))),
        a.media_type.startsWith('image/') ? el('div', null, el('img', { src: url, alt: a.title }))
          : text ? [a.media_type === 'text/html' && el('p', { class: 'small quiet' }, 'This is the source of the page. Agents write these pages, so they only run on the published address, away from this app.'),
            Code.block(new TextDecoder().decode(bytes), { lang: Code.langOf(a.name), name: a.name })]
            : el('p', null, `${a.name} (${a.media_type}, ${size(made.size)}) cannot be shown here. Download it to look at it.`));
    },
  };
};

// ------------------------------------------------------------------ memory
const memory = (() => {
  let at = { workspace: '', agent: '', query: '' };
  return {
    title: 'Memory',
    load: async () => {
      const p = await places();
      const workspace = at.workspace || p.workspaces[0] || '';
      if (!workspace) return { ...p, entries: [] };
      const { entries } = await call('memory/list', { workspace, agent: at.agent || undefined, query: at.query || undefined });
      return { ...p, entries, workspace };
    },
    draw: ({ workspaces, agents, entries, workspace }) => {
      if (!workspace) return [head('Memory'), el('div', { class: 'empty' }, el('h2', null, 'Nothing remembered yet'), el('p', null, 'What agents learn about you and your folders is listed here after the first session.'))];
      const set = (k) => (e) => { at = { ...at, [k]: e.target.value }; refresh(true); };
      const change = (m, method, said) => async () => {
        await call(method, { workspace, agent: at.agent || undefined, scope: m.scope, id: m.id });
        toast(said);
        refresh();
      };
      const forget = (m) => async () => {
        if (await ask({ title: 'Forget this for good?', body: el('p', { class: 'text' }, m.text), action: 'Forget', danger: true })) await change(m, 'memory/erase', 'Forgotten')();
      };
      const names = { user: 'About you', project: `About ${folder(workspace)}`, agent: `Only for ${at.agent}` };
      const pick = (label, k, options) => el('label', null, label, el('select', { 'data-key': k, on: { change: set(k) } }, options.map(([v, t]) => el('option', { value: v, selected: v === (k === 'workspace' ? workspace : at[k]) }, t))));
      const scopes = [...new Set(entries.map((m) => m.scope))];
      return [
        head('Memory'),
        el('div', { class: 'filters' },
          pick('Folder', 'workspace', workspaces.map((w) => [w, short(w)])),
          pick('Agent', 'agent', [['', 'Shared memory'], ...agents.map((a) => [a.spec.name, `Shared and ${a.spec.name}`])]),
          el('label', null, 'Search', el('input', { type: 'search', value: at.query, 'data-key': 'query', on: { change: set('query') } }))),
        scopes.length
          ? scopes.map((s) => el('section', { class: 'group' }, el('h2', null, names[s] || s), el('ul', { class: 'list' }, entries.filter((m) => m.scope === s).map((m) => el('li', { class: 'stack' },
            el('p', { class: 'text' }, m.text),
            el('p', { class: 'small quiet' }, `${m.id}, from ${m.origin}, ${ago(m.created_at)}`),
            el('div', { class: 'row' }, button('Undo last change', change(m, 'memory/undo', 'Took back the last change'), '', `u${s}${m.id}`), button('Forget', forget(m), 'danger', `f${s}${m.id}`)))))))
          : el('div', { class: 'empty' }, el('h2', null, at.query ? 'No match' : 'Nothing remembered here'), el('p', null, at.query ? 'Try fewer or other words.' : 'Agents save what is worth keeping about you and this folder.')),
      ];
    },
  };
})();

// ------------------------------------------------------------------ schedules
const DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];
const UNITS = { s: 'second', m: 'minute', h: 'hour', d: 'day' };
const two = (n) => String(n).padStart(2, '0');

/** Take the time of a schedule apart, as the form shows it. What the form has no fields for stays `cron`. */
function readWhen(when) {
  const at = when.indexOf(':'), rest = when.slice(at + 1).trim();
  const cron = rest.match(/^(\d{1,2}) +(\d{1,2}) +\* +\* +(\*|1-5|[0-7])$/), every = rest.match(/^(\d+)([smhd]?)$/);
  switch (when.slice(0, at)) {
    case 'once': return { kind: 'once', at: rest };
    case 'every': return every ? { kind: 'every', n: Number(every[1]), unit: every[2] || 's' } : { kind: 'cron', cron: rest };
    default: return cron ? { kind: { '*': 'day', '1-5': 'weekdays' }[cron[3]] || 'week', time: `${two(cron[2])}:${two(cron[1])}`, day: Number(cron[3]) % 7 || 0, cron: rest } : { kind: 'cron', cron: rest };
  }
}

function sayWhen(spec) {
  const w = readWhen(spec.when);
  const zone = spec.time_zone === HERE ? '' : `, ${spec.time_zone} time`;
  const time = w.time && new Date(2000, 0, 1, ...w.time.split(':')).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
  switch (w.kind) {
    case 'once': return `Once, ${moment(w.at)}`;
    case 'every': return w.n === 1 ? `Every ${UNITS[w.unit]}` : `Every ${w.n} ${UNITS[w.unit]}s`;
    case 'day': return `Every day at ${time}${zone}`;
    case 'weekdays': return `Monday to Friday at ${time}${zone}`;
    case 'week': return `Every ${DAYS[w.day]} at ${time}${zone}`;
    default: return `At "${w.cron}"${zone || `, ${HERE} time`}`;
  }
}

function writeWhen(f) {
  const [h, m] = (f.time || '0:0').split(':').map(Number);
  switch (f.kind) {
    case 'once': return `once:${new Date(f.at).toISOString()}`;
    case 'every': return `every:${f.n}${f.unit}`;
    case 'cron': return `cron:${f.cron.trim()}`;
    default: return `cron:${m} ${h} * * ${{ day: '*', weekdays: '1-5' }[f.kind] || f.day}`;
  }
}

/** The dialog for a new schedule, or to change the one of this name. */
async function editSchedule(name) {
  // Saving sends all of it, so it starts from what it is now and not from what the page showed.
  const [{ workspaces, agents }, all] = await Promise.all([places(), name && call('schedule/list')]);
  const old = all && all.schedules.find((s) => s.spec.name === name)?.spec;
  if (name && !old) { refresh(true); throw new Error(`${name} is gone`); }
  const now = old ? readWhen(old.when) : { kind: 'day', time: '08:00' };
  const start = new Date(now.at || Date.now() + 3600e3);
  const at = `${start.getFullYear()}-${two(start.getMonth() + 1)}-${two(start.getDate())}T${two(start.getHours())}:${two(now.at ? start.getMinutes() : 0)}`;
  const zones = Intl.supportedValuesOf ? Intl.supportedValuesOf('timeZone') : [];
  const part = (kinds, ...nodes) => el('fieldset', { 'data-for': kinds }, nodes);
  const parts = [
    part('week', pickField('Day', 'day', String(now.day ?? 1), [1, 2, 3, 4, 5, 6, 0].map((d) => [String(d), DAYS[d]]))),
    part('day weekdays week', el('label', null, 'Time', el('input', { type: 'time', name: 'time', required: true, value: now.time || '08:00' }))),
    part('every', el('label', null, 'Every', el('input', { type: 'number', name: 'n', required: true, min: '1', step: '1', value: now.n || 6 })),
      pickField('Unit', 'unit', now.unit || 'h', Object.entries(UNITS).filter(([u]) => u !== 's' || now.unit === 's').map(([u, t]) => [u, `${t}s`]))),
    part('once', el('label', null, `Date and time (${HERE})`, el('input', { type: 'datetime-local', name: 'at', required: true, value: at }))),
    part('cron', el('label', null, 'Minute, hour, day of month, month, day of week', el('input', { name: 'cron', required: true, value: now.cron || '0 8 * * *', autocomplete: 'off', spellcheck: false }))),
    part('day weekdays week cron', el('label', null, 'Time zone', el('input', { name: 'zone', required: true, value: old && now.kind !== 'once' && now.kind !== 'every' ? old.time_zone : HERE, list: 'zones', autocomplete: 'off' })), el('datalist', { id: 'zones' }, zones.map((z) => el('option', { value: z })))),
  ];
  // A disabled part is neither checked nor sent.
  const pick = (kind) => { for (const p of parts) p.hidden = p.disabled = !p.dataset.for.split(' ').includes(kind); };
  pick(now.kind);
  const names = agents.map((a) => a.spec.name);
  if (old?.resume && !names.includes(old.resume)) names.push(old.resume);
  await ask({
    title: old ? `Change ${old.name}` : 'New schedule', action: old ? 'Save changes' : 'Create schedule',
    fields: [
      !old && el('label', null, 'Name', el('input', { name: 'name', required: true, pattern: '[A-Za-z0-9._\\-]{1,64}', title: 'Letters, digits, - _ and .', autocomplete: 'off' })),
      el('label', null, 'What should it do?', el('textarea', { name: 'prompt', rows: 4, required: true, value: old?.prompt || '' }), el('span', { class: 'small quiet' }, 'Write down all it needs to know. Nobody may be there to ask.')),
      folderField(workspaces, old?.workspace),
      pickField('When', 'kind', now.kind, [['day', 'Every day'], ['weekdays', 'Monday to Friday'], ['week', 'Every week'], ['every', 'Again and again'], ['once', 'Once'], ['cron', 'Other times (cron)']], { change: (e) => pick(e.target.value) }),
      parts,
      modeField(old?.mode || 'manual'),
      el('details', null, el('summary', null, 'More choices'), el('div', { class: 'stack' }, el('span'),
        pickField('Where it works', 'resume', old?.resume || '', [['', 'In a new session each time'], ...names.map((n) => [n, `In the session of ${n}`])]),
        pickField('Times that passed while Stewpot was off', 'missed', old?.missed || 'run_once', [['run_once', 'Run once for all of them'], ['run_all', 'Run for each'], ['skip', 'Leave them out']]),
        pickField('When the last run is still going', 'overlap', old?.overlap || 'skip', [['skip', 'Leave the new run out'], ['queue', 'Wait for it'], ['replace', 'Stop it']]),
        modelField(old?.model))),
    ],
    work: async (f) => {
      await call(old ? 'schedule/update' : 'schedule/create', {
        ...old, name: old ? old.name : f.name, prompt: f.prompt, workspace: f.workspace, when: writeWhen(f), time_zone: f.zone || HERE,
        mode: f.mode, missed: f.missed, overlap: f.overlap, resume: f.resume || undefined, model: f.model.trim() || undefined,
      });
      toast(old ? `Changed ${old.name}` : `Created ${f.name}`);
    },
  });
  refresh(true);
}

const schedules = {
  title: 'Schedules',
  load: () => call('schedule/list'),
  draw: ({ schedules: all }) => {
    const may = scopes.includes('manage_schedules');
    const run = (name) => async () => { const s = await call('schedule/run', { name }); toast(`Started ${name}`); location.hash = `#/session/${s.session_id}`; };
    const remove = (name) => async () => {
      const f = await ask({ title: `Remove ${name}?`, body: el('p', null, 'It does not run again. Sessions it started stay.'), action: 'Remove', danger: true, work: () => call('schedule/delete', { name }) });
      if (f) { toast(`Removed ${name}`); refresh(true); }
    };
    const pause = (name) => async () => { await call('schedule/pause', { name }); toast(`Paused ${name}. A run that is going on goes on.`); refresh(true); };
    const resume = (name) => async () => {
      const s = await call('schedule/resume', { name });
      const now = s.next_fire && new Date(s.next_fire) <= new Date();
      toast(now ? `Resumed ${name}. It runs now, for times that passed.` : `Resumed ${name}`); refresh(true);
    };
    const outcome = (r) => ({ ok: 'Started', failed: 'Failed', skipped: 'Left out' }[r.outcome] || r.outcome);
    const one = ({ spec, next_fire: next, paused_at: paused, history, untrusted }) => el('li', { class: 'stack' },
      el('div', { class: 'wrap' },
        el('h2', null, spec.name),
        el('p', null, sayWhen(spec)),
        el('p', { class: 'quiet' }, paused ? `Paused since ${moment(paused)}` : next ? `Next: ${moment(next)}` : 'Does not run again')),
      el('p', { class: 'text' }, spec.prompt),
      untrusted && el('p', { class: 'small wrap' }, `Untrusted content may be behind these words: ${untrusted.map(untrustedText).join('; ')}. Its runs are checked more strictly.`),
      el('p', { class: 'small quiet wrap' }, `In ${short(spec.workspace)}${spec.resume ? `, in the session of ${spec.resume}` : ''}. ${{ manual: 'It asks before it changes anything.', plan: 'It only reads and plans.', auto: 'It decides by itself, checked by a second model.' }[spec.mode] || 'It does anything without asking.'}`),
      history.length > 0 ? el('details', { 'data-key': `h${spec.name}` },
        el('summary', null, 'Last run ', ago(history[0].at), history[0].outcome !== 'ok' && el('span', { class: history[0].outcome === 'failed' ? 'bad' : 'quiet' }, `, ${outcome(history[0]).toLowerCase()}`)),
        el('ul', { class: 'runs' }, history.map((r) => el('li', { class: r.outcome === 'failed' ? 'bad' : null }, `${outcome(r)} ${moment(r.at)}`, r.session_id && [' ', el('a', { href: `#/session/${r.session_id}`, 'aria-label': `Session of the run at ${moment(r.at)}` }, 'Open session')])))) : el('p', { class: 'small quiet' }, 'Has not run yet'),
      may && el('div', { class: 'row' }, button('Run now', run(spec.name), '', `r${spec.name}`), (paused || next) && (paused ? button('Resume', resume(spec.name), '', `p${spec.name}`) : button('Pause', pause(spec.name), '', `p${spec.name}`)), button('Change', () => editSchedule(spec.name), '', `c${spec.name}`), button('Remove', remove(spec.name), 'danger', `x${spec.name}`)));
    return [
      head('Schedules', may && all.length > 0 && button('New schedule', () => editSchedule(), 'main')),
      !may && [el('p', null, 'This browser was signed in before schedules could be changed here. To change them, sign it out under ', el('a', { href: '#/devices' }, 'Devices'), ' and sign in with a new link.'), el('br')],
      all.length ? [el('p', { class: 'quiet' }, `Times are in your time zone, ${HERE}, unless another is named.`), el('br'), el('ul', { class: 'list' }, all.map(one))]
        : el('div', { class: 'empty' }, el('h2', null, 'No schedules yet'), el('p', null, 'A schedule gives an agent work at set times, such as a report every morning.'), may && el('div', { class: 'row' }, button('New schedule', () => editSchedule(), 'main'))),
    ];
  },
};

// ------------------------------------------------------------------ devices
const devices = {
  title: 'Devices',
  load: async () => { const r = await fetch('/auth/devices'); if (!r.ok) throw new Error('The devices could not be read.'); return r.json(); },
  draw: (d) => {
    const out = (x, mine) => async () => {
      if (mine) { await endPush().catch(() => {}); await post('/auth/sign-out', {}); location.replace('/'); return; }
      if (!(await ask({ title: `Sign out ${x.label}?`, body: el('p', null, 'Its open pages stop within seconds. It needs a new link to come back.'), action: 'Sign out', danger: true }))) return;
      await post('/auth/revoke', { id: x.id });
      toast(`Signed out ${x.label}`);
      refresh();
    };
    return [
      head('Devices'),
      el('ul', { class: 'list' }, d.devices.map((x) => { const mine = x.id === d.this; return el('li', { class: 'entry' },
        el('div', { class: 'wrap' }, el('h3', null, x.label, mine && el('span', { class: 'good' }, ' (this one)')), el('p', { class: 'small quiet' }, `Last used ${ago(x.last_used)}, signed in ${ago(x.signed_in)}. Asked to sign in again on ${new Date(x.expires * 1000).toLocaleDateString()}.`)),
        button('Sign out', out(x, mine), mine ? '' : 'danger', x.id)); })),
      el('br'),
      el('p', null, 'To add a device, run this on the computer that runs Stewpot and open the link on the device:'),
      el('br'),
      el('pre', null, 'stewpot web login'),
    ];
  },
};

// ------------------------------------------------------------------ settings
const MASK_KINDS = { credentials: 'Keys, passwords and tokens', email: 'Email addresses', phone: 'Phone numbers', card: 'Payment card numbers', bank_account: 'Bank accounts', national_id: 'National IDs' };
const MASK_ACTIONS = [['off', 'Not looked for'], ['report', 'Left as they are, and counted'], ['stand_in', 'Replaced by a stand-in, the same one each time'], ['hide', 'Hidden'], ['refuse', 'Hidden, and what would send them is refused']];
const COUNTS = { new_sessions: 'Counts for new sessions.', opened_sessions: 'Counts for sessions that start or are opened again. Those that are open keep what they have.', at_once: 'Counts at once for this service and the commands it starts.' };
const FROM = { user: 'your file', administrator: 'the administrator\u2019s file', project: 'the project\u2019s file', 'built-in': 'not set in a file' };
const HELD = { locked: 'Locked by the administrator of this computer.', limited: 'The administrator set a limit. You can only be stricter.' };
const SET_GROUPS = [
  ['Models and mode', 'What new sessions start with, unless you choose something else for one.', (k) => ['model', 'mode', 'reviewer_model'].includes(k)],
  ['Masking', 'What happens to sensitive information before a model, the stored session, telemetry or a server gets it.', (k) => k.startsWith('masking.')],
  ['Guardrails', 'Rules that look at what goes to a model, what comes back, and what tools are asked to do.', (k) => k.startsWith('guardrails.')],
  ['Network', 'Where Stewpot and what it runs can connect to.', (k) => k.startsWith('network.')],
  ['External agents', 'Other agent programs that a session here can give work to.', (k) => k.startsWith('external_agents.')],
];
const setName = (k) => ({ model: 'Model', mode: 'What agents may do', reviewer_model: 'Second model in auto mode', 'network.only': 'Only these hosts', 'network.block': 'Never these hosts' })[k]
  || MASK_KINDS[k.replace('masking.kinds.', '')] || k.replace(/^guardrails\.use\.|^external_agents\.|\.enabled$/g, '');
const optionsOf = (c) => (c.key === 'mode' ? MODES : MASK_ACTIONS);
function setValue(c) {
  if (c.kind === 'switch') return c.now ? 'On' : 'Off';
  if (c.kind === 'hosts') return c.now?.length ? c.now.join(', ') : c.key === 'network.only' ? (c.now ? 'No host at all' : c.from === 'administrator' ? 'As the administrator says' : 'Any host') : c.from === 'administrator' ? 'As the administrator says' : 'None';
  if (c.kind === 'choice') return (optionsOf(c).find(([v]) => v === c.now) || [0, 'Different by place or form, as a file says'])[1];
  return c.now || (c.key === 'model' ? usualModel || 'None' : 'The one the session uses');
}

/** Change one setting. When less will be protected, the service says what, and only a yes to that counts. */
async function changeSetting(c, version, fields, read) {
  let lost = null, value;
  const send = (confirmed) => post('/auth/settings', { key: c.key, value, version, ...(confirmed && { confirmed }) });
  const first = async (values) => {
    value = read(values);
    try { await send(); } catch (e) {
      if (!e.confirm) throw e;
      lost = e.confirm;
    }
  };
  try {
    if (fields) { if (!(await ask({ title: setName(c.key), body: el('p', { class: 'small quiet' }, COUNTS[c.counts]), fields, action: 'Save', work: first }))) return; } else await first();
    if (lost && !(await ask({
      title: 'This protects less', danger: true, action: 'Change it anyway', work: () => send(lost),
      body: el('div', { class: 'stack' }, el('p', null, 'After this change:'), el('ul', { class: 'lost' }, lost.map((l) => el('li', { class: 'wrap' }, l)))),
    }))) return;
    toast(`Saved. ${COUNTS[c.counts]}`);
  } finally { await refresh(true); }
}

function editSetting(c, version) {
  const change = (fields, read) => changeSetting(c, version, fields, read);
  if (c.kind === 'switch') return change(null, () => !c.now);
  if (c.kind === 'model') return change(modelField(c.own ? c.now : ''), (v) => v.model.trim() || null);
  if (c.kind === 'choice') return change(pickField(setName(c.key), 'value', c.own ? c.now : '', [['', 'Not set in your file'], ...(c.now === 'mixed' ? [['mixed', 'As it is']] : []), ...optionsOf(c)]), (v) => {
    if (v.value === 'mixed') throw new Error('Choose what should happen everywhere.');
    return v.value || null;
  });
  const hosts = (v) => v.hosts.split(/[\s,]+/).filter(Boolean);
  const area = el('label', null, 'Hosts ', el('span', { class: 'small quiet' }, 'one in a line, such as example.com or *.example.com'), el('textarea', { name: 'hosts', rows: 6, value: (c.now || []).join('\n'), spellcheck: false }));
  if (c.key === 'network.block') return change(area, hosts);
  return change([pickField('Connect to', 'which', c.now ? 'only' : 'any', [['any', 'Any host'], ['only', 'Only these hosts']]), area], (v) => {
    if (v.which === 'any') return null;
    if (!hosts(v).length) throw new Error('Name a host. Without one, nothing could be reached, no model either.');
    return hosts(v);
  });
}

const settings = {
  title: 'Settings',
  load: seldom(async () => {
    const [s, r] = await Promise.all([call('settings/list'), fetch('/auth/devices')]);
    if (!r.ok) throw new Error('The settings could not be read.');
    const d = await r.json();
    return { ...s, until: d.devices.find((x) => x.id === d.this)?.settings_until || 0 };
  }),
  draw: (s) => {
    const may = s.until * 1000 > Date.now();
    const allow = async (e) => {
      e.preventDefault();
      const f = e.currentTarget, b = f.querySelector('button');
      b.disabled = true;
      try { await post('/auth/settings/allow', { code: f.code.value.trim() }); await refresh(true); } catch (err) { toast(err.message); }
      b.disabled = false;
    };
    const can = (c) => may && c.held !== 'locked' && !(c.kind === 'switch' && c.held === 'limited' && c.now);
    const one = (c, _, all) => el('li', { class: can(c) && 'entry' },
      el('div', { class: 'wrap' }, el('h3', null, setName(c.key)), el('p', null, setValue(c)),
        c.about && el('p', { class: 'small quiet' }, c.about[0].toUpperCase() + c.about.slice(1)),
        c.counts !== all[0].counts && el('p', { class: 'small quiet' }, COUNTS[c.counts]),
        el('p', { class: 'small quiet' }, `From ${FROM[c.from]}.`.replace('From not', 'Not'), HELD[c.held] && [' ', el('span', { class: 'hot' }, HELD[c.held])])),
      can(c) && el('button', { type: 'button', 'data-key': c.key, 'aria-label': `${c.kind === 'switch' ? (c.now ? 'Turn off' : 'Turn on') : 'Change'}: ${setName(c.key)}`, on: { click: press(() => editSetting(c, s.version)) } }, c.kind === 'switch' ? (c.now ? 'Turn off' : 'Turn on') : 'Change'));
    const rest = s.settings.filter((x) => !['model', 'mode', 'reviewer_model', 'network.only', 'network.block'].includes(x.key));
    return [
      head('Settings'),
      s.problem ? el('div', { class: 'setup' }, el('h2', null, 'The settings cannot be used'), el('p', { class: 'wrap' }, s.problem), el('p', null, 'No session starts until this is put right in the file, on the computer that runs Stewpot.'))
        : may ? el('p', null, `This browser can change your settings until ${new Date(s.until * 1000).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })}.`)
          : el('form', { class: 'setup', on: { submit: allow } }, el('h2', null, 'To change something here'), el('p', null, 'Run this on the computer that runs Stewpot, and paste the code it prints. This browser can then change settings for 15 minutes.'),
            el('pre', null, 'stewpot web settings'), el('label', null, 'Code', el('input', { name: 'code', autocomplete: 'off', required: true, spellcheck: false })), el('div', { class: 'row' }, el('button', { type: 'submit', class: 'main' }, 'Allow changes'))),
      el('br'),
      SET_GROUPS.map(([title, about, mine]) => { const all = s.changeable.filter((c) => mine(c.key)); return all.length > 0 && el('section', { class: 'group' }, el('h2', null, title), el('p', { class: 'small quiet' }, about, ' ', COUNTS[all[0].counts]), el('br'), el('ul', { class: 'list' }, all.map(one))); }),
      rest.length > 0 && el('section', { class: 'group' }, el('h2', null, 'Everything that is set'), el('p', { class: 'small quiet' }, 'By name only, without words, commands or keys. These are changed in the file, on the computer that runs Stewpot.'), el('br'),
        el('ul', { class: 'list' }, rest.map((x) => el('li', null, el('h3', { class: 'wrap' }, x.key), el('p', { class: 'wrap' }, x.value), el('p', { class: 'small quiet' }, `From ${FROM[x.from] || x.from}.`.replace('From not', 'Not'), HELD[x.held] && [' ', el('span', { class: 'hot' }, x.held === 'locked' ? HELD.locked : 'Users can only be stricter.')]))))),
      s.left_out.length > 0 && el('section', { class: 'group' }, el('h2', null, 'What does not count'), el('br'), el('ul', { class: 'list' }, s.left_out.map((x) => el('li', { class: 'wrap' }, x)))),
      el('br'),
      s.file && el('p', { class: 'small quiet wrap' }, `Your file: ${short(s.file)}.`, s.administrator && ` The administrator\u2019s file: ${s.administrator}.`, ' A project can have settings of its own: run ', el('code', null, 'stewpot config show'), ' in its folder to see them.'),
    ];
  },
};

// ------------------------------------------------------------------ notifications
// Whether this browser shows notifications outside the page. Each browser decides for itself.
const desktop = () => 'Notification' in window && Notification.permission === 'granted' && (localStorage.getItem('notifications') ?? localStorage.getItem('notices')) === 'on';

// Web Push: this browser is told while the app is closed. The browser's maker passes the messages on.
const canPush = 'serviceWorker' in navigator && 'PushManager' in window && 'Notification' in window;
const onApple = /iPhone|iPad/.test(navigator.userAgent) || (/Macintosh/.test(navigator.userAgent) && navigator.maxTouchPoints > 1);
const KINDS = [
  ['permission_prompt', 'An agent needs your permission'], ['agent_needs_input', 'An agent asks you something'],
  ['scheduled_run_failed', 'A scheduled run failed'], ['budget_exceeded', 'An agent reached a limit'],
  ['agent_completed', 'Work you asked for is over, after more than a minute'],
];
// The only script address the page's policy lets through, and it is this one.
const workerUrl = window.trustedTypes ? window.trustedTypes.createPolicy('stewpot-worker', { createScriptURL: () => '/worker.js' }).createScriptURL('') : '/worker.js';
const subscription = async () => (await navigator.serviceWorker.getRegistration('/'))?.pushManager.getSubscription();

/** What this browser chose, as far as both sides know of it. */
async function pushState() {
  if (!canPush) return null;
  const [r, s] = await Promise.all([fetch('/auth/push'), subscription()]);
  if (!r.ok) return null;
  const d = await r.json();
  return { ...d, on: d.on && !!s };
}
async function startPush(key, choice, wasOn) {
  // First, while the browser still counts it as the user's click.
  if ((await Notification.requestPermission()) !== 'granted') throw new Error('The browser does not allow it. You can change that in its settings for this site.');
  await navigator.serviceWorker.register(workerUrl, { scope: '/', updateViaCache: 'none' });
  const { pushManager } = await navigator.serviceWorker.ready;
  const text = (b) => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  let s = await pushManager.getSubscription();
  if (s && (!s.options.applicationServerKey || text(s.options.applicationServerKey) !== key)) { await s.unsubscribe(); s = null; }
  s ||= await pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: Uint8Array.from(atob(key.replace(/-/g, '+').replace(/_/g, '/')), (c) => c.charCodeAt(0)) });
  try {
    await post('/auth/push', { endpoint: s.endpoint, p256dh: text(s.getKey('p256dh')), auth: text(s.getKey('auth')), ...choice });
  } catch (e) {
    if (!wasOn) await s.unsubscribe();
    throw e;
  }
}
async function endPush() {
  if (!canPush) return;
  const s = await subscription();
  if (s) await s.unsubscribe();
  await post('/auth/push/off', {});
}
/** The part of the screen about this browser. */
function pushPart(p) {
  if (!p) {
    if (/StewpotDesktop\//.test(navigator.userAgent)) return null;
    const why = !window.isSecureContext ? 'That needs an address that starts with https://.'
      : onApple && !canPush ? 'On an iPhone or iPad, first put Stewpot on the home screen: tap Share, then Add to Home Screen. Open it from there and come back to this page.'
        : canPush ? 'This Stewpot cannot do that.' : 'This browser cannot do that.';
    return [el('h2', null, 'When Stewpot is closed'), el('p', { class: 'quiet' }, why), el('br')];
  }
  const choose = async () => {
    const box = (name, text, on) => el('label', { class: 'check' }, el('input', { type: 'checkbox', name, checked: on }), el('span', null, text));
    const f = await ask({
      title: 'Notifications on this device', action: p.on ? 'Save' : 'Turn on',
      body: el('p', null, 'They come through the company that makes this browser. It learns when there is one, but cannot read it.'),
      fields: [
        el('fieldset', null, el('legend', null, 'Tell me when'), KINDS.map(([k, text]) => box(k, text, p.kinds.includes(k)))),
        box('names', 'Name the agent. Others may see it on a locked screen.', p.names),
      ],
      work: (v) => startPush(p.key, { kinds: KINDS.map(([k]) => k).filter((k) => v[k]), names: !!v.names }, p.on),
    });
    if (f) { toast(p.on ? 'Saved' : 'This device gets notifications, also when Stewpot is closed'); refresh(true); }
  };
  const stop = async () => { await endPush(); toast('This device gets no more notifications when Stewpot is closed'); refresh(true); };
  return [
    el('h2', null, 'When Stewpot is closed'),
    el('p', { class: 'quiet' }, p.on ? 'This device gets notifications.' : 'This device gets no notifications.'),
    el('br'),
    el('div', { class: 'row' }, p.on ? [button('Choose which ones', choose, '', 'push'), button('Turn off', stop, 'danger', 'push-off')] : button('Get notifications on this device', choose, 'main', 'push')),
    el('br'),
  ];
}
if (canPush) navigator.serviceWorker.addEventListener('message', (e) => { if (String(e.data?.page).startsWith('#/')) location.hash = e.data.page; });

const notificationLink = (n) => (n.session_id ? `#/session/${encodeURIComponent(n.session_id)}` : '#/notifications');
const notifications = {
  title: 'Notifications',
  load: async () => { const [d, here] = await Promise.all([call('notification/list'), pushState()]); return { ...d, here }; },
  draw: (d) => {
    const turn = (on) => async () => {
      if (on && (await Notification.requestPermission()) !== 'granted') throw new Error('The browser does not allow it. You can change that in its settings for this site.');
      localStorage.setItem('notifications', on ? 'on' : 'off');
      toast(on ? 'This browser shows notifications while Stewpot is open in it' : 'This browser shows no more notifications outside the page');
      refresh(true);
    };
    const to = d.webhook && (d.webhook.disabled ? `Sending to ${d.webhook.host} stopped, because the receiver wants no more.` : `Notifications are ${d.web ? 'also ' : ''}sent to ${d.webhook.host}.`);
    const sent = (n) => n.delivery && { pending: n.delivery.tries ? `Not sent yet, tried ${n.delivery.tries} times: ${n.delivery.error}` : 'Being sent', failed: `Could not be sent: ${n.delivery.error}`, delivered: 'Sent' }[n.delivery.state];
    return [
      head('Notifications'),
      el('p', null, d.web ? `This app tells you when an agent needs you, a scheduled run fails or a limit is reached${d.kinds.includes('agent_completed') ? ', and when longer work is over' : ''}.` : 'Notifications in the open app are off. To turn them on, run this on the computer that runs Stewpot:', to && ` ${to}`),
      el('br'),
      !d.web && el('pre', null, 'stewpot notifications app on'),
      d.web && 'Notification' in window && [desktop() ? button('Stop showing them outside this page', turn(false), '', 'outside') : button('Also show them outside this page', turn(true), 'main', 'outside'), el('br')],
      el('br'),
      pushPart(d.here),
      d.notifications.length ? el('ul', { class: 'list' }, d.notifications.map((n) => el('li', null, el('a', { class: 'open', href: notificationLink(n) },
        el('h3', null, n.message), el('p', { class: 'small quiet' }, [ago(n.created_at), sent(n)].filter(Boolean).join('. ')))))) : el('p', { class: 'quiet' }, 'Nothing yet.'),
    ];
  },
};

/** Notifications that were there when the page opened are not news. */
let known = null;
/** Says which session the user has before them, so that nobody tells them it is done. */
let watching = null, saidAt = 0;
function sayWatching() {
  const [, name, id] = location.hash.split('/');
  const now = name === 'session' && id && !document.hidden && document.hasFocus() ? decodeURIComponent(id) : null;
  if (now === watching && (!now || Date.now() - saidAt < 20000)) return;
  watching = now;
  saidAt = Date.now();
  raw('notification/watching', now ? { session_id: now } : {}).catch(() => { watching = null; });
}
async function news() {
  const d = await call('notification/list').catch(() => null);
  if (!d) return;
  const fresh = known && d.web ? d.notifications.filter((n) => !known.has(n.id) && (d.kinds.includes(n.notification_type) || n.notification_type === 'test')).reverse() : [];
  known = new Set(d.notifications.map((n) => n.id));
  const here = !document.hidden && document.hasFocus();
  for (const n of fresh) {
    if (here && location.hash === notificationLink(n)) continue;
    toast(n.message);
    // With Web Push, the browser shows it by itself.
    if (here || !desktop() || (canPush && await subscription().catch(() => null))) continue;
    // The same tag in every tab, so that the system shows it once. Chrome on Android refuses this.
    try {
      const shown = new Notification('Stewpot', { body: clean(n.message), tag: n.id, icon: '/mark.svg' });
      shown.onclick = () => { window.focus(); location.hash = notificationLink(n); shown.close(); };
    } catch { /* the toast is there */ }
  }
}

const more = { title: 'More', load: async () => 0, draw: () => [head('More'), el('ul', { class: 'list' }, EXTRA.map((k) => el('li', null, el('a', { class: 'open', href: `#/${k}` }, el('h3', null, SCREENS[k].title)))))] };

// ------------------------------------------------------------------ screens
const SCREENS = { team, requests, sessions, tasks, copies, schedules, artifacts, memory, untrusted, notifications, settings, devices, more };
/** Screens that a phone shows under More. */
const EXTRA = ['copies', 'schedules', 'artifacts', 'memory', 'untrusted', 'notifications', 'settings', 'devices'];
/** Screens about one thing. */
const ONE = { artifact, copy, review, rewind };
let screen = null, shown = '', round = 0, waitingCount = 0;

function drawNav() {
  const [, now] = location.hash.split('/');
  const current = { session: 'sessions', rewind: 'sessions', review: 'sessions', copy: 'copies', artifact: 'artifacts' }[now] || now || 'team';
  const link = (k, cls) => el('a', { href: `#/${k}`, class: cls, 'aria-current': current === k ? 'page' : null }, SCREENS[k].title,
    k === 'requests' && waitingCount > 0 && el('span', { class: 'count', 'aria-label': `${waitingCount} waiting` }, waitingCount));
  const last = link('more', 'more');
  if (EXTRA.includes(current)) last.setAttribute('aria-current', 'page');
  $('nav').replaceChildren(el('div', { class: 'brand' }, el('img', { src: '/mark.svg', alt: '', width: 36, height: 36 }), 'Stewpot'),
    ...['team', 'requests', 'sessions', 'tasks'].map((k) => link(k)), ...EXTRA.map((k) => link(k, 'extra')), last);
}

async function badge() {
  const r = await openRequests().catch(() => null);
  const n = r ? r.approvals.length + r.questions.length : waitingCount;
  if (n !== waitingCount) { waitingCount = n; drawNav(); }
  if (screen) setTitle();
}
function setTitle() {
  if (!view) document.title = `${waitingCount ? `(${waitingCount}) ` : ''}${screen.title} - Stewpot`;
}

/** Load the current screen, and draw it when something changed and nobody is typing in it. */
async function refresh(force) {
  const mine = round, s = screen;
  try {
    if (typeof s === 'function') { await s(); return; }
    const data = await s.load(force);
    if (mine !== round) return;
    const state = JSON.stringify(data) + Math.floor(Date.now() / 60000);
    const active = document.activeElement;
    const typing = $('screen').contains(active) && active.matches('input:not([type=checkbox]), textarea') && active.value && !force;
    if (state === shown || typing || $('ask').open) return;
    const key = active?.dataset?.key;
    const opened = [...$('screen').querySelectorAll('details[open]')].map((d) => d.dataset.key);
    shown = state;
    $('screen').replaceChildren(...[s.draw(data)].flat(Infinity).filter(Boolean));
    for (const d of $('screen').querySelectorAll('details')) if (opened.includes(d.dataset.key)) d.open = true;
    if (key) [...$('screen').querySelectorAll('[data-key]')].find((n) => n.dataset.key === key)?.focus({ preventScroll: true });
  } catch (e) {
    if (mine !== round) return;
    if (shown || typeof s === 'function') { if (typeof s === 'function' && $('screen').querySelector('.log')?.childElementCount) return; toast(e.message); } else {
      $('screen').replaceChildren(head(s.title), el('p', { class: 'problem' }, e.message));
    }
  }
}

function go() {
  const [, name, id] = location.hash.split('/');
  round++;
  shown = '';
  view = null;
  Attach.forget();
  if (name === 'session' && id) screen = sessionScreen(decodeURIComponent(id));
  else {
    screen = Object.hasOwn(ONE, name || '') && id ? ONE[name](decodeURIComponent(id)) : SCREENS[name] || team;
    $('screen').replaceChildren(head(screen.title));
    window.scrollTo(0, 0);
    setTitle();
  }
  drawNav();
  refresh();
}

// A question belongs to the screen it was asked on.
window.addEventListener('hashchange', () => { $('ask').close(); go(); $('screen').focus({ preventScroll: true }); });
document.addEventListener('visibilitychange', () => {
  if (socket?.readyState !== WebSocket.OPEN) return;
  sayWatching();
  if (!document.hidden) { refresh(); badge(); }
});
connect();
go();
ready.then(() => { badge(); news(); });
setInterval(() => {
  if (socket.readyState !== WebSocket.OPEN) return;
  sayWatching();
  news();
  if (!document.hidden) { refresh(); badge(); }
}, 3000);
