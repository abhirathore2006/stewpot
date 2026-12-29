'use strict';
// Measuring models on the user's own tasks: tasks made from sessions, starting a measurement, and its results.

const measureLink = (run) => `#/measure/${encodeURIComponent(run)}`;
const percent = (n) => `${Math.round(n * 100)} %`;
const linesOf = (text) => String(text || '').split('\n').map((l) => l.trim()).filter(Boolean);
/** The models of a measurement, in few words. */
const variantName = (v) => (v.name === 'default' && v.model ? modelName(v.model) : v.name);
const comparedOf = (r) => r.variants.map((v) => (v.name === v.model ? modelName(v.model) : variantName(v))).join(', ');
const measureState = (r) => (r.running ? `${r.done} of ${r.runs} done` : r.problem ? 'Failed' : r.complete ? ago(r.started) : `Not finished, ${ago(r.started)}`);

/** Starting one: what to compare, then what it may cost, and only then does it begin. */
async function startMeasure(all) {
  let params, plan;
  const first = await ask({
    title: 'Measure models', action: 'See what it may cost',
    body: el('p', null, 'Each model does each test several times, in a folder of its own and without network. Then the checks say whether it worked.'),
    fields: [
      el('fieldset', null, el('legend', null, 'Tests'), all.map((t, i) => el('label', { class: 'check' }, el('input', { type: 'checkbox', name: `t${i}`, checked: true }), el('span', null, t.name, el('span', { class: 'small quiet' }, firstLine(t.request)))))),
      el('label', null, 'Models ', el('span', { class: 'small quiet' }, 'one on each line, empty for the usual one'), el('textarea', { name: 'models', rows: 3, placeholder: 'provider/model', spellcheck: false })),
      el('label', null, 'Attempts at each test', el('input', { type: 'number', name: 'attempts', min: '1', max: '100', step: '1', value: '3' })),
      el('label', null, 'Stop at this many US dollars', el('input', { type: 'number', name: 'cost', min: '0.01', step: '0.01', value: '5' })),
    ],
    work: async (f) => {
      const tasks = all.filter((_, i) => f[`t${i}`]).map((t) => t.name);
      if (!tasks.length) throw new Error('Choose a test.');
      params = { tasks, models: linesOf(f.models), attempts: numberOr(f.attempts), max_cost_usd: numberOr(f.cost) };
      plan = await call('evaluation/start', { ...params, preview: true });
    },
  });
  if (!first) return;
  const key = onceKey(), fact = (name, value) => el('div', null, el('dt', null, name), el('dd', { class: 'wrap' }, value));
  let made;
  const f = await ask({
    title: 'Start this measurement?', action: 'Start it',
    body: [
      el('dl', { class: 'facts' },
        fact('It runs', `${plural(plan.runs, 'agent')}: ${plural(plan.tasks.length, 'test')}, ${plural(plan.variants.length, 'model')}, ${plural(plan.attempts, 'attempt')} each`),
        fact('With', plan.variants.map((v) => v.model || v.name).join(', ')),
        fact('It stops at', el('strong', null, `${dollars(plan.max_cost_usd)} or ${tokens(plan.max_tokens)}`))),
      el('p', null, 'Calls to a model that have begun are not cut off, so it can go over by those. The limit in dollars only holds if Stewpot knows the price of the model.'),
      el('p', { class: 'small quiet' }, 'Nobody is asked while it runs. A call that would need you is refused and counted.'),
    ],
    work: async () => { made = await call('evaluation/start', { ...params, idempotency_key: key }); },
  });
  if (f) location.hash = measureLink(made.run);
}

/** A task from a session. What its commands did suggests the checks, and the person decides. */
async function makeTask(info) {
  const t = await call('evaluation/add_task', { session_id: info.session_id, preview: true }), key = onceKey();
  let made;
  const f = await ask({
    title: 'Make a test of this session', action: 'Make it', wide: true,
    body: el('p', null, 'The test begins with the project as it was before this session. You can then measure how often a model gets it done.'),
    fields: [
      el('label', null, 'What the agent is told', el('textarea', { name: 'request', rows: 4, required: true, value: t.request })),
      t.more_requests > 0 && el('p', { class: 'small quiet' }, `You wrote ${plural(t.more_requests, 'more message')} in this session. Add what the agent has to know from there.`),
      el('label', null, 'Commands that have to work afterwards ', el('span', { class: 'small quiet' }, 'one on each line'), el('textarea', { name: 'commands', rows: 3, spellcheck: false, value: t.checks.map((c) => c.command).filter(Boolean).join('\n'), placeholder: 'cargo test' })),
      el('p', { class: 'small quiet' }, t.checks.length ? 'These worked at the end of this session. Take out what does not show that the task is done.' : 'No command of this session looks like a check, so say here what shows that the task is done.'),
      el('label', null, 'Files that have to be there ', el('span', { class: 'small quiet' }, 'one on each line'), el('textarea', { name: 'files', rows: 2, spellcheck: false })),
      el('label', null, 'Name', el('input', { name: 'name', value: t.name, required: true, pattern: '[A-Za-z0-9_\\-]+', title: 'Letters, digits, - and _', autocomplete: 'off' })),
    ].filter(Boolean),
    work: async (v) => {
      const checks = [...linesOf(v.commands).map((command) => ({ command })), ...linesOf(v.files).map((file) => ({ file }))];
      if (!checks.length) throw new Error('Without a check nobody can say whether it worked.');
      made = await call('evaluation/add_task', { session_id: info.session_id, name: v.name.trim(), request: v.request.trim(), checks, idempotency_key: key });
    },
  });
  if (!f) return;
  if (made.left_out.length) await tell('The test is made', el('p', null, 'Some files are not as they were then, or not in it:'), notCovered(made.left_out));
  else toast(`Made the test ${made.name}`);
  location.hash = '#/measure';
}

const measure = {
  title: 'Measure', cls: 'roomy',
  load: () => call('evaluation/list'),
  draw: ({ tasks: all, runs, problem }) => [
    head('Measure', all.length > 0 && may('answer_approvals') && button('Measure models', () => startMeasure(all), 'main', 'start')),
    problem && el('p', { class: 'problem wrap' }, `Your tests cannot be used: ${problem}`),
    !all.length && !runs.length && !problem && empty('No tests yet', 'Open a session that went well and choose “Make a test of it”. Then you can see here how often other models get the same work done, and what they cost.'),
    runs.length > 0 && el('section', null, el('h2', null, 'Measurements'), el('ul', { class: 'list' }, runs.slice(0, 100).map((r) => el('li', null, el('a', { class: 'open entry', href: measureLink(r.run), 'data-key': r.run },
      el('div', { class: 'wrap' }, el('h3', null, comparedOf(r)), el('p', { class: 'small quiet' }, r.tasks.join(', '))),
      el('span', { class: `small ${r.problem ? 'bad' : 'quiet'}` }, measureState(r))))))),
    all.length > 0 && el('section', null, el('h2', null, 'Your tests'), all.map((t) => el('details', { 'data-key': `t${t.name}` }, el('summary', null, t.name), el('div', { class: 'stack' }, el('p', { class: 'wrap' }, t.request), el('h3', null, 'Checks'), pathList(t.checks, `Checks of ${t.name}`),
      may('manage_config') && el('div', { class: 'row' }, button('Delete', async () => {
        const f = await ask({ title: `Delete ${t.name}?`, action: 'Delete', danger: true, body: el('p', null, 'The test is gone for good. Results of measurements stay, and so does the session.'), work: () => call('evaluation/delete', { task: t.name, idempotency_key: onceKey() }) });
        if (f) refresh(true);
      }, 'danger', `d${t.name}`)))))),
  ],
};

const OUTCOME_WORDS = { failed: 'A check failed', error: 'Says nothing', interrupted: 'Stopped' };
const measureOf = (run) => {
  let every = 0, names = {};
  const spreadOf = (s, say) => (s.min === s.max ? say(s.median) : el('span', { title: `${say(s.min)} to ${say(s.max)}` }, say(s.median)));
  const table = (rows) => el('div', { class: 'scroll' }, el('table', { class: 'use' },
    el('thead', null, el('tr', null, el('th', { scope: 'col' }, 'Model'), ['Passed', 'Likely range', 'Tokens', 'Time', 'Cost'].map((h) => el('th', { scope: 'col', class: 'num' }, h)))),
    el('tbody', null, rows.map((s) => {
      const num = (v) => el('td', { class: 'num' }, v), some = s.judged > 0;
      return el('tr', null, el('th', { scope: 'row' }, names[s.variant]), num(some ? `${s.passed} of ${s.judged}` : 'none yet'), num(some ? `${percent(s.rate_from)} to ${percent(s.rate_to)}` : ''),
        num(some ? spreadOf(s.tokens, many) : ''), num(some ? spreadOf(s.seconds, (v) => Logic.lasted(v * 1000) || '0 s') : ''), num(!some ? '' : s.cost_usd ? spreadOf(s.cost_usd, dollars) : 'not known'));
    }))));
  const notes = (s) => [s.errors > 0 && `${plural(s.errors, 'attempt')} of ${names[s.variant]} say nothing, because the model or this computer failed.`, s.needed_person > 0 && `${names[s.variant]} wanted to do something ${s.needed_person === 1 ? 'once' : `${s.needed_person} times`} that only you can allow.`].filter(Boolean);
  return {
    title: 'Measurement', cls: 'roomy',
    load: seldom(() => call('evaluation/get', { run }), () => every),
    draw: ({ info, summary, attempts, pass_untouched: easy }) => {
      every = info.running ? 2000 : 30000;
      names = Object.fromEntries(info.variants.map((v) => [v.name, variantName(v)]));
      const all = summary.filter((s) => !s.task), wrong = attempts.filter((a) => OUTCOME_WORDS[a.outcome]);
      return [
        head('Measurement', info.running ? may('send_turns') && button('Stop', async () => { await call('evaluation/stop', { run }); await refresh(true); }, '', 'stop') : may('manage_config') && button('Delete', async () => {
          if (await ask({ title: 'Delete this measurement?', action: 'Delete', danger: true, body: el('p', null, 'Its results and the logs of its agents are gone for good.'), work: () => call('evaluation/delete', { run, idempotency_key: onceKey() }) })) location.hash = '#/measure';
        }, 'danger', 'delete')),
        el('p', { class: 'small quiet wrap' }, `${info.tasks.join(', ')}. ${info.running ? `${info.done} of ${info.runs} runs are done.` : `${info.done} of ${info.runs} runs, begun ${ago(info.started)}.`}`),
        info.problem && el('p', { class: 'problem wrap' }, info.problem),
        !info.running && !info.complete && !info.problem && el('p', { class: 'small bad' }, 'It was not finished, so it can look better or worse than it is.'),
        all.length ? table(all) : info.running && el('p', { class: 'quiet' }, 'It looks at the tests first.'),
        all.length > 0 && el('p', { class: 'small quiet' }, 'The true rate lies in the likely range in 95 of 100 measurements. Where the ranges of two models overlap much, more attempts are needed. Tokens, time and cost are those of a middle attempt.'),
        all.flatMap(notes).map((n) => el('p', { class: 'small quiet wrap' }, n)),
        easy.length > 0 && el('p', { class: 'small bad wrap' }, `The checks of ${easy.join(', ')} hold before anybody did anything, so passing says little.`),
        info.tasks.length > 1 && info.tasks.map((t) => [t, summary.filter((s) => s.task === t)]).filter(([, s]) => s.length).map(([t, s]) => el('details', { 'data-key': `s${t}` }, el('summary', null, t), table(s))),
        wrong.length > 0 && el('section', null, el('h2', null, 'What did not pass'), wrong.slice(0, 100).map((a) => el('details', { 'data-key': `a${a.task}/${a.variant}/${a.attempt}` }, el('summary', null, `${a.task}, ${names[a.variant]}, attempt ${a.attempt}: ${OUTCOME_WORDS[a.outcome]}`),
          el('div', { class: 'stack' }, a.outcome !== 'failed' && el('p', { class: 'wrap' }, a.reason), a.checks.filter((c) => !c.passed).map((c) => [el('h3', { class: 'wrap' }, c.name), el('pre', { tabIndex: 0 }, c.detail.trim() || 'It printed nothing.')]), a.figures.answer && [el('h3', null, 'What the agent said'), el('div', { class: 'says' }, rich(a.figures.answer))])))),
      ];
    },
  };
};
