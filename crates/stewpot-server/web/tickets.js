'use strict';
// Requests that wait for a person, as order tickets, and what sessions say about themselves in words.

const noModel = () => usualModel === null && el('section', { class: 'setup' },
  el('h2', null, 'Set up a model first'),
  el('p', null, 'Agents cannot answer without one. In a terminal on the computer that runs Stewpot, run the line for what you have:'),
  el('dl', null,
    [['A key from Anthropic', 'stewpot login anthropic'], ['A key from OpenAI', 'stewpot login openai'], ['A ChatGPT plan', 'stewpot login chatgpt']]
      .map(([what, line]) => el('div', null, el('dt', null, what), el('dd', null, el('pre', null, line))))),
  el('p', null, 'Then restart Stewpot, so that it finds the model:'),
  el('pre', null, 'stewpot service restart'),
  el('p', { class: 'small quiet' }, 'If you started it another way, for example in a container, stop it and start it again there. This page goes on by itself.'));


// ------------------------------------------------------------------ requests that wait for the owner
const asked = new Map(); // session -> { seq, questions }

async function openRequests() {
  const [{ approvals }, { sessions }] = await Promise.all([call('approval/list'), call('session/list')]);
  sessionsNow = sessions;
  const questions = [];
  for (const s of sessions.filter((s) => s.state === 'waiting')) {
    let known = asked.get(s.session_id);
    if (!known || known.seq !== s.last_seq) {
      const { events } = await call('events/read', { session_id: s.session_id, from_seq: Math.max(0, s.last_seq - 200) });
      const open = new Map();
      for (const e of events) {
        if (e.type === 'question.requested') open.set(e.request_id, { ...e, agent: s.agent });
        if (e.type === 'question.resolved') open.delete(e.request_id);
      }
      known = { seq: s.last_seq, questions: [...open.values()] };
      asked.set(s.session_id, known);
    }
    questions.push(...known.questions);
  }
  return { approvals, questions };
}

/** Where untrusted content came from, in words. */
const UNTRUSTED = {
  command: (n) => `a command (${n})`, mcp_server: (n) => `the MCP server ${n}`, client_tool: (n) => `the tool ${n}`, tool: (n) => `the tool ${n}`,
  event: (n) => `an event (${n})`, message: (n) => `a message from ${n}`, input: (n) => `turns written by ${n}`, skill: (n) => `the skill ${n}`,
  memory: (n) => `memory ${n}, saved after untrusted content was read`, file: (n) => `the file ${n}, changed after untrusted content was read`, session: (n) => `session ${n}, which had read some`,
  schedule: (n) => `the schedule ${n}, set up after untrusted content was read`, pull_request: (n) => `checks of the pull request ${n}`, agent: (n) => `the external agent ${n}`, plugin: (n) => `the plugin ${n}`,
};
/** How the project's checks ended, in the words that the terminal uses too. */
function checksText(e) {
  const told = (r) => {
    const took = `${r.duration_ms < 1000 ? 'under 1 s' : r.duration_ms < 120000 ? `${Math.floor(r.duration_ms / 1000)} s` : `${Math.floor(r.duration_ms / 60000)} min`}${r.failed_before ? ', as before the changes' : ''}`;
    return `${r.name} ${{ passed: `passed (${took})`, failed: `failed (${took})`, timeout: `did not end in time (${took})`, refused: `not run: ${r.note || 'a rule closes it'}`, cancelled: 'interrupted' }[r.outcome] || `could not run${r.note ? `: ${r.note}` : ''}`}`;
  };
  const files = e.definitions || [];
  return [
    e.results.length && `${{ edit: 'After a change', before: 'Before the first change' }[e.when] || 'Checked'}: ${e.results.map(told).join(', ')}`,
    e.not_checked && (e.results.length ? e.not_checked : `Not checked: ${e.not_checked}`),
    e.results.length && files.length && `This session changed what decides about the checks: ${files.slice(0, 5).join(', ')}${files.length > 5 ? ` and ${files.length - 5} more` : ''}`,
    e.going_on && 'The agent goes on',
  ].filter(Boolean).join('. ');
}
/** How the commands that prepare a copy ended, with the end of what a failed one printed. */
function setupText(e) {
  const told = (r) => {
    const took = `(${r.duration_ms < 1000 ? 'under 1 s' : r.duration_ms < 120000 ? `${Math.floor(r.duration_ms / 1000)} s` : `${Math.floor(r.duration_ms / 60000)} min`})`;
    const why = r.note ? `: ${r.note}` : '';
    return `${r.name} ${{ succeeded: `succeeded ${took}`, failed: `failed ${took}${why}`, timeout: `did not end in time ${took}${why}`, refused: `not run${why || ': a rule closes it'}`, cancelled: `interrupted${why}` }[r.outcome] || `could not run${why}`}`;
  };
  const cut = e.results.some((r) => r.outcome === 'cancelled');
  const goesOn = !cut && e.results.some((r) => r.outcome !== 'succeeded') ? '. The agent starts all the same, and was told' : '';
  const printed = e.results.filter((r) => r.output).map((r) => `\n${r.output.split('\n').slice(-10).join('\n')}`);
  const changed = e.changed || [], more = changed.length - 5 + (e.changed_more || 0);
  const files = changed.length ? `. It changed files of the project in the copy: ${changed.slice(0, 5).map((f) => (/^[\w./@+-]+$/.test(f) ? f : JSON.stringify(f))).join(', ')}${more > 0 ? ` and ${more} more` : ''}` : '';
  return `Setup of the copy: ${e.results.map(told).join(', ')}${files}${goesOn}${printed.join('')}`;
}
/** What a language server says about files that changed, in the words that the terminal uses too. */
function lspText(e) {
  const [first] = e.errors, n = e.errors.length + (e.more || 0);
  if (!first) return e.note ? `Language server ${e.server}: ${e.note}` : '';
  const what = n === 1 ? (e.unsure ? '1 error, perhaps not new' : '1 new error') : e.unsure ? `${n} errors, perhaps not all new` : `${n} new errors`;
  return `Language server ${e.server}: ${what}: ${first.path}:${first.line} ${firstLine(first.message).slice(0, 120)}${n > 1 ? ', and more' : ''}`;
}
const untrustedText = (s) => (UNTRUSTED[s.kind] || ((n) => n))(s.name);

/** Who asks a question: at the beginning of a sentence, and short. */
const asker = (q) => {
  const n = q.server || '';
  if (n.startsWith(EXTERNAL_MODEL)) return [`The external agent ${n.slice(EXTERNAL_MODEL.length)}`, n.slice(EXTERNAL_MODEL.length)];
  if (/^subagent( |$)/.test(n)) return [n === 'subagent' ? 'A subagent' : `The ${n}`, 'the subagent'];
  return [`The MCP server ${n}`, n || 'the server'];
};

const who = (r) => { const s = sessionOf(r.session_id); return el('a', { href: `#/session/${encodeURIComponent(r.session_id)}`, title: s ? Logic.titleOf(s) : null }, r.agent || (s ? `“${Logic.titleOf(s)}”` : 'A session')); };

/** Tickets of open requests. Kept, so that drawing the page again does not move what somebody reads. */
const approvalNodes = new Map();

/** The second half of a double click must not answer the ticket that moved up. */
let answeredAt = -Infinity;
function tooSoon() {
  const now = performance.now();
  if (now - answeredAt < 700) { toast('That was very quick for another request. Read it, and press again.'); return true; }
  answeredAt = now;
  return false;
}

const NO_ANSWER = 'This browser may see requests, not answer them.';
function approvalTicket(a, done) {
  // After a restart the same request can come again with another input.
  const key = a.request_id, kept = approvalNodes.get(key), of = JSON.stringify([a.reason, a.summary, a.input]);
  const when = a.requested_at ? `Asked ${ago(a.requested_at)}` : '';
  if (kept?.of === of) { kept.done = done; kept.when.textContent = when; Code.keepPlace(kept.node); return kept.node; }
  const mine = { of, done, when: el('p', { class: 'small quiet' }, when) };
  // A change of a file is shown as one. The answer names what was shown, and counts for nothing else.
  const change = Code.approval(a);
  const why = el('input', { type: 'text', maxlength: '2000', autocomplete: 'off', placeholder: 'If you reject: why, or what to do instead', 'aria-label': 'Why you reject it. The agent reads this' });
  const answer = (decision, said) => async () => {
    if (tooSoon()) return;
    try { await call('approval/respond', { session_id: a.session_id, request_id: key, decision, seen: change?.seen(), reason: decision === 'reject' && why.value.trim() || undefined }); } catch (e) { await change?.again(); throw e; }
    approvalNodes.delete(key);
    toast(said);
    mine.done();
  };
  const allow = [button('Allow once', answer('allow_once', 'Allowed once'), 'main', `o${key}`), button('Allow for this session', answer('allow_session', 'Allowed for this session'), 'plain', `s${key}`)];
  if (change) { for (const b of allow) b.disabled = true; change.ready.then(() => { for (const b of allow) b.disabled = false; }); }
  mine.node = el('article', { class: change ? 'ticket change-ticket' : 'ticket' },
    el('h2', { class: 'wrap' }, who(a), ` wants to ${{ 'core.shell': 'run a command', 'core.edit': 'change a file', 'core.read': 'read a file' }[a.tool] || `use ${toolName(a.tool)}`}`),
    el('pre', null, a.summary),
    a.reason && el('p', null, el('strong', null, 'Why you are asked: '), a.reason),
    a.lead && el('p', { class: 'small quiet' }, `${a.lead}, its lead agent, was asked too. The first answer counts.`),
    // A short command is all in its summary. Anything else is not.
    change ? change.node : Code.sent(a.input, `d${key}`, !(a.tool === 'core.shell' && Logic.isWhole(a.summary, a.input))),
    mine.when,
    !may('answer_approvals') ? el('p', { class: 'quiet' }, NO_ANSWER) : why,
    may('answer_approvals') && el('div', { class: 'row' }, allow[0], button('Reject', answer('reject', 'Rejected'), 'danger', `r${key}`), allow[1]));
  approvalNodes.set(key, mine);
  if (approvalNodes.size > 50) approvalNodes.delete(approvalNodes.keys().next().value);
  return mine.node;
}

const NAMES_ODD = 'This name is written with unusual letters. It can look like another one.';

/** Where one value of a form is filled in. Returns the node, and how to read it: undefined when left empty. */
function formField(f, key) {
  const name = f.title || f.name, start = f.default;
  const title = [name, !f.required && el('span', { class: 'quiet small' }, ' may be left empty')];
  const about = f.description && el('span', { class: 'small quiet text' }, f.description);
  const optionName = (o) => (o.title && o.title !== o.value ? `${o.title} (${o.value})` : o.value);
  if (f.kind === 'choices') {
    const boxes = f.options.map((o, i) => el('input', { type: 'checkbox', checked: (start || []).includes(o.value), 'data-key': `${key}-${i}` }));
    return {
      node: el('fieldset', null, el('legend', null, title), about, f.options.map((o, i) => el('label', { class: 'check' }, boxes[i], el('span', null, optionName(o))))),
      read: () => { const on = f.options.filter((o, i) => boxes[i].checked).map((o) => o.value); return on.length || f.required ? on : undefined; },
    };
  }
  if (f.kind === 'choice' || f.kind === 'boolean') {
    const all = f.kind === 'boolean' ? [{ name: 'Yes', value: true }, { name: 'No', value: false }] : f.options.map((o) => ({ name: optionName(o), value: o.value }));
    const s = el('select', { 'data-key': key, required: !!f.required }, el('option', { value: '' }, f.required ? 'Choose' : 'Leave it empty'), all.map((o, i) => el('option', { value: String(i) }, o.name)));
    const at = all.findIndex((o) => o.value === start);
    s.value = at < 0 ? '' : String(at);
    return { node: el('label', null, title, about, s), read: () => (s.value === '' ? undefined : all[Number(s.value)].value) };
  }
  const number = f.kind === 'number' || f.kind === 'integer';
  const type = number ? 'number' : { email: 'email', uri: 'url', date: 'date' }[f.format] || 'text';
  const input = el('input', { type, 'data-key': key, required: !!f.required, autocomplete: 'off', placeholder: f.format === 'date-time' ? '2026-12-31T18:00:00Z' : null });
  if (number) input.step = f.kind === 'integer' ? '1' : 'any';
  for (const [k, v] of Object.entries(number ? { min: f.min, max: f.max } : { minlength: f.min, maxlength: f.max })) if (v !== undefined) input.setAttribute(k, v);
  if (start !== undefined) input.value = start;
  return { node: el('label', null, title, about, input), read: () => (input.value.trim() === '' ? undefined : number ? Number(input.value) : input.value.trim()) };
}

/** Tickets of open questions. Kept, so that drawing the page again does not empty a form. */
const questionNodes = new Map();

/** A question of an MCP server or an agent. Everything in it is their words. */
function questionTicket(q, done) {
  const kept = questionNodes.get(q.request_id);
  // It is asked again when the lead agent leaves it to the user.
  if (kept) { kept.querySelector('.lead').hidden = !q.lead; return kept; }
  const key = q.request_id;
  const send = async (action, said, content) => {
    if (tooSoon()) return;
    await call('question/respond', { session_id: q.session_id, request_id: key, action, content });
    toast(said);
    done();
  };
  const fields = (q.fields || []).map((f, i) => ({ name: f.name, ...formField(f, `f${i}${key}`) }));
  const typed = (q.fields || []).some((f) => ['text', 'number', 'integer'].includes(f.kind));
  const no = [button('Decline', () => send('decline', 'Declined'), 'danger', `n${key}`), button('Close', () => send('cancel', 'Question closed'), 'plain', `x${key}`)];
  let answer;
  if (!may('answer_approvals')) answer = el('p', { class: 'quiet' }, NO_ANSWER);
  else if (q.url) {
    let u = null;
    try { u = new URL(q.url); } catch { /* cannot be opened */ }
    if (u && !/^https?:$/.test(u.protocol)) u = null;
    answer = [
      el('p', null, 'It wants you to open a page at ', el('strong', null, u ? u.host : 'an address that cannot be read')),
      u && /(^|\.)xn--/.test(u.hostname) && el('p', { class: 'problem' }, NAMES_ODD),
      el('pre', { class: 'address' }, q.url),
      el('div', { class: 'row' },
        // The browser opens it because of this click, and tells the page nothing about this one.
        u && el('a', { class: 'button main', href: u.href, target: '_blank', rel: 'noopener noreferrer', 'data-key': `o${key}`, on: { click: (e) => { if (performance.now() - answeredAt < 700) e.preventDefault(); send('accept', 'Page opened').catch((err) => toast(err.message)); } } }, 'Open this page'), no),
    ];
  } else {
    const submit = async (e) => {
      e.preventDefault();
      const b = e.submitter;
      if (b) b.disabled = true;
      const content = {};
      for (const f of fields) { const v = f.read(); if (v !== undefined) content[f.name] = v; }
      try { await send('accept', 'Answer sent', content); } catch (err) { toast(err.message); }
      if (b) b.disabled = false;
    };
    answer = el('form', { class: 'stack', on: { submit } }, fields.map((f) => f.node),
      typed && el('p', { class: 'small quiet' }, 'Do not type passwords, keys or codes here.'),
      el('div', { class: 'row' }, el('button', { type: 'submit', class: 'main', 'data-key': `y${key}` }, fields.length ? `Send to ${asker(q)[1]}` : 'Yes'), no));
  }
  const node = el('article', { class: 'ticket' },
    el('h2', null, `${asker(q)[0]} asks you`),
    el('p', { class: 'small quiet' }, 'In a call of ', who(q)),
    el('p', { class: 'small quiet lead', hidden: !q.lead }, `${q.lead}, its lead agent, was asked too. Your answer counts first.`),
    el('p', { class: 'text' }, q.question),
    answer);
  questionNodes.set(key, node);
  return node;
}

