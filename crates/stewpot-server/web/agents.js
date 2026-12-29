'use strict';
// Named agents, and starting work: a session, an agent.

// ------------------------------------------------------------------ forms for work that goes on by itself
const folderField = (workspaces, value) => [
  el('label', null, 'Folder on the computer that runs Stewpot', el('input', { name: 'workspace', required: true, value: value || workspaces[0] || '', list: 'folders', autocomplete: 'off' })),
  el('datalist', { id: 'folders' }, workspaces.map((w) => el('option', { value: w })))];
const pickField = (label, name, value, options, on) => el('label', null, label, el('select', { name, on }, options.map(([v, t]) => el('option', { value: v, selected: v === value }, t))));
const MODE_CHOICES = [['manual', 'Manual: ask before it changes anything'], ['plan', 'Plan: only read and plan'], ['auto', 'Auto: decide by itself, checked by a second model']];
const modeField = (value) => pickField('What it may do', 'mode', value, MODE_CHOICES.some(([m]) => m === value) ? MODE_CHOICES : [...MODE_CHOICES, [value, 'Dangerous: anything, without asking']]);
const modelField = (value, external = []) => el('label', null, 'Model ', el('span', { class: 'small quiet' }, 'empty for the usual one'), el('input', { name: 'model', value: value || '', placeholder: 'provider/model', autocomplete: 'off', ...(external.length && { list: 'external-agents' }) }),
  external.length > 0 && el('datalist', { id: 'external-agents' }, external.map((a) => el('option', { value: EXTERNAL_MODEL + a.name }, a.description))));
const numberOr = (v) => (v === '' || v === undefined ? undefined : Number(v));

// ------------------------------------------------------------------ team

function agentState(m) {
  if (m.state !== 'active') return { look: 'resting', text: m.state === 'paused' ? 'Paused' : 'Stopped' };
  if (m.activity === 'working') return { look: 'working', text: 'Working' };
  if (m.activity === 'waiting') return { look: 'waiting', text: m.waiting_for ? `Waiting for ${m.waiting_for}` : 'Waiting', hot: true };
  return { look: 'resting', text: 'Idle' };
}

/** The fields for limits per day. */
const limitFields = (daily, team) => {
  const midnight = new Date().setUTCHours(24, 0, 0, 0);
  const three = (d, of) => [
    el('label', null, 'Most US dollars a day', el('input', { type: 'number', name: `${of}cost`, min: '0.01', step: '0.01', value: d?.max_cost_usd ?? '' })),
    el('label', null, 'Most tokens a day', el('input', { type: 'number', name: `${of}tokens`, min: '1', step: '1', value: d?.max_tokens ?? '' })),
    el('label', null, 'Most tool calls a day', el('input', { type: 'number', name: `${of}actions`, min: '1', step: '1', value: d?.max_actions ?? '' })),
  ];
  return [
    ...three(daily, ''),
    team !== undefined && el('fieldset', { class: 'stack' }, el('legend', null, 'Together with everyone it leads'), ...three(team, 'team_')),
    el('p', { class: 'small quiet' }, `Leave empty for no limit. Its subagents count too, and the count starts again at ${new Date(midnight).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })} (${HERE}). For a model without a known price, use tokens: with a dollar limit it stops at once.`),
  ];
};
/** Names from a text field, or nothing when it is empty. */
const namesOf = (text) => { const all = text.split(/[\s,]+/).filter(Boolean); return all.length ? all : undefined; };
const limitsOf = (f, of = '') => { const d = { max_cost_usd: numberOr(f[`${of}cost`]), max_tokens: numberOr(f[`${of}tokens`]), max_actions: numberOr(f[`${of}actions`]) }; return d.max_cost_usd || d.max_tokens || d.max_actions ? d : undefined; };

async function newAgent() {
  const external = await externalAgents();
  const { workspaces, agents } = await places();
  await ask({
    title: 'New agent', action: 'Create agent',
    fields: [
      el('label', null, 'Name', el('input', { name: 'name', required: true, pattern: '[A-Za-z0-9_\\-]{1,64}', title: 'Letters, digits, - and _', autocomplete: 'off' })),
      el('label', null, 'What is it for?', el('textarea', { name: 'description', rows: 3 }), el('span', { class: 'small quiet' }, 'The agent reads this too.')),
      folderField(workspaces),
      modeField('manual'),
      el('details', null, el('summary', null, 'Model, lead and daily limits'), el('div', { class: 'stack' }, el('span'), modelField('', external), agents.length > 0 && pickField('Lead', 'lead', '', [['', 'You'], ...agents.map((a) => [a.spec.name, a.spec.name])]), limitFields())),
    ],
    work: async (f) => {
      await call('agent/create', {
        name: f.name, description: f.description, daily: limitsOf(f), lead: f.lead ? { agent: f.lead, destructive: false } : undefined,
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
    title: `Limits of ${name}`, action: 'Save limits',
    fields: [
      ...limitFields(spec.daily, spec.team_daily || null),
      ...[['May write to', 'peers'], ['Takes messages from', 'hears']].map(([label, of]) => el('label', null, label, el('input', { name: of, value: (spec[of] || []).join(', '), placeholder: spec[of] ? 'Nobody' : 'Everyone', autocomplete: 'off' }))),
      el('p', { class: 'small quiet' }, 'Names of agents and sessions, with commas between them, or * for everyone. You can always write to it yourself.'),
    ],
    // An empty list means nobody, and stays when its field is left empty.
    work: async (f) => { await call('agent/set_limits', { name, daily: limitsOf(f), team_daily: limitsOf(f, 'team_'), peers: namesOf(f.peers) || (spec.peers?.length === 0 ? [] : undefined), hears: namesOf(f.hears) || (spec.hears?.length === 0 ? [] : undefined) }); toast('Limits saved'); },
  });
  refresh(true);
};

const setJob = (name) => async () => {
  const { spec } = await call('agent/get', { name });
  await ask({
    title: `What ${name} is for`, action: 'Save',
    fields: [
      el('label', null, 'What is it for?', el('textarea', { name: 'description', rows: 3 }, spec.description || '')),
      el('label', null, 'Its instructions', el('textarea', { name: 'instructions', rows: 6 }, spec.session.system_prompt || '')),
      el('p', { class: 'small quiet' }, `It reads both from its next answer on. ${spec.session.credentials?.length ? `It may use these credentials: ${spec.session.credentials.join(', ')}. ` : ''}What it runs in the background ends.`),
    ],
    work: async (f) => { await call('agent/update', { name, description: f.description, instructions: f.instructions }); toast('Saved'); },
  });
  refresh(true);
};

const showVersions = (name) => async () => {
  const { versions } = await call('agent/versions', { name });
  const back = (v) => async () => { await call('agent/update', { name, version: v.version }); $('ask').close(); toast(`${name} is as it was in version ${v.version}`); refresh(true); };
  tell(`Versions of ${name}`, el('ul', { class: 'list' }, versions.reverse().map((v, i) => el('li', { class: 'entry' },
    el('div', { class: 'wrap' }, el('p', null, `Version ${v.version}`, el('span', { class: 'small quiet' }, ` ${new Date(v.created_at).toLocaleString()}${i ? '' : ', counts now'}`)),
      v.description && el('p', { class: 'small text' }, v.description), v.instructions && el('p', { class: 'small text' }, v.instructions),
      v.credentials?.length > 0 && el('p', { class: 'small quiet' }, `May use: ${v.credentials.join(', ')}`)),
    i > 0 && el('div', { class: 'row' }, button('Go back to it', back(v), '', `v${v.version}`))))));
  $('ask').classList.add('wide');
};

/** Who leads an agent: that one is asked first when it needs permission. */
const setLead = (m, members) => async () => {
  // Everybody it leads, over any number of steps, cannot lead it.
  const below = new Set([m.name]);
  for (let n = 0; n !== below.size;) { n = below.size; for (const x of members) if (below.has(x.lead)) below.add(x.name); }
  const { spec } = await call('agent/get', { name: m.name });
  await ask({
    title: `Who leads ${m.name}?`, action: 'Save',
    body: el('p', null, 'Its lead answers when it needs permission, and passes on to you what it may not decide.'),
    fields: [pickField('Lead', 'lead', spec.lead?.agent || '', [['', 'You'], ...members.filter((x) => !below.has(x.name)).map((x) => [x.name, x.name])]),
      el('label', { class: 'check' }, el('input', { type: 'checkbox', name: 'destructive', checked: !!spec.lead?.destructive }), el('span', null, 'The lead may allow what destroys or publishes something, too. Otherwise only you can.'))],
    work: async (f) => { await call('agent/set_lead', { name: m.name, lead: f.lead ? { agent: f.lead, destructive: !!f.destructive } : undefined }); toast(f.lead ? `${f.lead} leads ${m.name}` : `You lead ${m.name}`); },
  });
  refresh(true);
};
const stopAgent = (m, leads) => async () => {
  const f = await ask({ title: `Stop ${m.name}?`, action: 'Stop', danger: true, body: el('p', null, 'What it does now ends, and it does nothing until you resume it.'), fields: leads && el('label', { class: 'check' }, el('input', { type: 'checkbox', name: 'team' }), el('span', null, 'And everyone it leads')), work: (v) => call('agent/stop', { name: m.name, team: !!v.team }) });
  if (f) { toast(`Stopped ${m.name}`); refresh(true); }
};
const deleteAgent = (m) => async () => {
  const f = await ask({ title: `Delete ${m.name}?`, action: 'Delete', danger: true, body: el('p', null, 'The agent is gone, and with it its name and its limits. Nobody can write to it any more.'), work: () => call('agent/delete', { name: m.name }) });
  if (f) { toast(`Deleted ${m.name}`); refresh(true); }
};

const team = {
  title: 'Team',
  load: async () => {
    const [{ members }, { agents }] = await Promise.all([call('agent/team'), call('agent/list')]);
    const models = agents.map((a) => [a.spec.name, a.spec.session.model || '']);
    return { members, infos: Object.fromEntries(agents.map((a) => [a.spec.name, a])), external: Object.fromEntries(models.filter(([, m]) => m.startsWith(EXTERNAL_MODEL)).map(([n, m]) => [n, m.slice(EXTERNAL_MODEL.length)])) };
  },
  draw: ({ members, infos, external }) => {
    const limit = (d, what) => {
      if (!d) return false;
      const parts = [d.max_cost_usd && `$${d.max_cost_usd.toFixed(2)}`, d.max_tokens && cost({ input_tokens: d.max_tokens, output_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0 }), d.max_actions && `${d.max_actions} tool calls`].filter(Boolean);
      return parts.length > 0 && el('span', { class: 'quiet' }, `${what} ${parts.join(' or ')} a day`);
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
        el('div', { class: 'cost small' }, external[m.name] && !allTokens(m.usage) && !m.usage.cost_usd ? el('span', { class: 'quiet' }, 'use not known') : [el('strong', null, `${cost(m.today)} today`), ' ', el('span', { class: 'quiet' }, `${cost(m.usage)} in all`)], ' ', limit(infos[m.name]?.spec.daily, 'limit'),
          infos[m.name]?.spec.team_daily && el('p', null, `Team: ${cost(infos[m.name].team_today)} today, `, limit(infos[m.name].spec.team_daily, 'limit'))),
        el('div', { class: 'row' },
          may('send_turns') && button(step[0], set(m, step[1], false), '', `p${m.name}`),
          leads && may('send_turns') && button(`${step[0]} team`, set(m, step[1], true), '', `t${m.name}`),
          may('manage_config') && iconButton('more', `More for ${m.name}`, (e) => menu(e.currentTarget, { label: `More for ${m.name}`, rows: [knows('agent/update') && { label: 'What it is for', icon: 'edit', on: setJob(m.name) }, knows('agent/versions') && { label: 'Earlier versions', icon: 'back', on: showVersions(m.name) }, { label: 'Daily limits', icon: 'schedules', on: setLimits(m.name) }, { label: 'Who leads it', icon: 'team', on: setLead(m, members) }, m.state !== 'stopped' && { label: 'Stop', icon: 'stop', on: stopAgent(m, leads) }, { label: 'Delete', icon: 'trash', cls: 'bad', on: deleteAgent(m) }].filter(Boolean) })))));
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
      return [head('Team'), noModel(), el('div', { class: 'empty' }, el('h2', null, 'No agents yet'), el('p', null, 'An agent has a name, a job and its own session. It keeps what it learns, and others can write to it.'), usualModel !== null && may('manage_config') && el('div', { class: 'row' }, button('New agent', newAgent, 'main')))];
    }
    const count = (a) => active.filter((m) => m.activity === a).length;
    return [
      head('Team', active.length > 0 && may('send_turns') && button('Pause all', pauseAll), usualModel !== null && may('manage_config') && button('New agent', newAgent, 'main')),
      noModel(),
      el('p', { class: 'quiet' }, `${count('working')} working, ${count('waiting')} waiting, ${count('idle')} idle, ${members.length - active.length} paused or stopped`),
      el('br'),
      el('ul', { class: 'list' }, rows),
    ];
  },
};

