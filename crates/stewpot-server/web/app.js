'use strict';
// The frame: the list at the side, which page is shown, finding everything, and keys.

const SCREENS = { new: newScreen(), sessions: sessionsPage(), requests: requestsPage(), team, tasks, schedules, artifacts, memory, usage, notifications, settings, attempts: attemptsAll, measure, copies, snapshots, untrusted, panels: panelsPage(), devices, more: morePage() };
/** The pages at the bottom of the side, and those that are found under More. */
const PAGES = ['team', 'tasks', 'schedules', 'artifacts', 'memory', 'usage', 'notifications', 'settings', 'more'], EXTRA = ['attempts', 'measure', 'copies', 'snapshots', 'panels', 'untrusted', 'devices'];
/** Screens about one thing. */
const ONE = { artifact, copy, snapshot, rewind, attempts: attemptsOf, measure: measureOf };
let screen = null, shown = '', round = 0, waitingCount = 0;
const screenIsPage = () => !screen?.panel;
const parts = () => location.hash.split('/').map((p) => { try { return decodeURIComponent(p); } catch { return p; } });

// ------------------------------------------------------------------ the side
const side = { query: '', more: new Set(), folded: new Set(keep.get('side.folded', [])) };
let sideWas = '';

function sessionRow(n, depth, now, inNeeds) {
  const s = n.session, id = s.session_id, title = Logic.titleOf(s), here = now === id;
  const by = s.external_agent?.name || s.agent, state = s.state === 'waiting' ? el('span', { class: 'hot' }, 'Waiting for you') : s.state === 'running' ? 'Working' : null;
  const look = s.state === 'waiting' ? icon('requests', 'hot') : s.state === 'running' ? pot('working') : depth ? icon('agents', 'quiet') : null;
  const row = el('a', { class: `session-row${s.state === 'closed' ? ' closed' : ''}`, href: sessionLink(id), 'aria-current': here ? 'page' : null, 'data-key': `s${inNeeds ? 'n' : ''}${id}`, title: `${title}\n${s.workspace}\n${s.model}` },
    el('span', { class: 'row-state' }, look), el('span', { class: 'row-title' }, title), el('span', { class: 'row-age' }, age(Logic.lastUsed(s))),
    el('span', { class: 'row-about' }, [state, inNeeds ? folder(s.workspace) : null, by && by !== title ? by : null, s.attempt && `attempt ${s.attempt.nth}`, by || depth || s.model === usualModel ? null : modelName(s.model)].filter(Boolean).flatMap((x, i) => (i ? [', ', x] : [x]))));
  row.style.setProperty('--depth', depth);
  // Subagents show where they matter: at work, or in the session that is open.
  const near = (m) => ['running', 'waiting'].includes(m.session.state) || m.session.session_id === now || m.subagents.some(near), open = here || side.query || n.subagents.some(near);
  return [row, ...(open ? n.subagents.filter((m) => here || side.query || near(m) || n.subagents.some((x) => x.session.session_id === now)).flatMap((m) => sessionRow(m, depth + 1, now, inNeeds)) : [])];
}

function drawSide(force) {
  const [, name, id] = parts(), now = name === 'session' ? id : null;
  const groups = Logic.groupSessions(sessionsNow, side.query);
  const is = JSON.stringify([groups.map((g) => [g.key, g.nodes]), now, name, waitingCount, unseen.length, side.query, [...side.more], [...side.folded], Math.floor(Date.now() / 60000), ready && usualModel, sessionsNow.some((s) => s.state === 'running')]);
  if (is === sideWas && !force) return;
  sideWas = is;
  // The pot on the rim cooks while anything does, and is hot when somebody is needed.
  const look = waitingCount ? 'waiting' : sessionsNow.some((s) => s.state === 'running') ? 'working' : 'resting';
  if (!$('brand-pot').firstChild.classList.contains(look)) $('brand-pot').replaceChildren(pot(look));
  const need = $('side-needs');
  need.hidden = !waitingCount && !unseen.length;
  need.title = [waitingCount && plural(waitingCount, 'thing needs you', 'things need you'), unseen.length && `${plural(unseen.length, 'session')} ended while you were away`].filter(Boolean).join(', ');
  need.setAttribute('aria-label', need.title);
  need.replaceChildren(el('span', { class: waitingCount ? 'count' : 'count done' }, waitingCount || unseen.length));
  const list = $('side-list'), key = list.contains(document.activeElement) ? document.activeElement.dataset.key : null, y = list.scrollTop;
  list.replaceChildren(...(groups.length ? groups.map((g) => {
    const shut = side.folded.has(g.key) && !side.query, some = side.more.has(g.key) || side.query ? g.nodes : g.nodes.slice(0, 6);
    const flip = () => { if (shut) side.folded.delete(g.key); else side.folded.add(g.key); keep.set('side.folded', [...side.folded]); drawSide(true); };
    return el('section', { class: `side-group${g.key === 'needs' ? ' needs' : ''}` },
      el('h2', null, el('button', { type: 'button', 'aria-expanded': String(!shut), title: g.path || null, 'data-key': `g${g.key}`, on: { click: flip } }, el('span', { class: 'target' }, g.title), g.key === 'needs' ? el('span', { class: 'count' }, g.nodes.length) : shut && el('span', { class: 'quiet' }, g.nodes.length))),
      !shut && some.flatMap((n) => sessionRow(n, 0, now, g.key === 'needs')),
      !shut && some.length < g.nodes.length && el('button', { type: 'button', class: 'side-more', 'data-key': `m${g.key}`, on: { click: () => { side.more.add(g.key); drawSide(true); } } }, `${g.nodes.length - some.length} more`));
  }) : [el('p', { class: 'side-none' }, side.query ? 'No session fits.' : 'Sessions show up here.')]));
  list.scrollTop = y;
  if (key) [...list.querySelectorAll('[data-key]')].find((n) => n.dataset.key === key)?.focus({ preventScroll: true });
  const current = { rewind: 'sessions', copy: 'copies', snapshot: 'snapshots', artifact: 'artifacts' }[name] || name;
  for (const a of $('side').querySelectorAll('.pages a, .side-new')) { const k = a.dataset.page; if (k === current || (k === 'more' && EXTRA.includes(current))) a.setAttribute('aria-current', 'page'); else a.removeAttribute('aria-current'); }
}

function buildSide() {
  const fold = iconButton('side', 'Fold the side', () => foldSide(), 'fold-side not-phone');
  const search = el('input', { type: 'search', placeholder: 'Search sessions', 'aria-label': 'Search sessions', autocomplete: 'off', spellcheck: false, on: { input: () => { side.query = search.value; drawSide(); }, keydown: (e) => {
    if (e.key === 'Enter') $('side-list').querySelector('.session-row')?.click();
    if (e.key === 'Escape') { search.value = ''; side.query = ''; drawSide(); search.blur(); }
  } } });
  $('side').replaceChildren(
    el('div', { class: 'side-top' }, el('a', { class: 'brand', href: '#/', 'aria-label': 'Stewpot, start page' }, el('span', { id: 'brand-pot' }, pot('resting')), el('span', null, 'Stewpot')), iconButton('search', `Find everything (${MOD}K)`, () => palette(), 'find-all'), fold),
    el('a', { class: 'side-new', href: '#/new', 'data-page': 'new', title: 'New session' }, icon('new'), el('span', null, 'New session')),
    el('div', { class: 'side-search' }, icon('search'), search),
    el('div', { id: 'side-list', class: 'side-list' }),
    el('a', { id: 'side-needs', href: '#/requests', hidden: true }),
    el('div', { class: 'pages' }, PAGES.map((k) => el('a', { href: `#/${k}`, 'data-page': k, title: SCREENS[k].title }, icon(k), el('span', null, SCREENS[k].title)))));
}
function foldSide(on = !document.body.classList.contains('side-folded')) {
  document.body.classList.toggle('side-folded', on);
  keep.set('side.small', on);
}
/** Where three columns are too many, the side makes room for the panel, and comes back after it. */
const makeRoom = (panel) => document.body.classList.toggle('side-folded', keep.get('side.small', false) || (panel && innerWidth < 1200));

// ------------------------------------------------------------------ pages of the frame
/** The start of something new: the same box as in a session, with where and by whom below it. */
function newScreen() {
  let folderNow = '', mode = null, model = '', second = '', by = '', own = false, cost = '', external = [], usualMode = 'manual', box = null, several = null;
  return {
    /** Not drawn anew while it sends or listens. */
    holds: () => !!box?.held(),
    title: 'New session',
    load: async () => {
      const [p, open, set] = await Promise.all([places(), may('read_events') ? openRequests() : { approvals: [], questions: [] }, may('manage_config') ? call('settings/list').catch(() => null) : null]);
      external = may('send_turns') ? await externalAgents() : [];
      usualMode = set?.changeable?.find((c) => c.key === 'mode')?.now || 'manual';
      return { workspaces: p.workspaces, count: p.sessions.length, open, external, usualModel: usualModel ?? null, usualMode };
    },
    keepsTyping: true,
    draw: ({ workspaces, open, count }) => {
      if (!workspaces.includes(folderNow) && !folderNow) folderNow = keep.get('new.folder', '') || workspaces[0] || '';
      const where = el('button', { type: 'button', class: 'pick-button', 'aria-haspopup': 'menu', on: { click: () => menu(where, {
        label: 'Folder', wide: true, placeholder: 'Find, or type the full path of a folder', rows: [],
        find: (q) => {
          const t = q.trim(), known = Logic.search(workspaces, t, (w) => w, 30), typed = /^([/~]|[A-Za-z]:[\\/])/.test(t) && !workspaces.includes(t);
          return [...(typed ? [{ label: `Work in ${t}`, icon: 'add', on: () => setFolder(t) }] : []), ...known.map((w) => ({ label: folder(w), about: short(w), icon: 'folder', checked: w === folderNow, on: () => setFolder(w) })), ...(!known.length && !typed ? [el('p', { class: 'menu-none' }, 'Type the full path of a folder on the computer that runs Stewpot.')] : [])];
        },
      }) } });
      const agent = el('button', { type: 'button', class: 'pick-button', 'aria-haspopup': 'menu', on: { click: () => menu(agent, {
        label: 'Who does it', rows: [{ label: 'Stewpot', about: 'With the model below', icon: 'model', checked: !by, on: () => { by = ''; drawPicks(); } },
          ...external.map((a) => ({ label: a.name, about: `${a.description}${a.protocol === 'a2a' ? ' It is on another computer.' : a.sandboxed ? '' : ' It runs without a sandbox.'}`, icon: 'agents', checked: by === a.name, on: () => { by = a.name; drawPicks(); } }))],
        foot: el('p', null, 'Other agents work in their own copy unless your settings say otherwise. What they do by themselves is held by the sandbox only.'),
      }) } });
      const copyBox = el('input', { type: 'checkbox', checked: own, 'data-key': 'own', on: { change: () => { own = copyBox.checked; } } });
      const manyBox = el('input', { type: 'checkbox', checked: !!several, 'data-key': 'several', on: { change: () => { several = manyBox.checked ? attemptPicks(external, () => {}) : null; drawPicks(); } } });
      const ownLabel = el('label', { class: 'check slim' }, copyBox, el('span', { title: 'The folder stays as it is until you bring the changes back.' }, 'Work in its own copy')), who = el('div', { class: 'several' });
      const most = el('input', { type: 'number', min: '0.01', step: 'any', value: cost, placeholder: 'no limit', 'data-key': 'cost', 'aria-label': 'Most it may cost, in dollars', on: { input: () => { cost = most.value; } } });
      const costLabel = el('label', { class: 'check slim cost', title: 'The session stops when it has cost this much.' }, el('span', null, 'Stop at $'), most);
      const setFolder = (w) => { folderNow = w; keep.set('new.folder', w); drawPicks(); };
      const drawPicks = () => {
        where.replaceChildren(icon('folder'), el('span', null, folderNow ? short(folderNow) : 'Choose a folder'), icon('down', 'small-icon'));
        agent.replaceChildren(icon(by ? 'agents' : 'model'), el('span', null, by || 'Stewpot'), icon('down', 'small-icon'));
        agent.hidden = ownLabel.hidden = costLabel.hidden = !!several;
        box.node.querySelector('.pick-button.model').hidden = !!several;
        who.replaceChildren(...(several ? [several.node] : []));
        box.draw();
      };
      const send = async (text, attachments) => {
        if (!folderNow) throw new Error('Choose a folder first.');
        if (!several && !most.checkValidity()) throw new Error('The limit has to be a number of dollars, 0.01 or more.');
        const attempts = several?.take(), p = { workspace: folderNow, mode: mode || usualMode, reviewer_model: second || undefined, ...(!several && { model: by ? EXTERNAL_MODEL + by : model || undefined, own_copy: own || undefined, budgets: cost ? { max_cost_usd: numberOr(cost) } : undefined }) };
        // Not ticked leaves the copy to the user's settings, which can ask for one every time.
        const make = (more) => (attempts
          ? call('attempt/start', { session: { ...p, ...more, config_sources: [{ kind: 'user' }, { kind: 'project' }] }, text, attachments, attempts, idempotency_key: onceKey() })
          : call('session/create', { ...p, ...more, config_sources: [{ kind: 'user' }, { kind: 'project' }] }));
        const made = await make({}).catch(async (e) => {
          if (!/acknowledge_no_sandbox/.test(e.message)) throw e;
          if (!(await ask({ title: 'There is no sandbox here', action: 'Start it all the same', danger: true, body: el('p', null, `Nothing on this computer can hold what commands do. In the mode ${modeName(p.mode)} they run with all your rights, and you are not asked about each.`) }))) throw new Error('Not started. Choose the mode Manual to be asked instead.');
          return make({ acknowledge_no_sandbox: true });
        });
        if (attempts) {
          for (const a of attempts) if (!a.model.startsWith(EXTERNAL_MODEL)) lately(a.model);
          sessionsNow = [...made.attempts.map((a) => a.session), ...sessionsNow];
          mode = null; second = ''; several = null;
          setTimeout(() => { location.hash = attemptsLink(made.attempts_id); tick(); });
          return;
        }
        // A file that is refused must not leave an empty session behind.
        try {
          const own = text.startsWith('/') && knows('command/list') ? (await call('command/list', { session_id: made.session_id })).commands : [];
          await call('turn/send', { session_id: made.session_id, text, attachments, ...Logic.commandOf(text, own) });
        } catch (e) { await call('session/delete', { session_id: made.session_id }).catch(() => {}); throw e; }
        lately(p.model);
        sessionsNow = [made, ...sessionsNow];
        // A choice counts for one session. Dangerous mode above all is not the next one's, too.
        mode = null; model = ''; second = ''; by = ''; own = false; cost = '';
        // The box has to be empty before the page goes.
        setTimeout(() => { location.hash = sessionLink(made.session_id); tick(); });
      };
      box = composer({
        key: 'new', placeholder: 'Describe the work', session: () => null, busy: () => false, mode: () => mode || usualMode, model: () => model || usualModel || '', send,
        setMode: async (m) => { mode = m; box.draw(); }, setModel: async (m) => { model = m; box.draw(); }, second: () => may('change_mode') && { now: second, choose: async (m) => { second = m || ''; } }, stop: async () => {},
        noModelWhy: () => (several ? 'Each attempt has its own model. Choose them above.' : by ? `${by} brings its own model.` : ''),
        commands: () => STRICT.map((m) => ({ name: m, label: `Mode: ${MODES[m][1]}`, icon: m, on: async () => { if (m !== 'dangerous' || await sureDangerous()) { mode = m; box.draw(); } } })),
      });
      drawPicks();
      const waits = open.approvals.length + open.questions.length;
      return el('div', { class: 'start-page' },
        noModel(),
        may('send_turns') ? usualModel !== null && el('section', { class: 'start-box' }, el('h1', null, pot('resting'), 'What should be done?'),
          el('div', { class: 'picks' }, where, external.length > 0 && agent, ownLabel, costLabel, knows('attempt/start') && el('label', { class: 'check slim' }, manyBox, el('span', { title: 'Several models or agents do the same task at once, and you keep one.' }, 'Several attempts'))),
          who, box.node, el('p', { class: 'small quiet' }, count ? 'It keeps to the rules in your settings and those of the folder.' : 'It keeps to the rules in your settings and those of the folder. Sessions that you start with stewpot on the computer show up here too.'))
          : empty('Choose a session', 'This browser may read sessions, but not start any.'),
        // After the box: who came here wants to start something, and the side shows what waits.
        waits > 0 && el('section', null, el('h2', null, waits === 1 ? 'One thing needs you' : `${waits} things need you`), el('div', { class: 'tickets' }, open.questions.map((q) => questionTicket(q, refresh)), open.approvals.map((a) => approvalTicket(a, refresh)))));
    },
  };
}

function sessionsPage() {
  return {
    title: 'Sessions',
    load: places,
    draw: ({ sessions: all }) => {
      const main = all.filter((s) => !Logic.isSub(s));
      const about = (s) => [short(s.workspace), s.parent?.kind === 'replay' && 'a second run of another session', s.external_agent ? `by the external agent ${s.external_agent.name}` : modelName(s.model), s.copy && 'in its own copy'].filter(Boolean).join(', ');
      return [head('Sessions', el('a', { class: 'button main', href: '#/new' }, 'New session')), noModel(),
        main.length ? el('ul', { class: 'list' }, main.slice(0, 300).map((s) => el('li', null, el('a', { class: 'open entry', href: sessionLink(s.session_id), 'data-key': s.session_id },
          el('div', { class: 'wrap' }, el('h3', null, Logic.titleOf(s)), el('p', { class: 'small quiet' }, about(s))),
          el('span', { class: `small ${s.state === 'waiting' ? 'hot' : 'quiet'}` }, s.state === 'idle' ? ago(Logic.lastUsed(s)) : STATE[s.state]))))) : empty('No sessions yet', 'Start one here, or run stewpot on the computer. Both show up in this list.')];
    },
  };
}
function requestsPage() {
  return {
    title: 'Inbox', cls: 'roomy', load: async () => { const [open] = await Promise.all([openRequests(), loadInbox()]); return { ...open, unseen }; },
    draw: ({ approvals, questions }) => [head('Inbox'),
      approvals.length + questions.length > 0 && el('section', null, el('h2', null, 'Needs you'), el('div', { class: 'tickets' }, questions.map((q) => questionTicket(q, refresh)), approvals.map((a) => approvalTicket(a, refresh)))),
      endedParts(() => refresh(true)),
      approvals.length + questions.length + unseen.length === 0 && empty('Nothing waits for you', 'When an agent needs permission or an answer, or its work ends while you are not looking, it shows up here.')],
  };
}
function morePage() {
  const about = { attempts: 'Tasks that several models or agents did at once, side by side', measure: 'How often models get your own tasks done, and what they cost', copies: 'Separate copies of a project in which sessions work', snapshots: 'The files of a folder at one moment, for going back to', panels: 'What plugins show by themselves, for all sessions', untrusted: 'Files that were changed after untrusted content was read', devices: 'Browsers that are signed in here' };
  return { title: 'More', load: async () => 0, draw: () => [head('More'), el('ul', { class: 'list' }, EXTRA.map((k) => el('li', null, el('a', { class: 'open with-icon', href: `#/${k}` }, icon(k), el('span', null, el('h3', null, SCREENS[k].title), el('p', { class: 'small quiet' }, about[k])))))), el('p', null, button('Keys of this app', showKeys, 'plain'))] };
}

// ------------------------------------------------------------------ finding everything
async function palette() {
  const d = $('palette');
  if (d.open) { d.close(); return; }
  const id = screenIsPage() ? null : screen.id;
  const go = (label, hash, ic, about) => ({ label, about, icon: ic, on: () => { location.hash = hash; } });
  const commands = [
    go('New session', '#/new', 'new'), ...(id ? Object.entries(TABS).map(([k, t]) => go(t, sessionLink(id, k), k, 'of this session')) : []),
    go('Inbox', '#/requests', 'requests'), ...[...PAGES, ...EXTRA].filter((k) => k !== 'more').map((k) => go(SCREENS[k].title, `#/${k}`, k)),
    { label: 'Fold or unfold the side', icon: 'side', about: `${MOD}B`, on: () => foldSide() }, { label: 'Keys of this app', icon: 'keys', about: '?', on: showKeys },
    ...[...Theme.THEMES.map((t) => [t, THEME_NAMES[t]]), ...ownThemes.map((t) => [t.id, themeLabel(t)])].map(([t, name]) => ({ label: `Theme: ${name}`, icon: 'settings', on: () => wearTheme(t) })), ...Theme.VISIONS.map((v) => ({ label: `Colour vision: ${VISION_NAMES[v]}`, icon: 'settings', on: () => Theme.set('vision', v) })),
  ];
  let rows = [], at = 0, asking = 0;
  const list = el('div', { class: 'palette-list', role: 'listbox', id: 'palette-list', 'aria-label': 'What was found' });
  const input = el('input', { type: 'text', placeholder: id ? 'Sessions, files, commands' : 'Sessions and commands', 'aria-label': 'Find', role: 'combobox', 'aria-expanded': 'true', 'aria-controls': 'palette-list', autocomplete: 'off', spellcheck: false });
  const pick = (r) => { d.close(); Promise.resolve(r.on()).catch((e) => toast(e.message)); };
  const draw = () => {
    list.replaceChildren(...rows.flatMap((r, i) => [r.group !== rows[i - 1]?.group && el('p', { class: 'menu-head', role: 'presentation' }, r.group),
      el('div', { id: `found-${i}`, role: 'option', class: 'suggestion', 'aria-selected': String(i === at), on: { click: () => pick(r) } }, icon(r.icon), el('span', { class: 'suggest-name' }, r.label), r.about && el('span', { class: 'suggest-about' }, r.about))].filter(Boolean)));
    if (!rows.length) list.replaceChildren(el('p', { class: 'menu-none' }, 'Nothing found'));
    input.setAttribute('aria-activedescendant', rows.length ? `found-${at}` : '');
    list.querySelector('[aria-selected=true]')?.scrollIntoView({ block: 'nearest' });
  };
  const find = async () => {
    const q = input.value.trim(), mine = ++asking;
    const sessions = Logic.search([...sessionsNow].sort((a, b) => Logic.lastUsed(b).localeCompare(Logic.lastUsed(a))), q, (s) => `${Logic.titleOf(s)} ${folder(s.workspace)} ${s.agent || ''}`, q ? 8 : 5).map((s) => ({ group: 'Sessions', label: Logic.titleOf(s), about: `${folder(s.workspace)}, ${s.state === 'idle' ? age(Logic.lastUsed(s)) : STATE[s.state].toLowerCase()}`, icon: s.state === 'waiting' ? 'requests' : 'sessions', on: () => { location.hash = sessionLink(s.session_id); } }));
    const cmds = Logic.search(commands, q, (c) => c.label, q ? 8 : 40).map((c) => ({ group: 'Commands', ...c }));
    rows = q ? [...sessions, ...cmds] : [...sessions, ...cmds];
    at = 0;
    draw();
    if (!id || q.length < 2 || !knows('file/find') || !may('send_turns')) return;
    await new Promise((r) => setTimeout(r, 150));
    if (mine !== asking) return;
    const r = await call('file/find', { session_id: id, query: q }).catch(() => null);
    if (mine !== asking || !r?.paths.length) return;
    rows = [...rows, ...r.paths.slice(0, 12).map((p) => ({ group: 'Files', label: folder(p), about: p, icon: 'file', on: () => { location.hash = sessionLink(id, 'files', p); } }))];
    draw();
  };
  input.addEventListener('input', find);
  input.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); at = (at + (e.key === 'ArrowDown' ? 1 : -1) + rows.length) % Math.max(1, rows.length); draw(); }
    if (e.key === 'Enter' && rows[at]) { e.preventDefault(); pick(rows[at]); }
  });
  d.replaceChildren(el('div', { class: 'palette-find' }, icon('search'), input), list);
  d.showModal();
  find();
}

// ------------------------------------------------------------------ keys
const KEYS = [
  ['Everywhere', [[`${MOD}K`, 'Find sessions, files and commands'], [`${MOD},`, 'Settings'], [`${MOD}B`, 'Fold the side'], [`${MOD}J`, 'Open or close the panel'], ['Alt \u2191 \u2193', 'Session before or after'], ['N', 'New session'], ['?', 'This list']]],
  ['In a session', [['/', 'Go to the message box'], ['1 to 6', 'Changes, Files, Calls, Agents, Plugins, Details'], ['0', 'Close the panel'], ['Escape', 'Close what is open, or end dictation']]],
  ['In the message box', [[() => (keep.get('enter', 'enter') === 'enter' ? 'Enter' : `${MOD}Enter`), 'Send'], [() => (keep.get('enter', 'enter') === 'enter' ? 'Shift Enter' : 'Enter'), 'New line'], ['/', 'Commands, at the start'], ['@', 'Find a file and put its name in']]],
  ['In lists of calls and files', [['\u2191 \u2193', 'Move'], ['\u2190 \u2192', 'Close or open a folder']]],
];
function showKeys() {
  tell('Keys', KEYS.map(([title, keys]) => el('section', null, el('h3', null, title), el('dl', { class: 'keys' }, keys.map(([k, what]) => el('div', null, el('dt', null, el('kbd', null, typeof k === 'function' ? k() : k)), el('dd', null, what)))))));
}
function nextSession(by) {
  const all = [...$('side-list').querySelectorAll('.session-row')], ids = [...new Set(all.map((a) => a.getAttribute('href')))], [, name, id] = parts(), i = name === 'session' ? ids.indexOf(sessionLink(id)) : -1;
  if (ids.length) location.hash = ids[(i + by + ids.length) % ids.length] || ids[0];
}
/** What the keys and the menu of the desktop app can do. */
const DO = {
  new: () => { location.hash = '#/new'; }, find: () => palette(), settings: () => { location.hash = '#/settings'; }, side: () => foldSide(), keys: showKeys, next: () => nextSession(1), previous: () => nextSession(-1),
  search: () => { foldSide(false); $('side').querySelector('.side-search input').focus(); },
  panel: () => { if (screenIsPage()) return; location.hash = sessionLink(screen.id, screen.panel.name ? '' : keep.get('panel.last', 'changes')); },
};
// The desktop app has a menu with the same keys, and some systems tell both the menu and the page of one press.
let didLast = { what: '', by: '', at: 0 };
function act(what, by) {
  const now = Date.now();
  if (!Object.hasOwn(DO, what) || $('ask').open || (didLast.what === what && didLast.by !== by && now - didLast.at < 400)) return;
  didLast = { what, by, at: now };
  DO[what]();
}
document.addEventListener('stewpot-menu', (e) => act(e.detail, 'menu'));
document.addEventListener('keydown', (e) => {
  if (!$('menu').hidden && $('menu').contains(document.activeElement)) { menuKeys(e); return; }
  if (e.defaultPrevented || e.isComposing) return;
  const mod = (mac ? e.metaKey : e.ctrlKey) && !e.altKey, k = e.key.toLowerCase();
  if (mod && k === 'k') { e.preventDefault(); act('find', 'key'); return; }
  if ($('ask').open || $('palette').open) return;
  if (mod && k === ',') { e.preventDefault(); act('settings', 'key'); return; }
  if (mod && k === 'b') { e.preventDefault(); act('side', 'key'); return; }
  if (mod && k === 'j') { e.preventDefault(); act('panel', 'key'); return; }
  if (e.altKey && !e.ctrlKey && !e.metaKey && (e.key === 'ArrowDown' || e.key === 'ArrowUp')) { e.preventDefault(); act(e.key === 'ArrowDown' ? 'next' : 'previous', 'key'); return; }
  if (e.key === 'Escape' && Dictation.on) { Dictation.drop(); return; }
  if (e.metaKey || e.ctrlKey || e.altKey || e.target.closest?.('input, textarea, select, [contenteditable]')) return;
  if (e.key === '?') { e.preventDefault(); showKeys(); } else if (k === 'n') { e.preventDefault(); DO.new(); }
  else if (!screenIsPage()) {
    const tab = Object.keys(TABS)[Number(e.key) - 1];
    if (e.key === '/') { e.preventDefault(); screen.box.focus(); } else if (e.key >= '1' && tab) location.hash = sessionLink(screen.id, tab); else if (e.key === '0') location.hash = sessionLink(screen.id);
  }
});
document.addEventListener('pointerdown', (e) => { const m = $('menu'); if (!m.hidden && !m.contains(e.target) && !m.anchor?.contains(e.target)) shutMenu(); });
$('palette').addEventListener('click', (e) => { if (e.target === $('palette')) $('palette').close(); });
window.addEventListener('resize', () => { shutMenu(); if (!$('panel').hidden) panelWidth(keep.get('panel.width', innerWidth * 0.42)); });

// ------------------------------------------------------------------ what is shown
/** Ask what waits and what sessions do, for the side and the title. */
let ticking = null;
function tick() {
  ticking ||= Promise.all([openRequests(), loadInbox().catch(() => {})]).then(([r]) => r, () => null).then((r) => {
    ticking = null;
    if (r) waitingCount = r.approvals.length + r.questions.length;
    drawSide();
    setTitle();
  });
  return ticking;
}
function setTitle() {
  if (screen && screenIsPage()) document.title = `${waitingCount ? `(${waitingCount}) ` : ''}${screen.title} - Stewpot`;
}

/** Load the current screen, and draw it when something changed and nobody is typing in it. */
async function refresh(force) {
  const mine = round, s = screen;
  if (!s) return;
  try {
    if (s.panel) { await Promise.all([s.poll(), s.panel.poll()]); return; }
    const data = await s.load(force === true);
    if (mine !== round) return;
    const state = JSON.stringify(data) + (s.keepsTyping ? '' : Math.floor(Date.now() / 60000));
    const active = document.activeElement;
    const typing = $('screen').contains(active) && active.matches('input:not([type=checkbox]), textarea') && active.value && force !== true;
    if (state === shown || typing || $('ask').open || (s.keepsTyping && !$('menu').hidden) || s.holds?.()) return;
    const key = active?.dataset?.key;
    const opened = new Map([...$('screen').querySelectorAll('details[data-key]')].map((d) => [d.dataset.key, d.open]));
    shown = state;
    const y = $('screen').scrollTop;
    $('screen').replaceChildren(el('div', { class: `page ${s.cls || ''}` }, [s.draw(data)].flat(Infinity).filter(Boolean)));
    for (const d of $('screen').querySelectorAll('details[data-key]')) if (opened.has(d.dataset.key)) d.open = opened.get(d.dataset.key);
    if (key) [...$('screen').querySelectorAll('[data-key]')].find((n) => n.dataset.key === key)?.focus({ preventScroll: true });
    $('screen').scrollTop = y;
    s.after?.();
  } catch (e) {
    if (mine !== round) return;
    if (shown || s.panel) { if (s.panel && $('screen').querySelector('.turn')) return; toast(e.message); } else $('screen').replaceChildren(el('div', { class: 'page' }, head(s.title), el('p', { class: 'problem' }, e.message)));
  }
}

/** The connection is there, for the first time or again. What a page offers depends on what this browser
 *  may do, which the greeting says, so nothing is drawn before it. */
let begun = false;
async function opened() {
  tick();
  loadThemes().then(renewTheme).catch(() => {});
  if (begun) { refresh(); return; }
  begun = true;
  go();
  news();
  // What new sessions begin with is in the settings. The greeting only has the provider's own.
  if (usualModel && may('manage_config')) usualModel = (await call('settings/list').catch(() => null))?.changeable?.find((c) => c.key === 'model')?.now || usualModel;
  drawSide();
  if (screen === SCREENS.new) refresh();
}

function go() {
  const [, name, id, tab, rest] = parts();
  // Pages that moved keep their addresses.
  if (!begun) return;
  if (name === 'review' && id) { location.replace(sessionLink(id, 'changes')); return; }
  if (name === 'session' && id && screen?.panel && screen.id === id) { if (TABS[tab]) keep.set('panel.last', tab); screen.show(tab, rest); drawSide(); return; }
  if (name === 'settings' && screen === SCREENS.settings) { screen.part = id || null; shown = ''; $('screen').scrollTop = 0; refresh(); return; }
  round++;
  shown = '';
  screen?.close?.();
  Attach.forget();
  if (name === 'session' && id) {
    screen = sessionScreen(id);
    screen.show(tab, rest);
    if (TABS[tab]) keep.set('panel.last', tab);
    if (matchMedia('(hover: hover)').matches && may('send_turns')) screen.box.focus({ preventScroll: true });
  } else {
    screen = Object.hasOwn(ONE, name || '') && id ? ONE[name](id) : Object.hasOwn(SCREENS, name || '') ? SCREENS[name] : SCREENS.new;
    // On a phone the list is a screen of its own, and the first one.
    document.body.dataset.at = name === 'sessions' || !name ? 'list' : 'main';
    screen.part = id || null;
    $('screen').replaceChildren(el('div', { class: 'page' }, head(screen.title)));
    $('screen').scrollTop = 0;
    setTitle();
  }
  drawSide();
  refresh();
  sayWatching();
}

// A question belongs to the screen it was asked on.
window.addEventListener('hashchange', () => { $('ask').close(); $('palette').close(); shutMenu(); const before = screen; go(); if (before !== screen && screenIsPage()) $('screen').focus({ preventScroll: true }); });
document.addEventListener('visibilitychange', () => {
  if (socket?.readyState !== WebSocket.OPEN) return;
  sayWatching();
  if (!document.hidden) { refresh(); tick(); }
});
buildSide();
foldSide(keep.get('side.small', false));
$('screen').replaceChildren(el('p', { class: 'page quiet' }, 'Connecting…'));
connect();
setInterval(() => {
  if (socket.readyState !== WebSocket.OPEN) return;
  sayWatching();
  news();
  if (!document.hidden) { refresh(); tick(); }
}, 3000);
