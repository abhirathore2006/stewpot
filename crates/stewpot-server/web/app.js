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
  let para = [], items = null, code = null;
  const flush = () => {
    if (para.length) out.push(el('p', { class: 'text' }, para.flatMap((l, i) => (i ? ['\n', ...inline(l)] : inline(l)))));
    if (items) out.push(el('ul', null, items.map((i) => el('li', { class: 'wrap' }, inline(i)))));
    para = []; items = null;
  };
  for (const line of String(text ?? '').split('\n')) {
    if (code) {
      if (/^\s*```/.test(line)) { out.push(el('pre', null, code.join('\n'))); code = null; } else code.push(line);
      continue;
    }
    const bullet = line.match(/^\s*[-*] +(.*)/), heading = line.match(/^#{1,6} +(.*)/);
    if (/^\s*```/.test(line)) { flush(); code = []; }
    else if (heading) { flush(); out.push(el('h3', null, inline(heading[1]))); }
    else if (bullet) { if (!items) { flush(); items = []; } items.push(bullet[1]); }
    else if (!line.trim()) flush();
    else { if (items) flush(); para.push(line); }
  }
  flush();
  if (code) out.push(el('pre', null, code.join('\n')));
  return out;
}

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
  const n = u.input_tokens + u.output_tokens + u.cache_read_tokens + u.cache_write_tokens;
  return `${n >= 1e6 ? (n / 1e6).toFixed(1) + 'M' : n >= 1000 ? Math.round(n / 1000) + 'k' : n} tokens`;
}
const size = (n) => (n >= 1048576 ? `${(n / 1048576).toFixed(1)} MB` : n >= 1024 ? `${Math.round(n / 1024)} KB` : `${n} bytes`);
const folder = (path) => String(path).split(/[\\/]/).filter(Boolean).pop() || path;
const short = (path) => String(path).replace(/^\/(Users|home)\/[^/]+(?=\/|$)/, '~');
const toolName = (t) => String(t).replace(/^core\./, '');
const firstLine = (s) => String(s ?? '').split('\n')[0];

let toastTimer;
function toast(text) {
  $('toast').textContent = clean(text);
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { $('toast').textContent = ''; }, 5000);
}

/** A question in a dialog. Resolves to the form's values, or null. */
function ask({ title, body, action, danger, fields }) {
  const d = $('ask');
  return new Promise((done) => {
    let answer = null;
    const form = el('form', { class: 'stack', on: { submit: (e) => { e.preventDefault(); answer = Object.fromEntries(new FormData(form)); d.close(); } } },
      el('h2', null, title), body, fields,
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
let socket, ready, nextId = 1, retry = 0;
const waiting = new Map();

function connect() {
  ready = new Promise((resolve) => {
    const s = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/ws`);
    socket = s;
    s.onopen = async () => {
      try {
        await raw('initialize', { protocol_version: '0.1', client: { name: 'stewpot-web', version: '1' } });
      } catch { s.close(); return; }
      retry = 0;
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
  if (!r.ok) throw new Error(answer.error);
  return answer;
}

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

const who = (r) => el('a', { href: `#/session/${r.session_id}` }, r.agent || 'A session');

function approvalTicket(a, done) {
  const answer = (decision, said) => async () => {
    await call('approval/respond', { session_id: a.session_id, request_id: a.request_id, decision });
    toast(said);
    done();
  };
  const key = a.request_id;
  return el('article', { class: 'ticket' },
    el('h2', null, who(a), ` wants to use ${toolName(a.tool)}`),
    el('pre', null, a.summary),
    a.reason && el('p', null, el('strong', null, 'Why you are asked: '), a.reason),
    a.leader && el('p', { class: 'small quiet' }, `${a.leader}, its leader, was asked too. The first answer counts.`),
    // A command is all in its summary. A file is not: show what would be written.
    el('details', { class: 'small', 'data-key': `d${key}`, open: a.tool !== 'core.shell' }, el('summary', null, 'Everything it sends'), el('pre', null, JSON.stringify(a.input, null, 2))),
    a.requested_at && el('p', { class: 'small quiet' }, `Asked ${ago(a.requested_at)}`),
    el('div', { class: 'row' },
      button('Allow once', answer('allow_once', 'Allowed once'), 'main', `o${key}`),
      button('Reject', answer('reject', 'Rejected'), 'danger', `r${key}`),
      button('Allow for this session', answer('allow_session', 'Allowed for this session'), 'plain', `s${key}`)));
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
      el('div', { class: 'row' }, el('button', { type: 'submit', class: 'main', 'data-key': `y${key}` }, fields.length ? `Send to ${q.server || 'the server'}` : 'Yes'), no));
  }
  const node = el('article', { class: 'ticket' },
    el('h2', null, `The MCP server ${q.server || ''} asks you`),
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

// ------------------------------------------------------------------ team
const head = (title, ...actions) => el('div', { class: 'head' }, el('h1', { class: 'wrap' }, title), el('div', { class: 'row' }, actions));

function agentState(m) {
  if (m.state !== 'active') return { look: 'resting', text: m.state === 'paused' ? 'Paused' : 'Stopped' };
  if (m.activity === 'working') return { look: 'working', text: 'Working' };
  if (m.activity === 'waiting') return { look: 'waiting', text: m.waiting_for ? `Waiting for ${m.waiting_for}` : 'Waiting', hot: true };
  return { look: 'resting', text: 'Idle' };
}

const team = {
  title: 'Team',
  load: () => call('agent/team'),
  draw: ({ members }) => {
    const set = (m, method, withTeam) => async () => {
      await call(method, { name: m.name, team: withTeam });
      const done = method === 'agent/pause' ? 'Paused' : 'Resumed';
      toast(withTeam ? `${done} ${m.name} and everyone it leads` : `${done} ${m.name}`);
      refresh();
    };
    const row = (m, depth) => {
      const s = agentState(m);
      const leads = members.some((x) => x.leader === m.name);
      const step = m.state === 'paused' || m.state === 'stopped' ? ['Resume', 'agent/resume'] : ['Pause', 'agent/pause'];
      const li = el('li', null, el('div', { class: 'agent' },
        pot(s.look, s.text),
        el('div', { class: 'wrap' },
          el('h2', null, el('a', { href: `#/session/${m.session_id}`, 'data-key': `a${m.name}` }, m.name), depth > 0 && el('small', { class: 'quiet' }, ` led by ${m.leader}`)),
          el('p', null, el('span', { class: s.hot ? 'hot' : 'quiet' }, s.text), m.state === 'active' && el('span', { class: 'quiet' }, lasting(m.since))),
          m.detail && m.state === 'active' && el('p', { class: 'small' }, firstLine(m.detail)),
          m.tasks.map((t) => el('p', { class: 'small' }, `Task ${t}`)),
          m.workers.length > 0 && el('p', { class: 'small quiet' }, `${plural(m.workers.length, 'helper')}: ${m.workers.map((w) => w.name).join(', ')}`)),
        el('div', { class: 'cost small' }, el('strong', null, `${cost(m.today)} today`), ' ', el('span', { class: 'quiet' }, `${cost(m.usage)} in all`)),
        el('div', { class: 'row' },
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
      members.filter((x) => x.leader === m.name).forEach((x) => add(x, depth + 1));
    };
    members.filter((m) => !members.some((x) => x.name === m.leader)).forEach((m) => add(m, 0));
    members.forEach((m) => add(m, 0)); // leaders in a circle
    const active = members.filter((m) => m.state === 'active');
    const pauseAll = async () => {
      await call('agent/pause_all');
      toast('Paused every agent');
      refresh();
    };
    if (!members.length) {
      return [head('Team'), el('div', { class: 'empty' }, el('h2', null, 'No agents yet'), el('p', null, 'Create one on the computer that runs Stewpot:'), el('pre', null, 'stewpot agents create builder --description "builds what we plan"'))];
    }
    const count = (a) => active.filter((m) => m.activity === a).length;
    return [
      head('Team', active.length > 0 && button('Pause all', pauseAll)),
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
      const list = el('datalist', { id: 'folders' }, workspaces.map((w) => el('option', { value: w })));
      const f = await ask({
        title: 'Start a session', action: 'Start session',
        fields: [
          el('label', null, 'Folder on the computer that runs Stewpot', el('input', { name: 'workspace', required: true, value: workspaces[0] || '', list: 'folders' })), list,
          el('label', null, 'What should it do?', el('textarea', { name: 'text', rows: 4, required: true })),
          el('p', { class: 'small quiet' }, 'It asks you before it changes anything your settings do not already allow.'),
        ],
      });
      if (!f) return;
      const s = await call('session/create', { workspace: f.workspace, mode: 'manual', config_sources: [{ kind: 'user' }, { kind: 'project' }] });
      await call('turn/send', { session_id: s.session_id, text: f.text });
      location.hash = `#/session/${s.session_id}`;
    };
    const main = all.filter((s) => !(s.parent && s.parent.kind === 'subagent'));
    return [
      head('Sessions', button('Start a session', start, 'main')),
      main.length
        ? el('ul', { class: 'list' }, main.slice(0, 200).map((s) => el('li', null, el('a', { class: 'open entry', href: `#/session/${s.session_id}`, 'data-key': s.session_id },
          el('div', { class: 'wrap' }, el('h3', null, s.agent || s.name || folder(s.workspace)), el('p', { class: 'small quiet' }, `${short(s.workspace)}, started ${ago(s.created_at)}`)),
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
  const box = el('textarea', { rows: 1, 'aria-label': 'Message', placeholder: 'Write a message' });
  const stop = button('Stop', () => call('turn/interrupt', { session_id: id }));
  const title = el('h1', { class: 'wrap' }, 'Session');
  const steps = new Map(), pending = new Map();
  let info = null, busy = false, failed = false, streaming = null, loading = true;

  const atEnd = () => window.innerHeight + window.scrollY >= document.documentElement.scrollHeight - 160;
  const toEnd = () => window.scrollTo(0, document.documentElement.scrollHeight);
  const say = (...nodes) => log.append(...nodes);
  const note = (text, bad) => say(el('p', { class: bad ? 'note bad text' : 'note text' }, text));

  function drawStatus() {
    if (!info) return;
    const state = info.state === 'closed' ? 'Closed' : pending.size && busy ? 'Waiting for you' : busy ? 'Working' : 'Ready';
    status.replaceChildren(clean(`${state} in ${short(info.workspace)}, ${info.mode} mode, ${info.model}`));
    stop.hidden = !busy;
    const tickets = busy ? [...pending.values()].map((e) => (e.type === 'approval.requested' ? approvalTicket : questionTicket)({ ...e, requested_at: e.ts, agent: info.agent }, () => {})) : [];
    // Putting the same form back would take the keyboard away from it.
    if (tickets.length !== open.children.length || tickets.some((t, i) => t !== open.children[i])) open.replaceChildren(...tickets);
  }

  const SHOW = {
    'turn.started': (e) => {
      busy = true;
      failed = false;
      // The message itself was shown when it arrived.
      if (e.cause?.startsWith('message:')) return;
      const mine = e.provenance === 'user' && !e.cause;
      if (mine) say(el('div', { class: 'you text' }, e.text)); else note(e.text);
    },
    'input.added': (e) => {
      if (e.provenance === 'user') say(el('div', { class: 'you text' }, e.text)); else if (e.provenance !== 'other_session') note(e.text);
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
      const about = input.command || input.path || input.pattern || input.query || input.url || input.title || input.action || '';
      const result = el('span', { class: 'quiet' });
      const node = el('details', { class: 'step' }, el('summary', null, el('strong', null, toolName(e.tool)), ' ', firstLine(about), ' ', result), el('pre', null, JSON.stringify(e.input, null, 2)));
      steps.set(e.call_id, { node, result });
      say(node);
    },
    'tool.finished': (e) => {
      const s = steps.get(e.call_id);
      if (!s) return;
      const word = { ok: 'done', error: 'failed', timeout: 'took too long', rejected: 'not allowed', cancelled: 'stopped', unknown: 'interrupted', task: 'runs in the background' }[e.outcome] || e.outcome;
      s.result.textContent = clean(s.by ? `${word}, ${s.by}` : word);
      if (e.outcome === 'error' || e.outcome === 'rejected') s.result.className = 'bad';
      if (e.output) s.node.append(el('pre', null, e.output.length > 20000 ? `${e.output.slice(0, 20000)}\n…` : e.output));
    },
    'policy.decided': (e) => {
      if (e.source === 'reviewer') note(`Reviewer ${{ approved: 'allowed it', rejected: 'blocked it', needs_user: 'asked you' }[e.decision] || e.decision}: ${e.reason}`, e.decision === 'rejected');
      else if (e.decision === 'rejected') note(`Blocked: ${e.reason}`, true);
    },
    'approval.requested': (e) => pending.set(e.request_id, e),
    'question.requested': (e) => { pending.set(e.request_id, e); note(`${e.server || 'A tool'} asked you: ${e.question}`); },
    'approval.resolved': (e) => {
      pending.delete(e.request_id);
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
    'subagent.started': (e) => note(`Started helper ${e.name}: ${firstLine(e.task)}`),
    'subagent.finished': (e) => note(`Helper ${e.ok ? 'finished' : 'failed'}: ${firstLine(e.summary)}`, !e.ok),
    'mode.changed': (e) => { info.mode = e.to; note(`Mode changed from ${e.from} to ${e.to}`); },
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
    const text = box.value.trim();
    if (!text) return;
    if (info?.state === 'closed') { info = await call('session/resume', { session_id: id }); }
    await listen(id);
    try {
      await call(busy ? 'turn/steer' : 'turn/send', { session_id: id, text });
    } catch (e) {
      if (busy || !/already running/.test(e.message)) throw e;
      await call('turn/steer', { session_id: id, text });
    }
    if (busy) toast('It will read this at its next step');
    box.value = '';
    box.style.height = '';
    toEnd();
  }

  const submit = el('button', { type: 'submit', class: 'main' }, 'Send');
  const form = el('form', { on: { submit: async (e) => {
    e.preventDefault();
    submit.disabled = true;
    try { await send(); } catch (err) { toast(err.message); }
    submit.disabled = false;
  } } }, box, submit);
  box.addEventListener('input', () => { box.style.height = 'auto'; box.style.height = `${box.scrollHeight + 3}px`; });
  box.addEventListener('keydown', (e) => {
    // On a phone, Enter makes a new line.
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing && matchMedia('(hover: hover)').matches) { e.preventDefault(); form.requestSubmit(); }
  });

  stop.hidden = true;
  view = { id, add };
  $('screen').replaceChildren(el('div', { class: 'session' },
    el('div', { class: 'head' }, el('div', null, title, status), stop),
    el('div', { class: 'stack' }, log, open),
    el('div', { class: 'write' }, form)));
  return poll;
}

// ------------------------------------------------------------------ tasks
const tasks = {
  title: 'Tasks',
  load: async () => ({ ...(await call('board/list')), ...(await places()) }),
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
      const t = await call('board/add', { title: f.title, details: f.details, workspace: f.workspace, assignee: f.assignee || undefined });
      toast(`Added task ${t.id}`);
      refresh();
    };
    const row = (t) => {
      const waits = t.after.filter((id) => !all.some((x) => x.id === id && x.workspace === t.workspace && x.state === 'done'));
      const state = t.state === 'done' ? `Done by ${t.claimed_by || 'someone'}` : t.state === 'claimed' ? `${t.claimed_by} is on it` : waits.length ? `Waits for ${waits.join(', ')}` : t.assignee ? `Ready for ${t.assignee}` : 'Ready for anyone';
      const remove = async () => {
        if (!(await ask({ title: `Remove task ${t.id}?`, body: el('p', { class: 'wrap' }, t.title), action: 'Remove task', danger: true }))) return;
        await call('board/remove', { id: t.id });
        toast(`Removed task ${t.id}`);
        refresh();
      };
      const release = async () => { await call('board/release', { id: t.id }); toast(`Task ${t.id} is free again`); refresh(); };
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
            el('pre', null, new TextDecoder().decode(bytes.slice(0, 200000)))]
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

// ------------------------------------------------------------------ devices
const devices = {
  title: 'Devices',
  load: async () => { const r = await fetch('/auth/devices'); if (!r.ok) throw new Error('The devices could not be read.'); return r.json(); },
  draw: (d) => {
    const out = (x, mine) => async () => {
      if (mine) { await post('/auth/sign-out', {}); location.replace('/'); return; }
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

// ------------------------------------------------------------------ notices
// Whether this browser shows notices outside the page. Each browser decides for itself.
const outside = () => 'Notification' in window && Notification.permission === 'granted' && localStorage.getItem('notices') === 'on';
const noticeLink = (n) => (n.session_id ? `#/session/${encodeURIComponent(n.session_id)}` : '#/notices');
const notices = {
  title: 'Notices',
  load: () => call('notice/list'),
  draw: (d) => {
    const turn = (on) => async () => {
      if (on && (await Notification.requestPermission()) !== 'granted') throw new Error('The browser does not allow it. You can change that in its settings for this site.');
      localStorage.setItem('notices', on ? 'on' : 'off');
      toast(on ? 'This browser shows notices while Stewpot is open in it' : 'This browser shows no more notices outside the page');
      refresh(true);
    };
    const to = d.webhook && (d.webhook.disabled ? `Sending to ${d.webhook.host} stopped, because the receiver wants no more.` : `Notices are ${d.web ? 'also ' : ''}sent to ${d.webhook.host}.`);
    const sent = (n) => n.delivery && { pending: n.delivery.tries ? `Not sent yet, tried ${n.delivery.tries} times: ${n.delivery.error}` : 'Being sent', failed: `Could not be sent: ${n.delivery.error}`, delivered: 'Sent' }[n.delivery.state];
    return [
      head('Notices'),
      el('p', null, d.web ? 'This app tells you when an agent needs you, a scheduled run fails or a limit is reached.' : 'Notices in this app are off. To turn them on, run this on the computer that runs Stewpot:', to && ` ${to}`),
      el('br'),
      !d.web && el('pre', null, 'stewpot notices app on'),
      d.web && 'Notification' in window && [outside() ? button('Stop showing them outside this page', turn(false), '', 'outside') : button('Also show them outside this page', turn(true), 'main', 'outside'), el('br')],
      el('br'),
      d.notices.length ? el('ul', { class: 'list' }, d.notices.map((n) => el('li', null, el('a', { class: 'open', href: noticeLink(n) },
        el('h3', null, n.message), el('p', { class: 'small quiet' }, [ago(n.created_at), sent(n)].filter(Boolean).join('. ')))))) : el('p', { class: 'quiet' }, 'Nothing yet.'),
    ];
  },
};

/** Notices that were there when the page opened are not news. */
let known = null;
async function news() {
  const d = await call('notice/list').catch(() => null);
  if (!d) return;
  const fresh = known && d.web ? d.notices.filter((n) => !known.has(n.id)).reverse() : [];
  known = new Set(d.notices.map((n) => n.id));
  const here = !document.hidden && document.hasFocus();
  for (const n of fresh) {
    if (here && location.hash === noticeLink(n)) continue;
    toast(n.message);
    if (here || !outside()) continue;
    // The same tag in every tab, so that the system shows it once. Chrome on Android refuses this.
    try {
      const shown = new Notification('Stewpot', { body: clean(n.message), tag: n.id, icon: '/mark.svg' });
      shown.onclick = () => { window.focus(); location.hash = noticeLink(n); shown.close(); };
    } catch { /* the toast is there */ }
  }
}

const more = { title: 'More', load: async () => 0, draw: () => [head('More'), el('ul', { class: 'list' }, ['artifacts', 'memory', 'notices', 'devices'].map((k) => el('li', null, el('a', { class: 'open', href: `#/${k}` }, el('h3', null, SCREENS[k].title)))))] };

// ------------------------------------------------------------------ screens
const SCREENS = { team, requests, sessions, tasks, artifacts, memory, notices, devices, more };
let screen = null, shown = '', round = 0, waitingCount = 0;

function drawNav() {
  const [, now] = location.hash.split('/');
  const current = { session: 'sessions', artifact: 'artifacts' }[now] || now || 'team';
  const link = (k, cls) => el('a', { href: `#/${k}`, class: cls, 'aria-current': current === k ? 'page' : null }, SCREENS[k].title,
    k === 'requests' && waitingCount > 0 && el('span', { class: 'count', 'aria-label': `${waitingCount} waiting` }, waitingCount));
  const extra = ['artifacts', 'memory', 'notices', 'devices'];
  const last = link('more', 'more');
  if (extra.includes(current)) last.setAttribute('aria-current', 'page');
  $('nav').replaceChildren(el('div', { class: 'brand' }, el('img', { src: '/mark.svg', alt: '', width: 36, height: 36 }), 'Stewpot'),
    ...['team', 'requests', 'sessions', 'tasks'].map((k) => link(k)), ...extra.map((k) => link(k, 'extra')), last);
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
    const data = await s.load();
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
  if (name === 'session' && id) screen = sessionScreen(decodeURIComponent(id));
  else {
    screen = name === 'artifact' && id ? artifact(decodeURIComponent(id)) : SCREENS[name] || team;
    $('screen').replaceChildren(head(screen.title));
    window.scrollTo(0, 0);
    setTitle();
  }
  drawNav();
  refresh();
}

window.addEventListener('hashchange', () => { go(); $('screen').focus({ preventScroll: true }); });
document.addEventListener('visibilitychange', () => { if (!document.hidden && socket?.readyState === WebSocket.OPEN) { refresh(); badge(); } });
connect();
go();
ready.then(() => { badge(); news(); });
setInterval(() => {
  if (socket.readyState !== WebSocket.OPEN) return;
  news();
  if (!document.hidden) { refresh(); badge(); }
}, 3000);
