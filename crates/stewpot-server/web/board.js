'use strict';
// The work board: the tasks of a project in columns, and the queue that starts them.

/** Column, its name, and what belongs there, for when it is empty. */
const COLUMNS = [
  ['ideas', 'Ideas', 'Suggestions, and what is not ready. Nothing starts here.'],
  ['queue', 'Queue', 'What may start, in your order.'],
  ['working', 'Working', 'Tasks show up here when they start.'],
  ['needs_you', 'Needs you', 'What asks you something or did not work.'],
  ['review', 'Review', 'What is finished and waits for a look.'],
  ['done', 'Done', 'What you accepted.'],
];
/** Below each other, what waits for the person comes first, as in the terminal. */
const FIRST = ['needs_you', 'review', 'working', 'queue', 'ideas', 'done'];
const order = () => (phone.matches ? FIRST.map((k) => COLUMNS.find(([key]) => key === k)) : COLUMNS);
/** A reason as a sentence, unless it begins with the number of a task. */
const sentence = (t) => (/^t\d/.test(t) ? t : t.charAt(0).toUpperCase() + t.slice(1));

const boardPage = () => {
  let at = keep.get('board', null), dragged = null, allDone = false;
  const move = async (t, to, more) => { await call('board/move_task', { id: t.id, to, ...more }); await refresh(true); };
  const set = async (b, more) => { await call('board/set', { workspace: b.workspace, ...more }); await refresh(true); };

  const load = async () => {
    const [{ boards }, { workspaces }, external] = await Promise.all([call('board/list'), places(), externalAgents()]);
    const all = [...new Set([...boards.map((b) => b.workspace), ...workspaces])];
    if (!all.includes(at)) at = boards.find((b) => b.on || b.needs_you || b.review)?.workspace || all[0] || null;
    const board = at && await call('board/get', { workspace: at });
    // Empty lists are not sent.
    if (board) board.tasks = (board.tasks || []).map((t) => ({ after: [], files: [], checks: [], changed: [], overlaps: [], ...t }));
    return { boards, all, external, board };
  };

  /** Add a task, or change one that nothing works on. */
  const write = async (b, external, old) => {
    const older = b.tasks.filter((t) => t.column !== 'done' && t.id !== old?.id && (!old || Number(t.id.slice(1)) < Number(old.id.slice(1))));
    const f = await ask({
      title: old ? `Change ${old.id}` : 'Add a task', action: old ? 'Save changes' : 'Add task',
      fields: [
        el('label', null, 'Task', el('input', { name: 'title', required: true, maxLength: 200, value: old?.title || '' })),
        el('label', null, 'What the agent needs to know', el('textarea', { name: 'details', rows: 5, value: old?.details || '' }), el('span', { class: 'small quiet' }, 'What is wrong or missing, where, and how you will see that it is done. It knows nothing of your other sessions.')),
        !old && pickField('Where it goes', 'to', 'queue', [['queue', 'Last in the queue'], ['ideas', 'To the ideas, for later']]),
        el('details', null, el('summary', null, 'Order, files, model and limits'), el('div', { class: 'stack' }, el('span'),
          older.length > 0 && el('fieldset', { class: 'pick' }, el('legend', null, 'Only after these are done'), older.map((t) => el('label', { class: 'check' }, el('input', { type: 'checkbox', name: `after ${t.id}`, checked: !!old?.after.includes(t.id) }), el('span', { class: 'wrap' }, `${t.id} ${t.title}`)))),
          el('label', null, 'Files or folders it is about', el('input', { name: 'files', value: (old?.files || []).join(', '), placeholder: 'src/login, docs', autocomplete: 'off', spellcheck: false }), el('span', { class: 'small quiet' }, 'Tasks about the same ones do not work side by side.')),
          modelField(old?.model, external),
          pickField('What it may do', 'mode', old?.mode || '', [['', `As the board says (${b.mode})`], ['manual', 'Manual: ask before it changes anything'], ['plan', 'Plan: only read and plan']]),
          el('label', null, 'Most it may cost, in dollars', el('input', { name: 'cost', type: 'number', min: '0.01', step: 'any', value: old?.budgets?.max_cost_usd ?? '' })))),
      ],
      work: async (v) => {
        const cost = numberOr(v.cost), p = {
          title: v.title, details: v.details, files: v.files.split(',').map((x) => x.trim()).filter(Boolean), after: older.filter((t) => v[`after ${t.id}`]).map((t) => t.id),
          mode: v.mode || undefined, model: old ? v.model.trim() : v.model.trim() || undefined, budgets: cost || old?.budgets ? { ...old?.budgets, max_cost_usd: cost } : undefined,
        };
        if (old) await call('board/edit_task', { id: old.id, ...p }); else await call('shared_task/add', { workspace: b.workspace, queue: v.to === 'queue', ...p });
      },
    });
    if (f) refresh(true);
  };

  const limits = async (b, external) => {
    const f = await ask({
      title: `Limits for ${folder(b.workspace)}`, action: 'Save limits',
      fields: [
        el('label', null, 'Tasks that work at once', el('input', { name: 'slots', type: 'number', min: '1', max: '16', required: true, value: b.slots })),
        el('label', null, 'Tasks that may wait for your review', el('input', { name: 'review', type: 'number', min: '1', max: '50', required: true, value: b.review_limit }), el('span', { class: 'small quiet' }, 'When that many wait, nothing new starts.')),
        pickField('What tasks may do', 'mode', b.mode, MODE_CHOICES),
        modelField(b.model, external),
        el('div', { class: 'two' },
          el('label', null, 'A task: most dollars', el('input', { name: 'cost', type: 'number', min: '0.01', step: 'any', value: b.budgets.max_cost_usd ?? '', placeholder: 'no limit' })),
          el('label', null, 'A task: most tokens', el('input', { name: 'tokens', type: 'number', min: '1000', step: '1', required: true, value: b.budgets.max_tokens })),
          el('label', null, 'A day: most dollars', el('input', { name: 'dayCost', type: 'number', min: '0.01', step: 'any', value: b.day_cost_usd ?? '', placeholder: 'no limit' })),
          el('label', null, 'A day: most tokens', el('input', { name: 'dayTokens', type: 'number', min: '1000', step: '1', required: true, value: b.day_tokens }))),
      ],
      work: (v) => call('board/set', { workspace: b.workspace, slots: Number(v.slots), review_limit: Number(v.review), mode: v.mode, model: v.model.trim(), budgets: { ...b.budgets, max_cost_usd: numberOr(v.cost), max_tokens: Number(v.tokens) }, day_cost_usd: numberOr(v.dayCost) ?? 0, day_tokens: Number(v.dayTokens) }),
    });
    if (f) refresh(true);
  };

  const accept = async (t) => {
    let unsure = '';
    if (!t.changed.length) {
      try { await move(t, 'done'); return; } catch (e) {
        // It changed something since this was drawn, or that cannot be told.
        if (e.code !== 'conflict') throw e;
        unsure = e.message;
      }
    }
    const copy = copyOf(t);
    const f = await ask({
      title: `Accept ${t.id} without its changes?`, action: 'Accept without them', danger: true,
      body: [unsure ? el('p', { class: 'wrap' }, sentence(unsure)) : el('p', null, `Its session changed ${plural(t.changed.length, 'file')} that ${t.changed.length === 1 ? 'is' : 'are'} not in the project.`), t.changed.length > 0 && pathList(t.changed, 'Not in the project'),
        copy && el('p', null, el('a', { href: `#/copy/${copy}`, on: { click: () => $('ask').close() } }, 'Look at them and bring them back'))],
    });
    if (f) await move(t, 'done', { unmerged: true });
  };
  const copyOf = (t) => sessionsNow.find((s) => s.session_id === t.session_id)?.copy?.copy_id;
  const startOver = async (t) => {
    if (await ask({ title: `Start ${t.id} over?`, body: el('p', null, 'It goes to the end of the queue and gets a new session. The session it had, and what that changed, stay as they are.'), action: 'Start over' })) await move(t, 'queue');
  };
  const remove = async (t) => {
    if (!(await ask({ title: `Remove ${t.id}?`, body: el('p', { class: 'wrap' }, t.title), action: 'Remove task', danger: true }))) return;
    await call('shared_task/remove', { id: t.id });
    refresh(true);
  };

  const card = (b, external, line) => (t) => {
    const c = t.column, i = line.indexOf(t), copy = copyOf(t), free = t.state === 'open';
    // One that waits for an answer goes on after it, so it is not moved.
    const busy = ['running', 'waiting'].includes(sessionsNow.find((s) => s.session_id === t.session_id)?.state), own = may('send_turns') && !busy;
    const main = !own ? null : c === 'ideas' ? button('Queue', () => move(t, 'queue'), '', `q${t.id}`)
      : c === 'review' ? button('Accept', () => accept(t), '', `a${t.id}`)
      : c === 'needs_you' && t.session_id ? button('Start over', () => startOver(t), '', `o${t.id}`) : null;
    const rows = !own ? [] : [
      c === 'queue' && i > 0 && { label: 'Make it next', icon: 'latest', on: () => move(t, 'queue', { before: line[0].id }) },
      c === 'queue' && i > 0 && { label: 'Earlier', on: () => move(t, 'queue', { before: line[i - 1].id }) },
      c === 'queue' && i >= 0 && i < line.length - 1 && { label: 'Later', on: () => move(t, 'queue', { before: line[i + 2]?.id }) },
      c === 'queue' && i < 0 && free && { label: 'Give it to the queue', about: `Instead of ${t.assignee}`, on: () => move(t, 'queue') },
      free && { label: 'Change', icon: 'edit', on: () => write(b, external, t) },
      c === 'review' && { label: 'Start over', icon: 'again', on: () => startOver(t) },
      ['queue', 'needs_you', 'review'].includes(c) && !t.assignee && { label: 'Back to the ideas', on: () => move(t, 'ideas') },
      ['ideas', 'queue', 'needs_you'].includes(c) && { label: 'It is done', icon: 'check', on: () => accept(t) },
      c !== 'working' && { label: 'Remove', icon: 'trash', on: () => remove(t) },
    ].filter(Boolean);
    const drop = c === 'queue' && i >= 0 && { dragover: (e) => { if (dragged && dragged !== t.id) e.preventDefault(); }, drop: (e) => { e.preventDefault(); e.stopPropagation(); const d = dragged; dragged = null; if (d) call('board/move_task', { id: d, to: 'queue', before: t.id }).then(() => refresh(true)).catch((x) => toast(x.message)); } };
    const tags = [
      ...t.checks.map((k) => el('span', { class: `tag ${k.passed ? 'good' : 'bad'}` }, `${k.name} ${k.passed ? 'passed' : 'failed'}`)),
      t.changed.length > 0 && el(copy ? 'a' : 'span', { class: 'tag', href: copy && `#/copy/${copy}` }, plural(t.changed.length, 'changed file')),
      t.untrusted && el('span', { class: 'tag', title: 'Part of it is not from you, such as text from a web page, a plugin or a webhook' }, 'untrusted content'),
      t.model && el('span', { class: 'tag' }, modelName(t.model)),
    ].filter(Boolean);
    return el('li', { class: `card${c === 'needs_you' ? ' hot-edge' : ''}`, draggable: own && ['ideas', 'queue', 'needs_you', 'review'].includes(c), on: { dragstart: (e) => { dragged = t.id; e.dataTransfer.effectAllowed = 'move'; e.dataTransfer.setData('text/plain', t.id); }, dragend: () => { dragged = null; }, ...drop } },
      el('h3', { class: 'wrap' }, t.session_id ? el('a', { href: sessionLink(t.session_id), 'data-key': `s${t.id}` }, t.title) : t.title),
      t.why && el('p', { class: `small wrap ${c === 'needs_you' ? 'hot' : 'quiet'}` }, sentence(t.why)),
      t.short && el('p', { class: 'small quiet' }, 'It says very little. What an agent has to guess often comes back wrong.'),
      t.overlaps.length > 0 && el('p', { class: 'small hot' }, `Changed the same files as ${t.overlaps.join(', ')}`),
      tags.length > 0 && el('p', { class: 'tags' }, tags),
      (t.details || t.result) && el('details', { class: 'small', 'data-key': `d${t.id}` }, el('summary', null, t.result ? 'What it says' : 'Details'), el('div', { class: 'stack' }, t.result ? rich(t.result) : el('p', { class: 'text wrap' }, t.details))),
      el('div', { class: 'card-foot' }, el('span', { class: 'small quiet' }, t.id), el('div', { class: 'row' }, main, rows.length > 0 && iconButton('more', `More for ${t.id}`, (e) => menu(e.currentTarget, { label: `More for ${t.id}`, rows }), '', `m${t.id}`))));
  };

  const standing = (b) => {
    const spent = `Today: ${many(allTokens(b.used))} of ${tokens(b.day_tokens)}${b.used.cost_usd ? `, ${dollars(b.used.cost_usd)}${b.day_cost_usd ? ` of ${dollars(b.day_cost_usd)}` : ''}${b.unpriced ? ' and more with unknown prices' : ''}` : ''}`;
    const say = b.paused ? ['hot', `Paused: ${b.paused}`] : !b.on ? ['quiet', 'Tasks do not start by themselves'] : !b.service ? ['hot', 'No service runs that could start tasks'] : b.waits ? ['quiet', `Nothing new starts now: ${b.waits}`] : ['good', `Up to ${plural(b.slots, 'task')} at once`];
    return el('div', { class: 'board-state' }, el('p', { class: say[0], role: 'status' }, say[1]), el('p', { class: 'small quiet' }, spent));
  };

  return {
    title: 'Board', cls: 'wide-page', load, holds: () => !!dragged || !$('menu').hidden,
    draw: ({ boards, all, external, board: b }) => {
      if (!b) return [head('Board'), empty('No project yet', 'Start a session in a folder. Its tasks then have a board here.', el('a', { class: 'button main', href: '#/new' }, 'New session'))];
      const own = may('send_turns'), rule = own && may('manage_schedules'), count = (w) => { const s = boards.find((x) => x.workspace === w); return s?.needs_you ? ` (${s.needs_you} need you)` : ''; };
      const going = b.on && !b.paused, line = b.tasks.filter((t) => t.column === 'queue' && t.state === 'open' && !t.assignee);
      const accepts = { ideas: 'ideas', queue: 'queue', done: 'done' };
      return [
        head('Board',
          all.length > 1 && el('select', { 'aria-label': 'Project', 'data-key': 'project', on: { change: (e) => { at = e.target.value; keep.set('board', at); refresh(true); } } }, all.map((w) => el('option', { value: w, selected: w === b.workspace }, folder(w) + count(w)))),
          rule && iconButton('settings', 'Limits', () => limits(b, external)),
          rule && button(going ? 'Stop starting tasks' : b.paused ? 'Go on' : 'Start tasks by themselves', () => set(b, { on: !going }), '', 'on'),
          own && button('Add a task', () => write(b, external), 'main')),
        standing(b),
        el('div', { class: 'board' }, order().map(([key, title, about]) => {
          const mine = b.tasks.filter((t) => t.column === key), of = key === 'review' ? ` of ${b.review_limit}` : key === 'working' ? ` of ${b.slots}` : '';
          const shown = key === 'done' && !allDone ? mine.slice(-10).reverse() : key === 'done' ? [...mine].reverse() : mine;
          const drop = own && accepts[key] && { dragover: (e) => { if (dragged) e.preventDefault(); }, drop: (e) => { e.preventDefault(); const t = b.tasks.find((x) => x.id === dragged); dragged = null; if (t && !(t.column === key && key !== 'queue')) (key === 'done' ? accept(t) : move(t, key)).catch((x) => toast(x.message)); } };
          return el('section', { class: `lane${mine.length ? '' : ' vacant'}`, 'aria-label': title, on: drop || {} },
            el('h2', null, title, ' ', el('span', { class: 'small quiet' }, mine.length || of ? `${mine.length}${of}` : '')),
            mine.length ? el('ul', null, shown.map(card(b, external, line))) : el('p', { class: 'small quiet' }, about),
            shown.length < mine.length && button(`${mine.length - shown.length} more`, () => { allDone = true; return refresh(true); }, 'plain'));
        })),
      ];
    },
  };
};
const tasks = boardPage();
