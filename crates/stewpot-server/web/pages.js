'use strict';
// The pages about copies, going back, marked files, shared tasks, artifacts, memory and signed-in browsers.

// ------------------------------------------------------------------ going back
const DONE_BACK = [['replace', 'Gets its earlier content back'], ['create', 'Was deleted, and comes back'], ['remove', 'Was not there then, and is removed']];

const rewind = (id) => {
  const goBack = (info, checkpoint, undo) => async () => {
    const p = { session_id: id, checkpoint_id: checkpoint };
    const would = await call('session/rewind', { ...p, preview: true });
    const root = info.workspace.replace(/[\\/]$/, '');
    const inside = (path) => (path.startsWith(root) ? path.slice(root.length + 1) || path : path);
    const clear = would.changes.filter((c) => !c.conflict), held = would.changes.filter((c) => c.conflict);
    const boxes = held.map((c, i) => el('input', { type: 'checkbox', name: `over${i}` }));
    const key = onceKey();
    let r;
    const f = await ask({
      title: undo ? 'Undo going back?' : 'Go back to before this?', action: undo ? 'Undo it' : 'Go back', danger: would.changes.length > 0,
      body: [
        el('p', null, 'The conversation goes on in a new session from that moment. This one stays.'),
        would.changes.length === 0 && el('p', null, 'No file changes.'),
        DONE_BACK.map(([action, what]) => {
          const those = clear.filter((c) => c.action === action);
          return those.length > 0 && el('div', null, el('h3', null, `${what}: ${plural(those.length, 'file')}`), pathList(those.map((c) => inside(c.path)), what));
        }),
        would.changes.length > 0 && el('p', { class: 'small' }, 'What these files hold now goes. It is kept only for undoing this.'),
        notCovered(would.left_out),
      ],
      fields: held.length > 0 && el('fieldset', null,
        el('legend', null, `Left as it is, because someone else changed it: ${plural(held.length, 'file')}`),
        el('p', { class: 'small quiet' }, 'Tick a file to put it back all the same. The other change to it is then gone from the folder.'),
        el('div', { class: 'pick' }, held.map((c, i) => el('label', { class: 'check' }, boxes[i], el('span', { class: 'wrap' }, inside(c.path), el('span', { class: 'small quiet' }, c.conflict)))))),
      work: async () => { r = await call('session/rewind', { ...p, overwrite: held.filter((c, i) => boxes[i].checked).map((c) => c.path), idempotency_key: key }); },
    });
    if (!f) return;
    toast(r.files.length ? `Went back. ${plural(r.files.length, 'file')} changed.` : 'Went back. No file changed.');
    location.hash = `#/session/${r.session.session_id}`;
  };
  return {
    title: 'Go back',
    load: seldom(async () => {
      const [info, { events }] = await Promise.all([call('session/get', { session_id: id }), call('events/read', { session_id: id })]);
      const calls = new Map(), points = [];
      for (const e of events) {
        if (e.type === 'tool.requested') calls.set(e.call_id, e);
        if (e.type === 'checkpoint.created' && e.checkpoint_id) {
          const c = calls.get(e.call_id), input = c?.input && typeof c.input === 'object' ? c.input : {};
          points.push({ id: e.checkpoint_id, ts: e.ts, files: e.files, more: e.more || 0, tool: c?.tool, about: firstLine(input.command || input.path || '') });
        }
        if (e.type === 'checkpoint.restored' && e.undo) points.push({ id: e.undo, ts: e.ts, files: e.files, more: 0, undo: true });
      }
      return { info, points: points.reverse() };
    }),
    draw: ({ info, points }) => {
      const root = info.workspace;
      const names = (p) => {
        const some = p.files.slice(0, 3).map((f) => (f.startsWith(root) ? f.slice(root.length).replace(/^[\\/]/, '') : f));
        const rest = p.files.length + p.more - some.length;
        return some.join(', ') + (rest > 0 ? ` and ${rest} more` : '');
      };
      const row = (p) => el('li', { class: 'entry point' },
        el('div', { class: 'wrap' }, el('h3', null, p.undo ? 'You went back' : p.tool ? `${toolName(p.tool)} ${p.about}` : 'A change'),
          el('p', { class: 'small' }, p.undo ? `Changed ${names(p)}` : names(p)), el('p', { class: 'small quiet' }, ago(p.ts))),
        may('send_turns') && button(p.undo ? 'Undo' : 'Go back to before this', goBack(info, p.id, p.undo), '', p.id));
      return [
        head('Go back', el('a', { class: 'button', href: `#/session/${id}` }, 'Back to the session')),
        el('p', { class: 'wrap' }, `What ${info.agent || 'the agent'} changed in ${short(root)}, newest first. Going back undoes that change and all later ones of this session.`),
        el('br'),
        points.length ? [el('ul', { class: 'list' }, points.slice(0, 500).map(row)), points.length > 500 && el('p', { class: 'small quiet' }, `${points.length - 500} earlier ones are not shown. Use stewpot rewind for them.`)]
          : el('div', { class: 'empty' }, el('h2', null, 'Nothing to go back to'), el('p', null, 'This session has changed no files that Stewpot could keep.')),
      ];
    },
  };
};

// ------------------------------------------------------------------ own copies
const holds = (c) => (c.problem ? 'Cannot be compared' : [c.changed > 0 && `${plural(c.changed, 'file')} to bring back`, c.commits && 'has commits'].filter(Boolean).join(', ') || (c.unmerged ? 'Parts cannot be looked into' : 'Nothing to bring back'));

const copies = {
  title: 'Copies',
  load: seldom(() => call('copy/list')),
  draw: ({ copies: all }) => [
    head('Copies'),
    all.length
      ? [el('p', null, 'Separate copies of a project in which sessions work. Nothing in them reaches the project until you bring it back.'), el('br'),
        el('ul', { class: 'list' }, [...all].reverse().map((c) => el('li', null, el('a', { class: 'open entry', href: `#/copy/${c.copy_id}`, 'data-key': c.copy_id },
          el('div', { class: 'wrap' }, el('h3', null, folder(c.source)), el('p', { class: 'small quiet' }, `A copy of ${short(c.source)}, made ${ago(c.created_at)}`)),
          el('span', { class: c.problem ? 'small bad' : c.unmerged ? 'small' : 'small quiet' }, holds(c))))))]
      : el('div', { class: 'empty' }, el('h2', null, 'No copies'), el('p', null, 'When you start a session, you can let it work in its own copy of the folder. The copy then shows up here, and you decide what comes back.')),
  ],
};

const copy = (id) => {
  const chosen = new Map(); // file -> whether to bring it back, once somebody said
  let result = null, most = 200;
  const picked = (c) => (chosen.has(c.path) ? chosen.get(c.path) : !c.conflict);
  const read = async () => {
    try { return await call('copy/diff', { copy_id: id }); } catch (e) {
      // It may still be there, but cannot be compared, for example because the project is gone.
      const { copies: all } = await call('copy/list');
      const c = all.find((x) => x.copy_id === id);
      if (!c) throw e;
      return { copy: c, changes: [], left_out: [], failed: e.message };
    }
  };
  /** What is there now. Something else than what is on the screen has to be looked at first. */
  const still = async (seen) => {
    const now = await read();
    if (JSON.stringify([now.changes, now.copy.commits]) === JSON.stringify([seen.changes, seen.copy.commits])) return now;
    await refresh(true);
    throw new Error('Something changed since this was shown. Look at it again first.');
  };
  const bringBack = (seen) => async () => {
    await still(seen);
    const take = seen.changes.filter(picked);
    const all = seen.changes.every((c) => picked(c) || c.conflict);
    const p = {
      copy_id: id, overwrite: take.filter((c) => c.conflict).map((c) => c.path),
      // Naming thousands of files takes long. Without names it is all of them, and conflicts stay as they are.
      files: all && take.length > 1000 ? [] : take.map((c) => c.path),
    };
    const would = (await call('copy/apply', { ...p, preview: true })).changes;
    const over = new Set(p.overwrite), go = would.filter((c) => !c.conflict);
    const group = (title, l) => l.length > 0 && el('div', null, el('h3', null, `${title}: ${plural(l.length, 'file')}`), pathList(l.map((c) => c.path), title));
    const stay = would.filter((c) => c.conflict && over.has(c.path));
    if (!go.length) { tell('None of these can come back', pathList(stay.map((c) => `${c.path} (${c.conflict})`), 'Files that stay as they are')); return; }
    const lost = go.filter((c) => over.has(c.path)), key = onceKey();
    const f = await ask({
      title: `Bring back ${plural(go.length, 'file')}?`, action: 'Bring back', danger: lost.length > 0,
      body: [
        el('p', { class: 'wrap' }, `Into ${short(seen.copy.source)}. What is there now is kept as long as this copy is.`),
        group('Created', go.filter((c) => c.action === 'create')),
        group('Replaced', go.filter((c) => c.action === 'replace' && !over.has(c.path))),
        group('Removed', go.filter((c) => c.action === 'remove' && !over.has(c.path))),
        group('Also changed by the setup of the copy, and that comes along', go.filter((c) => c.by_setup)),
        stay.length > 0 && el('div', null, el('h3', null, 'Stays as it is'), pathList(stay.map((c) => `${c.path} (${c.conflict})`), 'Stays as it is')),
        lost.length > 0 && el('div', null, el('h3', { class: 'bad' }, `Loses the changes made in the project: ${plural(lost.length, 'file')}`), pathList(lost.map((c) => c.path), 'Loses the changes made in the project')),
      ],
      fields: lost.length > 0 && el('label', { class: 'check' }, el('input', { type: 'checkbox', required: true }), el('span', null, 'Replace these changes with the version of the copy')),
      work: async () => { result = await call('copy/apply', { ...p, idempotency_key: key }); },
    });
    if (!f) return;
    chosen.clear();
    toast(`Brought back ${plural(result.files.length, 'file')}`);
    refresh(true);
  };
  const discard = (seen) => async () => {
    const now = seen.failed ? seen : await still(seen);
    const c = now.copy;
    const blind = now.failed || c.problem, lost = c.unmerged || blind, key = onceKey();
    const f = await ask({
      title: 'Discard this copy?', action: 'Discard copy', danger: true,
      body: lost ? [
        blind ? el('p', { class: 'wrap' }, `Everything that was done in it is gone for good. What that is cannot be told: ${blind}`) : el('p', null, 'This is gone for good, and nothing brings it back:'),
        now.changes.length > 0 && el('div', null, el('h3', null, `Changes in ${plural(now.changes.length, 'file')} that are not in the project`), pathList(now.changes.map((x) => `${x.path} (${COPY_DOES[x.action]})`), 'Files with changes')),
        c.commits && el('p', null, 'Commits that were made in the copy.'),
        now.left_out.length > 0 && el('div', null, el('h3', null, 'What the comparison does not cover'), pathList(now.left_out.map((x) => `${x.path} (${x.why})`), 'Not covered')),
      ] : el('p', null, 'It holds nothing that is not in the project.'),
      fields: lost && el('label', { class: 'check' }, el('input', { type: 'checkbox', required: true }), el('span', null, 'Throw this work away')),
      work: () => call('copy/discard', { copy_id: id, unmerged: !!lost, idempotency_key: key }),
    });
    if (!f) return;
    toast('Copy discarded');
    location.hash = '#/copies';
  };
  return {
    title: 'Copy',
    load: seldom(read),
    draw: (d) => {
      const c = d.copy, n = () => d.changes.filter(picked).length;
      const bring = button('', bringBack(d), 'main', 'bring');
      const count = () => { bring.textContent = n() ? `Bring back ${plural(n(), 'file')}` : 'Bring back'; bring.disabled = !n(); };
      count();
      const row = (x) => {
        const box = el('input', { type: 'checkbox', checked: picked(x), 'aria-label': `Bring back ${x.path}`, 'data-key': `b${x.path}`, on: { change: () => { chosen.set(x.path, box.checked); count(); } } });
        const inside = el('div');
        // Drawn when somebody looks: there can be thousands.
        const show = (e) => { if (e.currentTarget.open && !inside.childNodes.length) inside.append(Code.diff({ path: x.path, text: x.diff })); };
        return el('li', { class: 'change' }, box, el('details', { 'data-key': `f${x.path}`, on: { toggle: show } },
          el('summary', null, el('span', { class: 'wrap' }, x.path), ' ', el('span', { class: 'small quiet' }, COPY_DOES[x.action]), x.by_setup && el('span', { class: 'small bad wrap' }, ' The setup of the copy changed it too, and that comes along'), x.conflict && el('span', { class: 'small bad wrap' }, ` Conflict: ${x.conflict}`)), inside));
      };
      const held = d.changes.filter((x) => x.conflict).length;
      return [
        head(`Copy of ${folder(c.source)}`, d.changes.length > 0 && may('answer_approvals') && bring, may('manage_config') && button('Discard', discard(d), 'danger')),
        el('p', { class: 'wrap' }, `Made ${ago(c.created_at)} from ${short(c.source)} for `, el('a', { href: `#/session/${c.session_id}` }, 'this session'), '. ', el('span', { class: 'quiet' }, `It is in ${short(c.path)}.`)),
        el('br'),
        sessionOf(c.session_id)?.attempt && [el('p', null, `This is attempt ${sessionOf(c.session_id).attempt.nth} of ${sessionOf(c.session_id).attempt.count} at one task. `, el('a', { href: attemptsLink(sessionOf(c.session_id).attempt.attempts_id) }, 'See them side by side')), el('br')],
        result?.replaced && [el('p', { class: 'wrap' }, `What was in the project before is kept in ${result.replaced}, as long as this copy is there.`), el('br')],
        (d.failed || c.problem) && [el('p', { class: 'problem wrap' }, `This copy cannot be compared with the project: ${d.failed || c.problem}`), el('br')],
        c.commits && [el('p', null, 'Commits were made in it. They are not brought back, only files are.'), el('br')],
        held > 0 && [el('p', null, `${plural(held, 'file was', 'files were')} changed in the project too, or cannot be written there. ${held === 1 ? 'It stays as it is' : 'They stay as they are'} unless you tick ${held === 1 ? 'it' : 'them'}. The two versions are not merged.`), el('br')],
        d.changes.length ? [el('ul', { class: 'list' }, d.changes.slice(0, most).map(row)),
          d.changes.length > most && [el('br'), button(`Show all ${d.changes.length} files`, () => { most = Infinity; shown = ''; return refresh(); }, '', 'all')]]
          : !d.failed && !c.problem && el('p', { class: 'quiet' }, 'No file differs from the project.'),
        el('br'),
        notCovered(d.left_out),
      ];
    },
  };
};

// ------------------------------------------------------------------ files with untrusted content
const untrusted = {
  title: 'Untrusted content',
  load: async () => { const [{ files }, { workspaces }] = await Promise.all([call('untrusted/list'), places()]); return { files, workspaces }; },
  draw: ({ files, workspaces }) => {
    const roots = [...workspaces].sort((a, b) => b.length - a.length);
    const rootOf = (f) => roots.find((w) => f === w || f.startsWith(w.replace(/[\\/]$/, '') + '/')) || '';
    const groups = new Map();
    for (const f of files) { const r = rootOf(f); if (!groups.has(r)) groups.set(r, []); groups.get(r).push(f); }
    const forget = (list, root) => async () => {
      const key = onceKey();
      let gone;
      const f = await ask({
        title: 'Forget these marks?', action: 'Forget', danger: true,
        body: [pathList(files.filter((x) => list.some((l) => x === l || x.startsWith(`${l}/`))), 'Files'),
          el('p', null, 'Do this when you have looked at what is in there. Sessions that read it later are then not checked more strictly because of it.'),
          el('p', { class: 'small quiet' }, 'The files do not change. Sessions that have read them already keep their own mark.')],
        // Full paths, so the folder only has to be one there is.
        work: async () => { ({ files: gone } = await call('untrusted/forget', { workspace: root || folderOf(list[0]), files: list, idempotency_key: key })); },
      });
      if (!f) return;
      toast(gone.length ? `Forgot ${plural(gone.length, 'mark')}` : 'These were not marked any more');
      refresh(true);
    };
    const part = (root, list) => el('section', { class: 'group' },
      el('div', { class: 'head' }, el('h2', { class: 'wrap', title: root }, root ? short(root) : 'Elsewhere'), list.length > 1 && may('manage_config') && button(`Forget all ${list.length}`, forget(list, root), '', `all${root}`)),
      el('ul', { class: 'list' }, list.slice(0, 500).map((f) => el('li', { class: 'entry' }, el('span', { class: 'wrap' }, root && f !== root ? f.slice(root.replace(/[\\/]$/, '').length + 1) : f), may('manage_config') && button('Forget', forget([f], root), 'plain', f)))),
      list.length > 500 && el('p', { class: 'small quiet' }, `and ${list.length - 500} more`));
    return [
      head('Untrusted content'),
      el('p', null, 'These files were changed by a session that had read untrusted content, such as a web page. What they hold may come from there, so a session that reads one is checked more strictly too.'),
      el('br'),
      files.length ? [...groups].map(([root, list]) => part(root, list))
        : el('div', { class: 'empty' }, el('h2', null, 'No files are marked'), el('p', null, 'When a session changes files after it read untrusted content, they show up here.')),
    ];
  },
};
const folderOf = (path) => path.replace(/[\\/][^\\/]*$/, '') || '/';

// ------------------------------------------------------------------ tasks
const tasks = {
  title: 'Tasks',
  load: async () => ({ ...(await call('shared_task/list')), ...(await places()) }),
  draw: ({ tasks: all, workspaces, agents }) => {
    const add = async () => {
      const before = all.filter((t) => t.state !== 'done');
      const f = await ask({
        title: 'Add a task', action: 'Add task',
        fields: [
          el('label', null, 'Task', el('input', { name: 'title', required: true, maxLength: 200 })),
          el('label', null, 'Details', el('textarea', { name: 'details', rows: 3 })),
          el('label', null, 'Folder', el('select', { name: 'workspace', required: true }, workspaces.map((w) => el('option', { value: w }, short(w))))),
          el('label', null, 'For', el('select', { name: 'assignee' }, el('option', { value: '' }, 'Any agent'), agents.map((a) => el('option', { value: a.spec.name }, a.spec.name)))),
          before.length > 0 && el('details', null, el('summary', null, 'Only after other tasks'), el('div', { class: 'pick' }, before.map((t) => el('label', { class: 'check' }, el('input', { type: 'checkbox', name: `after ${t.id}` }), el('span', null, `${t.id} ${t.title}`, el('span', { class: 'small quiet' }, folder(t.workspace))))))),
        ],
      });
      if (!f) return;
      const t = await call('shared_task/add', { title: f.title, details: f.details, workspace: f.workspace, assignee: f.assignee || undefined, after: before.filter((t) => f[`after ${t.id}`]).map((t) => t.id) });
      toast(`Added task ${t.id}`);
      refresh();
    };
    const row = (t) => {
      const waits = t.after.filter((id) => !all.some((x) => x.id === id && x.workspace === t.workspace && x.state === 'done'));
      const state = t.state === 'done' ? `Done by ${t.claimed_by || 'someone'}` : t.state === 'claimed' ? `${t.claimed_by} is on it` : waits.length ? `Waits for ${waits.join(', ')}` : t.assignee ? `Ready for ${t.assignee}` : 'Ready for anyone';
      const remove = async () => {
        if (!(await ask({ title: `Remove task ${t.id}?`, body: el('p', { class: 'wrap' }, t.title), action: 'Remove task', danger: true }))) return;
        await call('shared_task/remove', { id: t.id });
        toast(`Removed task ${t.id}`);
        refresh();
      };
      const release = async () => { await call('shared_task/release', { id: t.id }); toast(`Task ${t.id} is free again`); refresh(); };
      return el('li', { class: 'stack' },
        el('div', { class: 'entry' }, el('h3', { class: 'wrap' }, `${t.id}  ${t.title}`), el('span', { class: t.state === 'done' ? 'small good' : t.state === 'claimed' ? 'small hot' : 'small quiet' }, state)),
        t.details && el('p', { class: 'small text' }, t.details),
        t.result && el('details', { class: 'small', 'data-key': `t${t.id}` }, el('summary', null, 'Result'), el('div', { class: 'stack' }, rich(t.result))),
        may('send_turns') && el('div', { class: 'row' }, t.state === 'claimed' && button('Take back', release, '', `b${t.id}`), button('Remove', remove, 'plain', `x${t.id}`)));
    };
    const order = { claimed: 0, open: 1, done: 2 };
    const groups = [...new Set(all.map((t) => t.workspace))];
    return [
      head('Tasks', workspaces.length > 0 && may('send_turns') && button('Add a task', add, 'main')),
      groups.length
        ? groups.map((w) => el('section', { class: 'group' }, el('h2', { class: 'wrap', title: w }, folder(w)),
          el('ul', { class: 'list' }, all.filter((t) => t.workspace === w).sort((a, b) => order[a.state] - order[b.state]).map(row))))
        : el('div', { class: 'empty' }, el('h2', null, 'The list is empty'), el('p', null, 'Agents in one folder share this list. Add a task and one of them can take it.')),
    ];
  },
};

// ------------------------------------------------------------------ artifacts
const reach = (a) => (!a.published ? 'Private' : a.published.public ? `Version ${a.published.version} is public` : `Version ${a.published.version} is open to people with the link`);

const artifacts = {
  title: 'Artifacts',
  load: () => call('artifact/list'),
  draw: ({ artifacts: all }) => [
    head('Artifacts'),
    all.length
      ? el('ul', { class: 'list' }, all.map((a) => el('li', null, el('a', { class: 'open entry', href: `#/artifact/${a.id}`, 'data-key': a.id },
        el('div', { class: 'wrap' }, el('h3', null, a.title), el('p', { class: 'small quiet' }, `${a.name}, ${plural(a.versions.length, 'version')}, changed ${ago(a.updated_at)}`)),
        el('span', { class: a.published ? 'small hot' : 'small quiet' }, a.published ? 'Published' : 'Private')))))
      : el('div', { class: 'empty' }, el('h2', null, 'No artifacts yet'), el('p', null, 'Ask an agent to make a page, report or picture and save it as an artifact.')),
  ],
};

let blobs = [];
const artifact = (id) => {
  let at = null;
  return {
    title: 'Artifact',
    load: () => call('artifact/read', { id, version: at || undefined }),
    draw: ({ info: a, version, content }) => {
      blobs.forEach(URL.revokeObjectURL);
      const bytes = Uint8Array.from(atob(content), (c) => c.charCodeAt(0));
      const url = URL.createObjectURL(new Blob([bytes], { type: a.media_type.startsWith('image/') ? a.media_type : 'application/octet-stream' }));
      blobs = [url];
      const latest = a.versions.at(-1).version;
      const made = a.versions.find((v) => v.version === version);
      const publish = async () => {
        const f = await ask({
          title: `Publish version ${version} of "${a.title}"?`,
          body: el('p', null, 'Anyone who has the link can see it. Versions made later stay private until you publish them.'),
          fields: el('label', { class: 'check' }, el('input', { type: 'checkbox', name: 'public' }), el('span', null, 'Also list it on the public front page')),
          action: 'Publish',
        });
        if (!f) return;
        await call('artifact/publish', { id, version, public: f.public === 'on' });
        toast('Published');
        refresh();
      };
      const unpublish = async () => {
        const f = await ask({ title: `Unpublish "${a.title}"?`, body: el('p', null, 'It goes offline at once, and its link never works again, even if you publish it later.'), action: 'Unpublish', danger: true });
        if (!f) return;
        await call('artifact/unpublish', { id });
        toast('Unpublished');
        refresh();
      };
      const erase = async () => {
        const f = await ask({ title: `Delete "${a.title}"?`, body: el('p', null, `All ${plural(a.versions.length, 'version')} are gone for good.`, a.published && ' Its published address stops working at once.'), action: 'Delete', danger: true, work: () => call('artifact/delete', { id }) });
        if (f) { toast('Deleted'); location.hash = '#/artifacts'; }
      };
      const link = a.published && /^https?:\/\//.test(a.published.url || '') ? a.published.url : null;
      const text = /^text\/|json|xml|javascript/.test(a.media_type) && !a.media_type.startsWith('image/');
      return el('div', { class: 'artifact stack' },
        el('p', null, el('a', { href: '#/artifacts' }, 'All artifacts')),
        head(a.title,
          a.published?.version !== version && may('manage_config') && button('Publish', publish, 'main'),
          a.published && may('manage_config') && button('Unpublish', unpublish, 'danger'),
          may('manage_config') && button('Delete', erase, 'danger'),
          el('a', { class: 'button', href: url, download: a.name }, 'Download')),
        el('p', { class: a.published ? 'hot' : 'quiet' }, reach(a)),
        link && el('p', null, el('a', { class: 'wrap', href: link, target: '_blank', rel: 'noopener noreferrer' }, link)),
        a.published && !link && el('p', { class: 'small' }, 'The published address is not running. Start the service with --artifacts to serve it.'),
        el('label', null, 'Version', el('select', { 'data-key': 'version', on: { change: (e) => { at = Number(e.target.value); refresh(true); } } },
          [...a.versions].reverse().map((v) => el('option', { value: v.version, selected: v.version === version }, `${v.version}${v.version === latest ? ' (latest)' : ''}, ${size(v.size)}, ${v.agent ? `by ${v.agent}, ` : ''}${ago(v.created_at)}`)))),
        a.media_type.startsWith('image/') ? el('div', null, el('img', { src: url, alt: a.title }))
          : text ? [a.media_type === 'text/html' && el('p', { class: 'small quiet' }, 'This is the source of the page. Agents write these pages, so they only run on the published address, away from this app.'),
            Code.block(new TextDecoder().decode(bytes), { lang: Code.langOf(a.name), name: a.name })]
            : el('p', null, `${a.name} (${a.media_type}, ${size(made.size)}) cannot be shown here. Download it to look at it.`));
    },
  };
};

// ------------------------------------------------------------------ memory
const memory = (() => {
  let at = { workspace: '', agent: '', query: '' };
  return {
    title: 'Memory',
    load: async () => {
      const p = await places();
      const workspace = at.workspace || p.workspaces[0] || '';
      if (!workspace) return { ...p, entries: [] };
      const { entries, plugin } = await call('memory/list', { workspace, agent: at.agent || undefined, query: at.query || undefined });
      return { ...p, entries, plugin, workspace };
    },
    draw: ({ workspaces, agents, entries, plugin, workspace }) => {
      if (!workspace) return [head('Memory'), el('div', { class: 'empty' }, el('h2', null, 'Nothing remembered yet'), el('p', null, 'What agents learn about you and your folders is listed here after the first session.'))];
      const set = (k) => (e) => { at = { ...at, [k]: e.target.value }; refresh(true); };
      const change = (m, method, said) => async () => {
        await call(method, { workspace, agent: at.agent || undefined, scope: m.scope, id: m.id });
        toast(said);
        refresh();
      };
      const forget = (m) => async () => {
        if (await ask({ title: 'Forget this for good?', body: el('p', { class: 'text' }, m.text), action: 'Forget', danger: true })) await change(m, 'memory/erase', 'Forgotten')();
      };
      const names = { user: 'About you', project: `About ${folder(workspace)}`, agent: `Only for ${at.agent}` };
      const pick = (label, k, options) => el('label', null, label, el('select', { 'data-key': k, on: { change: set(k) } }, options.map(([v, t]) => el('option', { value: v, selected: v === (k === 'workspace' ? workspace : at[k]) }, t))));
      const scopes = [...new Set(entries.map((m) => m.scope))];
      return [
        head('Memory'),
        el('div', { class: 'filters' },
          pick('Folder', 'workspace', workspaces.map((w) => [w, short(w)])),
          pick('Agent', 'agent', [['', 'Shared memory'], ...agents.map((a) => [a.spec.name, `Shared and ${a.spec.name}`])]),
          el('label', null, 'Search', el('input', { type: 'search', value: at.query, 'data-key': 'query', on: { change: set('query') } }))),
        plugin && el('p', { class: 'small quiet' }, `The plugin ${plugin} keeps this memory.`),
        scopes.length
          ? scopes.map((s) => el('section', { class: 'group' }, el('h2', null, names[s] || s), el('ul', { class: 'list' }, entries.filter((m) => m.scope === s).map((m) => el('li', { class: 'stack' },
            el('p', { class: 'text' }, m.text),
            el('p', { class: 'small quiet' }, [m.id, `from ${m.origin}`, m.created_at && ago(m.created_at)].filter(Boolean).join(', ')),
            may('manage_config') && el('div', { class: 'row' }, button('Undo last change', change(m, 'memory/undo', 'Took back the last change'), '', `u${s}${m.id}`), button('Forget', forget(m), 'danger', `f${s}${m.id}`)))))))
          : el('div', { class: 'empty' }, el('h2', null, at.query ? 'No match' : 'Nothing remembered here'), el('p', null, at.query ? 'Try fewer or other words.' : 'Agents save what is worth keeping about you and this folder.')),
      ];
    },
  };
})();

// ------------------------------------------------------------------ devices
const devices = {
  title: 'Devices',
  load: async () => { const r = await fetch('/auth/devices'); if (!r.ok) throw new Error('The devices could not be read.'); return r.json(); },
  draw: (d) => {
    const out = (x, mine) => async () => {
      if (mine) { await endPush().catch(() => {}); await post('/auth/sign-out', {}); Theme.forget(); location.replace('/'); return; }
      if (!(await ask({ title: `Sign out ${x.label}?`, body: el('p', null, 'Its open pages stop within seconds. It needs a new link to come back.'), action: 'Sign out', danger: true }))) return;
      await post('/auth/revoke', { id: x.id });
      toast(`Signed out ${x.label}`);
      refresh();
    };
    return [
      head('Devices'),
      el('ul', { class: 'list' }, d.devices.map((x) => { const mine = x.id === d.this; return el('li', { class: 'entry' },
        el('div', { class: 'wrap' }, el('h3', null, x.label, mine && el('span', { class: 'good' }, ' (this one)')), el('p', { class: 'small quiet' }, `Last used ${ago(x.last_used)}, signed in ${ago(x.signed_in)}. Asked to sign in again on ${new Date(x.expires * 1000).toLocaleDateString()}.`)),
        button('Sign out', out(x, mine), mine ? '' : 'danger', x.id)); })),
      el('br'),
      el('p', null, 'To add a device, run this on the computer that runs Stewpot and open the link on the device:'),
      el('br'),
      el('pre', null, 'stewpot web login'),
    ];
  },
};

