'use strict';
// Themes of the user's own: asking the service for them, and what to say when one is not shown. theme.js puts them on.

/** The themes the service knows, as far as it was asked, and what to say when the chosen one is not what is shown. */
let ownThemes = [];
const themeLabel = (t) => `${t.name}${t.high_contrast ? ', high contrast' : ''} (${t.plugin || 'yours'})`;
const THEME_WHY = {
  gone: (n) => `\u201c${n}\u201d is not there any more or cannot be used, so the built-in theme of its kind is shown.`,
  contrast: () => 'Your system asks for high contrast, which this theme does not have. The built-in one with high contrast is shown.',
  vision: () => 'This theme cannot be read with the colours for your colour vision, so the built-in theme of its kind is shown.',
};
async function loadThemes() {
  const l = knows('theme/list') ? await call('theme/list') : { themes: [] };
  ownThemes = l.themes.filter((t) => t.from !== 'built_in');
  return l;
}
/** Choose a theme by its ID. One of the user's own is only chosen when it can be used. */
async function wearTheme(id) {
  if (Theme.isOwn(id)) Theme.wear(await call('theme/get', { id })); else Theme.set('theme', id);
}
/** The user may have changed the file since, or it is gone. */
async function renewTheme() {
  const id = Theme.get('theme');
  if (!Theme.isOwn(id) || !knows('theme/get')) return;
  try {
    const t = await call('theme/get', { id });
    if (Theme.get('theme') === id) Theme.wear(t);
  } catch (e) {
    if (Theme.get('theme') !== id || !['not_found', 'conflict'].includes(e.code) || Theme.why() === 'gone') return;
    Theme.lose();
    toast(`${THEME_WHY.gone(Theme.name())} Choose another one in the settings.`);
  }
}
