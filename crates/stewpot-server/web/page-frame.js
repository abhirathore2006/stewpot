'use strict';
// Pages that plugins and MCP servers bring. Each is in a frame that the browser gives an origin of its own and no network
// (see /frame). It speaks MCP Apps with this side, and what it may ask for is listed here and nowhere else.

const PageFrame = (() => {
  const VERSION = '2026-01-26', MAX_CALLS = 8;
  /** Names of the standard, and the tokens of theme.css that say the same. */
  const LOOK = {
    '--color-background-primary': 'ground', '--color-background-secondary': 'surface', '--color-background-tertiary': 'code', '--color-background-inverse': 'strong',
    '--color-text-primary': 'text', '--color-text-secondary': 'quiet', '--color-text-tertiary': 'quiet', '--color-text-inverse': 'on-strong',
    '--color-text-danger': 'failed', '--color-text-success': 'ok', '--color-text-warning': 'waiting', '--color-text-info': 'focus',
    '--color-border-primary': 'border', '--color-border-secondary': 'line', '--color-border-tertiary': 'line', '--color-ring-primary': 'focus',
  };
  const failed = (message, code = -32000) => Object.assign(new Error(message), { code });

  /** Answers what a page asks. `on`: call(name, arguments) → result, offer(text) or none, link(url), context(), grown(height). */
  function host(on) {
    let calls = 0;
    const known = {
      ping: async () => ({}),
      'ui/initialize': async () => ({ protocolVersion: VERSION, hostInfo: { name: 'stewpot', version: '1' }, hostCapabilities: { openLinks: {}, serverTools: {}, sandbox: { csp: {} } }, hostContext: on.context() }),
      'tools/call': async (p) => {
        if (typeof p.name !== 'string') throw failed('name is missing', -32602);
        if (calls >= MAX_CALLS) throw failed(`${MAX_CALLS} calls are under way already`);
        calls += 1;
        try { return await on.call(p.name, p.arguments ?? {}); } finally { calls -= 1; }
      },
      'ui/message': async (p) => {
        const parts = [p.content].flat();
        if (!parts.length || parts.some((c) => c?.type !== 'text' || typeof c.text !== 'string')) throw failed('only text can be put into the message box', -32602);
        if (!on.offer) throw failed('there is no message box here');
        on.offer(parts.map((c) => c.text).join('\n'));
        return {};
      },
      'ui/open-link': async (p) => {
        let u; try { u = new URL(p.url); } catch { throw failed('that is no address', -32602); }
        if (u.protocol !== 'https:' || u.username || u.password) throw failed('only addresses with https:// and no name in them are opened');
        if (!(await on.link(u))) throw failed('the user did not open it');
        return {};
      },
      'ui/request-display-mode': async () => ({ mode: 'inline' }),
    };
    /** The answer to a message, or nothing if none is due. */
    return async (m) => {
      if (m?.jsonrpc !== '2.0' || typeof m.method !== 'string') return null;
      const p = m.params && typeof m.params === 'object' ? m.params : {};
      if (m.id === undefined) {
        if (m.method === 'ui/notifications/initialized') on.begun();
        if (m.method === 'ui/notifications/size-changed' && Number.isFinite(p.height)) on.grown(p.height);
        return null;
      }
      const answer = { jsonrpc: '2.0', id: m.id };
      if (!Object.hasOwn(known, m.method)) return { ...answer, error: { code: -32601, message: `Stewpot has no ${String(m.method).slice(0, 60)} for pages` } };
      try { return { ...answer, result: await known[m.method](p) }; } catch (e) { return { ...answer, error: { code: Number.isInteger(e.code) ? e.code : -32000, message: e.message } }; }
    };
  }

  function context(session) {
    const css = getComputedStyle(document.documentElement), at = (t) => css.getPropertyValue(`--${t}`).trim();
    return {
      theme: css.colorScheme.includes('dark') ? 'dark' : 'light', styles: { variables: { ...Object.fromEntries(Object.entries(LOOK).map(([k, t]) => [k, at(t)])), '--font-sans': css.fontFamily } },
      displayMode: 'inline', availableDisplayModes: ['inline'], locale: navigator.language, timeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
      platform: phone.matches ? 'mobile' : 'web', deviceCapabilities: { touch: matchMedia('(pointer: coarse)').matches, hover: matchMedia('(hover: hover)').matches }, ...session,
    };
  }

  /** How long a browser counts a press for. It counts one in the app and one in a page alike, so for so long after somebody
   * typed here nobody can tell which it was. */
  const COUNTS = 5000;
  /** Whether a page may have the keyboard that it now has. It can take that by itself, and would then read what is typed into
   * Stewpot. `next`: it is the next stop of the tab key, pressed just now. `last`: what had the keyboard is for typing.
   * `ago`: since somebody typed or pressed something in the app. */
  const mayHold = ({ next, pressed, last, ago }) => next || (pressed && (!last || ago > COUNTS));
  const STOPS = 'a[href], button, input, select, textarea, iframe, summary, [tabindex], [contenteditable]';
  /** Whether the tab key leads from `a` to `b`: `step` is 1, or -1 with the shift key. */
  const isNext = (a, b, step) => {
    const all = [...document.querySelectorAll(STOPS)].filter((n) => n === b || (n.tabIndex >= 0 && !n.disabled && n.checkVisibility?.() !== false));
    return all.includes(a) && all.indexOf(b) - all.indexOf(a) === step;
  };
  const isTyped = (n) => !!n?.matches?.('input, textarea, select, [contenteditable]');

  const openLink = async (whose, u) => {
    if ($('ask').open) return false;
    const yes = await ask({ title: 'Open this address?', body: [el('p', null, `${whose[0].toUpperCase()}${whose.slice(1)} wants to open it in your browser. What it shows you there is not from Stewpot.`), el('p', { class: 'wrap' }, el('code', null, u.href))], action: 'Open' });
    if (yes) window.open(u.href, '_blank', 'noopener,noreferrer');
    return !!yes;
  };

  /** A page in its frame. `of`: html, whose (such as `the plugin acme`), title, call, offer. `tell(method, params)` waits until the page has begun. */
  function show(of) {
    const frame = el('iframe', { class: 'page-frame', title: `${of.title}, from ${of.whose}`, referrerPolicy: 'no-referrer' });
    frame.setAttribute('sandbox', 'allow-scripts allow-forms');
    const kept = new Map();
    let shown = frame;
    let begun = false, last = null, tab = 0, step = 1, usedAt = 0;
    /** Whether a person just did something in this page. Without it a page neither fills a box nor asks for a link to be opened. */
    const pressed = () => document.activeElement === frame && navigator.userActivation?.isActive === true;
    const post = (m) => frame.contentWindow?.postMessage(m, '*');
    /** The last of each kind is told again to a page that loads itself again. */
    const say = (method, params) => { kept.delete(method); kept.set(method, params); if (begun) post({ jsonrpc: '2.0', method, params }); };
    const answer = host({
      call: of.call, context: () => context(of.context), link: async (u) => pressed() && openLink(of.whose, u),
      offer: of.offer && ((t) => { if (!pressed()) throw failed('a person has to press something in the page first, some seconds after typing in Stewpot'); of.offer(t); }),
      grown: (h) => { frame.style.height = `${Math.round(Math.max(80, Math.min(4000, h)))}px`; },
      begun: () => { begun = true; for (const [method, params] of kept) post({ jsonrpc: '2.0', method, params }); },
    });
    const hear = async (e) => {
      if (e.source !== frame.contentWindow) return;
      if (e.data?.stewpotFrame === 'ready') { begun = false; post({ stewpotPage: of.html }); return; }
      if (e.data?.stewpotFrame === 'open') {
        instead('This browser cannot keep a page off the network, so this one is not shown. A newer browser can.');
        return;
      }
      const a = await answer(e.data);
      if (a) post(a);
    };
    // It gets the keyboard from a press in it or the tab key alone.
    const keys = (e) => { usedAt = Date.now(); if (e.key === 'Tab') { tab = usedAt; step = e.shiftKey ? -1 : 1; } };
    const press = () => { usedAt = Date.now(); };
    const was = (e) => { if (e.target !== frame) last = e.target; };
    const instead = (text) => { const says = el('p', { class: 'small quiet', role: 'status' }, text); shown.replaceWith(says); shown = says; };
    let taken = [];
    const back = () => {
      frame.blur(); window.focus(); last?.focus?.({ preventScroll: true });
      // One that takes it again and again while somebody types would catch some keys in between. Presses in it look the same,
      // but nobody does both at once.
      if (Date.now() - usedAt > 1000) return;
      taken = [...taken, Date.now()].filter((t) => Date.now() - t < 5000);
      if (taken.length > 3) instead('This page took the keyboard again and again, and was closed.');
    };
    const lost = () => setTimeout(() => {
      if (document.activeElement !== frame) return;
      const next = Date.now() - tab < 500 && !!last && isNext(last, frame, step);
      if (!mayHold({ next, pressed: navigator.userActivation?.isActive === true, last: isTyped(last), ago: Date.now() - usedAt })) back();
    });
    // From one page to another there is no such event, and what is typed into the first is not for the second.
    let had = null;
    const watch = setInterval(() => {
      const now = document.activeElement;
      if (now === frame && had?.matches?.('.page-frame') && had !== frame && had.isConnected) back();
      had = document.activeElement;
    }, 200);
    const look = new MutationObserver(() => say('ui/notifications/host-context-changed', context(of.context)));
    look.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme', 'data-vision', 'data-text', 'style'] });
    window.addEventListener('message', hear);
    window.addEventListener('blur', lost);
    document.addEventListener('keydown', keys, true);
    document.addEventListener('pointerdown', press, true);
    document.addEventListener('focusin', was, true);
    frame.src = '/frame';
    return {
      get node() { return shown; }, say,
      close: () => { look.disconnect(); window.removeEventListener('message', hear); window.removeEventListener('blur', lost); document.removeEventListener('keydown', keys, true); document.removeEventListener('pointerdown', press, true); clearInterval(watch); document.removeEventListener('focusin', was, true); },
    };
  }
  return { host, show, mayHold };
})();
