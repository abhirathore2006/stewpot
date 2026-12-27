// Pictures and PDFs in the web app (web/attach.js), without a browser: node --test this file.
// The canvas and the drawing of a picture are made up here.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

class Node {
  constructor(tag) { this.tag = tag; this.childNodes = []; this.events = {}; this.isConnected = true; }
  append(...n) { this.childNodes.push(...n); }
  replaceChildren(...n) { this.childNodes = n; }
  replaceWith(n) { this.instead = n; }
  addEventListener(e, f) { this.events[e] = f; }
  click() { clicked.push(this); this.events.click?.(); }
}
const clicked = [], toasts = [], asked = [], urls = new Map(), page = {}, watched = [];
let map = { width: 100, height: 50, close() {} }, drawn = [], answer = null, made = 0;
const el = (tag, props, ...children) => {
  const n = new Node(tag);
  const { on = {}, ...rest } = props || {};
  Object.assign(n, rest, { events: on });
  n.append(...children.flat(Infinity).filter((c) => c !== false && c !== null && c !== undefined && c !== ''));
  return n;
};
const all = (n, tag) => [n, ...(n.childNodes || []).flatMap((c) => all(c, tag))].filter((x) => x.tag === tag);

const world = {
  el, button: (label, work) => el('button', { label, on: { click: work } }), iconButton: (icon, label, work) => el('button', { label, on: { click: work } }), toast: (t) => toasts.push(t), clean: String,
  size: (n) => `${n} bytes`, plural: (n, one) => `${n} ${one}s`,
  call: async (method, params) => { asked.push([method, params]); return answer(params); },
  window: { addEventListener: (e, f) => { page[e] = f; } },
  document: { createElement: () => {
    const c = { getContext: () => ({ fillRect() {}, drawImage() {} }), toBlob: (done, type) => { drawn.push([c.width, c.height]); done(new Blob([new Uint8Array(c.width * 1500)], { type })); } };
    return c;
  } },
  createImageBitmap: async () => { if (!map) throw new Error('no'); return map; },
  FileReader: class { async readAsDataURL(b) { this.result = `data:x;base64,${Buffer.from(await b.arrayBuffer()).toString('base64')}`; this.onload(); } },
  URL: { createObjectURL: (b) => { const u = `blob:${++made}`; urls.set(u, b); return u; }, revokeObjectURL: (u) => urls.delete(u) },
  IntersectionObserver: class { constructor(f) { this.f = f; } observe(n) { watched.push(() => this.f([{ isIntersecting: true, target: n }])); } unobserve() {} disconnect() {} },
};
const Attach = new Function(...Object.keys(world), `${readFileSync(new URL('../web/attach.js', import.meta.url), 'utf8')}\nreturn Attach;`)(...Object.values(world));

const PNG = '\x89PNG\r\n\x1a\n rest', bytes = (s) => Uint8Array.from(s, (c) => c.charCodeAt(0));
const file = (name, content, type = '') => new File([typeof content === 'string' ? bytes(content) : content], name, { type });

test("the content says what a file is", async () => {
  const { typeOf, read } = Attach.inside;
  assert.deepEqual([PNG, '\xff\xd8\xff', 'GIF89a', 'RIFF1234WEBP', '%PDF-1.7', '<svg>', ''].map((s) => typeOf(bytes(s))),
    ['image/png', 'image/jpeg', 'image/gif', 'image/webp', 'application/pdf', null, null]);
  // Whatever the browser says of it.
  await assert.rejects(read(file('a.png', '<svg onload="x()">', 'image/svg+xml')), /a.png was not added: only PNG/);
  await assert.rejects(read(file('a.png', '<html>', 'image/png')), /only PNG/);
  assert.equal((await read(file('a.html', PNG, 'text/html'))).blob.type, 'image/png');
});

test("files are added in order, shown, taken out again and sent", async () => {
  toasts.length = 0;
  const t = Attach.tray();
  await Promise.all([t.add([file('a.png', PNG), file('b.txt', 'words')]), t.add([file('c.pdf', '%PDF-1.4')])]);
  assert.deepEqual((await t.files()).map((f) => f.name), ['a.png', 'c.pdf']);
  assert.equal(Buffer.from((await t.files())[0].data, 'base64').toString('latin1'), PNG);
  assert.match(toasts.join(), /b.txt was not added/);
  // Only the picture is drawn.
  assert.deepEqual(all(t.node, 'img').map((i) => urls.get(i.src).type), ['image/png']);
  all(t.node, 'button')[0].click();
  assert.deepEqual((await t.files()).map((f) => f.name), ['c.pdf']);
  assert.equal(urls.size, 0);
  await t.add(Array.from({ length: 11 }, (_, i) => file(`${i}.png`, PNG)));
  assert.equal((await t.files()).length, 10);
  assert.match(toasts.at(-1), /9.png was not added: a message can have 10 files/);
  t.clear();
  assert.equal((await t.files()).length, 0);
  await t.add([1, 2, 3].map((i) => file(`${i}.pdf`, `%PDF-${'x'.repeat(4 << 20)}`)));
  assert.equal((await t.files()).length, 2, 'not more than all may have together');
});

test("a picture that is too large is made smaller, and the user is told", async () => {
  const { read } = Attach.inside;
  drawn = [];
  map = { width: 9000, height: 4500, close() {} };
  const f = await read(file('big.png', PNG));
  assert.deepEqual([f.type, f.blob.size <= 5 << 20, drawn.length > 1], ['image/jpeg', true, true]);
  assert.match(f.note, /big.png was made smaller: from 9000 x 4500 to \d+ x \d+ pixels/);
  assert.equal(drawn[0].join(), '4000,2000');
  map = { width: 100, height: 100, close() {} };
  assert.match((await read(file('a.heic', 'x', 'image/heic'))).note, /converted to JPEG/);
  map = null;
  await assert.rejects(read(file('a.heic', 'x', 'image/heic')), /this browser cannot read it/);
  await assert.rejects(read(file('a.png', PNG + 'x'.repeat(6 << 20))), /are the most/);
  assert.equal((await read(file('a.png', PNG))).note, '');
  map = { width: 10, height: 10, close() {} };
});

test("paste and drop", async () => {
  const box = new Node('textarea'), t = Attach.tray().use(box);
  const event = (more) => ({ stopped: 0, preventDefault() { this.stopped++; }, ...more });
  const paste = (files, text) => event({ clipboardData: { files, getData: () => text } });
  // A table program sends a picture of the cells too. The words are meant.
  let e = paste([file('image.png', PNG)], 'a\tb');
  box.events.paste(e);
  assert.deepEqual([e.stopped, (await t.files()).length], [0, 0]);
  e = paste([file('image.png', PNG)], '');
  box.events.paste(e);
  assert.deepEqual([e.stopped, (await t.files()).length], [1, 1]);
  // A drop anywhere is taken, and never opens the file in place of the page.
  const drop = (types, files) => event({ dataTransfer: { types, files } });
  e = drop(['Files'], [file('b.png', PNG)]);
  page.drop(e);
  assert.deepEqual([e.stopped, (await t.files()).length], [1, 2]);
  t.node.isConnected = false;
  e = drop(['Files'], [file('c.png', PNG)]);
  page.drop(e);
  assert.deepEqual([e.stopped, (await t.files()).length], [1, 2], 'no box to put it in');
  e = drop(['text/plain'], []);
  page.drop(e);
  assert.equal(e.stopped, 0);
});

test("a sent file is drawn as a picture or saved, never opened", async () => {
  answer = () => ({ data: Buffer.from('<script>').toString('base64') });
  const list = [
    { id: 'h1', name: 'a.png', media_type: 'image/png', size: 9, width: 3, height: 4, notes: ['told'] },
    { id: 'h2', name: 'b.pdf', media_type: 'application/pdf', size: 9, pages: 2, text: 'h3' },
    { id: 'h4', name: 'c.pdf', media_type: 'application/pdf', size: 9, text: 'h4' },
    { id: 'h5', name: 'd.svg', media_type: 'image/svg+xml', size: 9 },
  ];
  asked.length = clicked.length = watched.length = 0;
  const nodes = Attach.shown('s1', list).flat(Infinity);
  assert.equal(asked.length, 0, 'only read when it is looked at');
  const imgs = nodes.filter((n) => n.tag === 'img');
  assert.equal(imgs.length, 1);
  watched.forEach((f) => f());
  await new Promise((r) => { setTimeout(r); });
  assert.deepEqual(asked, [['attachment/read', { session_id: 's1', id: 'h1' }]]);
  assert.equal(urls.get(imgs[0].src).type, 'image/png');
  for (const b of nodes.filter((n) => n.tag === 'button')) await b.events.click();
  const saved = clicked.filter((n) => n.tag === 'a');
  assert.deepEqual(saved.map((a) => a.download), ['b.pdf', 'c.pdf.txt', 'd.svg']);
  assert.ok(saved.every((a) => urls.get(a.href).type === 'application/octet-stream'));
  Attach.forget();
  assert.ok(!urls.has(imgs[0].src));
});

test("files wait with the words of a draft, and the box hears of them", async () => {
  const t = Attach.kept('new'), heard = [];
  t.changed = () => heard.push(t.count);
  const done = t.add([file('a.png', PNG)]);
  assert.equal(t.count, 1, "one that is still read counts, so that Send does not mean Stop");
  await done;
  assert.equal(heard.at(-1), 1);
  assert.equal(Attach.kept('new').count, 1);
  assert.equal(Attach.kept('other').count, 0);
  t.clear();
  assert.equal(heard.at(-1), 0);
});

test("only what was sent leaves the message box", async () => {
  const t = Attach.tray();
  await t.add([file('a.png', PNG)]);
  assert.equal((await t.files()).length, 1);
  await t.add([file('b.png', PNG)]);
  t.gone();
  assert.deepEqual((await t.files()).map((f) => f.name), ['b.png']);
});
