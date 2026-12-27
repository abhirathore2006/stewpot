'use strict';
// Everything a session did, as a list and as a timeline. Logic.spans makes it from the log.

/** Rows of one height, of which only those in sight are drawn. The arrow keys go through them. */
function rowsView({ label, height, draw, chosen }) {
  let rows = [], at = -1, from = -1, to = -1;
  const inner = el('div', { class: 'rows-inner', role: 'presentation' });
  const box = el('div', { class: 'rows', tabIndex: 0, role: 'listbox', 'aria-label': label, on: { scroll: () => paint(), keydown, click } }, inner);
  function paint(force) {
    const h = height(), a = Math.max(0, Math.floor(box.scrollTop / h) - 8), b = Math.min(rows.length, Math.ceil((box.scrollTop + box.clientHeight) / h) + 8);
    if (!force && a === from && b === to) return;
    [from, to] = [a, b];
    inner.replaceChildren(...rows.slice(a, b).map((r, i) => {
      const n = draw(r, a + i);
      n.id = `row-${a + i}`;
      n.dataset.row = a + i;
      n.setAttribute('role', 'option');
      n.setAttribute('aria-setsize', rows.length);
      n.setAttribute('aria-posinset', a + i + 1);
      n.setAttribute('aria-selected', String(a + i === at));
      n.style.setProperty('top', `${(a + i) * h}px`);
      return n;
    }));
  }
  function choose(i, tell = true) {
    at = Math.max(-1, Math.min(rows.length - 1, i));
    if (at >= 0) {
      const h = height(), y = at * h;
      if (y < box.scrollTop) box.scrollTop = y; else if (y + h > box.scrollTop + box.clientHeight) box.scrollTop = y + h - box.clientHeight;
      box.setAttribute('aria-activedescendant', `row-${at}`);
    } else box.removeAttribute('aria-activedescendant');
    paint(true);
    if (tell) chosen(rows[at] || null);
  }
  function keydown(e) {
    const page = Math.floor(box.clientHeight / height()), to = { ArrowDown: at + 1, ArrowUp: Math.max(0, at - 1), PageDown: at + page, PageUp: Math.max(0, at - page), Home: 0, End: rows.length - 1 }[e.key];
    if (to === undefined || !rows.length) return;
    e.preventDefault();
    choose(to);
  }
  function click(e) { const r = e.target.closest('[data-row]'); if (r) choose(Number(r.dataset.row)); }
  new ResizeObserver(() => paint(true)).observe(box);
  return {
    node: box, choose,
    set(next, keepRow) { rows = next; at = keepRow ? rows.indexOf(keepRow) : -1; inner.style.setProperty('height', `${rows.length * height()}px`); paint(true); },
  };
}

const STATE_WORD = { ok: 'done', failed: 'failed', refused: 'not allowed', stopped: 'stopped', running: 'running' };

/** Who or what let a call through, or did not. */
function allowedBy(s) {
  const p = s.policy, a = s.approval;
  if (!p) return null;
  const by = Logic.SOURCES[p.source] || p.source, did = p.decision === 'rejected' ? 'Not allowed' : 'Allowed';
  const person = a && (a.timed_out ? 'nobody answered in time' : `${a.by || 'you'} ${a.decision === 'reject' ? 'said no' : a.decision === 'allow_session' ? 'said yes, for the whole session' : 'said yes, once'}`);
  return [`${did} by ${by}${p.rule ? `, ${p.rule}` : ''}`, person, p.reason && p.source !== 'user' && p.reason !== 'approved' && p.reason].filter(Boolean).join('. ').replace(/\. ([a-z])/g, (_, c) => `. ${c.toUpperCase()}`);
}

/** Where telemetry goes, on one line. */
function telemetryLine(t) {
  if (!t) return null;
  const signals = (l) => (l.length ? `${l.join(', ').replace(/, ([^,]*)$/, ' and $1')} ` : '');
  if (!t.to.length) return ['Telemetry is not sent anywhere. ', el('a', { href: '#/settings/telemetry' }, 'How to send it')];
  return [...t.to.map((x) => [el('span', null, `Sends ${signals(x.signals)}to `, el('strong', null, x.host), `, set by ${x.managed ? 'the administrator' : 'you'}, ${x.content ? 'with prompts, answers and what tools read and write' : 'without prompts or answers'}. `)]), el('a', { href: '#/settings/telemetry' }, 'How to change it')];
}

function callsTab(id) {
  const state = { view: keep.get('calls.view', 'list'), kinds: null, failed: false, tool: '', text: '', turn: '' };
  let trace = Logic.spans(), chosen = null, sessions = new Set([id]), loaded = false, timer = 0, scale = [0, 1], closed = false;
  const sums = el('dl', { class: 'sums' }), telemetry = el('p', { class: 'small quiet telemetry' });
  const filters = el('div', { class: 'filters-row' }), axis = el('div', { class: 'axis', hidden: true }), detail = el('div', { class: 'span-detail', hidden: true }), none = el('p', { class: 'quiet none', hidden: true });
  const height = () => (phone.matches ? 44 : 30);
  const rows = rowsView({ label: 'Calls', height, draw: row, chosen: (s) => { chosen = s; drawDetail(); } });
  const node = el('div', { class: 'calls' }, el('div', { class: 'calls-top' }, sums, telemetry, filters), axis, rows.node, none, detail);

  const timeline = () => state.view === 'timeline';
  function row(s) {
    const mark = el('span', { class: `state-mark ${s.state}`, 'aria-hidden': 'true' });
    const time = s.kind === 'policy' ? '' : s.ms !== null ? lasted(s.ms) : s.state === 'running' ? '…' : '\u2013';
    const label = `${s.name}, ${s.what}, ${STATE_WORD[s.state]}${s.ms !== null ? `, ${lasted(s.ms)}` : ''}`;
    if (timeline()) {
      const bar = el('span', { class: `bar ${s.kind} ${s.state}` }), track = el('span', { class: 'track' }, bar);
      const [a, b] = scale, w = Math.max(1, b - a), start = s.start ?? s.asked ?? s.end, end = s.end ?? Date.now();
      if (s.start === null) bar.classList.add('point');
      bar.style.setProperty('left', `${Math.max(0, Math.min(100, ((start - a) / w) * 100))}%`);
      if (s.start !== null) bar.style.setProperty('width', `${Math.max(0, Math.min(100, ((end - s.start) / w) * 100))}%`);
      const name = el('span', { class: 'span-name', title: `${s.name} ${clean(s.what)}` }, mark, el('b', null, s.kind === 'policy' || s.kind === 'hook' ? s.what : s.name.replace(/^execute_tool /, '')), s.kind === 'tool' && el('span', { class: 'quiet' }, ` ${s.what}`));
      name.style.setProperty('--depth', Math.min(s.depth, 8));
      return el('div', { class: 'row-of timeline', 'aria-label': label }, name, track, el('span', { class: 'n' }, time));
    }
    const words = s.kind === 'tool' ? [el('b', null, Logic.verbOf(s.tool)), ' ', el('span', { class: 'target' }, s.what)] : s.kind === 'model' ? [el('b', null, s.purpose && s.purpose !== 'turn' ? { compaction: 'Summary', review: 'Second model', guardrail: 'Guardrail asks', side_question: 'Side question' }[s.purpose] : 'Model'), ' ', el('span', { class: 'target' }, s.name.replace(/^chat /, ''))] : s.kind === 'turn' ? [el('b', null, s.depth ? 'Turn of a subagent' : 'Turn'), ' ', s.what] : [el('b', null, { policy: 'Policy', hook: 'Hook', guardrail: 'Guardrail', other: s.name === 'error' ? 'Error' : s.name === 'setup' ? 'Setup' : 'Checks' }[s.kind]), ' ', s.what];
    const r = el('div', { class: `row-of list ${s.kind}`, 'aria-label': label }, mark, icon({ turn: 'turn', model: 'model', tool: 'tool' }[s.kind] || s.kind), el('span', { class: 'words' }, words), el('span', { class: 'n quiet' }, s.usage ? tokens(allTokens(s.usage)) : s.outcome && !['ok', 'rejected'].includes(s.outcome) ? Logic.OUTCOMES[s.outcome] : ''), el('span', { class: 'n' }, time));
    r.style.setProperty('--depth', Math.min(s.depth, 6));
    return r;
  }

  function drawFilters() {
    const kinds = Object.entries(Logic.KINDS).filter(([k]) => trace.list.some((s) => s.kind === k));
    const tools = [...new Set(trace.list.filter((s) => s.kind === 'tool').map((s) => s.tool))].sort(), turns = trace.list.filter((s) => s.kind === 'turn' && s.session === id);
    const flip = (k) => () => { const now = state.kinds || new Set(); state.kinds = new Set(now); if (now.has(k)) state.kinds.delete(k); else state.kinds.add(k); if (!state.kinds.size) state.kinds = null; draw(); };
    const text = el('input', { type: 'search', placeholder: 'Find in calls', 'aria-label': 'Find in calls', value: state.text, 'data-key': 'calls-text', on: { input: (e) => { state.text = e.target.value; later(); } } });
    filters.replaceChildren(
      choice('View', [['list', 'List'], ['timeline', 'Timeline']], state.view, (v) => { state.view = v; keep.set('calls.view', v); if (v === 'timeline' && !state.turn && turns.length > 1) state.turn = turns.at(-1).id; draw(true); }),
      el('label', { class: 'slim' }, el('span', { class: 'said' }, 'Which turn'), el('select', { 'data-key': 'calls-turn', on: { change: (e) => { state.turn = e.target.value; draw(); } } }, el('option', { value: '' }, 'All turns'), turns.map((t, i) => el('option', { value: t.id, selected: t.id === state.turn }, `${i + 1}. ${t.what.slice(0, 60)}`)))),
      tools.length > 1 && el('label', { class: 'slim' }, el('span', { class: 'said' }, 'Which tool'), el('select', { 'data-key': 'calls-tool', on: { change: (e) => { state.tool = e.target.value; draw(); } } }, el('option', { value: '' }, 'All tools'), tools.map((t) => el('option', { value: t, selected: t === state.tool }, toolName(t))))) || '',
      text,
      el('div', { class: 'chips', role: 'group', 'aria-label': 'Kinds' }, kinds.map(([k, t]) => el('button', { type: 'button', class: `chip ${k}`, 'aria-pressed': String(!!state.kinds?.has(k)), 'data-key': `kind-${k}`, on: { click: flip(k) } }, t)),
        el('button', { type: 'button', class: 'chip failed', 'aria-pressed': String(state.failed), 'data-key': 'kind-failed', on: { click: () => { state.failed = !state.failed; draw(); } } }, 'Failed or not allowed')));
  }

  function drawSums() {
    const t = Logic.sums(trace.list, trace.totals, id), u = t.usage, read = u && u.input_tokens + u.cache_read_tokens + u.cache_write_tokens;
    const one = (name, value, about) => el('div', null, el('dt', null, name), el('dd', null, value, about && el('span', { class: 'small quiet' }, ` ${about}`)));
    sums.replaceChildren(one('Time', lasted(t.ms) || '0 s', t.open ? 'and going on' : ''), one('Calls', String(t.tools), t.failed ? `${t.failed} not done` : ''),
      one('Tokens', u ? many(allTokens(u)) : '0', read > 0 && u.cache_read_tokens > 0 ? `${Math.round((u.cache_read_tokens / read) * 100)} % from cache` : ''), one('Cost', u ? dollars(u.cost_usd).replace('cost ', '') : '$0'));
  }

  function draw(top) {
    timer = 0;
    if (closed) return;
    const focus = document.activeElement?.dataset?.key, caret = document.activeElement?.selectionStart;
    drawSums();
    drawFilters();
    if (focus && !filters.contains(document.activeElement)) { const n = [...filters.querySelectorAll('[data-key]')].find((x) => x.dataset.key === focus); n?.focus({ preventScroll: true }); if (caret !== undefined && n?.setSelectionRange) try { n.setSelectionRange(caret, caret); } catch { /* not a text field */ } }
    let list = Logic.nest(trace.list);
    if (state.turn) { const inside = new Set([state.turn]); list = list.filter((s) => inside.has(s.id) || (inside.has(s.parent) && inside.add(s.id))); }
    list = Logic.pick(list, { ...state, parents: timeline() });
    axis.hidden = !timeline() || !list.length;
    if (timeline() && list.length) {
      const starts = list.map((s) => s.start ?? s.asked ?? s.end).filter((x) => x !== null), ends = list.map((s) => s.end ?? Date.now());
      let a = Infinity, b = -Infinity;
      for (const x of starts) if (x < a) a = x;
      for (const x of ends) if (x > b) b = x;
      scale = [a, Math.max(b, a + 1)];
      axis.replaceChildren(el('span', { class: 'span-name small quiet' }, clock(a)), el('span', { class: 'ticks' }, [0, 0.25, 0.5, 0.75].map((x) => { const t = el('span', null, x ? lasted((scale[1] - scale[0]) * x) : '0'); t.style.setProperty('left', `${x * 100}%`); return t; })), el('span', { class: 'n' }));
    }
    none.hidden = list.length > 0;
    none.textContent = !loaded ? 'Reading the log…' : trace.list.length ? 'No call fits these filters.' : 'This session has done nothing yet.';
    rows.node.hidden = !list.length;
    rows.set(list, chosen);
    if (top) rows.node.scrollTop = 0;
  }
  const later = () => { timer ||= setTimeout(draw, 150); };

  function drawDetail() {
    detail.hidden = !chosen;
    node.classList.toggle('with-detail', !!chosen);
    if (!chosen) { detail.replaceChildren(); return; }
    const s = chosen, facts = [], fact = (name, ...value) => { if (value.some((v) => v !== null && v !== undefined && v !== false && v !== '')) facts.push(el('div', null, el('dt', null, name), el('dd', { class: 'wrap' }, ...value))); };
    if (s.kind !== 'policy') fact('State', STATE_WORD[s.state], s.outcome && s.outcome !== 'ok' && s.state !== 'refused' ? ` (${Logic.OUTCOMES[s.outcome]})` : '', s.reason && s.kind !== 'model' && s.reason !== 'end_turn' ? ` (${s.reason})` : '');
    fact('Started', s.start !== null ? `${clock(s.start)}, ${new Date(s.start).toLocaleDateString()}` : s.asked ? `Asked for at ${clock(s.asked)}` : null);
    fact('Took', s.kind !== 'policy' && s.ms !== null && lasted(s.ms));
    fact('Not known', s.unclear);
    fact('Waited', s.waited && `${lasted(s.waited)} for an answer`);
    fact('Allowed', allowedBy(s));
    fact('Model', s.kind === 'model' && s.name.replace(/^chat /, ''), s.provider && ` from ${s.provider}`);
    const u = s.usage;
    if (u) { fact('Tokens', `${many(u.input_tokens)} in, ${many(u.output_tokens)} out${u.cache_read_tokens ? `, ${many(u.cache_read_tokens)} read from cache` : ''}${u.cache_write_tokens ? `, ${many(u.cache_write_tokens)} written to it` : ''}`); fact('Cost', dollars(u.cost_usd).replace('cost ', '')); }
    if (s.kind === 'policy') { fact('Mode', modeName(s.policy.mode)); fact('Effect', String(s.policy.effect).replace('_', ' ')); }
    if (s.guards) fact('Results', s.guards.map((g) => `${g.name}: ${g.outcome.replace('_', ' ')}${g.why ? ` (${g.why})` : ''}`).join('. '));
    if (s.results) fact('Results', s.results.map((r) => `${r.name}: ${r.outcome}`).join(', '));
    fact('In telemetry', el('code', null, s.name));
    const body = [];
    if (s.kind === 'tool') {
      const step = Code.step({ tool: s.tool, input: s.input });
      (s.changes || []).forEach(step.changed);
      if (s.output !== undefined) step.done(s.output, s.outcome === 'ok');
      step.draw();
      body.push(step.node);
    } else {
      if (s.input) body.push(el('h4', null, 'Asked'), el('pre', { tabIndex: 0 }, s.input));
      if (s.output) body.push(el('h4', null, s.kind === 'model' || s.kind === 'turn' ? 'Answer' : 'Says'), el('pre', { tabIndex: 0 }, s.output));
    }
    detail.replaceChildren(el('div', { class: 'detail-head' }, el('h3', { class: 'wrap' }, s.kind === 'tool' ? Logic.verbOf(s.tool) : s.name, ' ', el('span', { class: 'target' }, s.kind === 'tool' ? s.what : '')), iconButton('close', 'Close', () => { rows.choose(-1); rows.node.focus(); })),
      el('dl', { class: 'facts-list' }, facts), ...(s.subagent || s.session !== id ? [el('p', null, el('a', { href: `#/session/${encodeURIComponent(s.subagent || s.session)}` }, 'Open the session of the subagent'))] : []), ...body);
    detail.scrollTop = 0;
  }

  async function load() {
    sessions = new Set([id, ...belowOf(id).map((s) => s.session_id)]);
    const all = await Promise.all([...sessions].map((s) => readLog(s, true).catch(() => ({ events: [] }))));
    const next = Logic.spans();
    for (const e of all.flatMap((l) => l.events).map((e, i) => [Date.parse(e.ts), i, e]).sort((a, b) => a[0] - b[0] || a[1] - b[1])) next.add(e[2]);
    const was = chosen?.id;
    trace = next;
    chosen = was ? trace.list.find((s) => s.id === was) || null : null;
    loaded = true;
    if (timeline() && !state.turn) { const turns = trace.list.filter((s) => s.kind === 'turn' && s.session === id); if (turns.length > 1) state.turn = turns.at(-1).id; }
    draw();
  }
  const hear = (e) => {
    if (e.ephemeral || !sessions.has(e.session_id) || !loaded) return;
    trace.add(e);
    if (e.type === 'subagent.started') { call('session/list').then(({ sessions: s }) => { sessionsNow = s; return load(); }).catch(() => {}); return; }
    later();
  };
  ears.add(hear);
  draw();
  load().catch((e) => { loaded = true; none.textContent = clean(e.message); });
  if (knows('telemetry/get')) call('telemetry/get').then((t) => telemetry.replaceChildren(...[telemetryLine(t)].flat(3).filter(Boolean))).catch(() => { telemetry.hidden = true; }); else telemetry.hidden = true;

  async function save() {
    const t = await post('/session/trace', { session_id: id });
    const url = URL.createObjectURL(new Blob([JSON.stringify(t)], { type: 'application/json' })), a = el('a', { href: url, download: `trace-${id.slice(-8)}.json` });
    document.body.append(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 10000);
    toast('Saved the trace, without prompts, answers or what tools read and wrote');
  }
  return {
    node, tools: [iconButton('save', 'Save the trace as OpenTelemetry JSON', save)],
    poll: () => Promise.all([...sessions].map(catchUp)),
    close() { closed = true; ears.delete(hear); clearTimeout(timer); },
    get trace() { return trace; },
  };
}
