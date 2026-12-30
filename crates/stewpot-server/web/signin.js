'use strict';
const $ = (id) => document.getElementById(id);
let code = null;

function deviceName() {
  const ua = navigator.userAgent;
  const pick = (list) => (list.find(([re]) => re.test(ua)) || [])[1];
  const browser = pick([[/StewpotDesktop\//, 'Stewpot app'], [/Edg\//, 'Edge'], [/Firefox\//, 'Firefox'], [/Chrome\/|CriOS\//, 'Chrome'], [/Safari\//, 'Safari']]) || 'Browser';
  const system = pick([[/iPhone/, 'iPhone'], [/iPad/, 'iPad'], [/Android/, 'Android'], [/Mac OS X/, 'Mac'], [/Windows/, 'Windows'], [/Linux/, 'Linux']]);
  return system ? `${browser} on ${system}` : browser;
}

function help(problem) {
  $('form').hidden = true;
  $('help').hidden = false;
  $('problem').textContent = problem || '';
}

async function start() {
  const link = new URLSearchParams(location.hash.slice(1));
  code = link.get('code');
  // Out of the address bar and the history before anything else.
  if (location.hash) history.replaceState(null, '', '/');
  if (code) {
    $('help').hidden = true;
    $('problem').textContent = '';
    $('device').value = deviceName();
    $('form').hidden = false;
    $('device').focus();
    // Set by `stewpot web login --open`: the owner has already said yes in the terminal.
    if (link.get('now') === '1') $('form').requestSubmit();
    return;
  }
  // Links from other sites arrive without the cookie, so a signed-in browser can land here.
  const r = await fetch('/auth/nonce').catch(() => null);
  if (r && r.ok) location.replace('/');
  else help();
}

$('form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const button = e.target.querySelector('button');
  button.disabled = true;
  let key;
  // Some browsers forget the key of a page that nobody opens for a week, unless it asks them not to.
  if (navigator.storage && navigator.storage.persist) navigator.storage.persist().catch(() => {});
  try { key = await PageKey.make(); } catch (e) { $('problem').textContent = e.message; button.disabled = false; return; }
  try {
    const r = await fetch('/auth/sign-in', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ code, device: $('device').value, key: key.shown }),
    });
    if (r.ok) { await key.keep(); location.replace('/'); }
    else if (r.status === 401) help('This link has expired or was already used. Make a new one.');
    else throw new Error();
  } catch {
    $('problem').textContent = 'Stewpot did not answer. Check that the service is running, then try again.';
    button.disabled = false;
  }
});

// An app on a phone's home screen has no address bar, and may not share the browser's sign-in.
$('link').addEventListener('input', () => {
  const found = /#(code=[\w-]{20,100})$/.exec($('link').value.trim());
  if (!found) return;
  $('link').value = '';
  location.hash = found[1];
});

// Pasting a link into a tab that is already here does not load the page again.
window.addEventListener('hashchange', start);
start();
