// How the web app shows code and changes (web/code.js), without a browser: node --test this file.
// What a browser does with the nodes is not covered here.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

/** Just enough of a page to put nodes into. It has no way to turn text into nodes. */
class Text { constructor(t) { this.data = String(t); } get textContent() { return this.data; } }
class Element {
  constructor(tag) { this.tag = tag; this.childNodes = []; this.className = ''; this.dataset = {}; this.attributes = {}; this.events = {}; this.style = { setProperty() {} }; this.classList = { toggle: (c, on) => { if (on) this.className += ` ${c}`; } }; }
  append(...nodes) { for (const n of nodes) { const c = typeof n === 'string' ? new Text(n) : n; c.parent = this; this.childNodes.push(c); } }
  before(n) { n.parent = this.parent; this.parent.childNodes.splice(this.parent.childNodes.indexOf(this), 0, n); }
  replaceChildren(...n) { this.childNodes = []; this.append(...n); }
  replaceWith(...n) { const l = this.parent.childNodes; l.splice(l.indexOf(this), 1, ...n); }
  remove() { this.parent.childNodes = this.parent.childNodes.filter((n) => n !== this); }
  setAttribute(k, v) { this.attributes[k] = String(v); }
  addEventListener(e, f) { this.events[e] = f; }
  closest() { return null; }
  get childElementCount() { return this.childNodes.filter((n) => n instanceof Element).length; }
  get textContent() { return this.childNodes.map((n) => n.textContent).join(''); }
}
const all = (n, out = []) => { out.push(n); for (const c of n.childNodes || []) all(c, out); return out; };
const has = (cls) => (n) => n instanceof Element && n.className.split(' ').includes(cls);

let answers = async () => { throw new Error('nothing to compare with'); };
const asked = [];
const button = (label, work, cls) => { const b = new Element('button'); b.className = cls || ''; b.append(label); b.press = work; return b; };
const world = {
  document: { createElement: (t) => new Element(t), createTextNode: (t) => new Text(t), querySelectorAll: () => [], documentElement: new Element('html') },
  matchMedia: () => ({ matches: false, addEventListener() {} }),
  localStorage: { getItem: () => null, setItem() {} },
  IntersectionObserver: class { observe() {} unobserve() {} disconnect() {} },
  button, setTimeout: (f, ms) => { if (!ms) f(); }, toast() {},
  plural: (n, one) => `${n} ${n === 1 ? one : `${one}s`}`, clean: String,
  call: (method, params) => { asked.push([method, params]); return answers(params); },
};
const Code = new Function(...Object.keys(world), `${readFileSync(new URL('../web/code.js', import.meta.url), 'utf8')}\nreturn Code;`)(...Object.values(world));
const { scan, parse, compare, wordMarks, between, oddIn, editOf, exact } = Code.inside;
/** Without what a row has only for drawing. */
const plain = (v) => JSON.parse(JSON.stringify(v, (k, x) => (k === 'm' ? undefined : x)));

const HOSTILE = [
  '<img src=x onerror="alert(1)"><script>alert(1)</script>', '</span></code></pre><b>out</b>', '&lt;b&gt; &amp;', "it's a \"text\" // that `never ends", '/* open', '"""', "'''", '<!-- <a href="x', 'r##"raw',
  '\\', '"\\', '"\\"', '`${`${x}`}`', '\u202e\u2066evil\u2069', 'a\u200bb\u00ad\ufeff', '\u05e9\u05dc\u05d5\u05dd + 1', '\ud83d\udc69\u200d\ud83d\udcbb \u26a0\ufe0f', '\udce2 alone', '', ' ', '\t\tx', 'a\rb',
];
const LANGS = 'js ts rust py go java kotlin c cpp cs swift php ruby lua sh ps sql css json yaml toml ini docker make html xml md diff'.split(' ');

test("colours leave every character where it is, whatever a line before left open", () => {
  for (const lang of [...LANGS, null]) {
    let state = null;
    for (const line of [...HOSTILE, ...HOSTILE.map((l) => `x ${l}${l}`)]) {
      const [pieces, next] = scan(lang, line, state);
      assert.equal(pieces.map((p) => p[1]).join(''), line, `${lang}: ${JSON.stringify(line)}`);
      state = next;
    }
  }
  const kinds = (lang, line) => plain(scan(lang, line, null)[0]).filter((p) => p[1].trim()).map((p) => p.join(':'));
  assert.deepEqual(kinds('py', 'def f(x): # it\'s'), ['k:def', 'f:f', ':(x): ', "c:# it's"]);
  assert.deepEqual(kinds('rust', "&'a str = \"x\";"), [":&'a ", 'k:str', ': = ', 's:"x"', ':;']);
  assert.equal(scan('js', '/* one', null)[1], '*/');
  assert.deepEqual(plain(scan('js', 'two */ if', '*/')[0]), [['c', 'two */'], ['', ' '], ['k', 'if']]);
});

test("no line is slow to colour", () => {
  const lines = ['-', '"', "a'", 'a#', '#', 'a.', '\\"', '<', '<a ', '/*', '`', '0x', '1.', '[[', ': ', '=', '"""', "'"].map((s) => s.repeat(2000).slice(0, 2000));
  const from = performance.now();
  for (const lang of LANGS) for (const line of lines) scan(lang, line, null);
  // 500 lines at the length limit, which the page draws in three goes.
  assert.ok(performance.now() - from < 3000, `${performance.now() - from} ms`);
});

test("a comparison leads from one text to the other", () => {
  let seed = 7;
  const pick = (n) => { seed = (seed * 48271) % 2147483647; return seed % n; };
  for (let i = 0; i < 400; i++) {
    const [a, b] = [0, 0].map(() => Array.from({ length: pick(30) }, () => 'abcd'[pick(4)]));
    for (const most of [400, 2]) {
      const steps = compare(a, b, most);
      assert.deepEqual(steps.filter((s) => s[0] !== '+').map((s) => a[s[1]]), a);
      assert.deepEqual(steps.filter((s) => s[0] !== '-').map((s) => b[s[2]]), b);
      assert.ok(steps.every((s) => s[0] !== ' ' || a[s[1]] === b[s[2]]));
    }
  }
  assert.deepEqual(plain(wordMarks('let total = a + b;', 'let sum = a + b;')), [[[4, 9]], [[4, 7]]]);
  assert.deepEqual(plain(wordMarks('  x = 1', '    x = 1')), [[[0, 2]], [[0, 4]]], 'blanks count');
  assert.equal(wordMarks('one two three', 'completely else'), null);
});

test("every line of a diff is on the side it is on", () => {
  const rows = plain(parse('--- a/f\n+++ b/f\n@@ -10,3 +10,3 @@ x\n one\n--- two\n+++ two\n three\n@@ -20 +20 @@\n-a\n\\ No newline at end of file\n+b\n'));
  assert.deepEqual(rows.map((r) => [r.k, r.t ?? r.n, r.a, r.b].filter((x) => x !== undefined).join(' ')), ['gap 9', '  one 10 10', '- -- two 11', '+ ++ two 11', '  three 12 12', 'gap 7', '- a 20', 'end', '+ b 20']);
  // Words instead of a diff, and a hidden value that took line ends with it.
  assert.deepEqual(plain(parse('a link to x -> nothing\n')), [{ k: 'note', t: 'a link to x -> nothing' }]);
  const short = plain(parse('--- a\n+++ b\n@@ -1,4 +1,5 @@\n-[REDACTED private-key]\n+x\n y\n'));
  assert.ok(short.every((r) => r.a === undefined && r.b === undefined), 'no wrong numbers');
  assert.deepEqual(short.map((r) => r.k), ['-', '+', ' ']);
});

/** What is drawn of a diff: [added | removed | undefined, the text with its marks]. */
const drawn = (node) => {
  for (let more; (more = all(node).find((n) => n.tag === 'button' && /^(Draw all|Show)/.test(n.textContent)));) more.press();
  return all(node).filter(has('l')).map((l) => [all(l).find(has('said'))?.textContent, all(l).find(has('c')).textContent]);
};

test("text of a model becomes text, and what cannot be seen gets a mark", () => {
  const text = `--- a\n+++ b\n@@ -0,0 +1,${HOSTILE.length} @@\n${HOSTILE.map((l) => `+${l}\n`).join('')}`;
  const node = Code.diff({ path: 'x/<img src=x>\u202e.js', text });
  assert.deepEqual([...new Set(all(node).filter((n) => n instanceof Element).map((n) => n.tag))].sort(), ['button', 'div', 'mark', 'p', 'span', 'strong'].filter((t) => all(node).some((n) => n.tag === t)));
  assert.ok(!all(node).some((n) => ['img', 'script', 'b', 'a'].includes(n.tag)));
  const lines = drawn(node);
  assert.equal(lines.length, HOSTILE.length);
  assert.ok(lines.every(([said]) => said === 'added: '));
  assert.equal(lines[0][1], HOSTILE[0]);
  assert.equal(lines[13][1], 'U+202EU+2066evilU+2069');
  assert.equal(lines[14][1], 'aU+200BbU+00ADBOM');
  assert.equal(lines[16][1], HOSTILE[16], 'a picture stays one');
  assert.equal(lines[21][1], 'aCRb');
  assert.equal(all(node).find(has('path')).textContent, '<img src=x>U+202E.js');
  assert.equal(oddIn('plain text, caf\u00e9 \u4f60\u597d').length, 0);
});

test("a long diff is drawn piece by piece, and says what is missing", () => {
  const n = 20000, text = `--- a\n+++ b\n@@ -0,0 +1,${n} @@\n${Array.from({ length: n }, (_, i) => `+line ${i}\n`).join('')}`;
  const node = Code.diff({ path: 'x.js', text });
  assert.equal(all(node).filter(has('l')).length, 200);
  assert.match(all(node).find(has('rest')).textContent, /19,800 more rows below, not drawn yet/);
  assert.equal(all(node).find(has('counts')).textContent, `+${n} \u22120${n} lines added, 0 removed`);
  const lines = drawn(node);
  assert.ok(lines.length === n && lines.at(-1)[1] === `line ${n - 1}` && !all(node).some(has('rest')));
  // One very long line.
  const long = Code.block('x'.repeat(1e6), {});
  assert.match(long.textContent, /Show the other 998,000 characters of this line/);
  drawn(long);
  assert.equal(all(long).find(has('c')).textContent.length, 1e6);
});

test("a comment is on the line whose number was pressed, and is drawn below it", () => {
  const pressed = [], notes = { 'new:2': 'why?', 'old:2': 'keep this' };
  const talk = { on: (...where) => pressed.push(where), under: (side, line) => (notes[`${side}:${line}`] ? [Object.assign(new Element('div'), { className: 'said-here' })] : []) };
  const text = '--- a/x\n+++ b/x\n@@ -1,3 +1,4 @@\n one\n-two\n+2\n+3\n four\n';
  const node = Code.diff({ path: 'x', text, talk });
  const press = (label) => all(node).find((n) => n.attributes?.['aria-label'] === label).events.click();
  press('Comment on line 3');
  press('Comment on line 3 of the earlier text');
  assert.deepEqual(pressed, [['new', 3], ['old', 3]]);
  const piece = all(node).find(has('piece')).childNodes;
  assert.deepEqual(piece.map((n) => (has('said-here')(n) ? 'comment' : n.className.trim())), ['l', 'l del', 'comment', 'l add', 'comment', 'l add', 'l']);
  // Where the numbers are not sure, there is nothing to press.
  const lost = Code.diff({ path: 'x', text: text.replace('+3\n', ''), talk });
  assert.equal(all(lost).filter((n) => n.attributes?.['aria-label']?.startsWith('Comment on')).length, 0);
});

test("folded lines can be opened", () => {
  const old = Array.from({ length: 50 }, (_, i) => `line ${i}`), now = [...old];
  now[25] = 'changed';
  const rows = between(old.join('\n'), now.join('\n'));
  assert.deepEqual(rows.filter((r) => r.k === 'fold').map((r) => r.rows.length), [22, 21]);
  const node = Code.diff({ path: 'x', rows });
  assert.equal(all(node).filter(has('l')).length, 8);
  assert.equal(drawn(node).length, 51);
});

test("only an input that is known is shown as a change", () => {
  assert.ok(editOf('core.edit', { path: 'a', new_string: 'x' }));
  assert.ok(editOf('external.write', { path: 'a', content: 'x' }));
  for (const [tool, input] of [
    ['core.edit', { path: 'a', new_string: 'x', also: 1 }], ['core.edit', { path: 'a', new_string: 7 }], ['core.edit', { path: 'a', old_string: null, new_string: 'x' }], ['core.edit', null],
    ['core.edit', ['a']], ['core.edit', { path: 'a', new_string: 'x', replace_all: 'yes' }], ['mcp.x.edit', { path: 'a', new_string: 'x' }], ['external.write', { path: 'a', content: 'x', mode: 1 }],
  ]) assert.equal(Code.approval({ tool, input, request_id: 'r', session_id: 's' }), null, JSON.stringify(input));
  const input = { path: 'a', new_string: HOSTILE.filter((l) => !l.includes('\udce2')).join('\n') + '\u{e0041}' };
  assert.deepEqual(JSON.parse(exact(input)), input);
  assert.equal(oddIn(exact(input)).length, 0, 'also seen in the exact input');
});

test("who is asked sees what the service compared, and answers for that", async () => {
  const a = { tool: 'core.edit', session_id: 's', request_id: 'r', input: { path: 'f.py', old_string: 'a', new_string: 'b\u202e' } };
  answers = async () => ({ path: '/w/f.py', exists: true, diff: '--- a\n+++ b\n@@ -7 +7 @@\n-a\n+b\u202e\n', hidden: true, state: 'one' });
  const t = Code.approval(a);
  assert.equal(t.seen(), undefined);
  await t.ready;
  assert.deepEqual(plain(asked.at(-1)), ['approval/preview', { session_id: 's', request_id: 'r' }]);
  assert.equal(t.seen(), 'one');
  assert.deepEqual(drawn(t.node), [['removed: ', 'a'], ['added: ', 'bU+202E']]);
  assert.match(t.node.textContent, /6 lines without a change are not shown/);
  assert.match(t.node.textContent, /Some values are hidden/);
  assert.match(t.node.textContent, /One character of what is new cannot be seen/);
  // An empty file that is not there yet is a change.
  answers = async () => ({ path: '/w/f.py', exists: false, diff: '', state: 'new' });
  await t.again();
  assert.match(t.node.textContent, /This file is new, and empty/);
  assert.doesNotMatch(t.node.textContent, /Nothing would change/);
  // The answer was not taken: looked at again.
  answers = async () => ({ path: '/w/f.py', exists: true, diff: '', problem: 'old_string was not found in the file', state: 'two' });
  await t.again();
  assert.equal(t.seen(), 'two');
  assert.match(t.node.textContent, /compared again.*would fail and write nothing: old_string was not found/s);
  // An older service, or a session of another process.
  answers = async () => { throw new Error('no method approval/preview'); };
  await t.again();
  assert.equal(t.seen(), undefined);
  assert.match(t.node.textContent, /could not be compared with the file as it is now: no method/);
  assert.deepEqual(drawn(t.node), [['removed: ', 'a'], ['added: ', 'bU+202E']]);
});
