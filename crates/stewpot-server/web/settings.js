'use strict';
// Everything that can be set, in sections.

// ------------------------------------------------------------------ settings
const MASK_KINDS = { credentials: 'Keys, passwords and tokens', email: 'Email addresses', phone: 'Phone numbers', card: 'Payment card numbers', bank_account: 'Bank accounts', national_id: 'National IDs' };
const MASK_ACTIONS = [['off', 'Not looked for'], ['report', 'Left as they are, and counted'], ['stand_in', 'Replaced by a stand-in, the same one each time'], ['hide', 'Hidden'], ['refuse', 'Hidden, and what would send them is refused']];
const COUNTS = { new_sessions: 'Counts for new sessions.', opened_sessions: 'Counts for sessions that start or are opened again. Those that are open keep what they have.', at_once: 'Counts at once for this service and the commands it starts.' };
const FROM = { user: 'your file', administrator: 'the administrator\u2019s file', project: 'the project\u2019s file', 'built-in': 'not set in a file' };
const HELD = { locked: 'Locked by the administrator of this computer.', limited: 'The administrator set a limit. You can only be stricter.' };
// Names of themes, for the page, the commands and the menu.
const THEME_NAMES = { auto: 'As the system has it', light: 'Light', dark: 'Dark', 'light-high-contrast': 'Light, high contrast', 'dark-high-contrast': 'Dark, high contrast' };
const VISION_NAMES = { default: 'All colours', 'red-green': 'Red and green look alike', 'blue-yellow': 'Blue and yellow look alike', monochrome: 'No colours' };
const setName = (k) => ({ model: 'Usual model', mode: 'Mode of new sessions', reviewer_model: 'Second model in auto mode', 'network.only': 'Only these hosts', 'network.block': 'Never these hosts' })[k]
  || MASK_KINDS[k.replace('masking.kinds.', '')] || k.replace(/^guardrails\.use\.|^external_agents\.|\.enabled$/g, '');
const optionsOf = (c) => (c.key === 'mode' ? MODE_CHOICES : MASK_ACTIONS);
function setValue(c) {
  if (c.kind === 'switch') return c.now ? 'On' : 'Off';
  if (c.kind === 'hosts') return c.now?.length ? c.now.join(', ') : c.key === 'network.only' ? (c.now ? 'No host at all' : c.from === 'administrator' ? 'As the administrator says' : 'Any host') : c.from === 'administrator' ? 'As the administrator says' : 'None';
  if (c.kind === 'choice') return (optionsOf(c).find(([v]) => v === c.now) || [0, 'Different by place or form, as a file says'])[1];
  return c.now || (c.key === 'model' ? usualModel || 'None' : 'The one the session uses');
}

/** Change one setting. When less will be protected, the service says what, and only a yes to that counts. */
async function changeSetting(c, version, fields, read) {
  let lost = null, value;
  const send = (confirmed) => post('/auth/settings', { key: c.key, value, version, ...(confirmed && { confirmed }) });
  const first = async (values) => {
    value = read(values);
    try { await send(); } catch (e) {
      if (!e.confirm) throw e;
      lost = e.confirm;
    }
  };
  try {
    if (fields) { if (!(await ask({ title: setName(c.key), body: el('p', { class: 'small quiet' }, COUNTS[c.counts]), fields, action: 'Save', work: first }))) return; } else await first();
    if (lost && !(await ask({
      title: 'This protects less', danger: true, action: 'Change it anyway', work: () => send(lost),
      body: el('div', { class: 'stack' }, el('p', null, 'After this change:'), el('ul', { class: 'lost' }, lost.map((l) => el('li', { class: 'wrap' }, l)))),
    }))) return;
    toast(`Saved. ${COUNTS[c.counts]}`);
  } finally { await refresh(true); }
}

function editSetting(c, version) {
  const change = (fields, read) => changeSetting(c, version, fields, read);
  if (c.kind === 'switch') return change(null, () => !c.now);
  if (c.kind === 'model') return change(modelField(c.own ? c.now : ''), (v) => v.model.trim() || null);
  if (c.kind === 'choice') return change(pickField(setName(c.key), 'value', c.own ? c.now : '', [['', 'Not set in your file'], ...(c.now === 'mixed' ? [['mixed', 'As it is']] : []), ...optionsOf(c)]), (v) => {
    if (v.value === 'mixed') throw new Error('Choose what should happen everywhere.');
    return v.value || null;
  });
  const hosts = (v) => v.hosts.split(/[\s,]+/).filter(Boolean);
  const area = el('label', null, 'Hosts ', el('span', { class: 'small quiet' }, 'one in a line, such as example.com or *.example.com'), el('textarea', { name: 'hosts', rows: 6, value: (c.now || []).join('\n'), spellcheck: false }));
  if (c.key === 'network.block') return change(area, hosts);
  return change([pickField('Connect to', 'which', c.now ? 'only' : 'any', [['any', 'Any host'], ['only', 'Only these hosts']]), area], (v) => {
    if (v.which === 'any') return null;
    if (!hosts(v).length) throw new Error('Name a host. Without one, nothing could be reached, no model either.');
    return hosts(v);
  });
}

/** What a person sets in the file only: anything that starts programs, opens files or folders, or lets more
 *  through than a browser may decide. `line` is right as it stands; a test reads each with the service's own parser. */
const FILE_ONLY = {
  models: [
    { key: 'fallback_models', name: 'Models to fall back to', about: 'Tried in this order when the usual one does not answer.', line: `fallback_models = ["openai/gpt-5"]` },
    { key: 'compaction_model', name: 'Model that shortens long sessions', about: 'Without one, the session\u2019s own model does it.', line: `compaction_model = "openai/gpt-5-mini"` },
    { key: 'compact_at', name: 'When long sessions are shortened', about: 'In tokens, by estimate. Set it below the room of a small model. Usually 150,000, or less once a model said that it was full.', line: `compact_at = 24000` },
    { key: 'dictation', name: 'Dictation', about: 'A program of yours, or a server, that turns speech into text. Without one, the browser does it if it can.', words: 'speech voice microphone whisper transcription', line: `[dictation]
command = "whisper-cli"
args = ["-m", "~/models/ggml-base.bin", "-l", "{language}", "-nt", "-np", "-f", "{file}"]` },
  ],
  permissions: [
    { key: 'allow', name: 'Allow rules', about: 'What runs without asking you. Each lets more through, so a person writes them on the computer.', words: 'permissions rule', line: `[[allow]]
id = "run-tests"
match = "command"
program = "npm"
args = ["test"]` },
    { key: 'deny', name: 'Deny rules', about: 'What never runs, in no mode.', words: 'permissions rule forbid', line: `[[deny]]
id = "no-production"
match = "host"
host = "*.prod.example.com"` },
    { key: 'after_untrusted', name: 'After untrusted content', about: 'Whether risky calls are checked again once text from outside was read: off, review or ask.', words: 'injection', line: `after_untrusted = "ask"` },
    { key: 'review_all', name: 'Second model looks at every call', about: 'In auto mode, also at calls that a rule allows.', line: `review_all = true` },
    { key: 'reviewer_guidance', name: 'Words for the second model', about: 'What it should keep in mind when it decides.', line: `reviewer_guidance = "Never allow changes to the billing folder."` },
    { key: 'own_copy', name: 'New sessions work in their own copy', about: 'The folder stays as it is until you bring the changes back.', line: `own_copy = true` },
    { key: 'no_push', name: 'No pushes from Stewpot', about: 'Turns off pushing, pull requests and their checks. Commits stay possible.', words: 'github git', line: `no_push = true` },
    { key: 'hooks', name: 'Hooks', about: 'Programs of yours that run at certain moments and can stop a call.', line: `[[hooks]]
event = "PreToolUse"
matcher = "Bash|Write"
command = "./check.sh"` },
  ],
  sandbox: [
    { key: 'sandbox.network', name: 'Hosts that commands may reach', about: 'Commands reach none by themselves.', words: 'internet', line: `[sandbox]
network = ["registry.npmjs.org"]` },
    { key: 'sandbox.write', name: 'Folders outside the project that commands may change', about: 'They change nothing else.', line: `[sandbox]
write = ["~/logs"]` },
    { key: 'sandbox.allow', name: 'What servers and hooks of others may use', about: 'For one server, hook or plugin at a time.', line: `[[sandbox.allow]]
from = "plugin:acme.kit"
server = "docs"
network = ["docs.example.com"]` },
    { key: 'limits', name: 'Limits of commands and subagents', about: 'Memory, processor time, processes and the longest time of a command; how many subagents, and how deep.', words: 'cpu ram timeout nesting', line: `[limits]
memory = "4 GB"` },
  ],
  masking: [{ key: 'masking.patterns', of: 'masking', name: 'Words and patterns of your own', about: 'Such as customer numbers or names of projects.', line: `[[masking.patterns]]
name = "customer"
pattern = "CUST-[0-9]{6}"` }],
  guardrails: [{ key: 'guardrails.rule', of: 'guardrails', name: 'Guardrails of your own', about: 'With words, a pattern, a question to a model, or a program.', line: `[[guardrails.rule]]
name = "no-customers"
at = ["request", "answer"]
words = ["Blue Heron"]
then = "hide"` }],
  checks: [
    { key: 'checks', name: 'Checks', about: 'Commands of the project that run before an agent is done, such as its tests.', words: 'test lint', line: `[checks.tests]
run = "npm test"
files = ["*.js"]` },
    { key: 'setup', name: 'Setup of copies', about: 'Commands that install what a new copy of a project lacks.', words: 'install', line: `[setup.npm]
run = "npm ci"
files = ["package-lock.json"]
sandbox = { network = ["registry.npmjs.org"] }` },
    { key: 'lsp_servers', name: 'Language servers', about: 'They tell of errors after a change, and find where things are defined.', words: 'lsp', line: `[lsp_servers.rust]
command = "rust-analyzer"
extensions = [".rs"]` },
  ],
  external: [{ key: 'external_agents', name: 'An agent of your own', about: 'Any program that speaks the Agent Client Protocol, or an agent on another computer.', words: 'acp a2a', line: `[external_agents.mine]
command = "my-agent"
args = ["--acp"]` }],
  servers: [{ key: 'mcp_servers', name: 'MCP servers', about: 'Programs and services that bring tools of their own. Each call goes through the same rules.', words: 'model context protocol tools', line: `[mcp_servers.docs]
url = "https://mcp.example.com/mcp"` }],
  memory: [{ key: 'flags.memory', name: 'Memory', about: 'What agents keep from one session to the next. It is on unless the file says otherwise.', on: 'On', line: `[flags]
memory = false` }, { key: 'memory.search_model', name: 'Model that searches memory by meaning', about: 'Without one, only words are looked for. What is remembered is sent to it.', words: 'embedding semantic vector', line: `[memory]
search_model = "openai/text-embedding-3-small"` }],
  budgets: [
    { key: 'budgets.max_cost_usd', name: 'Most US dollars for a session', about: 'The session stops there.', words: 'cost money', line: `[budgets]
max_cost_usd = 5.0` },
    { key: 'budgets.max_tokens', name: 'Most tokens for a session', about: 'For models without a known price.', line: `[budgets]
max_tokens = 2000000` },
    { key: 'budgets.max_wall_secs', name: 'Longest time for one message, in seconds', about: 'Waiting for you does not count.', line: `[budgets]
max_wall_secs = 3600` },
    { key: 'budgets.max_age_secs', name: 'Longest life of a session, in seconds', about: 'After it, the session does no more work.', words: 'deadline', line: `[budgets]
max_age_secs = 86400` },
    { key: 'budgets.max_idle_secs', name: 'Close a session after, in seconds without work', about: 'You can open it again.', words: 'idle timeout', line: `[budgets]
max_idle_secs = 7200` },
    { key: 'budgets.max_steps_per_turn', name: 'Most steps for one message', line: `[budgets]
max_steps_per_turn = 100` },
    { key: 'budgets.max_turns', name: 'Most messages for a session', line: `[budgets]
max_turns = 50` },
  ],
  notifications: [
    { key: 'notifications.web', name: 'In the open app', about: 'Whether this app and other clients are told.', on: 'On', cmd: `stewpot notifications app on` },
    { key: 'notifications.kinds', name: 'What they are about', cmd: `stewpot notifications kind finished on` },
    { key: 'notifications.webhook', name: 'To another service', about: 'The address is often a key itself, so it is given on the computer.', words: 'slack webhook', cmd: `stewpot notifications send-to` },
  ],
  telemetry: [{ key: 'telemetry', name: 'Where telemetry goes', about: 'To a collector of yours, over OpenTelemetry. The values of headers are kept apart from the file.', words: 'otel opentelemetry otlp traces', cmd: `stewpot telemetry send-to https://otel.example.com:4318` }],
  storage: [
    { key: 'storage.sessions_retention_days', name: 'Delete sessions after, in days without use', about: 'Without it they stay until you delete them. Named agents and open tasks keep theirs.', words: 'retention history', on: 'Never', line: `[storage]
sessions_retention_days = 90` },
    { key: 'storage.encrypt', name: 'Encrypt new sessions', about: 'Each gets a key of its own, which is deleted with the session. What is left of it elsewhere can then not be read.', words: 'encryption key delete privacy', on: 'Off', line: `[storage]
encrypt = true` },
    { key: 'storage.scratch_max', name: 'Most room for one scratch folder', words: 'disk', line: `[storage]
scratch_max = "2 GB"` },
    { key: 'storage', name: 'Where sessions are kept', about: 'In files on this computer unless the file names a database or a bucket.', words: 'postgres s3 disk', on: 'Files on this computer', line: `[storage]
sessions = "~/stewpot-sessions"` },
    { key: 'skills.disabled', name: 'Skills that are turned off', line: `[skills]
disabled = ["draw-charts"]` },
    { key: 'plugins.disabled', name: 'Plugins that are turned off', line: `[plugins]
disabled = ["acme.kit"]` },
    { key: 'flags', name: 'Parts of Stewpot that are on or off', about: 'Each part has a name, such as tools.search.', words: 'features experimental', on: 'As they come', line: `[flags]
"tools.search" = true` },
  ],
};
/** The sections, in order: [address, icon, title, what it is about, which settings the browser can change]. */
const SECTIONS = [
  ['appearance', 'plan', 'Appearance and keys', 'How this browser shows Stewpot. Kept in this browser, and nobody else sees it.', () => false],
  ['models', 'model', 'Models', 'Which models do the work, and which providers are set up.', (k) => ['model', 'reviewer_model'].includes(k)],
  ['permissions', 'policy', 'What agents may do', 'The mode sessions start in, and the rules that count in every mode.', (k) => k === 'mode'],
  ['sandbox', 'copies', 'Sandbox and network', 'What holds the programs that agents start, and where anything can connect to.', (k) => k.startsWith('network.')],
  ['masking', 'untrusted', 'Masking', 'What happens to sensitive information before a model, the stored session, telemetry or a server gets it.', (k) => k.startsWith('masking.')],
  ['guardrails', 'guardrail', 'Guardrails', 'Rules that look at what goes to a model, what comes back, and what tools are asked to do.', (k) => k.startsWith('guardrails.')],
  ['checks', 'check', 'Checks, setup and language servers', 'Commands of a project that show whether the work is right.', () => false],
  ['external', 'agents', 'External agents', 'Other agent programs that a session here can give work to.', (k) => k.startsWith('external_agents.')],
  ['servers', 'tool', 'MCP servers', 'Where agents get more tools.', () => false],
  ['plugins', 'files', 'Plugins and hooks', 'What others wrote for Stewpot, what it may do, and what was changed when. Hooks of projects are approved on the command line, with stewpot hooks.', () => false],
  ['memory', 'memory', 'Memory', 'What agents remember between sessions.', () => false],
  ['budgets', 'schedules', 'Budgets', 'Where a session stops by itself. Agents have limits for each day too, on the Team page.', () => false],
  ['notifications', 'notifications', 'Notifications', 'How Stewpot tells you that something needs you.', () => false],
  ['telemetry', 'calls', 'Telemetry', 'What Stewpot sends about its work, for tools like Jaeger or Grafana.', () => false],
  ['storage', 'files', 'Storage and parts', 'Where things are kept, and what is turned off.', () => false],
];

/** Text to take along to the file or the command line. */
const copyButton = (text, what) => button([icon('copy', 'small-icon'), 'Copy'], async () => { await navigator.clipboard.writeText(text); toast(`${what} copied`); }, 'slim', `copy-${text.slice(0, 40)}`);
const takeAlong = (text, where) => el('div', { class: 'along' }, el('p', { class: 'small quiet' }, where), el('div', { class: 'along-text' }, el('pre', null, text), copyButton(text, 'Lines')));

/** One setting: what it is, what counts and where that comes from, and what can be done about it. */
function settingRow({ key, name, about, value, from, held, counts, action, more, control }) {
  return el('li', { class: 'setting', 'data-key': `row-${key}` },
    el('div', { class: 'setting-about' }, el('h3', null, name), about && el('p', { class: 'small quiet' }, about)),
    control || el('div', { class: 'setting-now' }, el('p', { class: 'wrap' }, value), from && el('p', { class: 'small quiet' }, from, held && [' ', el('span', { class: 'held' }, icon('policy', 'small-icon'), held)]), counts && el('p', { class: 'small quiet' }, counts)),
    action && el('div', { class: 'setting-do' }, action), more);
}
const fromText = (from) => (from === 'built-in' || !from ? 'Default.' : `From ${FROM[from] || from}.`);

const settings = {
  title: 'Settings', cls: 'settings', query: '', tried: {},
  load: seldom(async () => {
    const quiet = (method) => (knows(method) ? call(method).catch(() => null) : null);
    const [themes, s, r, have, sent, servers, external, changes, plugins] = await Promise.all([loadThemes().then(async (l) => { await renewTheme(); return l; }).catch(() => null), may('manage_config') ? call('settings/list') : null, fetch('/auth/devices'), models().catch(() => null), quiet('telemetry/get'), quiet('mcp/list'), quiet('external_agent/list'), quiet('change/list'), quiet('plugin/list')]);
    if (!r.ok) throw new Error('The settings could not be read.');
    const d = await r.json();
    return { ...(s || { settings: [], changeable: [], left_out: [], none: true }), have, sent, servers, external, changes, plugins, refused: themes?.refused, themes: ownThemes, look: [Theme.get('theme'), Theme.why()], until: d.devices.find((x) => x.id === d.this)?.settings_until || 0 };
  }),
  draw: (s) => {
    const open = s.until * 1000 > Date.now();
    /** Opens settings for a quarter of an hour, with a code that only somebody at the computer can get. */
    const unlock = (then) => async () => {
      const f = await ask({
        title: 'Change settings in this browser', action: 'Allow changes',
        body: [el('p', null, 'Run this on the computer that runs Stewpot, and paste the code it prints. This browser can then change settings for 15 minutes.'), takeAlong('stewpot web settings', 'On that computer')],
        fields: el('label', null, 'Code', el('input', { name: 'code', autocomplete: 'off', required: true, spellcheck: false })),
        work: (v) => post('/auth/settings/allow', { code: v.code.trim() }),
      });
      if (!f) return;
      await refresh(true);
      await then?.();
    };
    const changing = (c) => (open ? () => editSetting(c, s.version) : unlock(() => toast('This browser can change settings now')));
    /** When a change counts is said once for a section, unless its settings differ. */
    const countsOf = (c) => { const mine = SECTIONS.find((x) => x[4](c.key))?.[4]; return mine && s.changeable.find((x) => mine(x.key)).counts; };
    const own = (c) => {
      const word = c.kind === 'switch' ? (c.now ? 'Turn off' : 'Turn on') : 'Change';
      const stuck = c.held === 'locked' || (c.kind === 'switch' && c.held === 'limited' && c.now);
      return { key: c.key, name: setName(c.key), about: c.about && c.about[0].toUpperCase() + c.about.slice(1), value: setValue(c), from: fromText(c.from), held: HELD[c.held], counts: c.counts !== countsOf(c) && COUNTS[c.counts],
        action: !stuck && el('button', { type: 'button', 'data-key': c.key, 'aria-label': `${word}: ${setName(c.key)}`, on: { click: press(changing(c)) } }, word) };
    };
    const inFile = (x) => {
      const of = x.of || x.key, hits = s.settings.filter((y) => y.key === of || y.key.startsWith(`${of}.`)).filter((y) => x.key !== 'storage' || !/^storage\.(scratch|sessions_retention)/.test(y.key)).filter((y) => x.key !== 'flags' || y.key !== 'flags.memory');
      const value = hits.map((y) => (y.key === of ? y.value : `${y.key.slice(of.length + 1)}: ${y.value}`)).join(', ');
      return { ...x, value: x.of && !value ? 'None' : value || x.on || 'Not set', from: (value || x.on) && fromText(hits[0]?.from), held: HELD[hits.find((y) => y.held)?.held],
        more: el('details', { class: 'setting-line', 'data-key': `line-${x.key}` }, el('summary', null, x.cmd ? 'How to change it' : 'How to set it in the file'),
          x.cmd ? takeAlong(x.cmd, 'Run this on the computer that runs Stewpot:') : takeAlong(x.line, 'For example, in config.toml on the computer that runs Stewpot:')) };
    };
    const extra = { appearance: () => refusedPart(s.refused), models: () => providersPart(s.have), sandbox: () => null, masking: () => maskingTry(settings.tried), guardrails: () => guardrailsTry(settings.tried), external: () => externalPart(s.external), servers: () => serversPart(s.servers), plugins: () => [pluginsPart(s.plugins, (work) => (open ? work : unlock(work))), changesPart(s.changes)],
      memory: () => el('p', null, el('a', { href: '#/memory' }, 'See and change what they remember')), budgets: () => el('p', null, el('a', { href: '#/team' }, 'Daily limits of agents')),
      notifications: () => el('p', null, el('a', { href: '#/notifications' }, 'Notifications of this browser, and what was sent')), telemetry: () => s.sent && el('p', null, telemetryLine(s.sent).flat().slice(0, -1)) };
    const all = SECTIONS.map(([id, sign, title, about, mine]) => ({ id, sign, title, about, counts: COUNTS[s.changeable.find((c) => mine(c.key))?.counts], rows: id === 'appearance' ? appearanceRows() : [...s.changeable.filter((c) => mine(c.key)).map(own), ...(s.none ? [] : (FILE_ONLY[id] || []).map(inFile))] }));
    const box = el('div', { class: 'settings-main' }), nav = el('nav', { class: 'settings-nav', 'aria-label': 'Sections' });
    const section = (x, whole) => el('section', { class: 'group' }, el('h2', null, x.title), el('p', { class: 'quiet section-about' }, x.about, x.counts && ` ${x.counts}`), whole && x.id === 'appearance' && lookSample(),
      x.rows.length > 0 && el('ul', { class: 'list' }, x.rows.map(settingRow)), whole && extra[x.id]?.());
    const paint = () => {
      const now = all.find((x) => x.id === settings.part), found = Logic.findSettings(all, settings.query);
      nav.replaceChildren(...all.map((x) => el('a', { href: `#/settings/${x.id}`, 'aria-current': !settings.query && x === (now || (!phone.matches && all[0])) ? 'page' : null, on: { click: () => { settings.query = search.value = ''; } } }, icon(x.sign), el('span', null, x.title))));
      box.parentElement?.classList.toggle('at-list', !now && !settings.query);
      box.replaceChildren(...(settings.query ? (found.length ? found.map((x) => section(x)) : [empty('Nothing fits', 'Try another word, such as mode, budget or email.')]) : [section(now || all[0], true)]));
    };
    const search = el('input', { type: 'search', placeholder: 'Find a setting', 'aria-label': 'Find a setting', value: settings.query, 'data-key': 'find-setting', on: { input: () => { settings.query = search.value; paint(); } } });
    const page = el('div', { class: 'settings-body' }, nav, box);
    paint();
    page.classList.toggle('at-list', !all.some((x) => x.id === settings.part) && !settings.query);
    return [
      el('div', { class: 'head' }, el('h1', null, el('a', { class: 'only-phone back', href: '#/settings', 'aria-label': 'All sections' }, icon('back')), 'Settings'), el('div', { class: 'settings-find' }, icon('search'), search)),
      s.problem && el('div', { class: 'setup' }, el('h2', null, 'The settings cannot be used'), el('p', { class: 'wrap' }, s.problem), el('p', null, 'No session starts until this is put right in the file, on the computer that runs Stewpot.')),
      s.none ? el('p', null, 'This browser may not see the settings of Stewpot. How it looks can still be chosen.')
        : !s.problem && el('div', { class: `unlock${open ? ' open' : ''}` }, icon('policy'), el('p', null, open ? `This browser can change settings until ${new Date(s.until * 1000).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })}.` : 'Settings are read here. To change some of them, somebody at the computer has to allow it.'), !open && button('Allow changes', unlock(), '', 'unlock')),
      page,
      s.left_out.length > 0 && el('section', { class: 'group' }, el('h2', null, 'What does not count'), el('ul', { class: 'list' }, s.left_out.map((x) => el('li', { class: 'wrap' }, x)))),
      s.file && el('p', { class: 'small quiet wrap foot' }, `Your file: ${short(s.file)}.`, s.administrator && ` The administrator\u2019s file: ${s.administrator}.`, ' A project can have settings of its own: run ', el('code', null, 'stewpot config show'), ' in its folder to see them.'),
    ];
  },
};

// ------------------------------------------------------------------ how it looks, in this browser
function appearanceRows() {
  const pickOne = (key, name, about, options, now, set, words) => ({ key, name, about, words, control: el('div', { class: 'setting-now' }, el('select', { 'aria-label': name, 'data-key': `look-${key}`, on: { change: (e) => set(e.target.value) } }, options.map(([v, t]) => el('option', { value: v, selected: v === now }, t)))) });
  const theme = (what) => (v) => { Theme.set(what, v); refresh(true); };
  const now = Theme.get('theme'), missing = Theme.isOwn(now) && !ownThemes.some((t) => t.id === now);
  const themes = [...Theme.THEMES.map((t) => [t, THEME_NAMES[t]]), ...ownThemes.map((t) => [t.id, themeLabel(t)]), ...(missing ? [[now, `${Theme.name()} (not there)`]] : [])];
  const wear = (v) => wearTheme(v).catch((e) => toast(e.message)).then(() => refresh(true));
  return [
    pickOne('theme', 'Theme', THEME_WHY[Theme.why()]?.(Theme.name()) || 'High contrast follows the system too, when the system asks for it. Your own themes are files in the folder themes of your settings.', themes, now, wear, `dark light colour color mode contrast ${ownThemes.map((t) => t.name).join(' ')}`),
    pickOne('vision', 'Colour vision', 'Chooses colours that stay apart for you. Signs and words say the same in each.', Theme.VISIONS.map((v) => [v, VISION_NAMES[v]]), Theme.get('vision'), theme('vision'), 'colour color blind blindness protanopia deuteranopia tritanopia achromatopsia monochrome'),
    pickOne('text', 'Text size', null, [['small', 'Small'], ['usual', 'Usual'], ['large', 'Large'], ['largest', 'Largest']], Theme.get('text'), theme('text'), 'font zoom'),
    pickOne('enter', 'Key that sends a message', 'The other one makes a new line. On a phone, only the button sends.', [['enter', 'Enter'], ['mod', `${MOD}Enter`]], keep.get('enter', 'enter'), (v) => keep.set('enter', v === 'enter' ? null : v), 'keyboard'),
    pickOne('spoken', 'Language you dictate in', 'Without a choice it is that of this browser, or what the settings of your own program or server say.', [['', 'Not chosen'], ...['en-US', 'en-GB', 'en-IN', 'de-DE', 'es-ES', 'fr-FR', 'hi-IN', 'it-IT', 'ja-JP', 'ko-KR', 'nl-NL', 'pl-PL', 'pt-BR', 'zh-CN'].map((l) => [l, new Intl.DisplayNames([], { type: 'language' }).of(l)])], keep.get('dictation.lang', ''), (v) => keep.set('dictation.lang', v || null), 'microphone speech voice'),
    ...(keep.get('dictation.away', false) ? [{ key: 'away', name: 'Dictation through the browser\u2019s maker', about: 'You agreed that the browser may send what you say to its maker.', value: 'Agreed', action: button('Take it back', () => { keep.set('dictation.away', null); toast('It asks again next time'); refresh(true); }, '', 'away') }] : []),
    ...(keep.get('dictation.to', null) ? [{ key: 'spoken-to', name: 'Where dictation goes', about: `You agreed that what you say goes to ${clean(keep.get('dictation.to', ''))} to become text.`, value: 'Agreed', action: button('Take it back', () => { keep.set('dictation.to', null); toast('It asks again next time'); refresh(true); }, '', 'spoken-to') }] : []),
    { key: 'keys', name: 'Keys', about: 'What the keyboard can do here.', value: `${MOD}K finds everything`, words: 'keyboard shortcuts', action: button('Show all', showKeys, '', 'show-keys') },
  ];
}
/** Files in the user's folder that are no themes, and why. */
const refusedPart = (refused) => refused?.length > 0 && el('div', { class: 'beside' }, el('h3', null, 'Themes that are not used'), el('ul', { class: 'list' }, refused.map((r) => el('li', { class: 'wrap' }, el('b', null, r.file), el('p', { class: 'small quiet' }, r.why)))));
/** A diff, states and a request in the colours that were chosen. */
function lookSample() {
  const line = (sign, cls, no, ...text) => el('div', { class: `l ${cls}` }, el('span', { class: 'n', 'data-n': sign === '+' ? '' : no }), el('span', { class: 'n', 'data-n': cls === 'del' ? '' : no }), el('span', { class: 's' }, sign), el('span', { class: 'c' }, text));
  const bar = (cls, from, wide, name) => { const b = el('span', { class: `bar ${cls}` }); b.style.setProperty('left', `${from}%`); b.style.setProperty('width', `${wide}%`); return el('div', { class: 'sample-bar' }, el('span', { class: 'small' }, name), el('span', { class: 'track' }, b)); };
  const mark = (cls, name) => el('span', { class: 'sample-state' }, el('span', { class: `state-mark ${cls}` }), name);
  const code = el('div', { class: 'lines diff' }, line('', '', '3', el('span', { class: 't-k' }, 'const'), ' tax = ', el('span', { class: 't-n' }, '0.19'), ';'), line('\u2212', 'del', '4', 'total = ', el('mark', null, 'sum'), '(items);'), line('+', 'add', '4', 'total = ', el('mark', null, 'sumOf'), '(items, tax); ', el('span', { class: 't-c' }, '// with tax')));
  code.style.setProperty('--w', '4ch');
  return el('div', { class: 'sample', role: 'img', 'aria-label': 'A diff, a timeline and a request in the chosen colours' },
    el('div', { class: 'code' }, el('div', { class: 'bar' }, el('span', { class: 'path' }, 'prices.js'), plusMinus(1, 1)), code),
    el('div', { class: 'sample-side' }, el('div', { class: 'sample-states' }, mark('ok', 'Done'), mark('running', 'Running'), mark('failed', 'Failed'), el('span', { class: 'state waiting' }, 'Waiting for you')),
      bar('turn', 0, 96, 'Turn'), bar('model', 2, 34, 'Model'), bar('tool ok', 38, 22, 'Tool'), bar('tool failed', 62, 14, 'Failed'), bar('tool running', 78, 18, 'Running')),
    el('div', { class: 'ticket' }, el('h3', null, 'npm install wants to run'), el('div', { class: 'row' }, el('span', { class: 'button main' }, 'Allow once'), el('span', { class: 'button' }, 'Reject'))));
}

// ------------------------------------------------------------------ what belongs to a section
function providersPart(have) {
  if (!have) return null;
  const by = new Map(), silent = have.unlisted || [];
  for (const m of have.models) by.set(m.model.split('/')[0], (by.get(m.model.split('/')[0]) || 0) + 1);
  return el('div', { class: 'beside' }, el('h3', null, 'Providers'),
    by.size + silent.length > 0 ? el('ul', { class: 'list' }, [...by].map(([p, n]) => el('li', { class: 'entry' }, el('div', null, el('b', null, p)), el('span', { class: 'small quiet' }, plural(n, 'model')))),
      silent.map((u) => el('li', { class: 'entry' }, el('div', { class: 'wrap' }, el('b', null, u.provider), el('p', { class: 'small quiet' }, 'Gave no list of its models. They still work by name.', ' ', firstLine(u.why)))))) : el('p', { class: 'quiet' }, 'None is set up.'),
    el('p', { class: 'small quiet' }, 'Keys are never shown, and are given on the computer only.'), takeAlong('stewpot login anthropic', 'To set one up, run this there. chatgpt and openai work too:'));
}
function externalPart(d) {
  const all = d?.agents.filter((a) => a.enabled || a.problem === undefined) || [];
  return all.length > 0 && el('div', { class: 'beside' }, el('h3', null, 'Ready to use'), el('ul', { class: 'list' }, all.map((a) => el('li', null, el('b', null, a.name), a.problem ? el('p', { class: 'small bad' }, a.problem) : el('p', { class: 'small quiet' }, a.description, ' ', heldBy(a)), a.enabled && !a.problem && el('p', { class: 'small quiet' }, [a.own_copy && 'Works in its own copy.', a.network.length > 0 && `May reach ${a.network.join(', ')}.`, a.write.length > 0 && `May change ${a.write.map(short).join(', ')}.`].filter(Boolean).join(' '))))));
}
const SERVER_STATE = { running: 'Running', stopped: 'Not running. It starts when a session needs it.', failed: 'Failed to start' };
function serversPart(d) {
  return d && el('div', { class: 'beside' }, el('h3', null, 'Now'), d.servers.length ? el('ul', { class: 'list' }, d.servers.map((m) => el('li', { class: 'entry' }, el('div', null, el('b', null, m.name), el('p', { class: 'small quiet' }, `From ${m.scope}, ${m.instance === 'shared' ? 'shared by sessions' : 'one for each session'}`)),
    el('span', { class: `small${m.state === 'failed' ? ' bad' : ''}` }, SERVER_STATE[m.state] || m.state, m.sessions > 0 && `, ${plural(m.sessions, 'session')}`)))) : el('p', { class: 'quiet' }, 'No session uses one.'));
}
const askPlugin = (what) => post('/auth/plugins', what);
const NOW_ON = 'It counts for new sessions.';
/** What a plugin brings and may do. Its words are its own. */
const pluginDoes = (p) => [
  p.does.length > 0 ? el('ul', { class: 'lost' }, p.does.map((d) => el('li', { class: 'wrap' }, d))) : el('p', { class: 'quiet' }, 'It brings nothing that Stewpot uses.'),
  p.unused?.length > 0 && [el('p', { class: 'small quiet' }, 'Not used:'), el('ul', { class: 'lost small quiet' }, p.unused.map((d) => el('li', { class: 'wrap' }, d)))],
  p.warning && el('p', { class: 'bad wrap' }, p.warning),
];
/** Where a plugin is from, and who says so. */
const pluginFrom = (p) => [
  el('p', { class: 'small quiet wrap' }, `From ${short(p.source)}`, p.origin?.catalogue && `, listed by the catalogue ${p.origin.catalogue}`),
  p.origin && el('p', { class: 'small quiet wrap' }, 'Commit ', el('code', { title: p.origin.commit }, p.origin.commit.slice(0, 12)), p.origin.at && p.origin.at !== p.origin.commit && ` (${p.origin.at})`, p.origin.committed_at && `, made ${moment(p.origin.committed_at)}`),
  p.origin && el('p', { class: 'small quiet wrap' }, 'Got from ', el('code', null, p.origin.repository)),
  p.origin?.stray && el('p', { class: 'bad wrap' }, 'No branch or tag there names this commit. It can be from somebody’s copy of the repository.'),
  p.origin?.catalogue_stray && el('p', { class: 'bad wrap' }, 'No branch or tag there names the commit of the catalogue. It can be from somebody’s copy of it.'),
  p.publisher ? el('p', { class: 'small quiet wrap' }, 'Signed with the key ', el('code', null, p.publisher)) : p.origin && el('p', { class: 'small quiet' }, 'It is not signed.'),
];
const wordField = (label, name, more) => el('label', null, label, el('input', { name, autocomplete: 'off', spellcheck: false, ...more }));
/** Shows a plugin, and installs exactly that after a yes. `from`: `path`, `at` and `folder` as the service takes them. `seen`: when it was looked at already. */
async function installPlugin(from, seen) {
  if (from) seen ||= await askPlugin({ do: 'look', ...from });
  else if (!(await ask({ title: 'Install a plugin', action: 'Look at it', body: el('p', null, 'Give its folder on the computer that runs Stewpot, the address of its git repository, or its name and catalogue. You see what it may do before anything is installed.'),
    fields: [wordField('Folder, address or name', 'path', { required: true, placeholder: 'https://example.com/team/plugin' }), el('details', null, el('summary', null, 'More about a repository'), el('div', { class: 'stack' }, wordField('Tag, branch or commit', 'at', { placeholder: 'The newest one' }), wordField('Folder of the plugin in it', 'folder', { placeholder: 'The top' })))],
    work: async (v) => { from = { path: v.path, at: v.at || null, folder: v.folder || null }; seen = await askPlugin({ do: 'look', ...from }); } }))) return;
  const { plugin: p, replaces: had } = seen;
  if (had?.hash === p.hash) { toast(`${p.name} ${p.version} is installed already`); return; }
  const done = await ask({
    title: had ? `Update ${p.name} from ${had.version} to ${p.version}?` : `Install ${p.name} ${p.version}?`, action: had ? 'Update' : 'Install', wide: true, danger: Boolean(seen.other_publisher || seen.older),
    body: el('div', { class: 'stack' }, p.description && el('p', null, p.description), pluginFrom(p),
      seen.other_publisher && el('p', { class: 'bad wrap', role: 'alert' }, `${seen.other_publisher}. Go on only if the publisher told you so.`),
      seen.older && el('p', { class: 'bad wrap', role: 'alert' }, `Take care: ${seen.older}. Old versions can have known holes.`),
      had && (seen.new.length ? [el('h3', null, 'New in this version'), el('ul', { class: 'lost' }, seen.new.map((d) => el('li', { class: 'wrap' }, d)))] : el('p', null, 'It may do nothing that it could not do before.')),
      el('h3', null, had ? 'All that it brings and may do' : 'It brings and may do'), pluginDoes(p), el('p', { class: 'small quiet' }, 'Only install what you trust.')),
    work: () => askPlugin({ do: 'install', ...from, shown: seen.shown, new_publisher: Boolean(seen.other_publisher), older: Boolean(seen.older) }),
  });
  if (!done) return;
  toast(p.settings?.some((x) => x.needed) ? `${p.name} is installed. Some of it waits for its settings.` : `${p.name} is installed. ${NOW_ON}`);
  await refresh(true);
}
/** Looks where an installed plugin came from. Nothing asks a server for that by itself. */
async function updatePlugin(p) {
  if (!p.origin) return installPlugin({ path: p.source });
  const u = await askPlugin({ do: 'update', name: p.name });
  if (u.problem) throw new Error(u.problem);
  if (!u.newer) { toast(`There is nothing new for ${p.name}`); return null; }
  const o = p.origin;
  return installPlugin(o.catalogue ? { path: `${p.name}@${o.catalogue}` } : { path: o.repository, at: o.at || null, folder: o.folder || null }, u.newer);
}
/** The catalogues, and what is in one. What a catalogue says is somebody else's words. */
async function showCatalogues() {
  const { catalogues } = await askPlugin({ do: 'catalogues' });
  const leave = (work) => async () => { $('ask').close(); await work(); };
  const add = async () => {
    if (await ask({ title: 'Add a catalogue', action: 'Add', body: el('p', null, 'A catalogue is a git repository that lists plugins. Adding one installs nothing.'),
      fields: [wordField('What you call it', 'name', { required: true, placeholder: 'team', pattern: '[a-z0-9_\\-]+', title: 'Lower case letters, digits, - and _' }), wordField('Address of its repository', 'address', { required: true, placeholder: 'https://example.com/team/plugins' }), wordField('Tag, branch or commit', 'at', { placeholder: 'The newest one' })],
      work: (v) => askPlugin({ do: 'set_catalogue', name: v.name, address: v.address, at: v.at || null }) })) await showCatalogues();
  };
  const drop = async (c) => {
    if (await ask({ title: `Remove the catalogue ${c.name}?`, action: 'Remove', danger: true, body: el('p', null, 'The plugins that you installed from it stay, and get no updates.'), work: () => askPlugin({ do: 'set_catalogue', name: c.name, address: null, at: null }) })) await showCatalogues();
  };
  const see = async (c) => {
    const { plugins } = await askPlugin({ do: 'catalogue', name: c.name });
    $('ask').close();
    tell(`Plugins of ${c.name}`, plugins.length ? el('ul', { class: 'list' }, plugins.map((p) => el('li', { class: 'entry' },
      el('div', { class: 'wrap' }, el('b', null, clean(p.name)), ' ', el('span', { class: 'quiet' }, clean(p.version)), p.description && el('p', { class: 'small quiet wrap' }, clean(p.description)), p.problem && el('p', { class: 'small bad wrap' }, clean(p.problem))),
      !p.problem && button('Look at it', leave(() => installPlugin({ path: `${p.name}@${c.name}` })), 'slim', `look-${p.name}`)))) : el('p', { class: 'quiet' }, 'It lists no plugin.'));
  };
  tell('Catalogues', catalogues.length ? el('ul', { class: 'list' }, catalogues.map((c) => el('li', { class: 'entry' },
    el('div', { class: 'wrap' }, el('b', null, c.name), el('p', { class: 'small quiet wrap' }, c.repository, c.at && ` at ${c.at}`, c.administrator && ', from the administrator')),
    el('div', { class: 'row' }, button('See its plugins', () => see(c), 'slim', `see-${c.name}`), !c.administrator && button('Remove', leave(() => drop(c)), 'slim', `drop-${c.name}`))))) : el('p', { class: 'quiet' }, 'You have no catalogue. Stewpot comes with none.'),
  el('div', { class: 'row' }, button('Add a catalogue', leave(add))));
}
const settingNow = (x) => (x.kind === 'secret' ? (x.set ? 'Set, not shown' : 'Not set') : x.value === undefined ? 'Not set' : x.kind === 'switch' ? (x.value ? 'On' : 'Off') : String(x.value));
/** One setting of a plugin. A secret is typed on the computer, as all keys are. */
async function editPluginSetting(p, x) {
  const name = `${x.name} of ${p.name}`, about = el('p', { class: 'wrap' }, x.about);
  const send = (value) => askPlugin({ do: 'set', name: p.name, setting: x.name, value });
  if (x.kind === 'secret') {
    tell(name, about, el('p', null, `Stewpot adds it to requests to ${x.goes_to.join(', ')}. The plugin does not get it.`), takeAlong(`stewpot plugin set ${p.name} ${x.name}`, 'Keys are given on the computer only. Run this there, and it asks for it:'));
    return;
  }
  const none = ['', 'Not set'], shown = x.value === undefined ? '' : String(x.value);
  const field = x.kind === 'switch' ? pickField('Value', 'value', shown, [none, ['true', 'On'], ['false', 'Off']])
    : x.kind === 'choice' ? pickField('Value', 'value', shown, [none, ...x.options.map((o) => [o, o])])
    : el('label', null, x.kind === 'host' ? 'Server, such as example.com' : 'Value', el('input', { name: 'value', value: shown, autocomplete: 'off', spellcheck: false, inputMode: x.kind === 'number' ? 'decimal' : null }));
  const read = (v) => {
    if (v.trim() === '') return undefined;
    if (x.kind === 'switch') return v === 'true';
    if (x.kind !== 'number') return x.kind === 'host' ? v.trim() : v;
    if (Number.isNaN(Number(v))) throw new Error('Give a number.');
    return Number(v);
  };
  if (await ask({ title: name, action: 'Save', body: [about, x.kind === 'host' && el('p', { class: 'small quiet' }, 'The plugin may then contact this server.')], fields: field, work: (v) => send(read(v.value)) })) { toast(`Saved. ${NOW_ON}`); await refresh(true); }
}
function pluginsPart(d, guard) {
  if (!d) return null;
  const turn = (p, on) => async () => { await askPlugin({ do: 'turn', name: p.name, on }); toast(`${p.name} is ${on ? 'on' : 'off'}. ${NOW_ON}`); await refresh(true); };
  const remove = (p) => async () => {
    if (await ask({ title: `Remove ${p.name}?`, action: 'Remove', danger: true, body: el('p', null, 'Its files, its settings and its keys go.'), work: () => askPlugin({ do: 'remove', name: p.name }) })) { toast(`${p.name} is removed`); await refresh(true); }
  };
  const one = (p) => el('li', { class: 'plugin stack' },
    el('div', { class: 'entry' }, el('div', null, el('b', null, p.name), ' ', el('span', { class: 'quiet' }, p.version), p.description && el('p', { class: 'small quiet wrap' }, p.description)), el('span', { class: 'small' }, p.enabled ? 'On' : 'Off')),
    p.problem && el('p', { class: 'problem wrap' }, `It does not load: ${p.problem}`), p.warning && el('p', { class: 'small bad wrap' }, p.warning),
    p.settings?.length > 0 && el('ul', { class: 'plugin-settings' }, p.settings.map((x) => el('li', { class: 'entry' }, el('div', null, el('span', null, x.name), el('p', { class: 'small quiet wrap' }, x.about), el('p', { class: x.needed ? 'small bad' : 'small wrap' }, x.needed ? 'Not set. What uses it waits for it.' : settingNow(x))),
      el('button', { type: 'button', class: 'slim', 'data-key': `set-${p.name}-${x.name}`, 'aria-label': `Change ${x.name} of ${p.name}`, on: { click: press(x.kind === 'secret' ? () => editPluginSetting(p, x) : guard(() => editPluginSetting(p, x))) } }, x.kind === 'secret' ? 'How to set it' : 'Change')))),
    el('details', { 'data-key': `does-${p.name}` }, el('summary', null, 'What it brings and may do'), el('div', { class: 'stack' }, el('span'), pluginDoes({ ...p, warning: null }), pluginFrom(p), el('p', { class: 'small quiet' }, `Installed ${moment(p.installed_at)}`))),
    p.draft && el('p', { class: 'small quiet' }, 'A draft that somebody tries with stewpot plugin dev. It is gone when that ends.'),
    p.required && el('p', { class: 'small quiet' }, 'The administrator of this computer requires it.'),
    el('div', { class: 'row' }, !p.required && button(p.enabled ? 'Turn off' : 'Turn on', guard(turn(p, !p.enabled)), 'slim', `turn-${p.name}`), button('Look for a new version', guard(() => updatePlugin(p)), 'slim', `update-${p.name}`), !p.required && button('Remove', guard(remove(p)), 'slim', `remove-${p.name}`)));
  return el('div', { class: 'beside' }, el('h3', null, 'Installed'), d.plugins.length ? el('ul', { class: 'list' }, d.plugins.map(one)) : el('p', { class: 'quiet' }, 'No plugin is installed.'),
    el('div', { class: 'row' }, button('Install a plugin', guard(() => installPlugin()), '', 'install-plugin'), button('Catalogues', guard(showCatalogues), '', 'catalogues')));
}
function changesPart(d) {
  return d && el('div', { class: 'beside' }, el('h3', null, 'Changes'), d.changes.length ? el('ul', { class: 'list' }, d.changes.map((c) => {
    const { did, by, can } = Logic.changeText(c);
    return el('li', { class: 'wrap' }, el('b', null, did), el('p', { class: 'small quiet' }, `${moment(c.ts)}, by ${by}. From ${short(c.source)}. ${can}`), el('p', { class: 'small quiet' }, 'Hash ', el('code', null, c.hash.slice(0, 12))));
  })) : el('p', { class: 'quiet' }, 'Nothing was changed yet.'), d.more && el('p', { class: 'small quiet' }, 'Older ones are shown by ', el('code', null, 'stewpot changes --limit 1000'), '.'));
}
/** A form that asks the service what its rules do with a text. Nothing of it is stored or sent on. */
function tryForm(kept, key, { fields, note, work }) {
  const out = el('div', { class: 'stack', role: 'status' });
  const text = el('textarea', { name: 'text', rows: 3, required: true, value: kept[key] || '', 'aria-label': 'Text to try', placeholder: 'Paste a text', 'data-key': `try-${key}`, on: { input: () => { kept[key] = text.value; } } });
  const submit = async (e) => { e.preventDefault(); const f = e.currentTarget; const b = f.querySelector('[type=submit]'); b.disabled = true; try { out.replaceChildren(...[await work(Object.fromEntries(new FormData(f)))].flat(9).filter(Boolean)); } catch (err) { out.replaceChildren(el('p', { class: 'problem' }, err.message)); } b.disabled = false; };
  return el('form', { class: 'beside stack', on: { submit } }, el('h3', null, 'Try it'), el('p', { class: 'small quiet' }, note), text, fields, el('div', { class: 'row' }, el('button', { type: 'submit', class: 'main' }, 'Try')), out);
}
const maskingTry = (kept) => knows('masking/try') && tryForm(kept, 'masking', {
  note: 'See what your rules find in a text. It is not stored, and no model gets it.',
  work: async (f) => {
    const r = await call('masking/try', { text: f.text });
    return [r.found.length ? el('p', null, `Found ${r.found.map((x) => `${x.form}${x.count > 1 ? ` ${x.count} times` : ''}`).join(', ')}.`) : el('p', null, 'Nothing was found.'), el('p', { class: 'small quiet' }, 'As it would be stored and shown:'), el('pre', null, r.text)];
  },
});
const guardrailsTry = (kept) => knows('guardrails/try') && tryForm(kept, 'guardrails', {
  note: 'See what your guardrails decide about a text. One that asks a model does so here too, and that costs a little.',
  fields: pickField('As if it was', 'at', 'request', [['request', 'What somebody asks of the agent'], ['call', 'The input of a tool'], ['result', 'What a tool gave'], ['answer', 'What the model says']]),
  work: async (f) => {
    const r = await call('guardrails/try', { text: f.text, at: f.at, ...((f.at === 'call' || f.at === 'result') && { tool: 'core.shell' }) }), results = r.tried.flatMap((t) => t.results);
    const say = { passed: 'lets it through', refused: 'refuses it', hidden: 'hides a part', reported: 'reports it', asked: 'has you asked', failed: 'could not decide', not_tried: 'is not tried here' };
    return [results.length ? el('ul', { class: 'choices' }, results.map((x) => el('li', { class: x.outcome === 'passed' ? null : 'bad' }, `${x.name} ${say[x.outcome] || x.outcome}`, x.why && `: ${x.why}`))) : el('p', null, r.guardrails.length ? 'No guardrail looks at this moment.' : 'No guardrail is on.'), r.tried.filter((t) => t.text).map((t) => [el('p', { class: 'small quiet' }, 'What would go on:'), el('pre', null, t.text)])];
  },
});
