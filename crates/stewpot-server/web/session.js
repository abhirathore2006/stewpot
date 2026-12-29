'use strict';
// The screen of one session: its head, the conversation, and the message box. The panel is in panel.js.

// ------------------------------------------------------------------ running a session again
const notPutBack = new Map(); // session of a second run -> files that could not be put back

async function runAgain(info) {
  let params, plan;
  const first = await ask({
    title: 'Run it again', action: 'See what it may cost',
    body: el('p', null, 'The same requests go to a model once more, with what you change here. This session and your project stay as they are.'),
    fields: [
      el('label', null, 'Model ', el('span', { class: 'small quiet' }, `empty for the same one, ${info.model}`), el('input', { name: 'model', placeholder: 'provider/model', autocomplete: 'off' })),
      pickField('What it may do', 'mode', '', [['', 'The same as then'], ...MODE_CHOICES]),
      el('label', null, 'Add to its instructions', el('textarea', { name: 'instructions', rows: 2 })),
      el('details', null, el('summary', null, 'First request, files and limits'), el('div', { class: 'stack' }, el('span'),
        el('label', null, 'Another first request', el('textarea', { name: 'request', rows: 2 })),
        el('label', { class: 'check' }, el('input', { type: 'checkbox', name: 'record' }), el('span', null, 'Run nothing', el('span', { class: 'small quiet' }, 'Every call gets its answer from the first run. Else files and commands run again, in a copy and without network.'))),
        el('label', { class: 'check' }, el('input', { type: 'checkbox', name: 'current' }), el('span', null, 'Use the instructions, skills and memory of now')),
        el('label', null, 'Stop at this many US dollars', el('input', { type: 'number', name: 'cost', min: '0.01', step: '0.01', placeholder: '1' })),
        el('label', null, 'Stop at this many tokens', el('input', { type: 'number', name: 'tokens', min: '1', step: '1', placeholder: 'a million, or three times the first run' })))),
    ],
    work: async (f) => {
      params = {
        session_id: info.session_id, model: f.model.trim() || undefined, mode: f.mode || undefined, instructions: f.instructions.trim() || undefined, request: f.request.trim() || undefined,
        current_prompt: !!f.current, tools: f.record ? 'record' : 'copy', budgets: { max_cost_usd: numberOr(f.cost), max_tokens: numberOr(f.tokens) },
      };
      plan = await call('session/replay', { ...params, preview: true });
    },
  });
  if (!first) return;
  const { recorded: r, budgets: b } = plan, key = onceKey();
  let made;
  const f = await ask({
    title: 'Start this run?', action: 'Start the run',
    body: [
      el('dl', { class: 'facts' },
        el('div', null, el('dt', null, 'The first run took'), el('dd', { class: 'wrap' }, `${plural(r.turns, 'turn')}, ${tokens(allTokens(r.usage))}, ${dollars(r.usage.cost_usd)}, with ${r.model}`)),
        el('div', null, el('dt', null, 'This run stops at'), el('dd', { class: 'wrap' }, el('strong', null, `${dollars(b.max_cost_usd)} or ${tokens(b.max_tokens)}`), `, with ${params.model || info.model}`))),
      el('p', null, 'A call to the model that has begun is not cut off, so the run can go over by one call. The limit in dollars only holds if Stewpot knows the price of the model.'),
      el('p', { class: 'small quiet' }, 'Nobody is asked during the run. A call that would need you is refused and counted.'),
    ],
    work: async () => { made = await call('session/replay', { ...params, idempotency_key: key }); },
  });
  if (!f) return;
  if (made.left_out.length) notPutBack.set(made.session.session_id, made.left_out);
  location.hash = `#/session/${made.session.session_id}`;
}

const ENDED = { budget: 'a limit was reached', interrupted: 'it was stopped', error: 'of an error', rejected: 'a call was refused', paused: 'too many calls were refused', stuck: 'it went in circles' };

/** Both runs next to each other. Answers and calls are the words of models. */
function replayReport(r, info) {
  const time = (ms) => (ms < 60000 ? `${(ms / 1000).toFixed(1)} s` : `${Math.floor(ms / 60000)} min ${Math.round((ms % 60000) / 1000)} s`);
  const rows = [
    ['Model', (f) => f.model], ['Turns', (f) => f.turns], ['Steps', (f) => f.steps], ['Calls', (f) => f.calls], ['Refused', (f) => f.refused], ['Failed', (f) => f.failed],
    ['Tokens', (f) => tokens(allTokens(f.usage)).replace(' tokens', '')], ['Cost', (f) => dollars(f.usage.cost_usd).replace('cost ', '')], ['Time', (f) => time(f.duration_ms)],
  ];
  const both = (title, a, b, none) => el('div', { class: 'both' },
    [['First run', a], ['This run', b]].map(([name, text]) => el('div', null, el('h4', null, `${title}, ${name.toLowerCase()}`), text ? el('pre', { tabIndex: 0 }, text) : el('p', { class: 'quiet' }, none))));
  const callText = (c) => c && toolName(c).replace('|', ' ');
  const same = r.recorded.answer === r.replayed.answer, d = r.first_difference;
  return el('section', { class: 'report' },
    el('h2', null, 'The two runs'),
    r.reason !== 'finished' && el('p', { class: 'problem' }, `This run ended early, because ${ENDED[r.reason] || r.reason}.${r.turns_left ? ` ${plural(r.turns_left, 'request')} of the first run ${r.turns_left === 1 ? 'was' : 'were'} not sent.` : ''}`),
    el('table', null,
      el('thead', null, el('tr', null, el('td'), el('th', { scope: 'col' }, el('a', { href: `#/session/${r.of}` }, 'First run')), el('th', { scope: 'col' }, 'This run'))),
      el('tbody', null, rows.map(([name, of]) => el('tr', null, el('th', { scope: 'row' }, name), el('td', null, of(r.recorded)), el('td', null, of(r.replayed)))))),
    el('p', null, `${plural(r.same_calls, 'call is', 'calls are')} the same in both. In this run ${r.ran} ran and ${r.from_record} ${r.from_record === 1 ? 'was' : 'were'} answered from the first run.`),
    r.not_in_record.length > 0 && el('p', { class: 'wrap' }, `${plural(r.not_in_record.length, 'call was', 'calls were')} not made, because the first run has no answer to them: ${[...new Set(r.not_in_record)].map(toolName).join(', ')}.`),
    r.needed_person > 0 && el('p', null, `${plural(r.needed_person, 'call')} needed a person and ${r.needed_person === 1 ? 'was' : 'were'} refused.`),
    d && both(`Call ${d.call}, where they part`, callText(d.recorded), callText(d.replayed), 'No more calls.'),
    same ? el('p', null, 'The last answer is the same.') : both('Last answer', r.recorded.answer, r.replayed.answer, 'No answer.'),
    info.copy && el('p', null, el('a', { href: `#/copy/${info.copy.copy_id}` }, 'See how its files differ from the project')));
}


const STATE = { idle: 'Ready', running: 'Working', waiting: 'Waiting for you', closed: 'Closed' };
let view = null;

function sessionScreen(id) {
  const l = logOf(id);
  let info = sessionOf(id) || null, busy = info?.state === 'running' || info?.state === 'waiting', loading = true, list = null, prompts = [];
  const pending = new Map();
  const title = el('h1', { class: 'target' }, 'Session'), status = el('p', { class: 'sub' }), marks = el('span', { class: 'marks' });
  const parts = el('div', { class: 'parts', role: 'group', 'aria-label': 'Parts of the session' }, Object.entries(TABS).map(([k, t]) => el('a', { class: 'part', href: sessionLink(id, k), title: t, 'data-part': k }, icon(k), el('span', null, t))));
  const need = el('p', { class: 'problem', hidden: true }, 'No model is set up, so nothing answers here. ', el('a', { href: '#/new' }, 'How to set one up'));
  const talk = conversationView(id, { info: () => info, onFile: (path) => { location.hash = sessionLink(id, 'changes', path); }, offer: may('send_turns') && ((text) => { write.offer(text); toast('The page wrote this message. Read it before you send it.'); }) });
  const external = () => info?.external_agent;
  const change = async (method, params) => { await listen(id); info = await call(method, { session_id: id, ...params }); drawAll(); };

  const write = composer({
    key: id, placeholder: may('send_turns') ? 'Write a message. / for commands, @ for files' : '', session: () => (may('send_turns') ? id : null), busy: () => busy,
    mode: () => info?.mode || 'manual', model: () => info?.model || '',
    setMode: async (mode) => { await change('mode/set', { mode }); toast(`Mode: ${modeName(mode)}`); },
    setModel: async (model) => { await change('session/set_model', { model }); toast(busy ? `The next turn uses ${modelName(model)}` : `Model: ${modelName(model)}`); },
    second: () => may('change_mode') && knows('session/set_reviewer') && { now: info?.reviewer_model || '', choose: async (model) => { await change('session/set_reviewer', { model }); toast(`Second model: ${model ? modelName(model) : 'the usual one'}`); } },
    noModelWhy: () => (external() ? `The external agent ${external().name} works in this session, and it brings its own model. Start a new session to use another one.` : ''),
    stop: () => call('turn/interrupt', { session_id: id }),
    send, commands,
  });

  /** The commands made of a prompt that this session has. An older service has none. */
  async function learn() { prompts = info?.state !== 'closed' && knows('command/list') ? await call('command/list', { session_id: id }).then((r) => r.commands, () => []) : []; }
  async function send(text, attachments) {
    if (info?.state === 'closed') { info = await call('session/resume', { session_id: id }); await learn(); }
    await listen(id);
    const aside = text.match(/^\/btw\s+([^]+)$/);
    if (aside) {
      if (attachments?.length) throw new Error('A side question takes no files');
      // Nobody waits for it: the answer comes with the events.
      call('session/ask', { session_id: id, question: aside[1] }).catch((e) => toast(e.message));
      toast('Asked on the side');
      return;
    }
    const started = Logic.commandOf(text, prompts, commands().filter((c) => !c.prompt).map((c) => c.name));
    if (started) {
      if (busy) throw new Error('A command starts when the agent is done with what it does now');
      await call('turn/send', { session_id: id, attachments, ...started });
      talk.toEnd();
      return;
    }
    try {
      await call(busy ? 'turn/steer' : 'turn/send', { session_id: id, text, attachments });
    } catch (e) {
      if (busy || !/already running/.test(e.message)) throw e;
      await call('turn/steer', { session_id: id, text, attachments });
      busy = true;
    }
    if (busy) toast('It will read this at its next step');
    talk.toEnd();
  }
  function commands() {
    const tab = (k, label) => ({ name: k, label, icon: k, on: () => { location.hash = sessionLink(id, k); } });
    return [
      { name: 'new', label: 'Start a new session', icon: 'new', on: () => { location.hash = '#/new'; } },
      ...STRICT.filter((m) => m !== info?.mode).map((m) => ({ name: m, label: `Mode: ${MODES[m][1]}`, icon: m, on: async () => { if (m !== 'dangerous' || await sureDangerous()) await change('mode/set', { mode: m }); } })),
      ...(external() ? [] : [{ name: 'model', label: 'Choose another model', icon: 'model', on: () => write.node.querySelector('.pick-button.model').click() }]),
      ...(external() ? [] : [{ name: 'btw', label: 'Ask something on the side; the agent does not see it', icon: 'send', on: () => { write.box.value = '/btw '; write.box.dispatchEvent(new Event('input')); write.box.focus(); } }]),
      ...(busy ? [{ name: 'stop', label: 'Stop what it does now', icon: 'stop', on: () => call('turn/interrupt', { session_id: id }) }] : []),
      tab('changes', 'Review what changed, comment and commit'), tab('files', 'Look through the files'), tab('calls', 'Every call, with times and cost'), tab('agents', 'Subagents of this session'), tab('details', 'Folder, rules, tasks and options'),
      { name: 'rewind', label: 'Go back to before a change', icon: 'again', on: () => { location.hash = `#/rewind/${encodeURIComponent(id)}`; } },
      { name: 'fork', label: 'Go on in a second session', icon: 'agents', on: () => fork(info) },
      { name: 'rerun', label: 'Run it again with another model', icon: 'play', on: () => runAgain(info) },
      ...(knows('evaluation/add_task') && may('answer_approvals') ? [{ name: 'test', label: 'Make a test of it, to measure models with', icon: 'measure', on: () => makeTask(info) }] : []),
      { name: 'keys', label: 'Keys of this app', icon: 'keys', on: showKeys },
      ...prompts.map((c) => ({ name: c.name, label: Logic.commandAbout(c), icon: 'play', prompt: true, on: () => { write.box.value = `/${c.name} `; write.box.dispatchEvent(new Event('input')); write.box.focus(); } })),
    ];
  }

  let marksOf = '';
  function drawAll() {
    if (!info) return;
    title.textContent = clean(Logic.titleOf(info));
    title.title = title.textContent;
    const look = info.state === 'closed' ? 'closed' : pending.size && busy ? 'waiting' : busy ? 'running' : 'idle';
    status.replaceChildren(el('span', { class: `state ${look}` }, STATE[look]), el('span', { title: info.workspace }, icon('folder'), folder(info.workspace)), marks);
    const now = JSON.stringify([info.attempt, info.copy, info.parent, info.untrusted, info.external_agent, info.agent]);
    if (now !== marksOf) {
      marksOf = now;
      const mark = (text, tab, cls, about) => el('a', { class: `tag ${cls || ''}`, href: tab.startsWith('#') ? tab : sessionLink(id, tab), title: about }, text);
      marks.replaceChildren(...[
        info.agent && !Logic.isSub(info) && mark(info.agent, '#/team', '', 'The agent this session belongs to'),
        Logic.isSub(info) && mark('subagent', sessionLink(info.parent.session_id), '', 'Go to the session that started it'),
        info.parent?.kind === 'replay' && mark('second run', sessionLink(info.parent.session_id), '', 'Go to the first run'),
        info.external_agent && mark(info.external_agent.name, 'details', '', heldBy(info.external_agent)),
        info.attempt && mark(`attempt ${info.attempt.nth} of ${info.attempt.count}`, attemptsLink(info.attempt.attempts_id), '', 'See all attempts at this task side by side'),
        info.copy && mark('own copy', `#/copy/${encodeURIComponent(info.copy.copy_id)}`, '', 'Works in its own copy of the project'),
        info.untrusted?.length > 0 && mark('untrusted content', 'details', 'hot', 'It has read words that did not come from you. Risky actions are checked more strictly.'),
      ].filter(Boolean));
    }
    need.hidden = usualModel !== null;
    write.draw();
    write.full(Logic.contextOf(l.events, list?.models));
    // A page can ask while the agent does nothing. Other requests end with the turn.
    const tickets = may('answer_approvals') ? [...pending.values()].filter((e) => busy || e.cause === 'mcp_page').map((e) => (e.type === 'approval.requested' ? approvalTicket : questionTicket)({ ...e, requested_at: e.ts, agent: info.agent }, () => {})) : [];
    // Putting the same form back would take the keyboard away from it.
    if (tickets.length !== talk.open.children.length || tickets.some((t, i) => t !== talk.open.children[i])) talk.open.replaceChildren(...tickets);
    if (!screenIsPage()) document.title = `${waitingCount ? `(${waitingCount}) ` : ''}${title.textContent} - Stewpot`;
  }
  function follow(e) {
    switch (e.type) {
      case 'turn.started': busy = true; if (info) info.state = 'running'; break;
      case 'turn.finished': busy = false; for (const [k, p] of pending) if (p.cause !== 'mcp_page') pending.delete(k); if (info) info.state = 'idle'; break;
      case 'session.closed': busy = false; if (info) info.state = 'closed'; break;
      case 'mode.changed': if (info) info.mode = e.to; break;
      case 'approval.requested': case 'question.requested': pending.set(e.request_id, e); break;
      case 'tool.finished': for (const [k, p] of pending) if (p.call_id && p.call_id === e.call_id) pending.delete(k); break;
      case 'approval.resolved': pending.delete(e.request_id); approvalNodes.delete(e.request_id); break;
      case 'question.resolved': pending.delete(e.request_id); questionNodes.delete(e.request_id); break;
      default: return false;
    }
    return true;
  }
  const hear = (e) => {
    if (e.session_id !== id || loading) return;
    const news = follow(e) || ['usage.updated', 'context.untrusted'].includes(e.type);
    talk.add(e);
    if (news) drawAll();
  };
  ears.add(hear);

  /** A session also waits when a page asked and no turn runs. That is no work to stop or to add to. */
  const works = (i) => i.state === 'running' || (i.state === 'waiting' && (busy || ![...pending.values()].some((p) => p.cause === 'mcp_page')));
  async function load(all) {
    info = await call('session/get', { session_id: id });
    await readLog(id, all);
    if (view?.id !== id) return;
    pending.clear();
    loading = false;
    for (const e of l.events) follow(e);
    // A turn that was cut off has no end in the log.
    info = await call('session/get', { session_id: id });
    busy = works(info);
    talk.begin(l.events, { from: l.from, older: () => load(true) });
    talk.settle(busy);
    if (notPutBack.has(id)) talk.note(`Not put back to how it was before the first run: ${leftOutText(notPutBack.get(id))}`);
    drawAll();
    talk.toEnd();
    models().then((m) => { list = m; drawAll(); }).catch(() => {});
    learn();
    if ((busy || pending.size) && may('read_events')) await listen(id);
  }
  async function poll() {
    if (loading) { await load(); return; }
    if (l.live) return;
    const now = await call('session/get', { session_id: id });
    if (now.state === 'running' || now.state === 'waiting') {
      // What it waits for is in the events that come with this.
      await listen(id);
      info = await call('session/get', { session_id: id });
      busy = works(info);
      drawAll();
      return;
    }
    await catchUp(id);
  }

  const back = el('a', { class: 'icon-button only-phone', href: '#/sessions', 'aria-label': 'All sessions' }, icon('back'));
  const node = el('div', { class: 'session' }, el('header', { class: 'top' }, back, el('div', { class: 'names' }, title, status), parts), talk.node,
    el('div', { class: 'write' }, need, may('send_turns') ? write.node : el('p', { class: 'quiet' }, 'This browser may read this session, but not write to it.')));
  const ctx = { mention: (path) => write.put(`@${path}`), offer: may('send_turns') && ((command) => { write.offer(command); if (phone.matches) location.hash = sessionLink(id); }), began: () => poll().catch(() => {}) };
  const panel = sessionPanel(id, ctx);
  view = { id };
  $('screen').replaceChildren(node);
  drawAll();
  return {
    title: 'Session', id, poll, box: write.box, panel,
    show(tab, rest) { panel.show(tab, rest); for (const a of parts.children) { const on = a.dataset.part === tab; a.setAttribute('aria-current', String(on)); } document.body.dataset.at = TABS[tab] ? 'panel' : 'main'; },
    close() { ears.delete(hear); talk.close(); panel.close(); Dictation.drop(); view = null; },
  };
}
