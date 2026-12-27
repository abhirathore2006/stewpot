'use strict';
// Which colours a page has. Loaded before anything is drawn, so that no page flashes in the wrong ones.
// The desktop app's own pages have a copy of this file and of theme.css.

const Theme = (() => {
  const THEMES = ['auto', 'light', 'dark', 'light-high-contrast', 'dark-high-contrast'], VISIONS = ['default', 'red-green', 'blue-yellow', 'monochrome'], TEXTS = ['usual', 'small', 'large', 'largest'];
  const OF = { theme: THEMES, vision: VISIONS, text: TEXTS };
  const root = document.documentElement, dark = matchMedia('(prefers-color-scheme: dark)'), more = matchMedia('(prefers-contrast: more), (forced-colors: active)');
  const get = (what) => { let v; try { v = JSON.parse(localStorage.getItem(`look.${what}`)); } catch { /* nothing kept, or nothing that is one */ } return OF[what].includes(v) ? v : OF[what][0]; };
  function apply() {
    const chosen = get('theme');
    root.dataset.theme = chosen === 'auto' ? `${dark.matches ? 'dark' : 'light'}${more.matches ? '-high-contrast' : ''}` : chosen;
    root.dataset.vision = get('vision');
    root.dataset.text = get('text');
    // The bars of a phone, and the title bar of an installed app.
    const bar = document.querySelector('meta[name=theme-color]');
    if (bar) bar.content = getComputedStyle(root).getPropertyValue('--rim').trim() || bar.content;
  }
  function set(what, value) {
    try { if (value === OF[what][0]) localStorage.removeItem(`look.${what}`); else localStorage.setItem(`look.${what}`, JSON.stringify(value)); } catch { /* for this page only */ }
    apply();
  }
  dark.addEventListener('change', apply);
  more.addEventListener('change', apply);
  // Another window of the app chose.
  addEventListener('storage', apply);
  apply();
  return { THEMES, VISIONS, TEXTS, get, set, apply };
})();
