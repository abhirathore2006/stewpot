'use strict';
// What was used, what fills a context, and the list of what ended while nobody looked.

const PURPOSES = { turn: 'Work', compaction: 'Summaries', review: 'Reviews of commands', guardrail: 'Guardrails', side_question: 'Side questions' };
const USE_BY = [['workspace', 'Project'], ['agent', 'Agent'], ['model', 'Model'], ['purpose', 'Kind of work'], ['session', 'Session']];

/** The cost of some calls. A part whose price nobody knows is said, so that it is not taken for the whole. */
const costOf = (s) => (s.unpriced >= s.calls ? 'not known' : `${dollars(s.usage.cost_usd ?? 0)}${s.unpriced ? ` and ${plural(s.unpriced, 'call')} at an unknown price` : ''}`);

const usage = (() => {
  let days = keep.get('usage.days', 30), by = keep.get('usage.by', 'workspace');
  const nameOf = (r) => ({ workspace: short(r.workspace), agent: r.agent || 'No name', model: r.model, purpose: PURPOSES[r.purpose] || 'Not recorded' })[by];
  const set = (what) => (v) => { if (what === 'days') days = v; else by = v; keep.set(`usage.${what}`, v); refresh(true); };
  function chart(rows) {
    const { list, unit, most } = Logic.byDay(rows, days, new Date());
    const say = (d) => (unit === 'cost' ? dollars(d.value) : tokens(d.value));
    return el('figure', { class: 'use-days' },
      el('figcaption', null, unit === 'cost' ? 'Cost a day' : 'Tokens a day', el('span', { class: 'small quiet' }, most ? ` at most ${say({ value: most })}` : '')),
      el('ol', { tabIndex: 0, 'aria-label': unit === 'cost' ? 'Cost of each day' : 'Tokens of each day' }, list.map((d) => {
        const bar = el('span', { class: 'use-bar', 'aria-hidden': 'true' });
        bar.style.height = `${most ? Math.max(d.value ? 2 : 0, (d.value / most) * 100) : 0}%`;
        return el('li', { title: `${d.day}: ${say(d)}`, 'aria-label': `${d.day}: ${say(d)}` }, bar);
      })),
      el('div', { class: 'use-ends small quiet' }, el('span', null, list[0].day), el('span', null, 'today')));
  }
  const read = seldom(() => {
    const from = new Date(); from.setHours(0, 0, 0, 0); from.setDate(from.getDate() - days + 1);
    return call('usage/get', { since: from.toISOString(), utc_offset_minutes: -from.getTimezoneOffset() });
  });
  return {
    title: 'Usage', cls: 'roomy',
    // What was chosen is part of it: a page is drawn again when this changes.
    load: async (force) => ({ ...await read(force), days, by }),
    draw: ({ rows, sessions, unreadable }) => {
      const all = Logic.sumUse(rows, () => '')[0];
      const lines = by === 'session' ? sessions.map((s) => ({ ...s, name: el('a', { href: sessionLink(s.session_id) }, s.title || s.session_id) })) : Logic.sumUse(rows, nameOf);
      const num = (text) => el('td', { class: 'num' }, text);
      return [
        head('Usage', choice('Time', [[7, '7 days'], [30, '30 days'], [90, '90 days']], days, set('days'))),
        !all ? empty('Nothing used yet', 'What models do in your sessions is added up here, by day, project, agent and model.') : [
          el('p', null, el('strong', null, tokens(allTokens(all.usage))), ` in ${plural(all.calls, 'call')}, cost `, el('strong', null, costOf(all)), '.'),
          chart(rows),
          choice('By', USE_BY, by, set('by')),
          el('div', { class: 'scroll' }, el('table', { class: 'use' },
            el('thead', null, el('tr', null, el('th', { scope: 'col' }, USE_BY.find(([k]) => k === by)[1]), ['Calls', 'In', 'From cache', 'Out', 'Cost'].map((h) => el('th', { scope: 'col', class: 'num' }, h)))),
            el('tbody', null, lines.slice(0, 200).map((s) => el('tr', null, el('th', { scope: 'row' }, s.name), num(s.calls.toLocaleString('en')), num(many(s.usage.input_tokens + s.usage.cache_write_tokens)), num(many(s.usage.cache_read_tokens)), num(many(s.usage.output_tokens)), num(costOf(s))))))),
          by === 'session' && sessions.length === 50 && el('p', { class: 'small quiet' }, 'The 50 sessions that used most.')],
        unreadable > 0 && el('p', { class: 'small bad' }, `The logs of ${plural(unreadable, 'session')} could not be read. What they used is missing here.`),
        el('p', { class: 'small quiet' }, 'Costs are list prices or what the provider reported, not your bill. A subagent counts for itself, not again for the session that started it.')];
    },
  };
})();

// ------------------------------------------------------------------ what fills a context
const PART_WORDS = {
  system: () => 'Stewpot\u2019s own words, skills and memory', instructions: (n) => `Instructions: ${short(n)}`, tools: (n) => (n === 'core' ? 'Descriptions of Stewpot\u2019s tools' : `Descriptions of the tools of ${n}`),
  messages: () => 'Messages to the agent', files: () => 'Pictures and PDFs', answers: () => 'Answers', thinking: () => 'Thinking', calls: (n) => `Calls of ${toolName(n)}`, results: (n) => `Results of ${toolName(n || 'tools')}`,
};
function contextParts(c) {
  const parts = [...c.parts].sort((a, b) => b.tokens - a.tokens), some = parts.slice(0, 12), rest = parts.slice(12).reduce((n, p) => n + p.tokens, 0);
  const row = (what, n) => {
    const bar = el('span', { class: 'part-bar', 'aria-hidden': 'true' });
    bar.style.width = `${(n / Math.max(1, c.tokens)) * 100}%`;
    return el('li', null, el('span', { class: 'wrap' }, what), el('span', { class: 'num small quiet' }, `${many(n)}, ${Math.round((n / Math.max(1, c.tokens)) * 100)} %`), bar);
  };
  return [
    el('ul', { class: 'context-parts' }, some.map((p) => row((PART_WORDS[p.kind] || (() => p.kind))(p.name || ''), p.tokens)), rest > 0 && row(`${parts.length - 12} smaller ones`, rest)),
    el('p', { class: 'small quiet' }, [`About ${tokens(c.tokens)}, estimated.`, c.last_call && `${tokens(c.last_call)} went in at the last call, as the provider counted.`, c.compact_at && `Earlier messages are summarised from about ${tokens(c.compact_at)} on.`, !c.open && 'The session is not open, so the descriptions of its tools are not in this.'].filter(Boolean).join(' '))];
}

/** The parts with their text. Each can be pinned, so that no summary replaces it, or left out. */
async function contextDialog(id, changed) {
  const list = el('ul', { class: 'list context-items' }), more = el('p', { class: 'small quiet' });
  const STATE = { pinned: 'Pinned', left_out: 'Left out' }, CAN = ['messages', 'answers', 'results', 'files'];
  const set = (i, state) => async () => { await call('context/set', { session_id: id, seqs: [i.seq], state }); await read(); changed(); };
  const one = (i) => {
    const text = el('p', { class: 'small clamp text' }, i.text), name = (PART_WORDS[i.kind] || (() => i.kind))(i.name || '');
    const whole = async (e) => { const b = e.currentTarget; text.textContent = (await call('context/read', { session_id: id, seq: i.seq })).items.map((x) => x.text).join('\n'); text.classList.remove('clamp'); b?.remove(); };
    return el('li', { class: 'entry' },
      el('div', { class: 'wrap' }, el('p', null, name, el('span', { class: 'small quiet' }, ` ${tokens(i.tokens)}`), STATE[i.state] && el('strong', { class: 'small' }, ` ${STATE[i.state]}`)), i.text && text),
      el('div', { class: 'row' }, i.cut && button('Show all', whole),
        i.seq > 0 && CAN.includes(i.kind) && may('send_turns') && (i.state === 'normal' ? [button('Pin', set(i, 'pinned')), button('Leave out', set(i, 'left_out'))] : button(i.state === 'pinned' ? 'Unpin' : 'Take back', set(i, 'normal')))));
  };
  const read = async () => {
    const r = await call('context/read', { session_id: id });
    list.replaceChildren(...r.items.map(one));
    more.textContent = r.earlier ? `${plural(r.earlier, 'older part')} not listed.` : '';
  };
  await read();
  tell('What the model gets', el('p', { class: 'small quiet' }, 'In the order it is sent, from the next request on. What you pin stays word for word when earlier messages are summarised. What you leave out stays in the log. A summary that was already written can still mention it.'), more, list);
  $('ask').classList.add('wide');
}

// ------------------------------------------------------------------ what ended while nobody looked
let unseen = [];
async function loadInbox() {
  if (!knows('inbox/list')) return;
  const { items } = await call('inbox/list');
  unseen = items.filter((i) => i.kind !== 'waiting');
}
/** A session that is open here, in front of somebody, has been looked at. */
function sawSession(id) {
  if (!may('send_turns') || !unseen.some((i) => i.session.session_id === id)) return;
  unseen = unseen.filter((i) => i.session.session_id !== id);
  raw('inbox/seen', { sessions: [id] }).catch(() => {});
}
const HOW_ENDED = { budget: 'A limit was reached', error: 'It ended with an error', rejected: 'It was stopped: something was refused', refusal: 'The model refused' };
function endedList(items) {
  return el('ul', { class: 'list' }, items.map((i) => {
    const s = i.session, by = s.external_agent?.name || s.agent;
    return el('li', null, el('a', { class: 'open entry', href: sessionLink(s.session_id), 'data-key': `i${s.session_id}` },
      el('div', { class: 'wrap' }, el('h3', null, Logic.titleOf(s)), el('p', { class: 'small quiet' }, [i.kind === 'failed' && (HOW_ENDED[i.reason] || `It ended with: ${i.reason}`), by, short(s.workspace)].filter(Boolean).join(', '))),
      el('span', { class: 'small quiet' }, ago(i.at))));
  }));
}
function endedParts(after) {
  const failed = unseen.filter((i) => i.kind === 'failed'), done = unseen.filter((i) => i.kind === 'finished');
  return [
    failed.length > 0 && el('section', null, el('h2', null, 'Did not end well'), endedList(failed)),
    done.length > 0 && el('section', null, el('h2', null, 'Finished'), endedList(done)),
    unseen.length > 0 && may('send_turns') && el('p', null, button('Mark all as seen', async () => { const ids = unseen.map((i) => i.session.session_id); await call('inbox/seen', { sessions: ids }); unseen = []; after(); }, 'plain'))];
}
