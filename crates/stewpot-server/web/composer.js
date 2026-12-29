'use strict';
// The message box: the text on top, and below it what it is sent with.

const MODES = {
  plan: ['Plan', 'Reads and plans, and changes nothing.'],
  manual: ['Manual', 'Asks you before it does anything that your rules do not allow.'],
  auto: ['Auto', 'A second model decides about calls that no rule covers, and asks you when it is not sure.'],
  dangerous: ['Dangerous', 'Does everything that no deny rule forbids, without asking anybody.'],
};
const STRICT = ['plan', 'manual', 'auto', 'dangerous'];
const modeName = (m) => MODES[m]?.[0] || m;
/** A model without its provider, for places with little room. */
const modelName = (m) => String(m || '').split('/').slice(1).join('/') || String(m || '');

/** Dangerous mode is chosen, never slipped into. */
const sureDangerous = async () => !!(await ask({
  title: 'Turn on dangerous mode?', action: 'Turn it on', danger: true,
  body: [el('p', null, 'Every call runs without asking you or a second model. Only deny rules and the sandbox still hold.'), el('p', { class: 'small quiet' }, 'It counts until you choose another mode for this session.')],
  fields: el('label', { class: 'check' }, el('input', { type: 'checkbox', required: true }), el('span', null, 'I know what it can do here')),
}));

/** `second`: { now, choose(model or null) }, who decides in auto mode, where that can be chosen. */
function modeMenu(anchor, now, choose, second) {
  const who = second && { label: `Second model: ${second.now ? modelName(second.now) : 'the usual one'}`, about: 'Decides in auto mode, for this session.', icon: 'model', on: () => modelMenu(anchor, second.now, second.choose, {
    label: 'Second model', usual: 'The one in your settings, or else the model of the session', foot: 'It counts from the next call on.',
  }) };
  menu(anchor, {
    label: 'Mode', rows: [...STRICT.map((m) => {
      const looser = STRICT.indexOf(m) > STRICT.indexOf(now) && STRICT.indexOf(m) > 1 && !may('change_mode');
      return { label: modeName(m), about: looser ? 'This browser may not choose a mode that asks less.' : MODES[m][1], icon: m, checked: m === now, disabled: looser, cls: m === 'dangerous' ? 'bad' : '', on: async () => { if (m !== now && (m !== 'dangerous' || await sureDangerous())) await choose(m); } };
    }), ...(who ? [who] : [])],
  });
}

const lately = (m) => { if (m) keep.set('models.lately', [m, ...keep.get('models.lately', []).filter((x) => x !== m)].slice(0, 5)); };
/** With `usual`, what the choice of none means, it can be taken back. */
async function modelMenu(anchor, now, choose, { label = 'Model', usual, foot = 'It counts from the next turn on.' } = {}) {
  let list = { models: [], unlisted: [] }, failed = '';
  try { list = await models(); } catch (e) { failed = e.message; }
  const pick = (m) => async () => { await choose(m); lately(m); };
  const find = (q) => {
    const found = Logic.modelsFor({ ...list, default: usualModel || list.default }, keep.get('models.lately', []), q, now), name = q.trim(), typed = name.includes('/') && !found.some((m) => m.model === name);
    const row = (m) => ({ label: m.name && m.name !== modelName(m.model) ? m.name : modelName(m.model), tag: m.usual ? 'usual' : null, about: [m.model, m.context && `${tokens(m.context)} of context`].filter(Boolean).join(', '), checked: m.model === now, on: pick(m.model) });
    return [...(usual && !name ? [{ label: 'The usual one', about: usual, checked: !now, on: () => choose(null) }] : []), ...(typed ? [{ label: `Use ${name}`, about: 'Not in a list, so it is taken as you wrote it.', icon: 'add', on: pick(name) }] : []), ...found.slice(0, 100).map(row), ...(!found.length && !typed ? [el('p', { class: 'menu-none' }, 'No model of this name. Write it as provider/model to use it all the same.')] : [])];
  };
  menu(anchor, {
    label, find, wide: true, placeholder: 'Find, or type provider/model', rows: [],
    foot: [failed && el('p', { class: 'bad' }, failed), (list.unlisted || []).map((u) => el('p', null, `${u.provider} gave no list: ${u.why}`)), el('p', null, foot)],
  });
}

/** The ring: how full the model's context was at its last call. */
function ring(c) {
  if (!c?.most) return null;
  const share = Math.min(1, c.used / c.most), label = `${Math.round(share * 100)} % of the context is full: ${tokens(c.used)} of ${many(c.most)}, at the last call of ${c.model}`;
  const line = svg('circle', { cx: 10, cy: 10, r: 7, class: 'ring-is', pathLength: 100, 'stroke-dasharray': `${share * 100} 100` });
  const s = svg('svg', { viewBox: '0 0 20 20', class: `ring${share > 0.8 ? ' full' : ''}`, role: 'img', 'aria-label': label }, svg('circle', { cx: 10, cy: 10, r: 7, class: 'ring-of' }), line);
  return el('span', { class: 'ring-box', title: label }, s);
}

/** `of`: { key, placeholder, send(text, attachments), stop(), busy(), mode(), setMode(m), model(), setModel(m), second(), noModelWhy(), session(), commands() } */
function composer(of) {
  const kept = `draft.${of.key}`;
  const box = el('textarea', { rows: 1, 'aria-label': 'Message', placeholder: of.placeholder, value: keep.get(kept, ''), 'aria-autocomplete': 'list', 'aria-controls': 'suggest', 'data-key': 'message' });
  const mode = el('button', { type: 'button', class: 'pick-button', 'aria-haspopup': 'menu', on: { click: () => modeMenu(mode, of.mode(), of.setMode, of.second()) } });
  const model = el('button', { type: 'button', class: 'pick-button model', 'aria-haspopup': 'menu', on: { click: () => { const why = of.noModelWhy(); if (why) tell('The model cannot be changed here', el('p', null, why)); else modelMenu(model, of.model(), of.setModel).catch((e) => toast(e.message)); } } });
  const mic = iconButton('mic', 'Dictate', () => Dictation.toggle(box, mic, hear), 'mic');
  const heard = el('p', { class: 'heard', hidden: true, 'aria-live': 'polite' });
  const go = el('button', { type: 'submit', class: 'go main' }), hint = el('span', { class: 'hint' }), context = el('span');
  const suggest = el('div', { id: 'suggest', class: 'suggest', role: 'listbox', 'aria-label': 'Suggestions', hidden: true });
  const files = Attach.kept(of.key).use(box);
  const start = el('div', { class: 'start' }, files.button, files.input);
  const form = el('form', { class: 'composer', on: { submit } }, suggest, files.node, box, heard, el('div', { class: 'controls' }, start, mode, model, el('span', { class: 'gap' }), hint, context, mic, go));
  let found = [], at = 0, typed = null, asking = 0, sending = false;

  /** `now` and `seconds`: what dictation does, when its words come only at the end. */
  function hear(words, now, seconds) {
    heard.hidden = words === null;
    if (words === null) { heard.replaceChildren(); return; }
    if (now && heard.firstChild?.textContent === now) { if (seconds !== undefined) heard.children[1].textContent = clock(seconds); return; }
    // The seconds are not read out one by one.
    heard.replaceChildren(...(now ? [el('strong', null, now), el('span', { class: 'clock', 'aria-hidden': 'true' }, seconds === undefined ? '' : clock(seconds)), ...(seconds === undefined ? [] : ['Press the microphone again when you are done. ', button('Throw away', () => Dictation.drop(), 'small')])]
      : [el('strong', null, 'Listening. '), clean(words || 'Speak now. Escape ends it.')]));
  }
  const clock = (s) => ` ${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')} `;
  function grow() { box.style.height = 'auto'; box.style.height = `${box.scrollHeight + 2}px`; }
  function draw() {
    const m = of.mode(), something = !!box.value.trim() || files.count > 0, stop = of.busy() && !something;
    mode.replaceChildren(icon(m), el('span', null, modeName(m)), icon('down', 'small-icon'));
    mode.title = MODES[m]?.[1] || '';
    mode.classList.toggle('bad', m === 'dangerous');
    mode.setAttribute('aria-label', `Mode: ${modeName(m)}`);
    const name = of.model();
    model.replaceChildren(icon('model'), el('span', null, name ? modelName(name) : 'Usual model'), icon('down', 'small-icon'));
    model.title = clean(name || 'The model your settings name');
    model.setAttribute('aria-label', `Model: ${clean(name || 'the usual one')}`);
    if (go.dataset.is !== String(stop)) {
      go.dataset.is = String(stop);
      go.replaceChildren(icon(stop ? 'stop' : 'send'), el('span', null, stop ? 'Stop' : 'Send'));
      go.title = stop ? 'Stop what it does now' : 'Send';
    }
    hint.textContent = of.busy() && something ? 'It reads this at its next step' : '';
  }
  async function submit(e) {
    e?.preventDefault();
    if (sending) return;
    // Nobody has read these words yet, so they are not sent along: they go into the box first. A button that
    // says Stop does that at once.
    const stops = e?.submitter === go && go.dataset.is === 'true' && !box.value.trim() && !files.count;
    if (Dictation.done() && !stops) return;
    if (!box.value.trim() && !files.count) { if (of.busy()) try { await of.stop(); } catch (err) { toast(err.message); } return; }
    let text = box.value.trim();
    const command = text.match(/^\/([\w-]+)$/) && of.commands().find((c) => c.name === text.slice(1) && !c.prompt);
    if (command) { clear(); Promise.resolve(command.on()).catch((err) => toast(err.message)); return; }
    sending = true;
    go.disabled = true;
    // The last words come a moment after the microphone is off.
    await Dictation.finish();
    const sent = box.value;
    text = sent.trim();
    try { await of.send(text, await files.files()); files.gone(); keepRest(sent); } catch (err) { toast(err.message); }
    sending = false;
    go.disabled = false;
    draw();
  }
  /** What was written while the message was on its way stays. */
  function keepRest(sent) { const rest = Logic.rest(box.value, sent); if (rest) { box.value = rest; shut(); changed(); } else clear(); }
  function clear() { box.value = ''; keep.set(kept, null); grow(); shut(); draw(); }

  // ---------------------------------------------------------------- `/` and `@`
  function shut() { suggest.hidden = true; found = []; box.removeAttribute('aria-activedescendant'); }
  function drawFound() {
    suggest.hidden = !found.length;
    suggest.replaceChildren(...found.map((f, i) => el('div', { id: `suggest-${i}`, role: 'option', 'aria-selected': String(i === at), class: 'suggestion', on: { mousedown: (e) => { e.preventDefault(); take(f); } } }, icon(f.icon || 'file'), el('span', { class: 'suggest-name' }, f.label), f.about && el('span', { class: 'suggest-about' }, f.about))));
    if (found.length) { box.setAttribute('aria-activedescendant', `suggest-${at}`); suggest.children[at]?.scrollIntoView({ block: 'nearest' }); } else box.removeAttribute('aria-activedescendant');
  }
  async function look() {
    typed = Logic.typed(box.value, box.selectionStart);
    const mine = ++asking;
    if (!typed) { shut(); return; }
    at = 0;
    if (typed.sign === '/') {
      found = Logic.search(of.commands(), typed.word, (c) => `${c.name} ${c.label}`, 30).map((c) => ({ label: `/${c.name}`, about: c.label, icon: c.icon, run: c.on }));
      drawFound();
      return;
    }
    const session = of.session();
    if (!session || !knows('file/find')) { shut(); return; }
    await new Promise((r) => setTimeout(r, 120));
    if (mine !== asking) return;
    const r = await call('file/find', { session_id: session, query: typed.word }).catch(() => null);
    if (mine !== asking || !r) return;
    found = r.paths.slice(0, 12).map((p) => ({ label: folder(p), about: p, path: p }));
    drawFound();
  }
  function take(f) {
    if (f.run) { clear(); Promise.resolve(f.run()).catch((e) => toast(e.message)); return; }
    box.setRangeText(`@${f.path} `, typed.from, box.selectionStart, 'end');
    shut();
    changed();
  }
  function changed() { grow(); keep.set(kept, box.value || null); draw(); }

  // Not for what the page itself puts there.
  box.addEventListener('input', (e) => { if (e.isTrusted) Dictation.seen(); changed(); look(); });
  box.addEventListener('blur', shut);
  box.addEventListener('keydown', (e) => {
    if (e.isComposing) return;
    if (found.length) {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); at = (at + (e.key === 'ArrowDown' ? 1 : -1) + found.length) % found.length; drawFound(); return; }
      if (e.key === 'Enter' || e.key === 'Tab') { e.preventDefault(); take(found[at]); return; }
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); shut(); return; }
    }
    if (e.key === 'Escape' && Dictation.on) { e.preventDefault(); e.stopPropagation(); Dictation.drop(); return; }
    // On a phone, Enter makes a new line.
    const mod = e.metaKey || e.ctrlKey, usual = keep.get('enter', 'enter') === 'enter' && matchMedia('(hover: hover)').matches;
    if (e.key === 'Enter' && !e.shiftKey && (mod || usual)) { e.preventDefault(); form.requestSubmit(); }
  });
  files.changed = draw;
  requestAnimationFrame(grow);
  draw();
  return { node: form, box, draw, held: () => sending || Dictation.busy, full: (c) => context.replaceChildren(...[ring(c)].filter(Boolean)), put: (text) => { Dictation.put(box, text); box.focus(); },
    /** A whole command. Words of a person that wait in the box are not lost for it. */
    offer: (command) => { if (box.value.trim()) throw new Error('Send or clear what is in the message box first.'); box.value = command; changed(); box.focus(); } };
}
