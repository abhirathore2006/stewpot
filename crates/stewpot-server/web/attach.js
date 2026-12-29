'use strict';
// Pictures and PDFs that go with a message. What a file is, is found out by its content; the engine
// checks it all again. A picture is only ever drawn as a picture, and nothing else is shown at all.

const Attach = (() => {
  const MOST = 10, PICTURE = 5 << 20, ALL = 10 << 20, SIDE = 8000, SMALLER = 4000;
  const TYPES = 'image/png,image/jpeg,image/gif,image/webp,application/pdf';
  /** Types that a browser may be able to draw, and that models do not take. */
  const CONVERT = /^image\/(heic|heif|avif|bmp|tiff)$/;

  /** The media type by the first bytes, or null. */
  function typeOf(b) {
    const at = (i, s) => [...s].every((c, n) => b[i + n] === c.charCodeAt(0));
    if (at(0, '\x89PNG\r\n\x1a\n')) return 'image/png';
    if (b[0] === 0xff && b[1] === 0xd8 && b[2] === 0xff) return 'image/jpeg';
    if (at(0, 'GIF87a') || at(0, 'GIF89a')) return 'image/gif';
    if (at(0, 'RIFF') && at(8, 'WEBP')) return 'image/webp';
    if (at(0, '%PDF-')) return 'application/pdf';
    return null;
  }

  const base64 = (blob) => new Promise((done, fail) => {
    const r = new FileReader();
    r.onload = () => done(String(r.result).split(',')[1] || '');
    r.onerror = () => fail(new Error('The file could not be read.'));
    r.readAsDataURL(blob);
  });

  /** Draw a picture again, small enough. */
  async function redraw(blob, map) {
    const long = Math.max(map.width, map.height);
    let side = Math.min(long, SMALLER);
    do {
      const c = document.createElement('canvas');
      c.width = Math.max(1, Math.round((map.width * side) / long));
      c.height = Math.max(1, Math.round((map.height * side) / long));
      const draw = c.getContext('2d');
      // A JPEG has no transparent parts; they would become black.
      draw.fillStyle = '#fff';
      draw.fillRect(0, 0, c.width, c.height);
      draw.drawImage(map, 0, 0, c.width, c.height);
      const out = await new Promise((done) => { c.toBlob(done, 'image/jpeg', 0.9); });
      if (out && out.size <= PICTURE) return [out, c.width, c.height];
      side = Math.round(side * 0.7);
    } while (side >= 500);
    throw new Error('it could not be made small enough');
  }

  /** What is sent of a file: `{ name, type, blob, data, note }`. Throws what the user should know. */
  async function read(file) {
    const name = file.name || 'picture';
    const no = (why) => new Error(`${name} was not added: ${why}`);
    const type = typeOf(new Uint8Array(await file.slice(0, 16).arrayBuffer()));
    if (!type && !CONVERT.test(file.type)) throw no('only PNG, JPEG, GIF and WebP pictures and PDFs can be sent.');
    if (type === 'application/pdf') {
      if (file.size > ALL) throw no(`it has ${size(file.size)}, and ${size(ALL)} are the most.`);
      return { name, type, blob: file, data: await base64(file) };
    }
    let map = null;
    try { map = await createImageBitmap(file); } catch { if (!type) throw no('this browser cannot read it. Save it as PNG or JPEG first.'); }
    let blob = file.slice(0, file.size, type || file.type), note = '', drawn = type;
    try {
      const large = file.size > PICTURE || (map && Math.max(map.width, map.height) > SIDE);
      if (!type || large) {
        if (!map) throw new Error(`it has ${size(file.size)}, and ${size(PICTURE)} are the most`);
        const [out, w, h] = await redraw(blob, map);
        note = large ? `${name} was made smaller: from ${map.width} x ${map.height} to ${w} x ${h} pixels, as JPEG.` : `${name} was converted to JPEG.`;
        blob = out;
        drawn = 'image/jpeg';
      }
    } catch (e) { throw no(`${e.message}.`); } finally { map?.close(); }
    return { name, type: drawn, blob, data: await base64(blob), note };
  }

  /** Files that wait with the words of a draft, also when its box is drawn anew. */
  const trays = new Map();
  const kept = (key) => { if (!trays.has(key)) trays.set(key, tray()); return trays.get(key); };

  /** What takes files that are dropped anywhere on the page. */
  let taker = null;
  const isFiles = (e) => [...(e.dataTransfer?.types || [])].includes('Files');

  /** A place for the files of one message, with a button to choose them. */
  function tray() {
    let files = [], going = [], adding = Promise.resolve(), reading = 0;
    const list = el('ul', { class: 'picked-files', 'aria-label': 'Files for this message', hidden: true });
    const input = el('input', { type: 'file', accept: TYPES, multiple: true, hidden: true, 'aria-label': 'Choose pictures or PDFs' });
    const add = iconButton('add', 'Add pictures or PDFs. You can also paste or drop them.', () => input.click());
    const node = el('div', { class: 'tray' }, list);

    function draw() {
      list.replaceChildren(...files.map((f) => el('li', null,
        f.url ? el('img', { src: f.url, alt: '' }) : el('span', { class: 'kind' }, 'PDF'),
        el('span', { class: 'small wrap' }, f.name),
        el('button', { type: 'button', 'aria-label': `Remove ${clean(f.name)}`, on: { click: () => remove(f) } }, '\u00d7'))));
      list.hidden = !files.length;
      me.changed();
    }
    function remove(f) {
      if (f.url) URL.revokeObjectURL(f.url);
      files = files.filter((x) => x !== f);
      draw();
    }
    async function one(file) {
      if (files.length >= MOST) throw new Error(`${file.name || 'A picture'} was not added: a message can have ${MOST} files.`);
      const f = await read(file);
      if (files.reduce((n, x) => n + x.blob.size, f.blob.size) > ALL) throw new Error(`${f.name} was not added: the files of a message can have ${size(ALL)} together.`);
      if (f.type !== 'application/pdf') f.url = URL.createObjectURL(f.blob);
      files.push(f);
      draw();
      return f.note;
    }
    const me = {
      node, input, button: add,
      /** For who shows whether there is something to send. */
      changed() {},
      get count() { return files.length + reading; },
      /** One after the other, so that they keep their order. */
      add(chosen) {
        const all = [...chosen];
        reading += all.length;
        adding = adding.then(async () => {
          const said = [];
          for (const f of all) { try { said.push(await one(f)); } catch (e) { said.push(e.message); } reading--; }
          me.changed();
          if (said.some(Boolean)) toast(said.filter(Boolean).join(' '));
        });
        return adding;
      },
      /** For a request, when all that was chosen is read. */
      async files() { await adding; going = files.slice(); return files.map((f) => ({ name: f.name, data: f.data })); },
      /** Those of the last `files()` were sent. What came after them stays. */
      gone() { for (const f of going) remove(f); going = []; },
      clear() { files.forEach((f) => f.url && URL.revokeObjectURL(f.url)); files = []; draw(); },
      /** Take what is dropped on the page, and what is pasted into `box`. */
      use(box) {
        taker = me;
        box.addEventListener('paste', (e) => {
          const got = e.clipboardData;
          // Programs for text and tables add a picture of what was copied. The text is meant then.
          if (!got?.files.length || got.getData('text/plain').trim()) return;
          e.preventDefault();
          me.add(got.files);
        });
        return me;
      },
    };
    input.addEventListener('change', () => { me.add(input.files); input.value = ''; });
    return me;
  }

  // A file that is dropped next to the box must not replace the page.
  window.addEventListener('dragover', (e) => {
    if (!isFiles(e)) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = taker?.node.isConnected ? 'copy' : 'none';
  });
  window.addEventListener('drop', (e) => {
    if (!isFiles(e)) return;
    e.preventDefault();
    if (taker?.node.isConnected) taker.add(e.dataTransfer.files);
  });

  // ---------------------------------------------------------------- files of a message that was sent
  let urls = [];
  const wait = new Map();
  const seen = new IntersectionObserver((all) => {
    for (const e of all) if (e.isIntersecting) { seen.unobserve(e.target); wait.get(e.target)?.(); wait.delete(e.target); }
  }, { rootMargin: '400px' });

  async function content(session, a) {
    const { data } = await call('attachment/read', { session_id: session, id: a.id });
    return Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
  }
  function link(bytes, type) {
    const url = URL.createObjectURL(new Blob([bytes], { type }));
    urls.push(url);
    return url;
  }
  async function save(session, a) {
    const url = link(await content(session, a), 'application/octet-stream');
    // Of a PDF in which something was hidden, only the text is kept.
    el('a', { href: url, download: a.text === a.id ? `${a.name}.txt` : a.name }).click();
  }
  const about = (a) => [a.name, a.pages && plural(a.pages, 'page'), a.width && `${a.width} x ${a.height}`, size(a.size)].filter(Boolean).join(', ');

  /** What went with a message, and what the user should know about it. */
  function shown(session, list) {
    return (list || []).map((a) => {
      const notes = (a.notes || []).map((n) => el('p', { class: 'small quiet wrap' }, `${a.name}: ${n}`));
      if (!/^image\/(png|jpeg|gif|webp)$/.test(a.media_type)) return [button(`Save ${about(a)}`, () => save(session, a), 'plain'), notes];
      const img = el('img', { alt: about(a), title: about(a) });
      // A picture that is far up is only read when somebody goes there.
      wait.set(img, async () => {
        try { img.src = link(await content(session, a), a.media_type); } catch (e) { img.replaceWith(el('span', { class: 'small quiet' }, `${about(a)}: ${e.message}`)); }
      });
      seen.observe(img);
      return [img, notes];
    });
  }
  /** Another screen is shown now. */
  function forget() { urls.forEach(URL.revokeObjectURL); urls = []; wait.clear(); seen.disconnect(); taker = null; }

  return { kept, tray, shown, forget, inside: { typeOf, read } };
})();
