'use strict';
// The conversation of a session. Logic.conversation makes turns from events, and this draws them.

/** What other events say, and how loud: `bad`, `loud` when it stays in sight, or neither. */
function noteOf(info) {
  const quiet = (text) => ({ text }), loud = (text, more) => ({ text, look: 'loud', more }), bad = (text) => ({ text, look: 'bad' });
  const NOTES = {
    'session.closed': () => loud('Session closed'),
    error: (e) => bad(e.message),
    'policy.decided': (e) => (e.source === 'reviewer' ? { text: `The second model ${{ approved: 'allowed it', rejected: 'blocked it', needs_user: 'asked you' }[e.decision] || e.decision}: ${e.reason}`, look: e.decision === 'rejected' ? 'bad' : '' } : e.decision === 'rejected' ? bad(`Blocked: ${e.reason}`) : null),
    'question.requested': (e) => loud(`${e.server ? asker(e)[1] : 'A tool'} asked you: ${e.question}`),
    'approval.resolved': (e) => {
      const by = e.timed_out ? 'Nobody answered in time' : e.decision === 'reject' ? `${e.by || 'You'} rejected it` : `${e.by || 'You'} allowed it${e.decision === 'allow_session' ? ' for this session' : ''}`;
      return e.timed_out ? loud(by) : quiet(e.reason ? `${by}: ${e.reason}` : by);
    },
    'question.resolved': (e) => quiet(e.by ? `${e.by} answered the question` : { accepted: 'You answered', declined: 'You declined', cancelled: 'The question was closed' }[e.answer] || 'Nobody answered the question'),
    'message.received': (e) => loud(`Message from ${e.from}: ${e.text}`),
    'subagent.started': (e) => ({ text: `Started subagent ${e.name}: ${firstLine(e.task)}`, more: { session: e.subagent } }),
    'subagent.finished': (e) => ({ text: `Subagent ${e.ok ? 'finished' : 'failed'}: ${firstLine(e.summary)}`, look: e.ok ? '' : 'bad', more: { session: e.subagent } }),
    'mode.changed': (e) => loud(`Mode changed from ${e.from} to ${e.to}`),
    'config.loaded': (e) => Logic.serverNote(e.server),
    'config.changed': (e) => (/^model: /.test(e.what) ? loud(`Model changed from ${e.what.slice(7)}`) : null),
    'lsp.diagnostics': (e) => { const text = lspText(e); return text && { text, look: e.errors.length ? 'bad' : '' }; },
    'instructions.loaded': (e) => quiet(`Follows ${e.path}${e.again ? ', which changed' : ''}`),
    'side_question.answered': (e) => (e.answer ? loud(`Asked on the side, and the agent does not see it: ${e.question}\n${e.answer}`) : bad(`No answer on the side: ${e.problem}`)),
    'checks.started': (e) => quiet(`Checking: ${e.names.join(', ')}`),
    'checks.finished': (e) => { const no = e.results.some((r) => r.outcome !== 'passed'); return e.when === 'done' || no ? { text: checksText(e), look: no ? 'bad' : e.results.length ? 'loud' : '' } : null; },
    'setup.started': (e) => quiet(`Setup of the copy: ${e.names.join(', ')}`),
    'setup.finished': (e) => ({ text: setupText(e), look: e.results.some((r) => r.outcome !== 'succeeded') ? 'bad' : '' }),
    'context.untrusted': (e) => {
      const i = info();
      if (i && !(i.untrusted || []).some((x) => x.kind === e.source.kind && x.name === e.source.name)) i.untrusted = [...(i.untrusted || []), e.source];
      return loud(`Read untrusted content: ${untrustedText(e.source)}.${{ review: ' Risky actions are checked more strictly now.', ask: ' You are asked about every risky action now.' }[e.after_untrusted] || ''}`);
    },
    'session.started': (e) => e.telemetry && loud(`The administrator of this computer has telemetry${e.telemetry.content ? ' with prompts, answers and what tools read and write' : ', without prompts or answers,'} sent to ${e.telemetry.host}.`),
    'network.refused': (e) => bad(`A command could not reach ${e.host}: closed by ${e.rule}.`),
    'checkpoint.created': (e) => e.not_kept?.length > 0 && quiet(`Changed, but going back does not cover it: ${leftOutText(e.not_kept)}`),
    'checkpoint.restored': (e) => loud(`Went back. ${e.files.length ? `${plural(e.files.length, 'file')} put back to how they were` : 'No file was changed'}${e.conflicts?.length ? `, ${plural(e.conflicts.length, 'file')} left alone` : ''}.${e.undo ? ' You can undo that under Details, Go back.' : ''}`),
    'workspace.conflict': (e) => bad(`${e.path}: ${e.detail}`),
    'copy.created': (e) => loud(`Works in its own copy of ${short(e.source)}.${e.left_out?.length ? ` Not in it: ${leftOutText(e.left_out)}` : ''}`),
    'branch.pushed': (e) => loud(`Pushed ${plural(e.commits, 'commit')} of ${e.branch} to ${e.repository} on ${e.server}, up to ${e.commit.slice(0, 10)}`),
    'pull_request.opened': (e) => loud(`Opened pull request ${e.number} on ${e.repository} at ${e.server}, ${e.branch} into ${e.base}${e.draft ? ', as a draft' : ''}`),
    'copy.applied': (e) => loud(`${plural(e.files.length, 'file')} brought back into the project${e.conflicts?.length ? `, ${plural(e.conflicts.length, 'file')} left alone` : ''}`),
    'copy.discarded': (e) => loud(e.unmerged ? 'The copy was discarded, with work that was not brought back' : 'The copy was discarded'),
    'replay.finished': (e) => loud('The run is over', { report: e.report }),
    'context.changed': (e) => loud(`You ${{ pinned: 'pinned', left_out: 'left out' }[e.state] || 'took back a choice about'} ${plural(e.seqs.length, 'part')} of the context`),
    'context.compacted': (e) => loud(`Earlier messages were summarised to make room, from ${tokens(e.before_tokens)} to ${tokens(e.after_tokens)}${e.problem ? `. The model wrote the summary: ${e.problem}` : ''}`),
    'budget.exceeded': (e) => bad(`Budget reached: ${e.budget}`),
    'timer.fired': (e) => loud(`Timer: ${e.note}`),
    'guardrail.checked': (e) => { const hit = e.results.filter((r) => !['passed', 'not_tried'].includes(r.outcome)); return hit.length > 0 && { text: hit.map((r) => `Guardrail ${r.name} ${{ reported: 'found something', hidden: 'hid a part', asked: 'had you asked', refused: 'refused it', failed: 'failed' }[r.outcome] || r.outcome}${r.why ? `: ${r.why}` : ''}`).join('. '), look: hit.some((r) => ['refused', 'failed'].includes(r.outcome)) ? 'bad' : '' }; },
    'ui.block': (e) => loud(e.fallback_text, { shows: { from: e.tool, blocks: e.format === 'stewpot.blocks' && Array.isArray(e.payload?.blocks) ? e.payload.blocks : null } }),
  };
  return (e) => NOTES[e.type]?.(e) || null;
}

const STEP_LOOK = { waiting: 'wait', running: 'run', ok: 'ok', task: 'ok', error: 'bad', timeout: 'bad', rejected: 'bad', cancelled: 'off', unknown: 'off' };
const PIECE = 200;

/** Draws the turns of one session into a column that scrolls. */
function conversationView(id, { info, onFile, offer }) {
  const talk = Logic.conversation(noteOf(info));
  const column = el('div', { class: 'column', role: 'log', 'aria-live': 'polite', 'aria-relevant': 'additions' });
  const open = el('div', { class: 'column tickets', 'aria-live': 'assertive' });
  const early = el('p', { class: 'early', hidden: true });
  const scroll = el('div', { class: 'scroller', tabIndex: -1, on: { scroll: () => { newest.hidden = atEnd(); } } }, early, column, open);
  const newest = el('button', { type: 'button', class: 'newest', hidden: true, on: { click: () => toEnd(true) } }, icon('latest'), 'Newest');
  const views = new Map(); // turn -> its nodes
  const nothing = el('p', { class: 'note' }, 'Nothing has happened here yet.');
  const pages = new Set();
  let dirty = new Set(), timer = 0;

  const atEnd = () => scroll.scrollHeight - scroll.scrollTop - scroll.clientHeight < 80;
  const toEnd = (smooth) => scroll.scrollTo({ top: scroll.scrollHeight, behavior: smooth && !matchMedia('(prefers-reduced-motion: reduce)').matches ? 'smooth' : 'instant' });
  // Code that is drawn later, and a panel that opens, change the height. Who was at the end stays there.
  let was = true;
  new ResizeObserver(() => { if (was) toEnd(); newest.hidden = atEnd(); }).observe(column);
  scroll.addEventListener('scroll', () => { was = atEnd(); }, { passive: true });

  const mine = (m) => el('div', { class: 'you' }, m.text && el('div', { class: 'text' }, m.text), Attach.shown(id, m.files));
  /** One line for a call, and what is in it once somebody opens it. */
  function stepNode(s) {
    if (s.kind === 'you') return { node: mine(s) };
    if (s.kind === 'says') return { node: el('div', { class: 'says between' }, rich(s.text)) };
    if (s.kind === 'note') {
      if (s.shows) return { node: el('div', { class: 'shown stack' }, s.shows.from && el('p', { class: 'small quiet' }, `From ${s.shows.from}`), ...(s.shows.blocks ? s.shows.blocks.map((b, i) => panelBlock(b, i, {})) : [el('p', { class: 'text' }, s.text)])) };
      if (s.report) return { node: replayReport(s.report, info()) };
      if (s.fold) return { node: el('details', { class: 'note' }, el('summary', null, s.fold), el('div', { class: 'text wrap' }, s.text)) };
      return { node: el('p', { class: `note text ${s.look || ''}` }, s.look === 'bad' && icon('warn'), el('span', null, s.text, s.session && [' ', el('a', { href: `#/session/${encodeURIComponent(s.session)}` }, 'Open it')])) };
    }
    const mark = el('span', { class: 'mark', 'aria-hidden': 'true' }), counts = el('span', { class: 'n' }), time = el('span', { class: 'n quiet' }), how = el('span', { class: 'how' }), live = el('pre', { class: 'live', hidden: true });
    const inside = el('div', { class: 'inside', hidden: true });
    let drawn = '';
    const show = () => {
      if (inside.hidden) return;
      const now = `${s.state} ${s.changes.length}`;
      if (now === drawn) return;
      drawn = now;
      const step = Code.step(s.event);
      s.changes.forEach(step.changed);
      if (s.output !== undefined) step.done(s.output, s.state === 'ok');
      step.draw();
      inside.replaceChildren(step.node, ...(s.output_ref ? [el('p', { class: 'small quiet wrap' }, `The output was long. All of it is in the session's scratch folder, as ${folder(s.output_ref)}.`)] : []));
    };
    const root = info()?.copy?.path || info()?.workspace;
    const line = el('button', { type: 'button', class: 'line', 'aria-expanded': 'false', on: { click: () => { inside.hidden = !inside.hidden; line.setAttribute('aria-expanded', String(!inside.hidden)); show(); } } },
      mark, el('strong', null, Logic.verbOf(s.tool)), el('span', { class: 'target' }, Logic.targetOf(s.tool, s.input, root)), counts, how, time);
    const place = el('div', { class: 'result-page', hidden: true }), node = el('div', { class: 'step' }, line, live, inside, place);
    let page = null;
    const closePage = () => { page?.close(); pages.delete(closePage); page = null; };
    /** The page that the MCP server has for this result. */
    async function openPage() {
      place.hidden = false;
      place.replaceChildren(el('p', { class: 'small quiet' }, 'Loading its page…'));
      const again = (text) => button(text, openPage, 'plain');
      try {
        const of = { session_id: id, call_id: s.id }, p = await call('mcp/page', of), whose = `the MCP server ${p.server}`;
        closePage();
        page = PageFrame.show({
          html: p.html, title: p.title, whose, offer: offer && ((t) => offer(clean(t).replace(/\p{Cf}/gu, '').slice(0, 4000))),
          call: async (name, given) => {
            if (!may('send_turns')) throw new Error('This browser may look at this, but do nothing here.');
            return (await call('mcp/page_call', { ...of, name, arguments: given })).result;
          },
        });
        pages.add(closePage);
        page.say('ui/notifications/tool-input', { arguments: p.arguments });
        page.say('ui/notifications/tool-result', p.result);
        place.replaceChildren(el('p', { class: 'small quiet' }, `${p.title}, a page from ${whose} `, button('Hide it', () => { closePage(); place.replaceChildren(again('Show its page')); }, 'plain')), page.node);
      } catch (e) { place.replaceChildren(el('p', { class: 'small quiet' }, `${e.message} `, again('Try again'))); }
    }
    const update = () => {
      // Those of results that come while somebody looks open by themselves.
      if (s.page && place.hidden) { if (s.fresh) openPage(); else { place.hidden = false; place.replaceChildren(button('Show its page', openPage, 'plain')); } }
      node.dataset.look = STEP_LOOK[s.state] || 'off';
      mark.replaceChildren(...({ bad: [icon('close')], wait: [icon('requests')] }[node.dataset.look] || []));
      counts.replaceChildren(...[plusMinus(s.plus, s.minus)].filter(Boolean));
      const word = s.state === 'ok' ? '' : s.state === 'waiting' ? 'not started' : s.state === 'running' ? 'running' : Logic.OUTCOMES[s.state] || s.state;
      how.textContent = clean([word, s.from, s.by].filter(Boolean).join(', '));
      time.textContent = s.ms ? lasted(s.ms) : '';
      live.hidden = !s.live;
      // The end of what it prints, which is what somebody waits for.
      live.textContent = s.live ? clean(s.live.split('\n').slice(-6).join('\n')) : '';
      show();
    };
    update();
    return { node, update };
  }

  function turnView(t) {
    const steps = new Map(), asked = el('div', { class: 'asked' }), list = el('div', { class: 'steps' }), answer = el('div', { class: 'says' }), files = el('div'), more = el('p', { class: 'more-steps', hidden: true });
    const label = el('span'), fold = el('button', { type: 'button', class: 'fold', 'aria-expanded': 'false', on: { click: () => { v.open = !v.open; draw(); } } }, icon('next'), label);
    const node = el('section', { class: 'turn' }, asked, el('div', { class: 'work' }, fold, list, more), answer, files);
    const v = { open: t.state === 'none', most: PIECE, node, dirty: new Set() };
    let shownAnswer = null, stream = null, shownFiles = '';
    const nodeOf = (s) => { if (!steps.has(s.key)) steps.set(s.key, stepNode(s)); return steps.get(s.key); };

    function draw() {
      if (asked.childElementCount !== t.asked.length) asked.replaceChildren(...t.asked.map(mine));
      const working = t.state === 'working';
      node.dataset.state = t.state;
      label.textContent = Logic.workText(t, Date.now());
      fold.hidden = !t.steps.length || t.state === 'none';
      fold.setAttribute('aria-expanded', String(v.open));
      const all = v.open ? t.steps : Logic.inSight(t), some = all.length > v.most ? all.slice(-v.most) : all;
      const want = some.map((s) => nodeOf(s).node);
      // Only what changed is touched, so that the keyboard stays where it is.
      const have = [...list.children];
      let same = 0;
      while (same < have.length && have[same] === want[same]) same++;
      if (same < have.length) { const keepers = new Set(want); have.slice(same).forEach((n) => { if (!keepers.has(n)) n.remove(); }); }
      want.forEach((n, i) => { if (list.children[i] !== n) list.insertBefore(n, list.children[i] || null); });
      for (const s of v.dirty) steps.get(s.key)?.update?.();
      v.dirty.clear();
      more.hidden = all.length <= v.most;
      if (!more.hidden) more.replaceChildren(`${plural(all.length - v.most, 'earlier step')} not shown. `, el('button', { type: 'button', class: 'plain', on: { click: () => { v.most += PIECE * 5; draw(); } } }, `Show ${Math.min(PIECE * 5, all.length - v.most)} more`));
      if (t.answer !== shownAnswer || t.streaming || stream) {
        if (t.streaming) {
          if (!stream) { stream = { node: el('div', { class: 'text' }), n: 0 }; answer.replaceChildren(stream.node); shownAnswer = undefined; }
          if (t.streaming.length > stream.n) { stream.node.append(clean(t.streaming.slice(stream.n))); stream.n = t.streaming.length; }
        } else {
          stream = null;
          shownAnswer = t.answer;
          answer.replaceChildren(...(t.answer ? rich(t.answer.text) : []));
        }
      }
      const now = working || !t.files.size ? '' : JSON.stringify([...t.files]);
      if (now !== shownFiles) {
        shownFiles = now;
        files.replaceChildren(...(now ? [changedFiles(t)] : []));
      }
    }
    function changedFiles(t) {
      const all = [...t.files], sum = all.reduce((n, [, c]) => ({ plus: n.plus + c.plus, minus: n.minus + c.minus }), { plus: 0, minus: 0 });
      const root = info()?.copy?.path || info()?.workspace || '', inside = (p) => (p.startsWith(`${root}/`) ? p.slice(root.length + 1) : p);
      const row = ([path, c]) => el('li', null, el('button', { type: 'button', on: { click: () => onFile(inside(path)) } }, icon('file'), el('span', { class: 'target' }, inside(path)), plusMinus(c.plus, c.minus)));
      const rest = el('ul', { hidden: true }, all.slice(5).map(row));
      return el('div', { class: 'changed' }, el('div', { class: 'changed-head' }, el('strong', null, `${plural(all.length, 'file')} changed`), plusMinus(sum.plus, sum.minus), el('button', { type: 'button', class: 'plain', on: { click: () => onFile('') } }, 'Review')),
        el('ul', null, all.slice(0, 5).map(row)), rest,
        all.length > 5 && el('button', { type: 'button', class: 'plain', on: { click: (e) => { rest.hidden = false; e.currentTarget.remove(); } } }, `Show ${all.length - 5} more`));
    }
    v.draw = draw;
    return v;
  }

  function viewOf(t) {
    if (!views.has(t)) {
      const v = turnView(t);
      views.set(t, v);
      nothing.remove();
      column.append(v.node);
    }
    return views.get(t);
  }

  function drawNow() {
    timer = 0;
    const follow = was;
    for (const t of dirty) viewOf(t).draw();
    dirty = new Set();
    if (follow) toEnd();
    newest.hidden = atEnd();
  }
  const later = () => { timer ||= requestAnimationFrame(drawNow); };

  /** An event that just happened. */
  function add(e) {
    const before = talk.turns.at(-1);
    talk.add(e);
    const t = talk.turns.at(-1), s = e.call_id && talk.calls.get(e.call_id);
    for (const x of [before, t]) if (x) dirty.add(x);
    if (s && e.type === 'tool.finished') s.fresh = true;
    if (s) { const of = talk.turns.findLast((x) => x.steps.includes(s)); if (of) { viewOf(of).dirty.add(s); dirty.add(of); } }
    later();
  }

  /** The log up to now. Turns are drawn from the newest up, so that the last words are there at once. */
  function begin(events, { from, older }) {
    talk.turns.length = 0;
    talk.calls.clear();
    views.clear();
    for (const close of [...pages]) close();
    column.replaceChildren();
    for (const e of events) talk.add(e);
    early.hidden = !from;
    if (from) early.replaceChildren(button('Show everything before this', older, 'plain'));
    if (!talk.turns.length) column.append(nothing);
    for (const t of talk.turns) viewOf(t).draw();
    was = true;
    toEnd();
  }

  // The time of a turn that goes on.
  const ticking = setInterval(() => { const t = talk.turns.at(-1); if (t?.state === 'working' && !document.hidden) { dirty.add(t); later(); } }, 1000);

  return {
    node: el('div', { class: 'talk' }, scroll, newest), open, talk, add, begin, toEnd, note: (text) => { column.append(el('p', { class: 'note' }, text)); },
    /** The turn has no end in the log when the program was stopped in the middle of it. */
    settle(busy) { const t = talk.turns.at(-1); if (t?.state === 'working' && !busy) { t.state = 'cut off'; dirty.add(t); later(); } },
    close() { clearInterval(ticking); for (const close of [...pages]) close(); },
  };
}
