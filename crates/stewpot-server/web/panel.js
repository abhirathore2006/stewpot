'use strict';
// The panel at the side of a session: Changes, Files, Calls, Agents, Plugins, Details.

const TABS = { changes: 'Changes', files: 'Files', calls: 'Calls', agents: 'Agents', plugins: 'Plugins', details: 'Details' };
const COPY_DOES = { create: 'new', replace: 'changed', remove: 'removed' };
const placeOf = (c) => (c.line ? `${c.path}, line ${c.line}${c.side === 'old' ? ' of the earlier text' : ''}` : c.path);
const sessionLink = (id, tab, rest) => `#/session/${encodeURIComponent(id)}${tab ? `/${tab}${rest ? `/${encodeURIComponent(rest)}` : ''}` : ''}`;

// ------------------------------------------------------------------ the frame
const MIN = 360;
function panelWidth(px) {
  const side = $('side').offsetWidth, most = innerWidth - side - 380;
  const w = Math.round(Math.max(MIN, Math.min(most, px)));
  document.documentElement.style.setProperty('--panel', `${w}px`);
  return w;
}
/** The line between conversation and panel: dragged, or moved with the arrow keys. */
function grip() {
  const now = () => $('panel').offsetWidth;
  const set = (w) => { const to = panelWidth(w); keep.set('panel.width', to); g.setAttribute('aria-valuenow', to); };
  const g = el('div', { class: 'grip', role: 'separator', tabIndex: 0, 'aria-orientation': 'vertical', 'aria-label': 'Width of the panel', 'aria-valuemin': MIN, on: {
    pointerdown: (e) => { g.setPointerCapture(e.pointerId); g.dataset.on = 'yes'; e.preventDefault(); },
    pointermove: (e) => { if (g.dataset.on) set(innerWidth - e.clientX); },
    pointerup: () => { delete g.dataset.on; },
    keydown: (e) => { const by = { ArrowLeft: 24, ArrowRight: -24 }[e.key]; if (by) { e.preventDefault(); set(now() + by); } },
    dblclick: () => set(innerWidth * 0.42),
  } });
  return g;
}

/** Shows one tab at a time. A tab is { node, tools, show(rest), poll(), close() }. */
function sessionPanel(id, ctx) {
  const box = $('panel'), body = el('div', { class: 'panel-body', id: 'panel-body', role: 'tabpanel', tabIndex: -1 }), tools = el('div', { class: 'row tools' });
  const tabs = el('div', { class: 'tabs', role: 'tablist', 'aria-label': 'Parts of the session', on: { keydown: tabKeys } });
  const wide = iconButton('wide', 'Wide view', () => { const on = !document.body.classList.contains('panel-wide'); document.body.classList.toggle('panel-wide', on); wide.setAttribute('aria-pressed', String(on)); }, 'only-wide');
  const back = el('a', { class: 'icon-button only-phone', href: sessionLink(id), 'aria-label': 'Back to the conversation' }, icon('back'));
  const shut = el('a', { class: 'icon-button not-phone', href: sessionLink(id), title: 'Close the panel', 'aria-label': 'Close the panel' }, icon('close'));
  let name = null, tab = null;
  box.replaceChildren(grip(), el('div', { class: 'panel-head' }, back, tabs, tools, wide, shut), body);
  const MAKE = { changes: () => changesTab(id, ctx), files: () => filesTab(id, ctx), calls: () => callsTab(id, ctx), agents: () => agentsTab(id, ctx), plugins: () => pluginsTab(id, ctx), details: () => detailsTab(id, ctx) };
  return {
    show(now, rest) {
      const open = !!TABS[now];
      if (box.hidden === open) makeRoom(open);
      box.hidden = !open;
      document.body.classList.toggle('with-panel', open);
      if (!open) { tab?.close?.(); tab = name = null; body.replaceChildren(); document.body.classList.remove('panel-wide'); return; }
      panelWidth(keep.get('panel.width', Math.round(innerWidth * 0.42)));
      if (now !== name) {
        tab?.close?.();
        name = now;
        tab = MAKE[now]();
        body.replaceChildren(tab.node);
        body.scrollTop = 0;
        tools.replaceChildren(...(tab.tools || []));
        body.setAttribute('aria-label', TABS[now]);
        const kept = document.activeElement?.closest?.('.tabs') === tabs;
        tabs.replaceChildren(...Object.entries(TABS).map(([k, t]) => el('button', { type: 'button', role: 'tab', 'aria-selected': String(k === now), 'aria-controls': 'panel-body', tabIndex: k === now ? 0 : -1, on: { click: () => { location.hash = sessionLink(id, k); } } }, t)));
        const on = tabs.querySelector('[aria-selected=true]');
        if (kept) on?.focus();
        // Not all of them fit on a phone.
        requestAnimationFrame(() => on?.scrollIntoView({ block: 'nearest', inline: 'center' }));
      }
      tab.show?.(rest || '');
    },
    get name() { return name; },
    poll: () => tab?.poll?.(),
    close() { tab?.close?.(); if (!box.hidden) makeRoom(false); box.hidden = true; box.replaceChildren(); document.body.classList.remove('with-panel', 'panel-wide'); },
  };
}

/** Loads something for a tab and draws it again when it changed, with the same parts open. */
function drawn(node, load, draw) {
  let was = '', closed = false;
  const again = async (force) => {
    let d;
    try { d = await load(force); } catch (e) { if (!was) node.replaceChildren(el('p', { class: 'problem' }, e.message)); else toast(e.message); return; }
    const now = JSON.stringify(d);
    if (closed || (now === was && !force)) return;
    was = now;
    const key = node.contains(document.activeElement) ? document.activeElement.dataset.key : null;
    const open = new Map([...node.querySelectorAll('details[data-key]')].map((x) => [x.dataset.key, x.open])), y = node.parentElement?.scrollTop;
    node.replaceChildren(...[draw(d)].flat(Infinity).filter(Boolean));
    for (const x of node.querySelectorAll('details[data-key]')) if (open.has(x.dataset.key)) x.open = open.get(x.dataset.key);
    if (key) [...node.querySelectorAll('[data-key]')].find((n) => n.dataset.key === key)?.focus({ preventScroll: true });
    if (y) node.parentElement.scrollTop = y;
  };
  node.replaceChildren(el('p', { class: 'quiet' }, 'Loading…'));
  again();
  return { again, close: () => { closed = true; } };
}

// ------------------------------------------------------------------ push, pull request, checks
/** Show what goes where, and do it after a yes. `kept` is what somebody wrote before it had to be shown again. */
async function pushDialog(id, pull, kept, after) {
  const would = await post('/session/push/preview', { session_id: id, pull, ...kept });
  let done, anew;
  const fact = (name, ...value) => el('div', null, el('dt', null, name), el('dd', { class: 'wrap' }, value));
  const f = await ask({
    title: pull ? 'Push and open a pull request?' : 'Push?', action: pull ? 'Push and open' : 'Push', danger: would.warnings.length > 0, wide: true,
    body: [
      kept && el('p', { class: 'hot', role: 'status' }, 'Nothing was pushed yet. What goes, or what to know about it, is different now.'),
      el('dl', { class: 'facts-list' },
        fact('To', el('strong', null, would.repository), ` on ${would.server}`, el('br'), el('code', { class: 'small' }, would.address)),
        fact('Branch', el('strong', null, would.branch), would.new && ', which is new there'),
        fact('With', would.programs.join(' and '), el('span', { class: 'small quiet' }, el('br'), 'with your own sign-in. Hooks do not run, and nothing is forced.'))),
      el('h3', null, would.commits.length ? `${plural(would.commits.length, 'commit')} that it does not have` : 'Its commits are all there already'),
      would.commits.length > 0 && el('ul', { class: 'list goes', tabIndex: 0, 'aria-label': 'Commits that go' }, would.commits.map((c) => el('li', null, el('span', { class: 'wrap' }, c.subject), el('span', { class: 'small quiet wrap' }, el('code', null, c.commit.slice(0, 10)), ` by ${c.author}`)))),
      would.warnings.length > 0 && el('ul', { class: 'lost' }, would.warnings.map((w) => el('li', { class: 'wrap' }, w))),
    ],
    fields: [
      pull && [
        el('label', null, 'Title', el('input', { name: 'title', required: true, maxLength: 250, value: kept?.title ?? would.title })),
        el('label', null, 'Text ', el('span', { class: 'small quiet' }, 'optional'), el('textarea', { name: 'text', rows: 5, maxLength: 60000, value: kept?.text ?? would.text })),
        el('label', null, 'For the branch ', el('span', { class: 'small quiet' }, would.in_pull === would.commits.length ? '' : `with ${plural(would.in_pull, 'commit')} in all`), el('input', { name: 'base', required: true, value: would.base, spellcheck: false, autocapitalize: 'off' })),
        el('label', { class: 'check' }, el('input', { type: 'checkbox', name: 'draft', checked: !!kept?.draft }), el('span', null, 'As a draft')),
      ],
      would.warnings.length > 0 && el('label', { class: 'check' }, el('input', { type: 'checkbox', name: 'yes', required: true }), el('span', null, 'Push it all the same')),
    ],
    work: async (v) => {
      const p = pull ? { title: v.title, text: v.text, base: v.base.trim(), draft: !!v.draft } : {};
      // Another branch has other commits, and a key can be in the new words: that is shown before it goes.
      if (pull) {
        const now = await post('/session/push/preview', { session_id: id, pull, ...p });
        if (now.state !== would.state || now.warnings.join() !== would.warnings.join()) { anew = p; return; }
      }
      done = await post('/session/push', { session_id: id, pull, ...p, state: would.state, confirmed: !!v.yes });
    },
  });
  if (anew) { await pushDialog(id, pull, anew, after); return; }
  if (!f) return;
  const link = done.pull?.link || done.link, said = done.pull ? `Opened pull request ${done.pull.number}` : `Pushed ${done.branch} to ${done.to}`;
  if (link || done.problem) tell(said, done.problem && el('p', { class: 'wrap' }, done.problem), link && el('p', null, !done.pull && 'The server says: ', outLink(link, link)));
  else toast(said);
  after();
}
const outLink = (href, text) => el('a', { class: 'wrap', href, target: '_blank', rel: 'noopener noreferrer' }, text);
const CHECK_LOOK = { failed: ['Failed', 'warn', 'bad'], running: ['Running', 'schedules', ''], cancelled: ['Cancelled', 'close', 'quiet'], passed: ['Passed', 'check', 'good'], skipped: ['Skipped', 'next', 'quiet'] };

/** The pull request of the branch, asked for only when somebody opens this. */
function pullPart(id, ctx) {
  const inside = el('div', { class: 'pull', 'aria-live': 'polite' });
  let shown = false;
  const look = async () => {
    if (!shown) inside.replaceChildren(el('p', { class: 'quiet' }, 'Asking GitHub…'));
    let s;
    try { s = await post('/session/checks', { session_id: id }); } catch (e) { inside.replaceChildren(el('p', { class: 'wrap' }, e.message), el('div', { class: 'row' }, button('Try again', look))); return; }
    shown = true;
    const again = button('Look again', look, '', 'look'), p = s.pull, failed = s.checks.filter((c) => c.state === 'failed');
    inside.replaceChildren(...(p ? [
      el('p', { class: 'wrap' }, p.link ? outLink(p.link, `${p.title}`) : p.title, ` number ${p.number} `, el('span', { class: 'tag' }, p.state)),
      el('p', { class: 'small quiet wrap' }, `${p.branch} into ${p.base}, ${s.repository} on ${s.server}`),
      s.other && el('p', { class: 'small' }, 'The branch here has another commit than the pull request.'),
      s.checks.length ? el('ul', { class: 'list checks' }, s.checks.map((c) => { const [word, sign, look] = CHECK_LOOK[c.state]; return el('li', { class: 'entry' }, el('span', { class: 'wrap' }, c.link ? outLink(c.link, c.name) : c.name), el('span', { class: `small check-state ${look}` }, icon(sign, 'small-icon'), word)); })) : el('p', { class: 'small quiet' }, 'It has no checks yet.'),
      s.more && el('p', { class: 'small quiet' }, 'There are more checks than these.'),
    ] : [el('p', { class: 'wrap' }, `There is no pull request for ${s.branch} on ${s.repository}.`)]).filter(Boolean),
    el('div', { class: 'row' }, failed.length > 0 && may('send_turns') && button('Give the failed checks to the agent', () => give(failed), 'main', 'give'), again, el('span', { class: 'small quiet' }, s.age ? `Asked ${s.age} s ago` : 'Asked just now')));
  };
  const give = async (failed) => {
    const f = await ask({
      title: `Give the agent ${plural(failed.length, 'failed check')}?`, action: 'Send',
      body: [el('p', null, 'It gets your words, and after them the name of each check and the end of its log, as text that somebody else wrote. The session counts as one that read untrusted content.'), failed.length > 5 && el('p', null, 'The first five have their logs with them.')],
      fields: el('label', null, 'What it should do', el('textarea', { name: 'text', rows: 3, required: true, maxLength: 10000, value: 'Please find out why these checks fail, and fix it.' })),
      work: (v) => post('/session/checks/send', { session_id: id, text: v.text }),
    });
    if (f) { ctx.began(); if (phone.matches) location.hash = sessionLink(id); }
  };
  const node = el('details', { class: 'said-all', 'data-key': 'pull', on: { toggle: () => { if (node.open && !shown) look(); } } }, el('summary', null, 'Pull request and checks'), inside);
  return { node, again: () => { shown = false; if (node.open) look(); } };
}

// ------------------------------------------------------------------ changes
function changesTab(id, ctx) {
  const node = el('div', { class: 'changes' }), chosen = new Set(); // files to commit
  let last = null, wanted = '', most = 100, timer = 0, bodies = new Map();
  const load = async () => {
    const d = await call('review/get', { session_id: id });
    last = d;
    return d;
  };
  const view = drawn(node, load, draw);
  const again = () => view.again(true);
  const pulls = pullPart(id, ctx);
  const push = (pull) => pushDialog(id, pull, null, pulls.again);
  const pushes = (e) => { menu(e.currentTarget, { label: 'Push', rows: [
    { label: 'Push the branch', about: 'Shows the commits first.', icon: 'send', on: () => push(false) },
    { label: 'Push and open a pull request', about: 'At GitHub, with its program gh.', icon: 'link', on: () => push(true) }] }); };

  const commit = async () => {
    const files = [...chosen], would = await post('/session/commit/preview', { session_id: id, files });
    const left = would.left_out.length > 0 && el('div', null, el('h3', null, 'Not in this commit'), pathList(would.left_out.map((x) => `${x.path} (${x.why})`), 'Not in this commit'));
    if (!would.files.length) { tell('None of these can be committed', left); return; }
    let done;
    const f = await ask({
      title: `Commit ${plural(would.files.length, 'file')}?`, action: 'Commit', danger: would.warnings.length > 0, wide: true,
      body: [
        el('p', { class: 'wrap' }, 'On the branch ', el('strong', null, would.branch), `, by ${would.author}.${would.first ? ' This is the first commit of the branch.' : ''}`),
        el('p', { class: 'small quiet' }, 'Compared with the last commit. Hooks of the repository do not run, and the commit is not signed. Nothing leaves this computer.'),
        el('ul', { class: 'list' }, would.files.map((x) => {
          const inside = el('div');
          const show = (e) => { if (e.currentTarget.open && !inside.childNodes.length) inside.append(Code.diff({ path: x.path, text: x.diff })); };
          return el('li', null, el('details', { open: would.files.length < 4, on: { toggle: show } }, el('summary', null, el('span', { class: 'wrap' }, x.path), ' ', el('span', { class: 'small quiet' }, COPY_DOES[x.action]), x.note && el('span', { class: 'small bad wrap' }, ` Not only this session: ${x.note}`)), inside));
        })),
        left,
        would.warnings.length > 0 && el('ul', { class: 'lost' }, would.warnings.map((w) => el('li', { class: 'wrap' }, w))),
      ],
      fields: [
        el('label', null, 'Message', el('textarea', { name: 'message', rows: 3, required: true, maxLength: 10000, value: would.message })),
        would.warnings.length > 0 && el('label', { class: 'check' }, el('input', { type: 'checkbox', name: 'yes', required: true }), el('span', null, 'Commit it all the same')),
      ],
      work: async (v) => { done = await post('/session/commit', { session_id: id, files, message: v.message, state: would.state, confirmed: !!v.yes }); },
    });
    if (f) {
      chosen.clear();
      const text = `Committed ${done.commit.slice(0, 10)} on ${done.branch}`;
      if (done.problem || done.careful || done.commands.length) {
        tell(text, [
          done.problem && el('p', null, done.problem),
          done.careful && el('p', { class: 'wrap' }, done.careful),
          done.can_push && [el('p', { class: 'wrap' }, 'It is on this computer only.'),
            el('div', { class: 'row' }, [['Push…', false], done.can_pull && ['Push and open a pull request…', true]].filter(Boolean).map(([label, pull]) => button(label, () => { $('ask').close(); return push(pull); }, pull ? 'main' : '')))],
          done.commands.length > 0 && el('details', { open: !done.can_push }, el('summary', null, 'Push it yourself'), el('p', { class: 'wrap' }, `To send it to ${done.to || 'origin'} with your own sign-in and hooks, run this in the project’s folder:`),
            done.commands.map((c) => Code.block(c, { lang: 'sh' }))),
        ]);
      } else toast(text);
    }
    await again();
  };
  const write = async (x, side, line, c) => {
    const key = onceKey();
    const f = await ask({
      title: c ? 'Change the comment' : 'Comment', action: c ? 'Save' : 'Add comment',
      body: el('p', { class: 'wrap' }, c ? placeOf(c) : line ? placeOf({ path: x.path, side, line }) : x.path),
      fields: [
        // From the button of a file, for whoever cannot or does not want to press a line number.
        !c && !line && [el('label', null, 'Line ', el('span', { class: 'small quiet' }, 'empty for the whole file'), el('input', { name: 'line', type: 'number', min: 1, step: 1 })),
          el('label', { class: 'check' }, el('input', { name: 'old', type: 'checkbox' }), el('span', null, 'The line is in the earlier text'))],
        el('label', null, 'Comment', el('textarea', { name: 'text', rows: 4, required: true, maxLength: 10000, value: c?.text || '' })),
      ],
      work: (v) => call('review/comment', c ? { session_id: id, comment_id: c.comment_id, text: v.text, idempotency_key: key }
        : { session_id: id, path: x.path, state: x.state, side: side || (v.old ? 'old' : 'new'), line: line || (v.line ? +v.line : undefined), text: v.text, idempotency_key: key }),
    });
    if (f) await again();
  };
  const send = (d) => async () => {
    const old = d.comments.filter((c) => c.outdated).length, key = onceKey();
    const f = await ask({
      title: `Send ${plural(d.comments.length, 'comment')}?`, action: 'Send',
      body: [el('p', null, 'The agent gets them together, as one message from you, with the file, the number and the text of each line.'),
        old > 0 && el('p', null, `${old === 1 ? 'The file of one of them' : `The files of ${old} of them`} changed since. The agent is told that the line is from before.`)],
      fields: el('label', null, 'Something to say first ', el('span', { class: 'small quiet' }, 'optional'), el('textarea', { name: 'text', rows: 3, maxLength: 10000 })),
      work: (v) => call('review/send', { session_id: id, text: v.text || undefined, idempotency_key: key }),
    });
    if (f) { ctx.began(); await again(); if (phone.matches) location.hash = sessionLink(id); }
  };

  function draw(d) {
    const go = button('', commit, '', 'commit');
    const count = () => { go.textContent = chosen.size ? `Commit ${plural(chosen.size, 'file')}` : 'Commit'; go.disabled = !chosen.size; };
    for (const f of chosen) if (!d.files.some((x) => x.path === f)) chosen.delete(f);
    count();
    const rowsOf = new Map(d.files.map((x) => [x.path, Code.parse(x.diff)])), size = (x) => rowsOf.get(x.path).reduce((n, r) => ({ plus: n.plus + (r.k === '+'), minus: n.minus + (r.k === '-') }), { plus: 0, minus: 0 });
    const sum = d.files.map(size).reduce((n, c) => ({ plus: n.plus + c.plus, minus: n.minus + c.minus }), { plus: 0, minus: 0 });
    const can = may('send_turns') && !d.copy_id;
    let budget = 600; // lines that are open from the start
    bodies = new Map();
    const row = (x) => {
      const box = can && el('input', { type: 'checkbox', checked: chosen.has(x.path), title: 'Take it into the commit', 'aria-label': `Commit ${x.path}`, 'data-key': `p${x.path}`, on: { change: () => { if (box.checked) chosen.add(x.path); else chosen.delete(x.path); count(); }, click: (e) => e.stopPropagation() } });
      const mine = d.comments.filter((c) => c.path === x.path), n = size(x), rows = rowsOf.get(x.path);
      const talk = may('send_turns') && {
        on: (side, line) => { write(x, side, line).catch((e) => toast(e.message)); },
        // One on a file that changed since may belong to another line now, so it is only in the list.
        under: (side, line) => mine.filter((c) => !c.outdated && c.line === line && (c.side || 'new') === side).map((c) => el('div', { class: 'said-here' }, c.text)),
      };
      const inside = el('div', { class: 'file-body' });
      // Drawn when somebody looks: there can be thousands.
      const show = () => {
        if (!det.open || inside.childNodes.length) return;
        inside.append(...[x.hidden && el('p', { class: 'small about' }, 'Some values are hidden, with a mark in their place.'), rows.some((r) => r.k === '+' || r.k === '-') ? Code.diff({ path: x.path, text: x.diff, rows, talk, flow: node.parentElement }) : el('p', { class: 'small quiet about' }, x.diff.trim() ? `Too large to show, or not text: ${x.diff.trim()}` : 'Nothing to show: the file is empty, or not text.')].filter(Boolean));
      };
      const open = budget > 0;
      budget -= rows.length;
      const dir = x.path.includes('/') ? x.path.slice(0, x.path.lastIndexOf('/') + 1) : '';
      const det = el('details', { class: 'file', open, 'data-key': `f${x.path}`, on: { toggle: show } },
        el('summary', null, icon('next', 'turns'), box, el('span', { class: 'file-name', title: x.path }, el('span', { class: 'quiet dir' }, dir), el('b', null, folder(x.path))), x.action !== 'replace' && el('span', { class: 'tag' }, COPY_DOES[x.action]), mine.length > 0 && el('span', { class: 'tag' }, plural(mine.length, 'comment')), plusMinus(n.plus, n.minus),
          el('span', { class: 'row file-tools', on: { click: (e) => e.preventDefault() } }, may('send_turns') && iconButton('comment', `Comment on ${x.path}`, () => write(x), '', `c${x.path}`), iconButton('copy', 'Copy the changes', () => Code.copyText(x.diff), '', `k${x.path}`))),
        x.note && el('p', { class: 'small bad wrap about' }, `Not only this session: ${x.note}`), inside);
      bodies.set(x.path, det);
      return det;
    };
    const said = (c) => el('li', { class: 'entry' },
      el('div', { class: 'wrap' }, el('p', { class: 'small quiet wrap' }, placeOf(c)), c.quote?.trim() && el('p', { class: 'small wrap' }, el('code', null, c.quote)), el('p', { class: 'text' }, c.text),
        c.outdated && el('p', { class: 'small bad' }, 'The file changed since, so this line may be somewhere else now, or gone.')),
      may('send_turns') && el('div', { class: 'row' }, iconButton('edit', 'Edit', () => write(null, null, null, c), '', `e${c.comment_id}`),
        iconButton('trash', 'Remove', async () => { await call('review/uncomment', { session_id: id, comment_id: c.comment_id }); await again(); }, '', `r${c.comment_id}`)));
    const leaf = (f) => el('li', null, el('button', { type: 'button', class: 'leaf', 'data-key': `t${f.path}`, on: { click: () => { location.hash = sessionLink(id, 'changes', f.path); show(f.path); } } }, icon('file'), el('span', { class: 'target' }, f.name), plusMinus(size({ path: f.path }).plus, size({ path: f.path }).minus)));
    const branch = (t) => el('ul', { class: 'tree' }, t.folders.map((f) => el('li', null, el('span', { class: 'leaf folder' }, icon('folder'), f.name), branch(f))), t.files.map(leaf));
    const share = can && button('Push', pushes, '', 'push');
    if (!d.files.length) return [can && el('div', { class: 'changes-top' }, el('span'), el('div', { class: 'row' }, share)), can && pulls.node, d.comments.length > 0 && el('ul', { class: 'list' }, d.comments.map(said)), empty('No changes', d.left_out.length ? 'Nothing that can be shown is changed. See below for what is not covered.' : 'No file differs from how it was before this session.'), notCovered(d.left_out)];
    queueMicrotask(() => { if (wanted) show(wanted); });
    return [
      el('div', { class: 'changes-top' },
        el('p', null, el('strong', null, plural(d.files.length, 'file')), ' ', plusMinus(sum.plus, sum.minus), ' ', d.copy_id ? el('span', { class: 'quiet small' }, 'in ', el('a', { href: `#/copy/${encodeURIComponent(d.copy_id)}` }, 'its own copy')) : null),
        el('div', { class: 'row' }, choice('Layout', [['one', 'One column'], ['split', 'Side by side']], Code.split ? 'split' : 'one', (v) => { Code.setSplit(v === 'split'); node.querySelectorAll('.choice.two-ways button').forEach((b, i) => b.setAttribute('aria-pressed', String((i === 1) === Code.split))); if (v === 'split' && node.clientWidth < 760) toast('Side by side shows when the panel is wide enough. Drag its edge, or use Wide view.'); }, 'two-ways not-phone'),
          d.copy_id ? el('a', { class: 'button', href: `#/copy/${encodeURIComponent(d.copy_id)}` }, 'Bring back') : can && [go, share],
          d.comments.length > 0 && may('send_turns') && button(`Send ${plural(d.comments.length, 'comment')}`, send(d), 'main', 'send'))),
      can && pulls.node,
      d.comments.length > 0 && el('details', { class: 'said-all', open: true, 'data-key': 'comments' }, el('summary', null, 'Comments not sent yet'), el('ul', { class: 'list' }, d.comments.map(said))),
      el('div', { class: 'changes-in' },
        d.files.length > 1 && el('details', { class: 'files-of', open: d.files.length < 13 && !phone.matches, 'data-key': 'tree' }, el('summary', null, 'All files'), branch(Logic.tree(d.files.map((x) => x.path)))),
        el('div', { class: 'files-all' }, may('send_turns') && el('p', { class: 'small quiet' }, 'Press a line number to comment on it.'), d.files.slice(0, most).map(row),
          d.files.length > most && button(`Show all ${d.files.length} files`, () => { most = Infinity; return again(); }, '', 'all'), notCovered(d.left_out))),
    ];
  }
  function show(path) {
    wanted = path;
    if (!path || !last) return;
    let det = bodies.get(path);
    if (!det && last.files.some((f) => f.path === path) && most !== Infinity) { most = Infinity; again(); return; }
    if (!det) return;
    det.open = true;
    det.scrollIntoView({ block: 'start' });
    wanted = '';
  }
  const hear = (e) => { if (e.session_id === id && ['file.changed', 'turn.finished', 'checkpoint.restored', 'copy.applied'].includes(e.type)) { clearTimeout(timer); timer = setTimeout(() => view.again(), 800); } };
  ears.add(hear);
  return { node, show, tools: [iconButton('again', 'Compare again', again)], close() { ears.delete(hear); clearTimeout(timer); view.close(); } };
}

// ------------------------------------------------------------------ files
function filesTab(id, ctx) {
  const node = el('div', { class: 'files' }), side = el('div', { class: 'files-side' }), viewer = el('div', { class: 'files-view' });
  if (!knows('file/list') || !may('send_turns')) { node.append(empty('Files are not shown here', 'This browser may read the conversation, but not the files of the project.')); return { node }; }
  const root = el('ul', { class: 'tree', role: 'tree', 'aria-label': 'Files of the project' }), found = el('ul', { class: 'tree', hidden: true });
  const input = el('input', { type: 'search', placeholder: 'Find a file by name', 'aria-label': 'Find a file by name', autocomplete: 'off', spellcheck: false, on: { input: find } });
  const open = new Set(), folders = new Map(); // folder -> its list
  let changed = new Map(), now = null, asking = 0;
  side.append(input, found, root);
  node.append(side, viewer);

  const join = (a, b) => (a ? `${a}/${b}` : b);
  const list = (path) => { if (!folders.has(path)) folders.set(path, call('file/list', { session_id: id, path }).catch((e) => { folders.delete(path); throw e; })); return folders.get(path); };
  const inChanged = (path) => [...changed.keys()].some((f) => f.startsWith(`${path}/`));
  const mark = (path, isFolder) => { const c = isFolder ? inChanged(path) : changed.get(path); return c && el('span', { class: 'changed-mark', title: isFolder ? 'Holds files that this session changed' : `This session ${{ create: 'made it', remove: 'removed it' }[c] || 'changed it'}` }, isFolder ? '' : { create: 'new', remove: 'gone' }[c] || 'changed'); };
  const file = (path, name) => el('li', { role: 'none' }, el('button', { type: 'button', role: 'treeitem', class: 'leaf', 'aria-current': path === now ? 'true' : null, 'data-path': path, on: { click: () => { location.hash = sessionLink(id, 'files', path); } } }, icon('file'), el('span', { class: 'target' }, name), mark(path)));

  function branch(path, name) {
    const inside = el('ul', { role: 'group', hidden: true });
    const btn = el('button', { type: 'button', role: 'treeitem', class: 'leaf folder', 'aria-expanded': 'false', 'data-path': path, on: { click: press(() => set(inside.hidden)) } }, icon('next', 'turns'), icon('folder'), el('span', { class: 'target' }, name), mark(path, true));
    const set = async (on) => {
      if (on) open.add(path); else open.delete(path);
      if (on) await fillIn(inside, path);
      inside.hidden = !on;
      btn.setAttribute('aria-expanded', String(on));
    };
    if (open.has(path)) set(true).catch(() => {});
    return el('li', { role: 'none' }, btn, inside);
  }
  async function fillIn(ul, path) {
    const d = await list(path);
    ul.replaceChildren(...d.entries.map((x) => (x.kind === 'folder' ? branch(join(path, x.name), x.name) : x.kind === 'file' ? file(join(path, x.name), x.name) : el('li', { role: 'none' }, el('span', { class: 'leaf quiet', title: x.kind === 'link' ? 'A link. It is not followed here.' : 'Not a file' }, icon(x.kind === 'link' ? 'link' : 'file'), el('span', { class: 'target' }, x.name))))),
      ...(d.more ? [el('li', { class: 'small quiet leaf' }, `and ${plural(d.more, 'more', 'more')}. Find them by name.`)] : []), ...(!d.entries.length ? [el('li', { class: 'small quiet leaf' }, 'Empty')] : []));
  }
  async function find() {
    const q = input.value.trim(), mine = ++asking;
    found.hidden = !q;
    root.hidden = !!q;
    if (!q) return;
    await new Promise((r) => setTimeout(r, 150));
    if (mine !== asking) return;
    try {
      const r = await call('file/find', { session_id: id, query: q });
      if (mine !== asking) return;
      found.replaceChildren(...r.paths.map((p) => { const li = file(p, folder(p)); li.firstChild.append(el('span', { class: 'quiet small target' }, p.includes('/') ? p.slice(0, p.lastIndexOf('/')) : '')); return li; }),
        ...(!r.paths.length ? [el('li', { class: 'small quiet leaf' }, 'No file of this name')] : !r.complete ? [el('li', { class: 'small quiet leaf' }, 'There may be more. The project is large.')] : []));
    } catch (e) { found.replaceChildren(el('li', { class: 'bad small leaf' }, e.message)); }
  }
  async function look(path) {
    now = path || null;
    node.classList.toggle('one-file', !!path);
    for (const b of side.querySelectorAll('[data-path]')) b.setAttribute('aria-current', String(b.dataset.path === path));
    if (!path) { viewer.replaceChildren(el('p', { class: 'quiet none' }, 'Choose a file to read it.')); return; }
    const crumbs = path.split('/');
    const bar = el('div', { class: 'file-bar' }, el('a', { class: 'icon-button back-to-tree', href: sessionLink(id, 'files'), 'aria-label': 'All files' }, icon('back')), el('span', { class: 'file-name', title: path }, el('span', { class: 'quiet dir' }, crumbs.slice(0, -1).map((c) => `${c}/`).join('')), el('b', null, crumbs.at(-1))),
      changed.has(path) && el('a', { class: 'small', href: sessionLink(id, 'changes', path) }, 'See its changes'), iconButton('add', 'Put its name into the message', () => { ctx.mention(path); }));
    viewer.replaceChildren(bar, el('p', { class: 'quiet about' }, 'Loading…'));
    let d;
    try { d = await call('file/read', { session_id: id, path }); } catch (e) { d = { why: e.message }; }
    if (now !== path) return;
    const none = d.content === undefined || d.content === null;
    viewer.replaceChildren(bar, ...[d.hidden && el('p', { class: 'small about' }, 'Some values are hidden, with a mark in their place, as your settings say.'),
      none ? el('p', { class: 'about' }, `This file cannot be shown here: ${d.why || 'it is not text'}.${d.size ? ` It has ${size(d.size)}.` : ''}`) : d.content === '' ? el('p', { class: 'quiet about' }, 'This file is empty.') : Code.block(d.content, { lang: Code.langOf(path), name: size(d.size), first: 1, label: path, flow: node.parentElement })].filter(Boolean));
  }
  const readChanges = async () => {
    const d = await call('review/get', { session_id: id }).catch(() => null);
    if (d) changed = new Map(d.files.map((f) => [f.path, f.action]));
  };
  const all = async () => { folders.clear(); await readChanges(); await fillIn(root, ''); };
  all().catch((e) => root.replaceChildren(el('li', { class: 'problem' }, e.message)));
  root.addEventListener('keydown', (e) => {
    const all = [...root.querySelectorAll('[role=treeitem]')].filter((b) => b.offsetParent), i = all.indexOf(document.activeElement), b = all[i];
    if (!b) return;
    const to = { ArrowDown: i + 1, ArrowUp: i - 1, Home: 0, End: all.length - 1 }[e.key];
    if (to !== undefined) { e.preventDefault(); all[to]?.focus(); return; }
    const isOpen = b.getAttribute('aria-expanded');
    if ((e.key === 'ArrowRight' && isOpen === 'false') || (e.key === 'ArrowLeft' && isOpen === 'true')) { e.preventDefault(); b.click(); }
    else if (e.key === 'ArrowLeft') { e.preventDefault(); b.closest('ul[role=group]')?.previousElementSibling?.focus(); }
  });
  return { node, tools: [iconButton('again', 'Read the folders again', async () => { await all(); await look(now); })], show: (path) => { if (path !== now) look(path).catch((e) => toast(e.message)); } };
}

// ------------------------------------------------------------------ agents
/** What the log of its session says of a subagent: its task, and how it ended. */
function agentsTab(id) {
  const node = el('div', { class: 'agents' });
  const load = async () => {
    const { sessions } = await call('session/list');
    sessionsNow = sessions;
    const below = belowOf(id), parents = [...new Set(below.map((s) => s.parent.session_id))];
    await Promise.all([...new Set([...parents, ...below.map((s) => s.session_id)])].map(async (s) => { await readLog(s, parents.includes(s)); await catchUp(s); }));
    const depth = (s) => (s.parent?.session_id === id ? 0 : 1 + depth(sessionOf(s.parent?.session_id) || {}));
    return below.sort((a, b) => a.created_at.localeCompare(b.created_at)).map((s) => {
      const { begun, over } = Logic.lastWork(logOf(s.parent.session_id).events, s.session_id);
      const own = logOf(s.session_id).events, used = own.findLast((e) => e.type === 'usage.updated')?.total, calls = own.filter((e) => e.type === 'tool.requested').length;
      const last = own.findLast((e) => e.type === 'tool.requested');
      return { s, depth: Math.min(depth(s), 4), name: begun?.name && begun.name !== 'subagent' ? begun.name : firstLine(begun?.task) || Logic.titleOf(s), task: begun?.name && begun.name !== 'subagent' ? begun.task : '', ok: over?.ok, summary: over?.summary, used, calls, ms: begun && over ? Date.parse(over.ts) - Date.parse(begun.ts) : null, since: begun?.ts, last: !over && last ? `${Logic.verbOf(last.tool)} ${Logic.targetOf(last.tool, last.input, s.workspace)}` : '' };
    });
  };
  const view = drawn(node, load, (all) => (all.length ? [
    el('p', { class: 'quiet small' }, `${plural(all.length, 'subagent')}, ${all.filter((a) => a.ok === undefined && ['running', 'waiting'].includes(a.s.state)).length} at work`),
    el('ul', { class: 'list' }, all.map((a) => {
      const going = a.ok === undefined && ['running', 'waiting'].includes(a.s.state), look = a.s.state === 'waiting' ? 'waiting' : going ? 'working' : 'resting';
      const word = a.s.state === 'waiting' ? 'Waiting for you' : going ? 'Working' : a.ok === true ? 'Finished' : a.ok === false ? 'Failed' : 'Not running';
      const li = el('li', { class: 'subagent' }, pot(look), el('div', { class: 'wrap' }, el('h3', null, el('a', { href: sessionLink(a.s.session_id), 'data-key': a.s.session_id }, a.name)),
        el('p', { class: `small ${a.s.state === 'waiting' ? 'hot' : a.ok === false ? 'bad' : 'quiet'}` }, [word, going ? lasting(a.since).trim() : a.ms ? `after ${lasted(a.ms)}` : ''].filter(Boolean).join(' ')),
        a.last && el('p', { class: 'small target' }, a.last), a.task && el('p', { class: 'small clamp' }, a.task),
        el('p', { class: 'small quiet' }, [modelName(a.s.model), plural(a.calls, 'call'), a.used && cost(a.used)].filter(Boolean).join(', ')),
        a.summary && el('details', { class: 'small', 'data-key': `s${a.s.session_id}` }, el('summary', null, 'What it reported'), el('div', { class: 'says' }, rich(a.summary)))));
      li.style.setProperty('--depth', a.depth);
      return li;
    })),
  ] : empty('No subagents', 'When the agent gives a part of the work to another one, you can follow it here.')));
  return { node, poll: () => view.again(), close: () => view.close() };
}

// ------------------------------------------------------------------ details
const MASK_WORDS = { ask: 'you are asked about every risky action', review: 'risky actions are checked more strictly', off: 'nothing changes' };
function detailsTab(id, ctx) {
  const node = el('div', { class: 'details' });
  const get = (method, params) => (knows(method) ? call(method, params).catch(() => null) : Promise.resolve(null));
  const slow = seldom(async () => { const [policy, own, config, tools] = await Promise.all([get('policy/get', { session_id: id }), may('manage_config') ? get('config/get', { session_id: id }) : null, get('config/explain', { session_id: id }), get('tool/list', { session_id: id })]); return { policy, own, config, tools: tools?.tools?.map((t) => t.name) }; });
  const load = async (force) => {
    const [info, tasks, timers, rest, context] = await Promise.all([call('session/get', { session_id: id }), get('task/list', { session_id: id }), get('timer/list', { session_id: id }), slow(force), get('context/get', { session_id: id })]);
    await readLog(id);
    const ev = logOf(id).events, last = (t) => ev.findLast((e) => e.type === t);
    return { info, context, tasks: tasks?.tasks || [], timers: timers?.timers || [], ...rest, started: last('session.started'), checks: last('checks.finished'), setup: last('setup.finished'), used: last('usage.updated')?.total };
  };
  const view = drawn(node, load, draw);
  const again = () => view.again(true);
  const TASK = { working: 'Runs', input_required: 'Waits for an answer', completed: 'Done', failed: 'Failed', cancelled: 'Stopped', lost: 'Lost when Stewpot ended' };
  function draw({ info, own, context, tasks, timers, policy, config, tools, started, checks, setup, used }) {
    const one = (name, ...value) => value.some(Boolean) && el('div', null, el('dt', null, name), el('dd', { class: 'wrap' }, value));
    const b = own?.budgets || started?.budgets || {}, limits = [b.max_cost_usd && `$${b.max_cost_usd}`, b.max_tokens && tokens(b.max_tokens), b.max_wall_secs && lasted(b.max_wall_secs * 1000), b.max_steps_per_turn && `${b.max_steps_per_turn} steps a turn`, b.max_turns && plural(b.max_turns, 'turn')].filter(Boolean);
    const output = async (t) => {
      const ref = String(t.result_ref || '').replace(/^scratch:/, '');
      const now = await call('task/get', { session_id: id, task_id: t.task_id });
      const text = ref ? (await call('scratch/read', { session_id: id, path: ref })).content : now.summary;
      tell(t.title, text ? Code.block(text, { name: 'Output' }) : el('p', null, now.state === 'working' ? `It is still running. Its output is kept when it ends.${now.doing ? ` Last: ${now.doing}` : ''}` : 'It printed nothing.'));
    };
    const option = (ic, label, about, work, cls) => el('li', null, el('button', { type: 'button', class: `option ${cls || ''}`, 'data-key': `o${label}`, on: { click: press(work) } }, icon(ic), el('span', null, el('b', null, label), el('span', { class: 'small quiet' }, about))));
    const root = info.copy?.path || info.workspace;
    return [
      el('dl', { class: 'facts-list' },
        one('Folder', short(info.workspace)), info.copy && one('Works in', el('a', { href: `#/copy/${encodeURIComponent(info.copy.copy_id)}` }, 'its own copy'), ` at ${short(root)}`),
        one('Mode', `${modeName(info.mode)}. ${MODES[info.mode]?.[1] || ''}`), one('Model', info.model),
        info.agent && one('Agent', info.agent), info.external_agent && one('External agent', `${info.external_agent.name}. ${heldBy(info.external_agent)}`),
        info.parent && one({ replay: 'Second run of', fork: 'Went on from', subagent: 'Subagent of' }[info.parent.kind] || 'Comes from', el('a', { href: sessionLink(info.parent.session_id) }, sessionOf(info.parent.session_id) ? Logic.titleOf(sessionOf(info.parent.session_id)) : 'another session')),
        one('Started', moment(info.created_at)), used && one('Used', `${tokens(allTokens(used))}, ${dollars(used.cost_usd)}`), one('Limits', limits.length ? limits.join(', ') : 'none for this session'),
        policy && one('Sandbox', policy.sandbox === 'none' ? el('span', { class: 'bad' }, 'None: commands run with all your rights') : policy.sandbox),
        policy && one('After untrusted content', MASK_WORDS[policy.after_untrusted] || policy.after_untrusted), one('ID', el('code', null, info.session_id))),
      info.untrusted?.length > 0 && el('section', null, el('h3', null, 'Untrusted content'), el('p', { class: 'small' }, 'This session has read words that did not come from you. They could try to steer it.'), el('ul', { class: 'paths', tabIndex: 0, 'aria-label': 'Where it came from' }, info.untrusted.map((s) => el('li', null, untrustedText(s)))), el('p', { class: 'small' }, el('a', { href: '#/untrusted' }, 'Files that it changed since'))),
      el('section', null, el('h3', null, 'Background tasks'), tasks.length ? el('ul', { class: 'list' }, tasks.map((t) => el('li', { class: 'entry' }, el('div', { class: 'wrap' }, el('p', { class: 'clamp' }, el('code', null, t.title)), el('p', { class: `small ${t.state === 'failed' ? 'bad' : 'quiet'}` }, TASK[t.state] || t.state, t.progress != null && `, ${Math.round(t.progress * 100)} %`), t.doing && el('p', { class: 'small quiet clamp' }, t.doing)),
        el('div', { class: 'row' }, button('Output', () => output(t), '', `t${t.task_id}`), t.state === 'working' && may('send_turns') && button('Stop', async () => { await call('task/cancel', { session_id: id, task_id: t.task_id }); await again(); }, 'danger', `x${t.task_id}`))))) : el('p', { class: 'quiet small' }, 'None')),
      timers.length > 0 && el('section', null, el('h3', null, 'Timers'), el('ul', { class: 'list' }, timers.map((t) => el('li', { class: 'entry' }, el('div', { class: 'wrap' }, el('p', null, t.note), el('p', { class: 'small quiet' }, moment(t.fires_at))), may('manage_schedules') && button('Cancel', async () => { await call('timer/cancel', { session_id: id, timer_id: t.timer_id }); await again(); }, '', `m${t.timer_id}`))))),
      (checks || setup) && el('section', null, el('h3', null, 'Checks and setup'), checks && el('p', { class: 'small wrap' }, checksText(checks)), setup && el('p', { class: 'small text' }, setupText(setup))),
      el('section', null, el('h3', null, 'What you can do with it'), el('ul', { class: 'options' },
        option('again', 'Go back', 'Put files and conversation back to before something the agent did.', () => { location.hash = `#/rewind/${encodeURIComponent(id)}`; }),
        may('send_turns') && option('agents', 'Go on in a second session', 'Both have the conversation up to now, and each goes its own way.', () => fork(info)),
        may('send_turns') && option('play', 'Run it again', 'Give the same requests to another model or with other instructions, and compare the two runs.', () => runAgain(info)),
        may('answer_approvals') && knows('evaluation/add_task') && option('measure', 'Make a test of it', 'Measure how often models get this task done, and what they cost.', () => makeTask(info)),
        info.parent?.kind !== 'subagent' && knows('session/set_limits') && may('manage_config') && may('send_turns') && option('policy', 'Limits and rules', 'What it may use and do, also while it works.', async () => { if (await limitsAndRules(id)) await view.again(true); }),
        info.copy && option('copies', 'See its copy', 'What it changed there, and bring it back into the project.', () => { location.hash = `#/copy/${encodeURIComponent(info.copy.copy_id)}`; }),
        info.state !== 'closed' && may('send_turns') && option('close', 'Close it', 'Stops what runs. You can open it again by writing to it.', async () => { if (info.state !== 'running' || await ask({ title: 'Close this session?', body: el('p', null, 'It is still working. What it does now is stopped.'), action: 'Close it', danger: true })) { await call('session/close', { session_id: id }); ctx.began(); await again(); } }),
        may('manage_config') && knows('session/delete') && option('trash', 'Delete it', 'Its conversation and log are gone for good. Files stay as they are.', () => remove(info), 'bad'))),
      context && el('details', { 'data-key': 'context' }, el('summary', null, `What fills its context: about ${tokens(context.tokens)}`), contextParts(context), knows('context/read') && el('div', { class: 'row' }, button('Look inside', () => contextDialog(id, again)))),
      policy && el('details', { 'data-key': 'rules' }, el('summary', null, `Rules: ${policy.deny.length} deny, ${policy.allow.length} allow`), el('h4', null, 'Never'), policy.deny.length ? pathList(policy.deny, 'Deny rules') : el('p', { class: 'quiet small' }, 'None'), el('h4', null, 'Without asking'), policy.allow.length ? pathList(policy.allow, 'Allow rules') : el('p', { class: 'quiet small' }, 'None')),
      tools?.length > 0 && el('details', { 'data-key': 'tools' }, el('summary', null, plural(tools.length, 'tool')), pathList(tools.map(toolName), 'Tools')),
      // Something that protected the user does not any more, so it is not folded away.
      config?.skipped.filter((i) => i.note?.startsWith('changed since you approved it')).map((i) => el('p', { class: 'note bad small wrap' }, `${i.name}: ${i.note}`)),
      config && (config.items.length > 0 || config.skipped.length > 0) && el('details', { 'data-key': 'config' }, el('summary', null, `Loaded: ${plural(config.items.length, 'item')} of configuration${config.skipped.length ? `, ${config.skipped.length} left out` : ''}`), pathList(config.items.map((i) => `${i.kind} ${i.name}, from ${short(i.origin)}${i.note ? ` (${i.note})` : ''}`), 'Loaded'), config.skipped.length > 0 && [el('h4', null, 'Left out'), pathList(config.skipped.map((i) => `${i.kind} ${i.name}: ${i.note || short(i.origin)}`), 'Left out')]),
    ];
  }
  return { node, poll: () => view.again(), close: () => view.close() };
}

async function fork(info) {
  const key = onceKey();
  let made;
  const f = await ask({
    title: 'Go on in a second session?', action: 'Start it',
    body: el('p', null, 'It begins with the conversation up to now. This session stays as it is.'),
    fields: el('label', { class: 'check' }, el('input', { type: 'checkbox', name: 'own' }), el('span', null, 'Give it its own copy of the folder', el('span', { class: 'small quiet' }, 'Without one, both work in the same folder.'))),
    work: async (v) => { made = await call('session/fork', { session_id: info.session_id, own_copy: !!v.own, idempotency_key: key }); },
  });
  if (f) location.hash = sessionLink(made.session_id);
}
async function limitsAndRules(id) {
  const now = await call('config/get', { session_id: id }), b = now.budgets, lines = (rules) => rules.map(Logic.ruleText).join('\n');
  const number = (label, name, step) => el('label', null, label, el('input', { type: 'number', name, min: step === 'any' ? '0.0001' : step, step, value: b[name] ?? '' }));
  const rules = (label, name) => el('label', null, label, el('textarea', { name, rows: 3, spellcheck: false, value: lines(now[name]) }));
  // What the rules in the fields would have done with calls of this folder. Nothing is saved.
  const seen = el('div', { class: 'small', role: 'status' });
  const tryThem = async () => {
    const f = Object.fromEntries(new FormData(seen.closest('form')));
    const deny = Logic.rulesOf(f.deny, now.deny, now.allow), allow = Logic.rulesOf(f.allow, now.allow, deny);
    const added = (all, was) => all.filter((r) => !was.some((w) => w.id === r.id)), gone = (all, was) => was.filter((w) => !all.some((r) => r.id === w.id)).map((r) => r.id);
    const p = { session_id: id, deny: added(deny, now.deny), allow: added(allow, now.allow), without: [...gone(deny, now.deny), ...gone(allow, now.allow)] };
    if (!p.deny.length && !p.allow.length && !p.without.length) { seen.replaceChildren('Change a rule first.'); return; }
    const r = await call('policy/simulate', p), ends = { approved: 'runs', rejected: 'is refused', needs_user: 'asks you', needs_review: 'asks the reviewer' };
    seen.replaceChildren(...[el('p', null, `${plural(r.changed, 'call')} of ${r.calls} in ${plural(r.sessions, 'session')} of this folder would end differently.`),
      r.skipped > 0 && el('p', null, `${plural(r.skipped, 'more call')} could not be judged: the tool is not there now, or does not take them.`),
      r.items.length > 0 && pathList(r.items.slice(0, 50).map((c) => `${toolName(c.tool)}: ${c.call} (${ends[c.was]}, then ${ends[c.now]})`), 'Calls that would end differently')].filter(Boolean));
  };
  return ask({
    title: 'Limits and rules of this session', action: 'Save', wide: true,
    fields: [
      number('Most US dollars', 'max_cost_usd', 'any'), number('Most tokens', 'max_tokens', '1'), number('Most turns', 'max_turns', '1'), number('Most steps in a turn', 'max_steps_per_turn', '1'),
      rules('Never', 'deny'), rules('Without asking', 'allow'),
      el('p', { class: 'small quiet' }, 'One rule in each line, such as read:workspace/*.env, command:git push or host:example.com. They come on top of the rules in your settings. MCP servers that run already keep to the old rules until the session is opened again.'),
      knows('policy/simulate') && el('div', { class: 'row' }, button('Try on past calls', () => tryThem().catch((e) => seen.replaceChildren(clean(e.message))))), seen,
    ],
    work: async (f) => {
      const budgets = { ...b }, deny = Logic.rulesOf(f.deny, now.deny, now.allow), allow = Logic.rulesOf(f.allow, now.allow, deny);
      const names = ['max_cost_usd', 'max_tokens', 'max_turns', 'max_steps_per_turn'], other = (a, was) => JSON.stringify(a) !== JSON.stringify(was);
      for (const k of names) budgets[k] = numberOr(f[k]);
      // Only what was changed here, as somebody else can have changed the rest meanwhile.
      await call('session/set_limits', { session_id: id, budgets: names.some((k) => budgets[k] !== (b[k] ?? undefined)) ? budgets : undefined, deny: other(deny, now.deny) ? deny : undefined, allow: other(allow, now.allow) ? allow : undefined });
      toast('Saved. It counts from the next step on.');
    },
  });
}
async function remove(info) {
  const f = await ask({
    title: 'Delete this session for good?', action: 'Delete it', danger: true, body: el('p', { class: 'wrap' }, `“${Logic.titleOf(info)}” with its conversation, calls and kept file states. Nothing brings it back.`),
    fields: el('label', { class: 'check' }, el('input', { type: 'checkbox', required: true }), el('span', null, 'Delete it')), work: () => call('session/delete', { session_id: info.session_id }),
  });
  if (f) { toast('Session deleted'); location.hash = '#/sessions'; }
}
