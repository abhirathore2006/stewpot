'use strict';
// Which colours a page has. Loaded before anything is drawn, so that no page flashes in the wrong ones.
// The desktop app's own pages have a copy of this file and of theme.css.
//
// A theme of the user's own is a set of colours for the variables of theme.css. The service checked them.
// They are kept here for the next time, and set one by one, so no text ever becomes a style sheet.

const Theme = (() => {
  const THEMES = ['auto', 'light', 'dark', 'light-high-contrast', 'dark-high-contrast'], VISIONS = ['default', 'red-green', 'blue-yellow', 'monochrome'], TEXTS = ['usual', 'small', 'large', 'largest'];
  const OF = { theme: THEMES, vision: VISIONS, text: TEXTS };
  const root = document.documentElement, dark = matchMedia('(prefers-color-scheme: dark)'), more = matchMedia('(prefers-contrast: more), (forced-colors: active)');
  // The page before the sign-in is for everybody, so it shows nothing of a user's own.
  const everybody = document.currentScript?.dataset.everybody !== undefined;
  const isOwn = (v) => typeof v === 'string' && !THEMES.includes(v) && /^[a-z0-9][a-z0-9_.-]{0,119}$/.test(v);
  const read = (k) => { try { return JSON.parse(localStorage.getItem(`look.${k}`)); } catch { return null; /* nothing kept, or nothing that is one */ } };
  const write = (k, v) => { try { if (v === null) localStorage.removeItem(`look.${k}`); else localStorage.setItem(`look.${k}`, JSON.stringify(v)); } catch { /* for this page only */ } };
  const get = (what) => { const v = read(what); return OF[what].includes(v) || (what === 'theme' && isOwn(v)) ? v : OF[what][0]; };
  /** What is kept of the user's own theme that is chosen, if it is. */
  const kept = () => { const o = read('own'), id = get('theme'); return isOwn(id) && o && o.id === id && (o.base === 'light' || o.base === 'dark') ? o : null; };
  let worn = [], why = '';
  function apply() {
    const chosen = get('theme'), own = kept(), vision = get('vision'), system = `${dark.matches ? 'dark' : 'light'}${more.matches ? '-high-contrast' : ''}`;
    let shown = isOwn(chosen) || chosen === 'auto' ? system : chosen, colours = {};
    why = isOwn(chosen) && !own ? 'unknown' : '';
    if (own) {
      shown = `${own.base}${own.high || more.matches ? '-high-contrast' : ''}`;
      // What a person needs to see counts more than any theme.
      why = own.gone ? 'gone' : more.matches && !own.high ? 'contrast' : !own.visions?.includes(vision) ? 'vision' : '';
      if (!why && !everybody) colours = { ...own.page, ...(vision === 'default' && own.states) };
    }
    for (const k of worn) root.style.removeProperty(k);
    worn = [];
    for (const [k, v] of Object.entries(colours)) if (/^[a-z-]{1,40}$/.test(k) && /^#[0-9a-f]{6}$/.test(v)) { root.style.setProperty(`--${k}`, v); worn.push(`--${k}`); }
    root.dataset.theme = shown;
    root.dataset.vision = vision;
    root.dataset.text = get('text');
    // The bars of a phone, and the title bar of an installed app.
    const bar = document.querySelector('meta[name=theme-color]');
    if (bar) bar.content = getComputedStyle(root).getPropertyValue('--rim').trim() || bar.content;
  }
  function set(what, value) {
    write(what, value === OF[what][0] ? null : value);
    if (what === 'theme' && !isOwn(value)) write('own', null);
    apply();
  }
  /** Choose a theme of the user's own, or renew it: the answer of `theme/get`. */
  function wear({ theme: t, page, page_states }) {
    write('own', { id: t.id, name: t.name, base: t.base, high: !!t.high_contrast, visions: t.visions, page: page || {}, states: page_states || {} });
    set('theme', t.id);
  }
  /** It is not there any more. The built-in one of its kind is shown, and the choice stays for when it comes back. */
  function lose() {
    const o = kept();
    write('own', { id: get('theme'), name: o?.name || get('theme'), base: o?.base || (dark.matches ? 'dark' : 'light'), high: !!o?.high, gone: true });
    apply();
  }
  /** Leave nothing of it to who uses this browser next. */
  const forget = () => write('own', null);
  dark.addEventListener('change', apply);
  more.addEventListener('change', apply);
  // Another window of the app chose.
  addEventListener('storage', apply);
  apply();
  return { THEMES, VISIONS, TEXTS, get, set, apply, wear, lose, forget, isOwn, name: () => kept()?.name || get('theme'), why: () => why,
    /** The built-in theme that is chosen, or that the one of the user is based on. For the desktop app's own page. */
    base: () => (isOwn(get('theme')) ? root.dataset.theme : get('theme')) };
})();
