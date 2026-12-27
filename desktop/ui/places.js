'use strict';
const $ = (id) => document.getElementById(id);
const call = (command, args) => window.__TAURI_INTERNALS__.invoke(command, args);
let shown = '';

function button(text, work, cls) {
  const b = document.createElement('button');
  b.textContent = text;
  b.className = cls || '';
  b.addEventListener('click', async () => {
    b.disabled = true;
    try { await work(); } catch (e) { $('status').textContent = String(e); }
    b.disabled = false;
    draw();
  });
  return b;
}

async function draw() {
  const d = await call('places');
  const now = JSON.stringify(d);
  if (now === shown) return;
  shown = now;
  $('status').textContent = d.status;
  // The app ends what it is still doing with three dots.
  const busy = d.status.endsWith('…');
  document.body.className = busy ? 'working' : '';
  $('status').className = d.status && !busy ? 'problem' : '';
  $('places').replaceChildren(...d.places.map((p) => {
    const li = document.createElement('li'), about = document.createElement('div');
    const name = document.createElement('strong'), url = document.createElement('small');
    name.textContent = p.name;
    url.textContent = [p.about, p.chosen && 'chosen'].filter(Boolean).join(', ');
    about.append(name, url);
    li.append(about);
    if (p.saved) li.append(button('Forget', () => call('forget_place', { url: p.url })));
    li.append(button('Open', () => call('open_place', { url: p.url }), 'main'));
    return li;
  }));
}

$('add').addEventListener('submit', async (e) => {
  e.preventDefault();
  $('problem').textContent = '';
  try {
    await call('add_place', { address: $('address').value });
    $('address').value = '';
  } catch (err) { $('problem').textContent = String(err); }
  draw();
});

draw();
setInterval(() => { if (!document.hidden) draw(); }, 1000);
