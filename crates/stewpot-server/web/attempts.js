'use strict';
// Several attempts at one task by different models or agents: starting them, and seeing them side by side.

const MOST_ATTEMPTS = 6;
const attemptsLink = (id) => `#/attempts/${encodeURIComponent(id)}`;
/** Who makes an attempt, in few words. */
const whoOf = (model) => (String(model).startsWith(EXTERNAL_MODEL) ? String(model).slice(EXTERNAL_MODEL.length) : modelName(model));

/** The part of "New session" that says who makes the attempts. `changed` is told when one of them is. */
function attemptPicks(external, changed) {
  let rows = keep.get('new.attempts', []).filter((m) => typeof m === 'string').slice(0, MOST_ATTEMPTS).map((model) => ({ model, limit: '' }));
  while (rows.length < 2) rows.push({ model: rows.length ? '' : usualModel || '', limit: '' });
  const node = el('div', { class: 'attempt-picks' });
  const draw = () => {
    node.replaceChildren(
      el('ol', null, rows.map((r, i) => {
        const set = (model) => { r.model = model; keep.set('new.attempts', rows.map((x) => x.model)); draw(); changed(); };
        const choose = () => modelMenu(who, r.model, async (m) => set(m)).catch((e) => toast(e.message));
        const who = el('button', { type: 'button', class: 'pick-button', 'aria-haspopup': 'menu', 'aria-label': `Attempt ${i + 1}: ${r.model ? clean(r.model) : 'choose who makes it'}`, title: clean(r.model), on: { click: () => (external.length ? menu(who, {
          label: `Attempt ${i + 1}`, rows: [{ label: 'A model', about: 'Choose which', icon: 'model', checked: !!r.model && !r.model.startsWith(EXTERNAL_MODEL), on: choose },
            ...external.map((a) => ({ label: a.name, about: a.description, icon: 'agents', checked: r.model === EXTERNAL_MODEL + a.name, on: () => set(EXTERNAL_MODEL + a.name) }))],
        }) : choose()) } }, icon(r.model.startsWith(EXTERNAL_MODEL) ? 'agents' : 'model'), el('span', null, r.model ? whoOf(r.model) : 'Choose a model'), icon('down', 'small-icon'));
        const limit = el('input', { type: 'number', min: '0.01', step: '0.01', value: r.limit, placeholder: 'no limit', 'aria-label': `Attempt ${i + 1} stops at this many US dollars`, 'data-key': `limit${i}`, on: { input: () => { r.limit = limit.value; } } });
        return el('li', null, el('span', { class: 'nth', 'aria-hidden': 'true' }, i + 1), who, el('label', { class: 'small limit' }, 'Stop at $', limit), rows.length > 2 ? iconButton('close', `Take attempt ${i + 1} out`, () => { rows.splice(i, 1); draw(); }) : el('span'));
      })),
      el('div', { class: 'row' }, rows.length < MOST_ATTEMPTS && button('Add an attempt', () => { rows.push({ model: '', limit: '' }); draw(); node.querySelectorAll('.pick-button')[rows.length - 1]?.focus(); }, 'plain'),
        el('span', { class: 'small quiet' }, 'Each works in its own copy of the folder, and costs what a session of its own does.')));
  };
  draw();
  return {
    node,
    /** For `attempt/start`. */
    take: () => rows.map((r, i) => {
      if (!r.model) throw new Error(`Choose who makes attempt ${i + 1}.`);
      return { model: r.model, budgets: { max_cost_usd: numberOr(r.limit) } };
    }),
  };
}

// ------------------------------------------------------------------ all tasks with several
const attemptsAll = {
  title: 'Attempts',
  load: () => call('attempt/list'),
  draw: ({ tasks: all }) => [
    head('Attempts', el('a', { class: 'button main', href: '#/new' }, 'New session')),
    all.length ? el('ul', { class: 'list' }, all.map((t) => {
      const states = t.attempts.map((a) => a.session.state), hot = states.includes('waiting');
      return el('li', null, el('a', { class: 'open entry', href: attemptsLink(t.attempts_id), 'data-key': t.attempts_id },
        el('div', { class: 'wrap' }, el('h3', null, firstLine(t.task) || 'No task'), el('p', { class: 'small quiet' }, `${short(t.workspace)}, ${t.attempts.map((a) => whoOf(a.model)).join(', ')}`)),
        el('span', { class: `small ${hot ? 'hot' : 'quiet'}` }, hot ? 'Waiting for you' : states.includes('running') ? 'Working' : ago(t.created_at))));
    })) : empty('No attempts yet', 'When you start a session, you can give the task to several models or agents at once. Here you see side by side what each of them did, and keep one.'),
  ],
};

// ------------------------------------------------------------------ the attempts at one task
const attemptsOf = (id) => {
  let every = 0, one = null, against = 'start', asked = 0, drawn = '';
  const inside = el('div', { class: 'attempt-files' });
  const load = seldom(async () => {
    const all = await call('attempt/get', { attempts_id: id });
    // The page is not drawn again when only the text of a file is another one.
    for (const d of inside.querySelectorAll('details.file[open]')) d.again();
    return all;
  }, () => every);

  /** The files that differ, and each difference when somebody opens it. */
  async function drawDiff(all) {
    // Only when something differs: what is open and read stays as it is.
    const is = JSON.stringify([one, against, all.attempts.filter((x) => x.nth === one || x.nth === against).map((x) => [x.result.changed, x.result.files, x.result.files_problem])]);
    if (is === drawn) return;
    const open = new Set(drawn.startsWith(JSON.stringify([one, against]).slice(0, -1)) ? [...inside.querySelectorAll('details.file[open]')].map((d) => d.dataset.path) : []);
    drawn = is;
    const mine = ++asked, a = all.attempts.find((x) => x.nth === one), b = all.attempts.find((x) => x.nth === against);
    if (!a) return;
    const p = { attempts_id: id, session_id: a.session.session_id, against: b?.session.session_id };
    let d;
    try { d = await call('attempt/diff', p); } catch (e) { drawn = ''; if (mine === asked) inside.replaceChildren(el('p', { class: 'problem wrap' }, e.message)); return; }
    if (mine !== asked) return;
    const rowOf = (x) => {
      const body = el('div');
      let was = null, on = false;
      // Again at each look: a file can change and keep its number of lines.
      const show = async () => {
        if (!row.open || on) return;
        on = true;
        if (was === null) body.replaceChildren(el('p', { class: 'small quiet about' }, 'Loading…'));
        try {
          const text = (await call('attempt/diff', { ...p, files: [x.path] })).files[0].diff;
          if (text === was) return;
          was = text;
          body.replaceChildren(/^@@/m.test(text) ? Code.diff({ path: x.path, text }) : el('p', { class: 'small quiet about wrap' }, text.trim() || 'Nothing to show.'));
        } catch (err) { was = null; body.replaceChildren(el('p', { class: 'problem about wrap' }, err.message)); } finally { on = false; }
      };
      const row = el('details', { class: 'file', 'data-path': x.path, open: open.has(x.path), on: { toggle: show } }, el('summary', null, icon('next', 'turns'), el('span', { class: 'file-name', title: x.path }, el('b', null, x.path)), el('span', { class: 'small quiet' }, Logic.fileDid(x, !!b)), plusMinus(x.added || 0, x.removed || 0)), body);
      row.again = show;
      return row;
    };
    inside.replaceChildren(...[
      d.files.length ? el('div', { class: 'files-all' }, d.files.map(rowOf)) : el('p', { class: 'quiet about' }, b ? 'Both have the same files.' : 'It changed no files.'),
      d.more > 0 && el('p', { class: 'small quiet about' }, `${plural(d.more, 'more file')} ${d.more === 1 ? 'differs' : 'differ'} and cannot be listed here.`),
      d.left_out?.length > 0 && el('div', { class: 'about' }, notCovered(d.left_out)),
    ].filter(Boolean));
  }

  const checks = (r) => (r.checks?.length ? el('ul', { class: 'attempt-checks' }, r.checks.map((c) => {
    const good = c.outcome === 'passed';
    return el('li', null, el('details', { 'data-key': `c${r.key}${c.name}` }, el('summary', { class: good ? '' : 'bad' }, icon(good ? 'check' : 'close'), el('span', { class: 'wrap' }, c.name), el('span', { class: 'small' }, Logic.checkWord(c))), el('pre', { tabIndex: 0 }, c.output || 'It printed nothing.')));
  })) : el('p', { class: 'small quiet wrap' }, r.not_checked ? `Not checked: ${r.not_checked}` : 'Not checked yet'));

  /** A call that runs takes a moment to end. */
  const stop = async (which) => {
    await Promise.all(which.map((a) => call('turn/interrupt', { session_id: a.session.session_id })));
    await new Promise((r) => setTimeout(r, 700));
    await refresh(true);
  };

  function card(a, all) {
    const r = { ...a.result, key: a.nth }, f = r.figures, look = Logic.attemptState(a), copy = a.session.copy, works = ['running', 'waiting'].includes(a.session.state), files = r.files || [];
    const fact = (name, value) => el('div', null, el('dt', null, name), el('dd', { class: 'wrap' }, value));
    const sum = Logic.changedLines(files);
    return el('article', { class: 'attempt', 'aria-label': `Attempt ${a.nth}, ${a.model}` },
      el('header', null, el('span', { class: 'nth' }, a.nth), el('div', { class: 'wrap' }, el('h2', { title: a.model }, whoOf(a.model)), el('p', { class: `sub state ${look.cls}` }, look.text))),
      el('dl', { class: 'attempt-facts' }, fact('Time', Logic.lasted(f.duration_ms) || '0 s'), fact('Tokens', many(allTokens(f.usage))), fact('Cost', Logic.attemptCost(r, dollars)), fact('Calls', f.calls)),
      el('section', null, el('h3', null, 'Checks'), checks(r), r.check_definitions?.length > 0 && el('p', { class: 'small bad wrap' }, `It changed what decides about the checks: ${r.check_definitions.slice(0, 5).join(', ')}`)),
      el('section', null, el('h3', null, r.files_problem ? 'Changes' : plural(r.changed, 'file') + ' changed', ' ', plusMinus(sum.plus, sum.minus)),
        r.files_problem ? el('p', { class: 'small quiet wrap' }, `Not known: ${r.files_problem}`) : files.length > 0 && el('ul', { class: 'attempt-names' }, files.slice(0, 6).map((x) => el('li', null, el('span', { class: 'target', title: x.path }, x.path), plusMinus(x.added || 0, x.removed || 0) || el('span', { class: 'small quiet' }, Logic.fileDid(x)))), r.changed > 6 && el('li', { class: 'small quiet' }, `and ${r.changed - 6} more`)),
        r.commits && el('p', { class: 'small quiet' }, 'It made commits. They stay in its copy.'),
        r.brought_back > 0 && el('p', { class: 'small good' }, icon('check'), `${plural(r.brought_back, 'file')} brought back into the project`)),
      el('section', { class: 'attempt-says' }, el('h3', null, 'Answer'), f.answer ? el('div', { class: 'says', tabIndex: 0, role: 'group', 'aria-label': `Answer of attempt ${a.nth}` }, rich(f.answer)) : el('p', { class: 'small quiet' }, 'None yet')),
      el('div', { class: 'row' }, el('a', { class: 'button', href: sessionLink(a.session.session_id), 'data-key': `o${a.nth}` }, 'Open'),
        !r.files_problem && r.changed > 0 && button('Changes', () => { one = a.nth; against = 'start'; showDiff(all); $('attempt-diff')?.scrollIntoView({ block: 'start' }); }, '', `d${a.nth}`),
        works ? may('send_turns') && button('Stop', () => stop([a]), '', `s${a.nth}`)
          : copy && !r.files_problem && r.changed > 0 && may('answer_approvals') && el('a', { class: 'button', href: `#/copy/${encodeURIComponent(copy.copy_id)}`, 'data-key': `k${a.nth}`, title: 'Shows first what would come back into the project' }, r.brought_back ? 'Its copy' : 'Keep this one')));
  }

  const picks = el('div', { class: 'attempt-picker' });
  function showDiff(all) {
    const names = all.attempts.filter((a) => !a.result.files_problem).map((a) => [a.nth, `${a.nth}`]);
    if (!names.some(([n]) => n === one)) one = names[0]?.[0] ?? null;
    if (against === one || !(against === 'start' || names.some(([n]) => n === against))) against = 'start';
    picks.replaceChildren(el('span', null, 'Attempt'), choice('Attempt', names, one, (v) => { one = v; showDiff(all); }), el('span', null, 'against'), choice('Compared with', [['start', 'the start'], ...names.filter(([n]) => n !== one)], against, (v) => { against = v; showDiff(all); }));
    drawDiff(all);
  }

  /** Copies go only after everything that is lost with them was on the screen, and is still the same. */
  const throwAway = (all) => async () => {
    const there = all.attempts.filter((a) => a.session.copy && !a.result.files_problem);
    const look = (a) => call('copy/diff', { copy_id: a.session.copy.copy_id });
    const seen = await Promise.all(there.map(look)), same = (d) => JSON.stringify([d.changes, d.copy.commits, d.left_out]);
    let gone = 0;
    const f = await ask({
      title: 'Throw copies away', action: 'Throw away', danger: true, wide: there.length > 2,
      body: el('p', null, 'What is not in the project is then gone for good. The sessions stay, with what was said in them.'),
      fields: [
        el('ul', { class: 'attempt-loss' }, there.map((a, i) => {
          const d = seen[i], back = a.result.brought_back > 0;
          return el('li', null, el('label', { class: 'check' }, el('input', { type: 'checkbox', name: `a${i}` }), el('span', null, el('strong', null, `${a.nth}, ${whoOf(a.model)}`), el('span', { class: 'small quiet' }, [back && 'You brought files of it back.', d.changes.length ? `${plural(d.changes.length, 'file')} ${d.changes.length === 1 ? 'differs' : 'differ'} from the project${d.copy.commits ? ', and it has commits' : ''}.` : d.copy.commits ? 'It has commits.' : d.copy.unmerged ? 'Parts of it cannot be compared with the project.' : d.left_out.length ? 'Nothing that can be compared is missing in the project.' : 'Nothing in it is missing in the project.'].filter(Boolean).join(' ')))),
            d.changes.length > 0 && pathList(d.changes.map((x) => `${x.path} (${COPY_DOES[x.action]})`), `What is lost with attempt ${a.nth}`),
            notCovered(d.left_out));
        })),
        el('label', { class: 'check' }, el('input', { type: 'checkbox', required: true }), el('span', null, 'Throw this work away')),
      ],
      work: async (v) => {
        const which = there.map((a, i) => [a, seen[i]]).filter((_, i) => v[`a${i}`]);
        if (!which.length) throw new Error('Tick the copies that shall go.');
        const now = await Promise.all(which.map(([a]) => look(a)));
        const other = which.filter(([, was], i) => same(now[i]) !== same(was));
        if (other.length) throw new Error(`Attempt ${other.map(([a]) => a.nth).join(', ')} changed since this was shown. Close this and look again.`);
        for (const [a, was] of which) { await call('copy/discard', { copy_id: a.session.copy.copy_id, unmerged: !!was.copy.unmerged, idempotency_key: onceKey() }); gone++; }
      },
    });
    if (gone) refresh(true);
    if (f) toast(`Threw ${plural(gone, 'copy', 'copies')} away`);
  };

  return {
    title: 'Attempts', cls: 'attempts',
    load,
    draw: (all) => {
      const busy = all.attempts.filter((a) => ['running', 'waiting'].includes(a.session.state)), missing = all.count - all.attempts.length;
      // Comparing folders takes the computer some work, so not at each look.
      every = busy.length ? 5000 : 30000;
      const there = all.attempts.filter((a) => a.session.copy && !a.result.files_problem);
      showDiff(all);
      return [
        head('Attempts', busy.length > 0 && may('send_turns') && button(busy.length === 1 ? 'Stop the last one' : `Stop all ${busy.length}`, () => stop(busy), '', 'stop-all'),
          !busy.length && there.length > 0 && may('manage_config') && button('Throw copies away', throwAway(all), 'danger', 'throw')),
        el('details', { class: 'attempt-task', 'data-key': 'task' }, el('summary', null, el('span', { class: 'target' }, firstLine(all.task) || 'The task')), el('div', { class: 'says' }, rich(all.task))),
        el('p', { class: 'small quiet wrap' }, `${plural(all.count, 'attempt')} in ${short(all.workspace)}, started ${ago(all.created_at)}. ${missing > 0 ? `${missing} ${missing === 1 ? 'is' : 'are'} not here any more. ` : ''}All began with the same files. Nothing reaches the project until you keep one.`),
        el('div', { class: 'attempt-side' }, all.attempts.map((a) => card(a, all))),
        el('section', { id: 'attempt-diff', class: 'attempt-diff' }, el('h2', null, 'What differs'), one === null ? el('p', { class: 'quiet about' }, 'None of the copies can be looked at.') : [picks, inside]),
      ];
    },
  };
};
