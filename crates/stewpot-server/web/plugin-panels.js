'use strict';
// Panels of plugins. A panel is data, drawn here with the parts of this app and as text. Its plugin is always named, so
// that nobody takes it for something of Stewpot's own.

const TONES = { good: ['good', 'Good: ', '✓ '], warning: ['hot', 'Warning: ', '! '], bad: ['bad', 'Problem: ', '✕ '], quiet: ['quiet'] };
/** A text with a tone, which also has a sign and is read out: not everybody sees the colour. */
const toned = (text, tone) => { const t = TONES[tone]; return t ? el('span', { class: t[0] }, t[1] && [el('span', { class: 'only-read' }, t[1]), el('span', { 'aria-hidden': 'true' }, t[2])], text) : text; };

/** `act(name, values)` tells the plugin. `put(text)` fills the message box, where there is one. */
function panelBlock(b, i, { act, put }) {
  const key = (k) => `p${i}.${k}`;
  switch (b.type) {
    case 'heading': return el('h3', { class: 'wrap' }, b.text);
    case 'text': return el('p', { class: 'text' }, toned(b.text, b.tone));
    case 'list': return el('ul', { class: 'list' }, b.items.map((x) => el('li', { class: 'stack' }, el('span', { class: 'wrap' }, toned(x.text, x.tone)), x.note && el('span', { class: 'small quiet wrap' }, x.note))));
    case 'table': return el('div', { class: 'scroll', tabIndex: 0, role: 'group', 'aria-label': `Table: ${b.columns.join(', ')}` }, el('table', { class: 'plugin-table' },
      el('thead', null, el('tr', null, b.columns.map((c) => el('th', { scope: 'col' }, c)))),
      el('tbody', null, b.rows.map((r) => el('tr', null, r.map((c) => el('td', null, toned(c.text, c.tone))))))));
    case 'progress': { const n = Math.round(b.value * 100); return el('div', { class: 'stack' }, el('span', { class: 'wrap' }, `${b.label}, ${n} %`), el('progress', { max: 100, value: n, 'aria-label': b.label })); }
    case 'buttons': return el('div', { class: 'row' }, b.buttons.map((x, n) => {
      if (x.command && !put) return null;
      return button(x.label, async () => {
        if (x.confirm && !(await ask({ title: x.label, body: el('p', { class: 'text' }, x.confirm), action: x.label }))) return;
        if (x.command) put(x.command); else await act(x.act, {});
      }, '', key(n));
    }));
    case 'form': return el('form', { class: 'stack', on: { submit: async (e) => {
      e.preventDefault();
      const f = e.currentTarget, send = f.querySelector('button[type=submit]');
      const values = Object.fromEntries(b.fields.map((x, n) => { const at = f.elements[`f${n}`]; return [x.name, x.kind === 'switch' ? String(at.checked) : at.value]; }));
      send.disabled = true;
      try { await act(b.act, values); } catch (err) { toast(err.message); }
      send.disabled = false;
    } } }, b.fields.map((x, n) => {
      const p = { name: `f${n}`, 'data-key': key(`f${n}`) };
      if (x.kind === 'switch') return el('label', { class: 'check' }, el('input', { ...p, type: 'checkbox', checked: x.value === 'true' }), el('span', null, x.label));
      return el('label', null, x.label, x.kind === 'choice' ? el('select', p, x.options.map((o) => el('option', { value: o, selected: o === x.value }, o)))
        : x.kind === 'lines' ? el('textarea', { ...p, rows: 5, value: x.value }) : el('input', { ...p, type: 'text', autocomplete: 'off', value: x.value }));
    }), el('div', { class: 'row' }, el('button', { type: 'submit', 'data-key': key('send') }, b.label)));
    // A newer service can know more than this page.
    default: return el('p', { class: 'quiet' }, 'This part cannot be shown here. Load the page again.');
  }
}

/** What a page gets, as the result of a tool. */
const resultOf = (v) => ({ content: [], structuredContent: v.data ?? {} });

/** One panel that keeps itself up to date while it is seen. */
function pluginPanel(info, session, put) {
  const node = el('section', { class: 'plugin-panel stack', 'aria-label': `${info.title}, from the plugin ${info.plugin}` }), body = el('div', { class: 'stack' }, el('p', { class: 'quiet' }, 'Loading…'));
  const of = { plugin: info.plugin, name: info.name, session_id: session };
  let was = '', timer = 0, closed = false, round = 0, page = null;
  /** What somebody is filling in is not taken away from them. */
  const busy = () => { const f = document.activeElement?.closest?.('form'); return (f && body.contains(f)) || [...body.querySelectorAll('input, textarea, select')].some((x) => (x.type === 'checkbox' ? x.checked !== x.defaultChecked : x.dataset.was !== undefined && x.value !== x.dataset.was)); };
  const draw = (v, force) => {
    clearTimeout(timer);
    if (closed) return;
    if (v.again_secs) timer = setTimeout(() => { if (document.hidden) draw(v); else load(); }, Math.max(5, v.again_secs) * 1000);
    if (page) { page.say('ui/notifications/tool-result', resultOf(v)); return; }
    const now = JSON.stringify(v.blocks);
    if (now === was || (!force && was && busy())) return;
    was = now;
    const key = body.contains(document.activeElement) ? document.activeElement.dataset.key : null;
    body.replaceChildren(...(v.blocks.length ? v.blocks.map((b, i) => panelBlock(b, i, { act, put })) : [el('p', { class: 'quiet' }, 'It shows nothing now.')]));
    for (const x of body.querySelectorAll('input:not([type=checkbox]), textarea, select')) x.dataset.was = x.value;
    if (key) [...body.querySelectorAll('[data-key]')].find((n) => n.dataset.key === key)?.focus({ preventScroll: true });
  };
  /** The answer to the last question counts: an earlier one can come later. */
  const tell = async (method, more, force) => { const mine = ++round, v = await call(method, { ...of, ...more }); if (mine === round) draw(v, force); };
  const act = async (name, values) => { if (!may('send_turns')) throw new Error('This browser may look at this, but do nothing here.'); await tell('panel/act', { act: name, values }, true); };
  /** As for the command of a button: what is offered can be seen whole. */
  const oneLine = (t) => { const l = clean(t).replace(/\p{Cf}/gu, '').replace(/\s+/g, ' ').trim(); if (l.length > 500) throw new Error('a command that is offered has at most 500 characters'); return l; };
  /** The page of a panel. A button in it is an act of the panel, and the plugin's commands are all that it can offer. */
  const open = async () => {
    const { html } = await call('panel/page', of);
    if (closed) return;
    page = PageFrame.show({
      html, title: info.title, whose: `the plugin ${info.plugin}`,
      call: async (name, given) => {
        if (!may('send_turns')) throw new Error('This browser may look at this, but do nothing here.');
        const values = Object.fromEntries(Object.entries(given).map(([k, v]) => [k, typeof v === 'string' ? v : JSON.stringify(v)]));
        return resultOf(await call('panel/act', { ...of, act: name, values }));
      },
      offer: put && ((t) => { if (!t.startsWith(`/${info.plugin}.`) || /\s/.test(t[info.plugin.length + 2] || ' ')) throw new Error(`only a command of the plugin can be offered, such as /${info.plugin}.NAME`); put(oneLine(t)); }),
    });
    page.say('ui/notifications/tool-input', { arguments: {} });
    body.replaceChildren(page.node);
  };
  const load = async (force) => {
    try {
      if (info.page && !page) await open();
      await tell('panel/show', {}, force);
    } catch (e) {
      if (closed) return;
      page?.close();
      page = null;
      was = '';
      body.replaceChildren(el('p', { class: 'problem', role: 'status' }, e.message), el('div', { class: 'row' }, button('Try again', () => load(true))));
    }
  };
  node.append(el('div', { class: 'row' }, el('h2', { class: 'wrap' }, info.title), iconButton('again', `Load ${info.title} again`, () => load(true))), el('p', { class: 'small quiet' }, `From the plugin ${info.plugin}`), body);
  load();
  return { node, close: () => { closed = true; clearTimeout(timer); page?.close(); } };
}

/** Panels below each other, for a session or by themselves. */
function allPanels(node, session, put) {
  let all = [], closed = false, was = '';
  const load = async () => {
    let panels;
    try { panels = knows('panel/list') ? (await call('panel/list', session ? { session_id: session } : {})).panels : []; } catch (e) { if (!was) node.replaceChildren(el('p', { class: 'problem' }, e.message)); return; }
    const now = JSON.stringify(panels);
    if (closed || now === was) return;
    was = now;
    all.forEach((p) => p.close());
    all = panels.map((p) => pluginPanel(p, session, put));
    node.replaceChildren(...(all.length ? all.map((p) => p.node) : [empty('No panels', session ? 'No plugin of this session shows something here.' : 'No plugin shows a page of its own. Those that show something beside a session are found there, under Plugins.')]));
  };
  node.replaceChildren(el('p', { class: 'quiet' }, 'Loading…'));
  load();
  return { load, close: () => { closed = true; all.forEach((p) => p.close()); } };
}

function pluginsTab(id, ctx) {
  const node = el('div', { class: 'plugin-panels' }), all = allPanels(node, id, ctx.offer);
  return { node, poll: all.load, close: all.close };
}

/** The page with those that belong to no session. */
function panelsPage() {
  const node = el('div', { class: 'plugin-panels' });
  let all = null;
  return {
    title: 'Plugin panels', keepsTyping: true,
    load: async () => { all?.load(); return 0; },
    draw: () => { all ||= allPanels(node); return [head('Plugin panels'), node]; },
    close: () => { all?.close(); all = null; },
  };
}
