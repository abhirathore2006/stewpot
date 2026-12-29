'use strict';
// What pages are made of. Everything on screen comes from models, tools and agents, so it is only
// ever added as text.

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
const svg = (tag, attrs, ...kids) => {
  const n = document.createElementNS(SVG, tag);
  for (const [k, v] of Object.entries(attrs)) n.setAttribute(k, v);
  n.append(...kids);
  return n;
};
function pot(look, label) {
  const rect = (x, y, width, height, rx) => svg('rect', { x, y, width, height, rx });
  return svg('svg', { viewBox: '0 0 120 120', class: `pot ${look}`, ...(label ? { role: 'img', 'aria-label': label } : { 'aria-hidden': 'true' }) },
    svg('g', { class: 'lid' }, rect(52, 16, 16, 11, 5.5), rect(22, 30, 76, 11, 5.5)),
    svg('g', { class: 'body' }, rect(6, 54, 15, 12, 6), rect(99, 54, 15, 12, 6), svg('path', { d: 'M26 48H94V80A22 22 0 0 1 72 102H48A22 22 0 0 1 26 80Z' })),
    svg('polyline', { class: 'ink', points: '45,62 56,72 45,82' }),
    svg('line', { class: 'ink', x1: 63, y1: 84, x2: 78, y2: 84 }));
}

/** One pen, one width, on a field of 20 by 20. */
const ICONS = {
  new: 'M10 4v12M4 10h12', add: 'M10 4v12M4 10h12', search: 'M9 3.5a5.5 5.5 0 1 1 0 11 5.5 5.5 0 0 1 0-11zM13 13l4 4', close: 'M5 5l10 10M15 5L5 15', check: 'M4 10.5l4 4 8-9', back: 'M12 4l-6 6 6 6', next: 'M8 4l6 6-6 6', down: 'M4 8l6 6 6-6', latest: 'M10 3v13M4.5 10.5L10 16l5.5-5.5',
  team: 'M7 4.5a2.5 2.5 0 1 1 0 5 2.5 2.5 0 0 1 0-5zM2.5 16c0-2.6 2-4.5 4.5-4.5s4.5 1.9 4.5 4.5M13 5.5a2.2 2.2 0 1 1 0 4.4M14 12c2 .3 3.5 1.9 3.5 4', tasks: 'M3 4h4v12H3zM8 4h4v7H8zM13 4h4v4.5h-4z',
  schedules: 'M10 3a7 7 0 1 1 0 14 7 7 0 0 1 0-14zM10 6v4.3l3 1.7', artifacts: 'M5 2.5h7l3.5 3.5v11.5H5zM12 2.5V6h3.5M8 13l1.5-2 1.5 1.5 1-1', memory: 'M5.5 3h9v14L10 13.5 5.5 17z', notifications: 'M5 14V9a5 5 0 0 1 10 0v5l1.5 1h-13zM8.5 17.5h3', settings: 'M3 6h8M15 6h2M3 14h2M9 14h8M13 4v4M7 12v4',
  usage: 'M3 17h14M5 14v-4M8.5 14V5M12 14V8M15.5 14v-2.5',
  more: 'M4.5 10h.01M10 10h.01M15.5 10h.01', measure: 'M3 17h14M5 14V9M10 14V4M15 14v-7', attempts: 'M3 4h4v12H3zM8.5 4h4v12h-4zM14 4h3v12h-3z', copies: 'M7 7h9.5v9.5H7zM13 7V3.5H3.5V13H7', snapshots: 'M10 3a7 7 0 1 1-6.6 4.6M3 3.5v4.3h4.3M10 6.5V10l2.5 1.7', untrusted: 'M10 3l7.5 13.5h-15zM10 8v4M10 14.2h.01', devices: 'M3 4.5h14v9H3zM7.5 16.5h5M10 13.5v3', requests: 'M3 6h14v3a1.5 1.5 0 0 0 0 3v3H3v-3a1.5 1.5 0 0 0 0-3zM12 6v9', sessions: 'M3 5h14M3 10h14M3 15h9',
  side: 'M3 4h14v12H3zM8 4v12', panel: 'M3 4h14v12H3zM12 4v12', wide: 'M7.5 4L2.5 10l5 6M12.5 4l5 6-5 6', changes: 'M5 6h6M8 3v6M5 14h6M14.5 3v14', files: 'M2.5 5h5l2 2.5h8V16h-15z', file: 'M5 2.5h7l3.5 3.5v11.5H5zM12 2.5V6h3.5', calls: 'M3 5h6M7 10h8M11 15h6', agents: 'M6 4.5a1.5 1.5 0 1 1 0 3 1.5 1.5 0 0 1 0-3zM14 12.5a1.5 1.5 0 1 1 0 3 1.5 1.5 0 0 1 0-3zM6 7.5V11a3 3 0 0 0 3 3h3.5', details: 'M10 3a7 7 0 1 1 0 14 7 7 0 0 1 0-14zM10 9v4.5M10 6.3h.01',
  mic: 'M10 2.5a2.5 2.5 0 0 1 2.5 2.5v4.5a2.5 2.5 0 0 1-5 0V5A2.5 2.5 0 0 1 10 2.5zM5 9.5a5 5 0 0 0 10 0M10 14.5v3', send: 'M10 16.5V4M4.5 9.5L10 4l5.5 5.5', stop: 'M6 6h8v8H6z', model: 'M10 2.5l6.5 3.7v7.6L10 17.5l-6.5-3.7V6.2zM3.7 6.3L10 10l6.3-3.7M10 10v7.3',
  plan: 'M2.5 10S5.5 5 10 5s7.5 5 7.5 5-3 5-7.5 5-7.5-5-7.5-5zM10 8a2 2 0 1 1 0 4 2 2 0 0 1 0-4z', manual: 'M6.5 10V5.3a1.2 1.2 0 0 1 2.4 0V9M8.9 8.5V4a1.2 1.2 0 0 1 2.4 0v5M11.3 9V5.3a1.2 1.2 0 0 1 2.4 0V12c0 3-1.7 5.5-4.7 5.5-2.2 0-3.3-1.2-4.3-3.2L3.3 11.5c-.5-1.2 1-2 1.9-1z', auto: 'M3.5 10.5l3 3 5-6.5M9.5 13l1 .5 6-6.5', dangerous: 'M10 2.5c.5 3 4.5 5 4.5 9a4.5 4.5 0 0 1-9 0c0-1.5.7-2.7 1.5-3.5.2 1.2.8 1.8 1.5 2C8.3 7.5 8.5 4.5 10 2.5z',
  copy: 'M7 7h9.5v9.5H7zM13 7V3.5H3.5V13H7', edit: 'M4 16l.7-3L13 4.7l2.3 2.3L7 15.3z', trash: 'M4 6h12M8 6V4h4v2M5.5 6l.7 10.5h7.6L14.5 6', play: 'M7 4.5v11l8-5.5z', pause: 'M7.5 5v10M12.5 5v10', save: 'M10 3v9.5M6 9l4 4 4-4M4 16.5h12', warn: 'M10 3l7.5 13.5h-15zM10 8v4M10 14.2h.01', link: 'M8 12l4-4M9 6l1.5-1.5a3.2 3.2 0 0 1 4.5 4.5L13.5 10.5M11 14l-1.5 1.5A3.2 3.2 0 0 1 5 11l1.5-1.5',
  plugins: 'M8 3v4M12 3v4M5.5 7h9v3a4.5 4.5 0 0 1-9 0zM10 14.5V18', panels: 'M8 3v4M12 3v4M5.5 7h9v3a4.5 4.5 0 0 1-9 0zM10 14.5V18',
  commit: 'M10 7a3 3 0 1 1 0 6 3 3 0 0 1 0-6zM2.5 10H7M13 10h4.5', comment: 'M3.5 4h13v9.5H9L5.5 16.5v-3h-2z', folder: 'M2.5 5h5l2 2.5h8V16h-15z', keys: 'M2.5 6h15v8.5h-15zM5 9h.01M8 9h.01M11 9h.01M14 9h.01M7 12h6', again: 'M16 10a6 6 0 1 1-2-4.5M16.5 3v3.5H13', tool: 'M12.5 3.5a4 4 0 0 0-3.7 5.3L3.5 14l2.5 2.5 5.2-5.3a4 4 0 0 0 5.2-4.8L14 8.5 11.5 6z', turn: 'M4 5h12v8H9l-3.5 3v-3H4z', policy: 'M10 2.5l6 2.3v4.7c0 4-2.6 6.7-6 8-3.4-1.3-6-4-6-8V4.8z', hook: 'M10 3v8.5a3 3 0 1 1-6 0', guardrail: 'M3 7h14M3 12h14M6 4v12M14 4v12', other: 'M4 10.5l4 4 8-9',
};
function icon(name, cls = '') {
  return svg('svg', { viewBox: '0 0 20 20', class: `icon ${cls}`, 'aria-hidden': 'true' }, svg('path', { d: ICONS[name] || ICONS.more }));
}

/** Text with the few marks models use, built as nodes. Links stay plain text. */
function rich(text) {
  const inline = (line) => line.split(/(`[^`]+`|\*\*[^*]+\*\*)/).map((p) => {
    if (/^`[^`]+`$/.test(p)) return el('code', null, p.slice(1, -1));
    if (/^\*\*[^*]+\*\*$/.test(p)) return el('strong', null, p.slice(2, -2));
    return p;
  });
  const cells = (line) => line.trim().replace(/^\||\|$/g, '').split('|').map((c) => c.trim());
  const out = [], lines = String(text ?? '').split('\n');
  let para = [], items = null, code = null, lang = '';
  const flush = () => {
    if (para.length) out.push(el('p', { class: 'text' }, para.flatMap((l, i) => (i ? ['\n', ...inline(l)] : inline(l)))));
    if (items) out.push(el(items.of, { start: items.start }, items.map((i) => el('li', { class: 'wrap' }, inline(i)))));
    para = []; items = null;
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (code) {
      if (/^\s*```/.test(line)) { out.push(Code.block(code.join('\n'), { lang })); code = null; } else code.push(line);
      continue;
    }
    const bullet = line.match(/^\s*(?:[-*]|(\d{1,4})[.)]) +(.*)/), heading = line.match(/^#{1,6} +(.*)/);
    if (/^\s*```/.test(line)) { flush(); code = []; lang = line.match(/^\s*`+\s*([^\s`{]*)/)[1]; }
    else if (heading) { flush(); out.push(el('h3', null, inline(heading[1]))); }
    else if (line.includes('|') && /^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$/.test(lines[i + 1] || '')) {
      flush();
      const head = cells(line), rows = [];
      for (i += 2; i < lines.length && lines[i].includes('|'); i++) rows.push(cells(lines[i]));
      i--;
      out.push(el('div', { class: 'scroll', tabIndex: 0, role: 'group', 'aria-label': 'Table' }, el('table', null, el('thead', null, el('tr', null, head.map((c) => el('th', { scope: 'col' }, inline(c))))), el('tbody', null, rows.map((r) => el('tr', null, head.map((_, n) => el('td', null, inline(r[n] || '')))))))));
    } else if (bullet) {
      const of = bullet[1] ? 'ol' : 'ul';
      if (items?.of !== of) { flush(); items = Object.assign([], { of, start: bullet[1] ? Number(bullet[1]) : undefined }); }
      items.push(bullet[2]);
    } else if (!line.trim()) { if (!/^\s*\d+[.)] +/.test(lines[i + 1] || '') || items?.of !== 'ol') flush(); }
    else { if (items) flush(); para.push(line); }
  }
  flush();
  if (code) out.push(Code.block(code.join('\n'), { lang }));
  return out;
}

const HERE = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
const moment = (at) => new Date(at).toLocaleString([], { weekday: 'short', day: 'numeric', month: 'short', ...(new Date(at).getFullYear() !== new Date().getFullYear() && { year: 'numeric' }), hour: 'numeric', minute: '2-digit' });
const clock = (at) => new Date(at).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit', second: '2-digit' });
const plural = (n, one, many) => `${typeof n === 'number' ? n.toLocaleString('en') : n} ${n === 1 ? one : many || one + 's'}`;
function ago(at) {
  const s = Math.max(0, (Date.now() - (typeof at === 'number' ? at * 1000 : Date.parse(at))) / 1000);
  if (Number.isNaN(s)) return '';
  if (s < 90) return 'just now';
  if (s < 5400) return `${Math.round(s / 60)} min ago`;
  if (s < 129600) return plural(Math.round(s / 3600), 'hour') + ' ago';
  return plural(Math.round(s / 86400), 'day') + ' ago';
}
/** The same in a few letters, for lists: "now", "5m", "3h", "12d". */
function age(at) {
  const s = Math.max(0, (Date.now() - Date.parse(at)) / 1000);
  return Number.isNaN(s) ? '' : s < 60 ? 'now' : s < 3600 ? `${Math.floor(s / 60)}m` : s < 86400 ? `${Math.floor(s / 3600)}h` : `${Math.floor(s / 86400)}d`;
}
/** " for 5 min", or nothing when it has just begun. */
const lasting = (at) => { const t = at ? ago(at) : ''; return t && t !== 'just now' ? ` for ${t.replace(' ago', '')}` : ''; };
function cost(u) {
  if (!u) return '';
  if (u.cost_usd !== undefined && u.cost_usd !== null) return dollars(u.cost_usd);
  return tokens(allTokens(u));
}
const dollars = (c) => (c === undefined || c === null ? 'cost not known' : `$${c > 0 && c < 0.1 ? c.toFixed(4) : c.toFixed(2)}`);
const allTokens = (u) => u.input_tokens + u.output_tokens + u.cache_read_tokens + u.cache_write_tokens;
const many = (n) => (n >= 1e6 ? (n / 1e6).toFixed(1).replace(/\.0$/, '') + 'M' : n >= 1000 ? Math.round(n / 1000) + 'k' : String(n));
const tokens = (n) => `${many(n)} tokens`;
const size = (n) => (n >= 1048576 ? `${(n / 1048576).toFixed(1)} MB` : n >= 1024 ? `${Math.round(n / 1024)} KB` : `${n} bytes`);
const { folder, lasted } = Logic;
const short = (path) => String(path).replace(/^\/(Users|home)\/[^/]+(?=\/|$)/, '~');
const toolName = (t) => String(t).replace(/^core\./, '');
const firstLine = (s) => String(s ?? '').split('\n')[0];

// ------------------------------------------------------------------ what this browser keeps for itself
const keep = {
  get(k, or) { try { const v = localStorage.getItem(k); return v === null ? or : JSON.parse(v); } catch { return or; } },
  set(k, v) { try { if (v === undefined || v === null) localStorage.removeItem(k); else localStorage.setItem(k, JSON.stringify(v)); } catch { /* for this page only */ } },
};
const phone = matchMedia('(max-width: 47.99rem)');
const mac = /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);
const MOD = mac ? '\u2318' : 'Ctrl+';

let toastTimer;
function toast(text) {
  $('toast').textContent = clean(text);
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { $('toast').textContent = ''; }, 5000);
}

/** A question in a dialog. Resolves to the form's values, or null. With `work`, the dialog stays open
 *  until that went well, so nobody has to fill it in twice. */
function ask({ title, body, action, danger, fields, work, wide }) {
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
      el('div', { class: 'row ends' },
        el('button', { type: 'button', on: { click: () => d.close() } }, 'Cancel'),
        el('button', { type: 'submit', class: danger ? 'danger' : 'main' }, action)));
    d.className = wide ? 'wide' : '';
    d.replaceChildren(form);
    d.onclose = () => { if (d.open) return; d.replaceChildren(); done(answer); };
    d.showModal();
  });
}

/** A dialog that only tells something. */
function tell(title, ...body) {
  const d = $('ask');
  d.className = '';
  d.replaceChildren(el('div', { class: 'stack' }, el('h2', null, title), body, el('div', { class: 'row ends' }, el('button', { type: 'button', class: 'main', on: { click: () => d.close() } }, 'Close'))));
  // Browsers tell of a closed dialog a little later. When another is open by then, it is not that one's.
  d.onclose = () => { if (!d.open) d.replaceChildren(); };
  d.showModal();
}

/** Run what a button does: once at a time, and say what went wrong. */
const press = (work) => async (e) => {
  const b = e.currentTarget;
  b.disabled = true;
  try { await work(e); } catch (err) { toast(err.message); }
  b.disabled = false;
};
const button = (label, work, cls, key) => el('button', { type: 'button', class: cls, 'data-key': key || (typeof label === 'string' ? label : null), on: { click: press(work) } }, label);
/** A button that is a picture. Its words are read out, and show when somebody points at it. */
const iconButton = (name, label, work, cls = '', key) => el('button', { type: 'button', class: `icon-button ${cls}`, title: label, 'aria-label': label, 'data-key': key || label, on: { click: press(work) } }, icon(name));

/** A list that opens at a button. `rows`: { label, about, icon, on, checked, disabled }, a string for a
 *  heading, or a node. With `find`, typing asks it for the rows. */
function menu(anchor, { label, rows, find, placeholder, foot, wide }) {
  const box = $('menu'), old = box.anchor;
  shutMenu();
  if (old === anchor) return;
  const list = el('div', { class: 'menu-rows', role: 'menu', 'aria-label': label });
  const draw = (all) => list.replaceChildren(...all.map((r) => {
    if (typeof r === 'string') return el('p', { class: 'menu-head' }, r);
    if (r instanceof Node) return r;
    return el('button', { type: 'button', role: r.checked === undefined ? 'menuitem' : 'menuitemradio', 'aria-checked': r.checked === undefined ? null : String(!!r.checked), disabled: r.disabled, class: `menu-row ${r.cls || ''}`, on: { click: () => { shutMenu(); Promise.resolve(r.on?.()).catch((e) => toast(e.message)); } } },
      r.icon && icon(r.icon), el('span', { class: 'menu-text' }, el('span', { class: 'menu-label' }, r.label, r.tag && el('span', { class: 'tag' }, r.tag)), r.about && el('span', { class: 'menu-about' }, r.about)), r.checked && icon('check', 'on'));
  }));
  const input = find && el('input', { type: 'search', placeholder, 'aria-label': placeholder, autocomplete: 'off', spellcheck: false, on: { input: () => draw(find(input.value)), keydown: (e) => { if (e.key === 'Enter') { e.preventDefault(); list.querySelector('button:not(:disabled)')?.click(); } } } });
  draw(find ? find('') : rows);
  box.className = wide ? 'wide' : '';
  box.replaceChildren(...[input && el('div', { class: 'menu-find' }, input), list, foot && el('div', { class: 'menu-foot' }, foot)].filter(Boolean));
  box.anchor = anchor;
  anchor.setAttribute('aria-expanded', 'true');
  box.hidden = false;
  placeMenu();
  (input || list.querySelector('[aria-checked=true]') || list.querySelector('button:not(:disabled)'))?.focus({ preventScroll: true });
}
function placeMenu() {
  const box = $('menu'), a = box.anchor?.getBoundingClientRect();
  if (!a || box.hidden) return;
  const w = box.offsetWidth, below = innerHeight - a.bottom - 12, above = a.top - 12, up = below < Math.min(box.scrollHeight, 320) && above > below;
  box.style.setProperty('left', `${Math.max(8, Math.min(a.left, innerWidth - w - 8))}px`);
  box.style.setProperty('top', up ? 'auto' : `${a.bottom + 4}px`);
  box.style.setProperty('bottom', up ? `${innerHeight - a.top + 4}px` : 'auto');
  box.style.setProperty('max-height', `${Math.max(160, up ? above : below)}px`);
}
function shutMenu(back) {
  const box = $('menu');
  if (box.hidden) return;
  box.hidden = true;
  box.replaceChildren();
  box.anchor?.setAttribute('aria-expanded', 'false');
  if (back) box.anchor?.focus({ preventScroll: true });
  box.anchor = null;
}
function menuKeys(e) {
  const all = [...$('menu').querySelectorAll('input, button:not(:disabled)')], i = all.indexOf(document.activeElement);
  if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); shutMenu(true); }
  else if (e.key === 'ArrowDown') { e.preventDefault(); all[(i + 1) % all.length]?.focus(); }
  else if (e.key === 'ArrowUp') { e.preventDefault(); all[(i - 1 + all.length) % all.length]?.focus(); }
  else if (e.key === 'Tab') shutMenu();
}

/** Tabs that are links or buttons, with the arrow keys between them. */
function tabKeys(e) {
  if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(e.key)) return;
  const all = [...e.currentTarget.querySelectorAll('[role=tab]')], i = all.indexOf(document.activeElement);
  if (i < 0) return;
  e.preventDefault();
  const to = { ArrowLeft: i - 1, ArrowRight: i + 1, Home: 0, End: all.length - 1 }[e.key];
  const t = all[(to + all.length) % all.length];
  t.focus(); t.click();
}

/** Paths in a box that scrolls, so that a long list pushes no button off the screen. */
const pathList = (items, label) => el('ul', { class: 'paths', tabIndex: 0, 'aria-label': label }, items.slice(0, 1000).map((i) => el('li', null, i)), items.length > 1000 && el('li', null, `and ${items.length - 1000} more`));
/** Names and reasons of what is not covered, on one line. */
const leftOutText = (l) => l.slice(0, 5).map((x) => `${short(x.path)} (${x.why})`).join(', ') + (l.length > 5 ? ` and ${l.length - 5} more` : '');
const notCovered = (l) => l?.length > 0 && el('details', { class: 'small', 'data-key': 'left-out' }, el('summary', null, `Not covered: ${plural(l.length, 'file or folder', 'files and folders')}`), pathList(l.map((x) => `${x.path} (${x.why})`), 'Not covered'));
const head = (title, ...actions) => el('div', { class: 'head' }, el('h1', { class: 'wrap' }, title), el('div', { class: 'row' }, actions));
const empty = (title, text, ...actions) => el('div', { class: 'empty' }, el('h2', null, title), el('p', null, text), actions.some(Boolean) && el('div', { class: 'row' }, actions));
/** One question at a page's top when it is about a choice of a few: buttons of which one is on. */
const choice = (label, options, value, on, cls = '') => el('div', { class: `choice ${cls}`, role: 'group', 'aria-label': label }, options.map(([v, text]) => el('button', { type: 'button', 'aria-pressed': String(v === value), 'data-key': `${label}-${v}`, on: { click: () => on(v) } }, text)));
/** `+3 −1`, in words for who cannot see it. */
const plusMinus = (plus, minus) => (plus > 0 || minus > 0) && el('span', { class: 'counts', 'aria-label': `${plural(plus, 'line')} added, ${minus} removed` }, plus > 0 && el('span', { class: 'plus', 'aria-hidden': 'true' }, `+${plus.toLocaleString('en')}`), plus > 0 && minus > 0 && ' ', minus > 0 && el('span', { class: 'minus', 'aria-hidden': 'true' }, `\u2212${minus.toLocaleString('en')}`));
