// The colours of the web and desktop app (web/theme.css): node --test this file.
// It fails when a colour is changed so that text gets hard to read, or so that people who see fewer
// colours cannot tell two states apart.

import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { test } from 'node:test';

const web = new URL('../web/', import.meta.url), read = (f, at = web) => readFileSync(new URL(f, at), 'utf8').replaceAll('\r\n', '\n');
const css = read('theme.css').replace(/\/\*[\s\S]*?\*\//g, '');
const THEMES = ['light', 'dark', 'light-high-contrast', 'dark-high-contrast'], VISIONS = ['default', 'red-green', 'blue-yellow', 'monochrome'];

const blocks = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map(([, on, body]) => ({
  on: on.split(',').map((s) => s.trim()),
  has: Object.fromEntries([...body.matchAll(/--([\w-]+):\s*([^;]+);/g)].map(([, k, v]) => [k, v.trim()])),
}));
/** The tokens as a page has them with these two choices. */
function tokens(theme, vision) {
  const own = {};
  for (const step of [':root', `:root[data-theme=${theme}]`, `:root[data-vision=${vision}]`, `:root[data-theme=${theme}][data-vision=${vision}]`]) for (const b of blocks) if (b.on.includes(step)) Object.assign(own, b.has);
  return own;
}
const rgb = (hex) => { assert.match(hex, /^#[0-9a-f]{6}$/); return [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255); };
const linear = (c) => c.map((v) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
const light = (hex) => { const [r, g, b] = linear(rgb(hex)); return 0.2126 * r + 0.7152 * g + 0.0722 * b; };
const contrast = (a, b) => { const [x, y] = [light(a), light(b)].sort((m, n) => n - m); return (x + 0.05) / (y + 0.05); };
/** Machado, Oliveira and Fernandes, 2009, at full strength. */
const SEES = {
  everything: [[1, 0, 0], [0, 1, 0], [0, 0, 1]],
  protanopia: [[0.152286, 1.052583, -0.204868], [0.114503, 0.786281, 0.099216], [-0.003882, -0.048116, 1.051998]],
  deuteranopia: [[0.367322, 0.860646, -0.227968], [0.280085, 0.672501, 0.047413], [-0.01182, 0.04294, 0.968881]],
  tritanopia: [[1.255528, -0.076749, -0.178779], [-0.078411, 0.930809, 0.147602], [0.004733, 0.691367, 0.3039]],
};
function lab(hex, sees) {
  const c = linear(rgb(hex)), [r, g, b] = SEES[sees].map((row) => Math.min(1, Math.max(0, row.reduce((n, m, i) => n + m * c[i], 0))));
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b), m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b), s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  return [0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s, 1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s, 0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s];
}
/** How far apart two colours look: 0.02 is just seen side by side, 0.1 is plain. */
const apart = (a, b, sees) => { const [x, y] = [lab(a, sees), lab(b, sees)]; return Math.hypot(x[0] - y[0], x[1] - y[1], x[2] - y[2]); };

const GROUNDS = ['ground', 'surface', 'hover', 'code'];
const SYNTAX = ['t-comment', 't-text', 't-word', 't-number', 't-name', 't-call'];
/** Text, and what is behind it. */
const TEXT = [
  ...['text', 'quiet', 'ok', 'failed', 'waiting', 'added', 'removed'].flatMap((t) => GROUNDS.map((g) => [t, g])),
  ...[...SYNTAX, 'text'].flatMap((t) => ['code', 'surface', 'ground', 'added-line', 'removed-line', 'added-word', 'removed-word'].map((g) => [t, g])),
  ...['quiet', 'added', 'removed'].flatMap((t) => ['added-line', 'removed-line'].map((g) => [t, g])),
  ['on-strong', 'strong'], ['on-strong', 'strong-hover'], ['on-ember', 'ember'], ['on-rim', 'rim'], ['on-odd', 'odd'], ['on-side-button', 'side-button'], ['on-side-button', 'side-button-hover'],
  ...['on-rim', 'side-quiet', 'side-hot'].flatMap((t) => ['rim', 'side-hover', 'side-on'].map((g) => [t, g])),
];
/** Marks, borders and bars, and what is behind them. */
const MARKS = [
  ...['focus', 'border'].flatMap((t) => ['ground', 'surface', 'hover'].map((g) => [t, g])), ['side-focus', 'rim'], ['side-focus', 'side-on'], ['side-border', 'rim'], ['side-button', 'rim'], ['strong', 'ground'], ['strong', 'surface'],
  ...['running', 'resting', 'ember-edge'].flatMap((t) => ['ground', 'surface', 'hover'].map((g) => [t, g])),
  ...['bar-turn', 'bar-model', 'bar-tool', 'bar-other', 'failed', 'running'].flatMap((t) => ['surface', 'hover'].map((g) => [t, g])),
];
const each = (f) => { for (const theme of THEMES) for (const vision of VISIONS) f(tokens(theme, vision), theme, vision); };

test("text and marks can be read in every theme and mode", () => {
  const bad = [];
  each((t, theme, vision) => {
    const high = theme.endsWith('high-contrast'), look = (pairs, least) => { for (const [a, b] of pairs) { const c = contrast(t[a], t[b]); if (c < least) bad.push(`${theme}, ${vision}: ${a} on ${b} is ${c.toFixed(2)}, less than ${least}`); } };
    look(TEXT, high ? 7 : 4.5);
    look(MARKS, 3);
    if (high) look(['ground', 'surface'].map((g) => ['line', g]), 3);
  });
  assert.deepEqual(bad, []);
});

test("two states never look the same, for who sees fewer colours too", () => {
  const bad = [];
  // What each mode is made for has to be plain, and no mode may be useless for anybody.
  const made = { default: ['everything'], 'red-green': ['everything', 'protanopia', 'deuteranopia'], 'blue-yellow': ['everything', 'tritanopia'], monochrome: Object.keys(SEES) };
  const pairs = [['added', 'removed'], ['ok', 'failed'], ['waiting', 'running'], ['ember', 'removed'], ['waiting', 'removed'], ['waiting', 'failed'], ['ember', 'failed'], ['side-button', 'ember'], ['strong', 'ember'], ['running', 'ok']];
  each((t, theme, vision) => {
    for (const sees of Object.keys(SEES)) {
      const least = made[vision].includes(sees) ? 0.1 : 0.03;
      // Greys that can be read as text are few. There a waiting request and a failure differ by shape and word.
      for (const [a, b] of vision === 'monochrome' ? pairs.slice(0, 4) : pairs) { const d = apart(t[a], t[b], sees); if (d < least) bad.push(`${theme}, ${vision}, ${sees}: ${a} and ${b} are ${d.toFixed(3)} apart, less than ${least}`); }
      // Near each other where few colours are left, and one is a dot and the other a word with a cross.
      if (vision !== 'monochrome') { const d = apart(t.running, t.failed, sees), few = made[vision].includes(sees) ? 0.05 : 0.03; if (d < few) bad.push(`${theme}, ${vision}, ${sees}: running and failed are ${d.toFixed(3)} apart, less than ${few}`); }
      // Backgrounds of lines are pale, and have + and - in front.
      const lines = apart(t['added-line'], t['removed-line'], sees), few = made[vision].includes(sees) ? 0.03 : 0.004;
      if (lines < few) bad.push(`${theme}, ${vision}, ${sees}: the lines are ${lines.toFixed(3)} apart, less than ${few}`);
    }
  });
  assert.deepEqual(bad, []);
});

test("nothing rests on colour in monochrome", () => {
  for (const theme of THEMES) {
    const t = tokens(theme, 'monochrome');
    for (const k of ['ok', 'failed', 'waiting', 'running', 'resting', 'added', 'removed', 'added-line', 'removed-line', 'added-word', 'removed-word', 'ember', 'ember-edge', 'side-hot', 'focus', 'side-focus', 'side-button', 'side-button-hover', 'on-side-button', 'odd', 'bar-turn', 'bar-model', 'bar-tool', 'bar-other', ...SYNTAX]) {
      const [r, g, b] = rgb(t[k]);
      assert.ok(r === g && g === b, `${theme}: ${k} is ${t[k]}`);
    }
    // On a light ground the main button is blue-black, which is as good as grey.
    if (theme.startsWith('dark')) for (const k of ['strong', 'strong-hover', 'on-strong']) { const [r, g, b] = rgb(t[k]); assert.ok(r === g && g === b, `${theme}: ${k} is ${t[k]}`); }
  }
});

test("every colour is a token of theme.css", () => {
  const all = Object.keys(tokens('light', 'default'));
  each((t) => assert.deepEqual(Object.keys(t).sort(), [...all].sort()));
  const used = new Set();
  for (const f of readdirSync(web).filter((f) => /\.(css|js|html)$/.test(f) && f !== 'theme.css')) {
    const text = read(f).replace(/\/\*[\s\S]*?\*\//g, '');
    for (const [, k] of text.matchAll(/var\(--([\w-]+)/g)) used.add(k);
    // A drawn edge is made of nothing and something, and a mask has no colour.
    if (f.endsWith('.css')) for (const [c] of text.matchAll(/#[0-9a-fA-F]{3,8}\b|\b(?:rgba?|hsla?|oklch|oklab|color-mix)\([^)]*\)/g)) assert.ok(['#0000', '#000'].includes(c), `${f} has ${c}`);
  }
  for (const k of used) assert.ok(all.includes(k) || ['round', 'mono', 'side', 'panel', 'depth', 'w', 'tear'].includes(k), `nothing sets --${k}`);
});

test("the pages of the desktop app and the core have the same colours", () => {
  const desktop = new URL('../../../desktop/ui/', import.meta.url);
  for (const f of ['theme.css', 'theme.js']) assert.equal(read(f, desktop), read(f), `copy web/${f} to desktop/ui`);
  // The core is published by itself, so it has all it needs in its own folder.
  assert.equal(read('theme.css', new URL('../../stewpot-core/src/themes/', import.meta.url)), read('theme.css'), 'copy web/theme.css to stewpot-core/src/themes');
});

/** theme.js in a page that has only what it needs. */
function page({ kept = {}, dark = false, contrast = false, everybody = false } = {}) {
  const style = {}, root = { dataset: {}, style: { setProperty: (k, v) => { style[k] = v; }, removeProperty: (k) => { delete style[k]; } } }, media = {}, meta = { content: '' };
  const world = {
    document: { documentElement: root, querySelector: () => meta, currentScript: { dataset: everybody ? { everybody: '' } : {} } }, getComputedStyle: () => ({ getPropertyValue: () => ' #123456' }),
    localStorage: { getItem: (k) => kept[k] ?? null, setItem: (k, v) => { kept[k] = v; }, removeItem: (k) => { delete kept[k]; } },
    matchMedia: (q) => (media[q] ||= { matches: q.includes('contrast') ? contrast : dark, addEventListener(_, f) { this.f = f; } }), dispatchEvent() {}, addEventListener() {}, Event: class {},
  };
  const Theme = new Function(...Object.keys(world), `${read('theme.js')}\nreturn Theme;`)(...Object.values(world));
  return { Theme, root, media, kept, style };
}
test("the choice is there before the page is, and follows the system when it is left to it", () => {
  assert.deepEqual(page().root.dataset, { theme: 'light', vision: 'default', text: 'usual' });
  assert.equal(page({ dark: true }).root.dataset.theme, 'dark');
  assert.equal(page({ contrast: true }).root.dataset.theme, 'light-high-contrast');
  assert.equal(page({ dark: true, contrast: true }).root.dataset.theme, 'dark-high-contrast');
  const chosen = page({ kept: { 'look.theme': '"dark"', 'look.vision': '"red-green"' }, contrast: true });
  assert.deepEqual([chosen.root.dataset.theme, chosen.root.dataset.vision], ['dark', 'red-green'], 'who chose is not overruled');
  for (const bad of ['{', '"<b>"', '7', 'null']) assert.deepEqual(page({ kept: { 'look.theme': bad, 'look.vision': bad } }).root.dataset, { theme: 'light', vision: 'default', text: 'usual' });
  const p = page();
  for (const m of Object.values(p.media)) if (m.f) { m.matches = true; m.f(); }
  assert.equal(p.root.dataset.theme, 'dark-high-contrast', 'also when the system changes later');
  p.Theme.set('theme', 'light');
  assert.equal(p.kept['look.theme'], '"light"');
  p.Theme.set('theme', 'auto');
  assert.equal(p.kept['look.theme'], undefined);
  assert.deepEqual([p.Theme.THEMES, p.Theme.VISIONS], [['auto', ...THEMES], VISIONS]);
});

/** As `theme/get` answers. */
const DUSK = { theme: { id: 'dusk', name: 'Dusk', base: 'dark', from: 'user', visions: ['default', 'red-green'] }, colors: {}, page: { ground: '#1e1a2b' }, page_states: { added: '#aaffcc' } };
/** What this browser keeps once it was chosen. */
const chosen = (t = DUSK) => { const p = page(); p.Theme.wear(t); return p.kept; };

test("a theme of the user's own is there at once and before the next page is", () => {
  const p = page();
  p.Theme.wear(DUSK);
  assert.deepEqual([p.style, p.root.dataset.theme, p.Theme.get('theme')], [{ '--ground': '#1e1a2b', '--added': '#aaffcc' }, 'dark', 'dusk']);
  const next = page({ kept: chosen() });
  assert.deepEqual([next.style, next.root.dataset.theme, next.Theme.why()], [{ '--ground': '#1e1a2b', '--added': '#aaffcc' }, 'dark', '']);
  next.Theme.set('theme', 'light');
  assert.deepEqual([next.style, next.root.dataset.theme, next.kept], [{}, 'light', { 'look.theme': '"light"' }], 'nothing of it stays');
});

test("only colours are set, whatever is kept", () => {
  const p = page({ kept: chosen({ ...DUSK, page: { ground: '#1e1a2b', surface: 'url(https://example.com)', hover: 'red', 'x;y': '#ffffff', code: '#FFF', quiet: 7 } }) });
  assert.deepEqual(p.style, { '--ground': '#1e1a2b', '--added': '#aaffcc' });
  for (const own of ['null', '7', '{}', '{"id":"dusk"}', '{"id":"dusk","base":"x"}', '{"id":"dawn","base":"dark","visions":["default"],"page":{"ground":"#1e1a2b"}}', '{"id":"dusk","base":"dark","visions":["default"]}']) {
    const q = page({ kept: { 'look.theme': '"dusk"', 'look.own': own } });
    assert.deepEqual([q.style, Object.keys(q.root.dataset)], [{}, ['theme', 'vision', 'text']], own);
  }
});

test("what a person needs to see counts more than a theme", () => {
  const more = page({ kept: chosen(), contrast: true });
  assert.deepEqual([more.style, more.root.dataset.theme, more.Theme.why()], [{}, 'dark-high-contrast', 'contrast']);
  const high = page({ kept: chosen({ ...DUSK, theme: { ...DUSK.theme, high_contrast: true } }), contrast: true });
  assert.deepEqual([high.style['--ground'], high.root.dataset.theme, high.Theme.why()], ['#1e1a2b', 'dark-high-contrast', '']);
  // States, changes and code have the colours made for who sees fewer, and what is not readable with them is not used.
  const p = page({ kept: chosen() });
  p.Theme.set('vision', 'red-green');
  assert.deepEqual([p.style, p.root.dataset], [{ '--ground': '#1e1a2b' }, { theme: 'dark', vision: 'red-green', text: 'usual' }]);
  p.Theme.set('vision', 'monochrome');
  assert.deepEqual([p.style, p.root.dataset.theme, p.Theme.why()], [{}, 'dark', 'vision']);
  p.Theme.set('vision', 'default');
  assert.equal(p.style['--added'], '#aaffcc');
});

test("the page before the sign-in shows nothing of a user's theme", () => {
  assert.deepEqual(page({ kept: chosen(), everybody: true }).style, {});
  assert.match(read('signin.html'), /theme\.js" data-everybody/);
  const p = page({ kept: chosen() });
  p.Theme.forget();
  assert.equal(p.kept['look.own'], undefined);
  assert.match(read('pages.js'), /'\/auth\/sign-out', \{\}\); await PageKey\.forget\(\); Theme\.forget\(\)/);
});

/** themes.js with a page and a service that answers `answer`. */
function asking(p, answer, known = ['theme/list', 'theme/get']) {
  const said = [], call = async (method, params) => { const a = await answer(method, params); if (a instanceof Error) throw a; return a; };
  const own = new Function('Theme', 'call', 'knows', 'toast', `${read('themes.js')}\nreturn { loadThemes, wearTheme, renewTheme };`)(p.Theme, call, (m) => known.includes(m), (t) => said.push(t));
  return { ...own, said };
}
const failed = (code) => Object.assign(new Error('no'), { code });

test("a theme that is gone is said once, and comes back with its file", async () => {
  for (const code of ['not_found', 'conflict']) {
    const p = page({ kept: chosen() }), a = asking(p, () => failed(code));
    await a.renewTheme();
    await a.renewTheme();
    assert.deepEqual([p.style, p.root.dataset.theme, p.Theme.why(), p.Theme.get('theme'), a.said.length], [{}, 'dark', 'gone', 'dusk', 1]);
    assert.match(a.said[0], /Dusk.*not there any more/);
    assert.deepEqual([page({ kept: p.kept }).root.dataset.theme, page({ kept: p.kept }).style], ['dark', {}], 'the next page begins with the fallback');
    await asking(p, () => DUSK).renewTheme();
    assert.deepEqual([p.style['--ground'], p.Theme.why()], ['#1e1a2b', '']);
  }
  // A lost connection says nothing about a theme.
  const p = page({ kept: chosen() });
  await asking(p, () => failed(undefined)).renewTheme();
  await asking(p, () => failed('not_found'), []).renewTheme();
  assert.equal(p.style['--ground'], '#1e1a2b');
});

test("a theme that cannot be used is not chosen, and a changed file is seen", async () => {
  const p = page(), a = asking(p, () => failed('conflict'));
  await assert.rejects(a.wearTheme('dusk'));
  assert.equal(p.Theme.get('theme'), 'auto');
  await asking(p, () => DUSK).wearTheme('dusk');
  await asking(p, () => ({ ...DUSK, page: { ground: '#000000' } })).renewTheme();
  assert.equal(p.style['--ground'], '#000000');
  // Chosen while the answer was on its way: the answer is late.
  await asking(p, () => { p.Theme.set('theme', 'light'); return DUSK; }).renewTheme();
  assert.deepEqual([p.Theme.get('theme'), p.style], ['light', {}]);
  assert.deepEqual([p.Theme.base(), page({ kept: chosen() }).Theme.base()], ['light', 'dark'], 'the desktop app is told of built-in ones only');
});
