'use strict';
// Work at set times.

// ------------------------------------------------------------------ schedules
const { DAYS, UNITS, two, readWhen, writeWhen } = Logic;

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

/** The built-in tools a run can be held to, in words. */
const RUN_TOOLS = [['core.read', 'Read files'], ['core.search', 'Search files'], ['core.edit', 'Change files'], ['core.shell', 'Run commands'], ['core.agent', 'Start subagents'], ['core.artifact', 'Save artifacts'], ['core.memory_read', 'Look at memory'], ['core.memory_write', 'Change memory'], ['core.message', 'Write to other agents']];

/** The dialog for a new schedule, or to change the one of this name. */
async function editSchedule(name) {
  // Saving sends all of it, so it starts from what it is now and not from what the page showed.
  const [{ workspaces, agents }, all, external] = await Promise.all([places(), name && call('schedule/list'), externalAgents()]);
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
  // The service works the times out, as it will when it runs them.
  const next = el('div', { class: 'next-times', role: 'status' });
  let asked = 0, later;
  const preview = async () => {
    const form = next.closest('form'), mine = ++asked;
    if (!form || !knows('schedule/preview')) return;
    const f = Object.fromEntries(new FormData(form));
    try {
      const r = await call('schedule/preview', { when: writeWhen(f), time_zone: f.zone || HERE });
      if (mine === asked) next.replaceChildren(r.next.length ? el('p', { class: 'small' }, el('b', null, r.next.length > 1 ? 'Next times: ' : 'Runs: '), r.next.map(moment).join('; '), f.zone && f.zone !== HERE && ` (in your time zone, ${HERE})`) : el('p', { class: 'small bad' }, 'That time is over. It would never run.'));
    } catch (e) { if (mine === asked) next.replaceChildren(el('p', { class: 'small bad' }, e instanceof RangeError ? 'Choose a date and a time.' : e.message)); }
  };
  const soon = () => { clearTimeout(later); later = setTimeout(preview, 200); };
  const when = el('div', { class: 'stack when', on: { input: soon, change: soon } }, pickField('When', 'kind', now.kind, [['day', 'Every day'], ['weekdays', 'Monday to Friday'], ['week', 'Every week'], ['every', 'Again and again'], ['once', 'Once'], ['cron', 'Other times (cron)']], { change: (e) => pick(e.target.value) }), el('div', { class: 'when-parts' }, parts), next);
  soon();
  const known = RUN_TOOLS.map(([t]) => t), other = (old?.tools || []).filter((t) => !known.includes(t)), some = el('fieldset', { hidden: !old?.tools, disabled: !old?.tools }, RUN_TOOLS.map(([t, what]) => el('label', { class: 'check' }, el('input', { type: 'checkbox', name: `tool ${t}`, checked: old?.tools ? old.tools.includes(t) : t === 'core.read' || t === 'core.search' }), el('span', null, what))), other.length > 0 && el('p', { class: 'small quiet' }, `Also ${other.join(', ')}, which stay.`));
  const rules = [...(old?.allow || []), ...(old?.deny || [])].map((x) => x.id);
  const names = agents.map((a) => a.spec.name);
  const cost = el('label', null, 'Most dollars for a run', el('input', { name: 'cost', type: 'number', min: '0.01', step: 'any', value: old?.budgets?.max_cost_usd ?? '', placeholder: 'no limit' }));
  const most = el('label', null, 'Most tokens for a run', el('input', { name: 'tokens', type: 'number', min: '1', step: '1', value: old?.budgets?.max_tokens ?? '', placeholder: 'no limit' }));
  const totals = (resume) => { cost.hidden = most.hidden = !!resume; };
  totals(old?.resume);
  if (old?.resume && !names.includes(old.resume)) names.push(old.resume);
  await ask({
    title: old ? `Change ${old.name}` : 'New schedule', action: old ? 'Save changes' : 'Create schedule',
    fields: [
      !old && el('label', null, 'Name', el('input', { name: 'name', required: true, pattern: '[A-Za-z0-9._\\-]{1,64}', title: 'Letters, digits, - _ and .', autocomplete: 'off' })),
      el('label', null, 'What should it do?', el('textarea', { name: 'prompt', rows: 4, required: true, value: old?.prompt || '' }), el('span', { class: 'small quiet' }, 'Write down all it needs to know. Nobody may be there to ask.')),
      folderField(workspaces, old?.workspace),
      when,
      modeField(old?.mode || 'manual'),
      modelField(old?.model, external),
      el('details', null, el('summary', null, 'More choices'), el('div', { class: 'stack' }, el('span'),
        pickField('Where it works', 'resume', old?.resume || '', [['', 'In a new session each time'], ...names.map((n) => [n, `In the session of ${n}`])], { change: (e) => totals(e.target.value) }),
        pickField('Times that passed while Stewpot was off', 'missed', old?.missed || 'run_once', [['run_once', 'Run once for all of them'], ['run_all', 'Run for each'], ['skip', 'Leave them out']]),
        pickField('When the last run is still going', 'overlap', old?.overlap || 'skip', [['skip', 'Leave the new run out'], ['queue', 'Wait for it'], ['replace', 'Stop it']]),
        pickField('Tools it may use', 'tools', old?.tools ? 'some' : 'all', [['all', 'All of its tools'], ['some', 'Only these']], { change: (e) => { some.hidden = some.disabled = e.target.value === 'all'; } }), some,
        pickField('After it read untrusted content', 'untrusted', old?.after_untrusted || '', [['', 'As your settings say'], ['review', 'Check risky calls again'], ['ask', 'Ask you about each risky call'], ...(old?.after_untrusted === 'off' ? [['off', 'Nothing changes']] : [])]),
        cost, most,
        el('label', { class: 'check' }, el('input', { type: 'checkbox', name: 'review', checked: old?.review_all }), el('span', null, 'In auto mode, let the second model look at every call')),
        rules.length > 0 && el('p', { class: 'small quiet' }, `Its own rules stay: ${rules.join(', ')}.`),
        el('p', { class: 'small quiet' }, 'Without a limit here the budgets in the settings hold for each run. In the session of an agent all runs add up, so there only its daily limits count.'))),
    ],
    work: async (f) => {
      await call(old ? 'schedule/update' : 'schedule/create', {
        ...old, name: old ? old.name : f.name, prompt: f.prompt, workspace: f.workspace, when: writeWhen(f), time_zone: f.zone || HERE,
        mode: f.mode, missed: f.missed, overlap: f.overlap, resume: f.resume || undefined, model: f.model.trim() || undefined,
        tools: f.tools === 'some' ? [...known.filter((t) => f[`tool ${t}`]), ...other] : undefined, after_untrusted: f.untrusted || undefined, review_all: !!f.review,
        budgets: f.resume ? { max_wall_secs: old?.budgets?.max_wall_secs, max_steps_per_turn: old?.budgets?.max_steps_per_turn } : { ...old?.budgets, max_cost_usd: numberOr(f.cost), max_tokens: numberOr(f.tokens) },
      });
      toast(old ? `Changed ${old.name}` : `Created ${f.name}`);
    },
  });
  refresh(true);
}

/** What each run did, for a list that somebody opened: how it ended and what it cost, from its log. */
async function tellRuns(list) {
  for (const li of [...list.querySelectorAll('[data-run]')].slice(0, 20)) {
    const id = li.dataset.run, out = li.querySelector('.run-end');
    if (out.childNodes.length) continue;
    try {
      const info = await call('session/get', { session_id: id }), { events } = await call('events/read', { session_id: id, from_seq: Math.max(0, info.last_seq - 60) });
      const used = events.findLast((e) => e.type === 'usage.updated')?.total, end = events.findLast((e) => e.type === 'turn.finished');
      const how = info.state === 'waiting' ? 'waits for you' : info.state === 'running' ? 'still going' : end ? { end_turn: 'done', interrupted: 'stopped', budget: 'reached a limit', error: 'failed' }[end.reason] || end.reason : 'no end in the log';
      out.replaceChildren(el('span', { class: how === 'failed' ? 'bad' : how === 'waits for you' ? 'hot' : 'quiet' }, how), used ? el('span', { class: 'quiet' }, `, ${cost(used)}`) : '');
    } catch { out.append('its session is gone'); }
  }
}

const schedules = {
  title: 'Schedules',
  load: () => call('schedule/list'),
  draw: ({ schedules: all }) => {
    const allowed = may('manage_schedules');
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
    const one = ({ spec, next_fire: next, paused_at: paused, history, untrusted }) => el('li', { class: 'schedule' },
      el('div', { class: 'schedule-top' },
        icon(paused ? 'pause' : 'schedules'),
        el('div', { class: 'wrap' }, el('h2', null, spec.name), el('p', null, sayWhen(spec))),
        el('p', { class: `small ${paused ? '' : 'quiet'}` }, paused ? `Paused since ${moment(paused)}` : next ? `Next: ${moment(next)}` : 'Does not run again')),
      el('div', { class: 'schedule-rest' },
        el('p', { class: 'text' }, spec.prompt),
        untrusted && el('p', { class: 'small wrap' }, icon('untrusted', 'small-icon'), ` Untrusted content may be behind these words: ${untrusted.map(untrustedText).join('; ')}. Its runs are checked more strictly.`),
        el('p', { class: 'facts-line small quiet' }, el('span', { title: spec.workspace }, icon('folder', 'small-icon'), short(spec.workspace)), el('span', null, icon(spec.mode, 'small-icon'), modeName(spec.mode)), spec.model && el('span', null, icon('model', 'small-icon'), spec.model.startsWith(EXTERNAL_MODEL) ? spec.model.slice(EXTERNAL_MODEL.length) : modelName(spec.model)), spec.resume && el('span', null, icon('agents', 'small-icon'), `In the session of ${spec.resume}`), spec.tools && el('span', null, icon('tool', 'small-icon'), `Only ${spec.tools.map(toolName).join(', ')}`)),
        history.length > 0 ? el('details', { 'data-key': `h${spec.name}`, on: { toggle: (e) => { if (e.currentTarget.open) tellRuns(e.currentTarget); } } },
          el('summary', { class: 'small' }, `${plural(history.length, 'run')}, the last one `, ago(history[0].at), history[0].outcome !== 'ok' && el('span', { class: history[0].outcome === 'failed' ? 'bad' : 'quiet' }, `, ${outcome(history[0]).toLowerCase()}`)),
          el('ul', { class: 'runs' }, history.map((r) => el('li', { 'data-run': r.session_id || null }, el('span', null, moment(r.at)), el('span', { class: r.outcome === 'failed' ? 'bad' : null }, outcome(r)), el('span', { class: 'run-end small' }), r.session_id && el('a', { href: sessionLink(r.session_id), 'aria-label': `Session of the run at ${moment(r.at)}` }, 'Open session'))))) : el('p', { class: 'small quiet' }, 'Has not run yet'),
        allowed && el('div', { class: 'row' }, button([icon('play', 'small-icon'), 'Run now'], run(spec.name), 'slim', `r${spec.name}`), (paused || next) && (paused ? button([icon('again', 'small-icon'), 'Resume'], resume(spec.name), 'slim', `p${spec.name}`) : button([icon('pause', 'small-icon'), 'Pause'], pause(spec.name), 'slim', `p${spec.name}`)), button([icon('edit', 'small-icon'), 'Change'], () => editSchedule(spec.name), 'slim', `c${spec.name}`), button([icon('trash', 'small-icon'), 'Remove'], remove(spec.name), 'slim danger', `x${spec.name}`))));
    return [
      head('Schedules', allowed && all.length > 0 && button('New schedule', () => editSchedule(), 'main')),
      !allowed && [el('p', null, 'This browser may see schedules, not change them. If it was signed in a long time ago, sign it out under ', el('a', { href: '#/devices' }, 'Devices'), ' and sign in with a new link.'), el('br')],
      all.length ? [el('p', { class: 'quiet' }, `Times are in your time zone, ${HERE}, unless another is named.`), el('br'), el('ul', { class: 'list' }, all.map(one))]
        : el('div', { class: 'empty' }, el('h2', null, 'No schedules yet'), el('p', null, 'A schedule gives an agent work at set times, such as a report every morning.'), allowed && el('div', { class: 'row' }, button('New schedule', () => editSchedule(), 'main'))),
    ];
  },
};

