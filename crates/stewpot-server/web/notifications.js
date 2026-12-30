'use strict';
// Telling the person that something needs them or is done.

// ------------------------------------------------------------------ notifications
// Whether this browser shows notifications outside the page. Each browser decides for itself.
const desktop = () => 'Notification' in window && Notification.permission === 'granted' && (localStorage.getItem('notifications') ?? localStorage.getItem('notices')) === 'on';

// Web Push: this browser is told while the app is closed. The browser's maker passes the messages on.
const canPush = 'serviceWorker' in navigator && 'PushManager' in window && 'Notification' in window;
const onApple = /iPhone|iPad/.test(navigator.userAgent) || (/Macintosh/.test(navigator.userAgent) && navigator.maxTouchPoints > 1);
const KINDS = [
  ['permission_prompt', 'An agent needs your permission'], ['agent_needs_input', 'An agent asks you something'],
  ['scheduled_run_failed', 'A scheduled run failed'], ['budget_exceeded', 'An agent reached a limit'],
  ['agent_completed', 'Work you asked for is over, after more than a minute'], ['plugin_message', 'A plugin has something to tell you'],
  ['board_stopped', 'A task of the board needs you, or its queue paused'],
];
// The only script address the page's policy lets through, and it is this one.
const workerUrl = window.trustedTypes ? window.trustedTypes.createPolicy('stewpot-worker', { createScriptURL: () => '/worker.js' }).createScriptURL('') : '/worker.js';
const subscription = async () => (await navigator.serviceWorker.getRegistration('/'))?.pushManager.getSubscription();

/** What this browser chose, as far as both sides know of it. */
async function pushState() {
  if (!canPush) return null;
  const [r, s] = await Promise.all([PageKey.ask('/auth/push'), subscription()]);
  if (!r.ok) return null;
  const d = await r.json();
  return { ...d, on: d.on && !!s };
}
async function startPush(key, choice, wasOn) {
  // First, while the browser still counts it as the user's click.
  if ((await Notification.requestPermission()) !== 'granted') throw new Error('The browser does not allow it. You can change that in its settings for this site.');
  await navigator.serviceWorker.register(workerUrl, { scope: '/', updateViaCache: 'none' });
  const { pushManager } = await navigator.serviceWorker.ready;
  const text = (b) => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  let s = await pushManager.getSubscription();
  if (s && (!s.options.applicationServerKey || text(s.options.applicationServerKey) !== key)) { await s.unsubscribe(); s = null; }
  s ||= await pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: Uint8Array.from(atob(key.replace(/-/g, '+').replace(/_/g, '/')), (c) => c.charCodeAt(0)) });
  try {
    await post('/auth/push', { endpoint: s.endpoint, p256dh: text(s.getKey('p256dh')), auth: text(s.getKey('auth')), ...choice });
  } catch (e) {
    if (!wasOn) await s.unsubscribe();
    throw e;
  }
}
async function endPush() {
  if (!canPush) return;
  const s = await subscription();
  if (s) await s.unsubscribe();
  await post('/auth/push/off', {});
}
/** The part of the screen about this browser. */
function pushPart(p) {
  if (!p) {
    if (/StewpotDesktop\//.test(navigator.userAgent)) return null;
    const why = !window.isSecureContext ? 'That needs an address that starts with https://.'
      : onApple && !canPush ? 'On an iPhone or iPad, first put Stewpot on the home screen: tap Share, then Add to Home Screen. Open it from there and come back to this page.'
        : canPush ? 'This Stewpot cannot do that.' : 'This browser cannot do that.';
    return [el('h2', null, 'When Stewpot is closed'), el('p', { class: 'quiet' }, why), el('br')];
  }
  const choose = async () => {
    const box = (name, text, on) => el('label', { class: 'check' }, el('input', { type: 'checkbox', name, checked: on }), el('span', null, text));
    const f = await ask({
      title: 'Notifications on this device', action: p.on ? 'Save' : 'Turn on',
      body: el('p', null, 'They come through the company that makes this browser. It learns when there is one, but cannot read it.'),
      fields: [
        el('fieldset', null, el('legend', null, 'Tell me when'), KINDS.map(([k, text]) => box(k, text, p.kinds.includes(k)))),
        box('names', 'Name the agent. Others may see it on a locked screen.', p.names),
      ],
      work: (v) => startPush(p.key, { kinds: KINDS.map(([k]) => k).filter((k) => v[k]), names: !!v.names }, p.on),
    });
    if (f) { toast(p.on ? 'Saved' : 'This device gets notifications, also when Stewpot is closed'); refresh(true); }
  };
  const stop = async () => { await endPush(); toast('This device gets no more notifications when Stewpot is closed'); refresh(true); };
  return [
    el('h2', null, 'When Stewpot is closed'),
    el('p', { class: 'quiet' }, p.on ? 'This device gets notifications.' : 'This device gets no notifications.'),
    el('br'),
    el('div', { class: 'row' }, p.on ? [button('Choose which ones', choose, '', 'push'), button('Turn off', stop, 'danger', 'push-off')] : button('Get notifications on this device', choose, 'main', 'push')),
    el('br'),
  ];
}
if (canPush) navigator.serviceWorker.addEventListener('message', (e) => { if (String(e.data?.page).startsWith('#/')) location.hash = e.data.page; });

const notificationLink = (n) => (n.session_id ? `#/session/${encodeURIComponent(n.session_id)}` : '#/notifications');
const notifications = {
  title: 'Notifications',
  load: async () => { const [d, here] = await Promise.all([call('notification/list'), pushState()]); return { ...d, here }; },
  draw: (d) => {
    const turn = (on) => async () => {
      if (on && (await Notification.requestPermission()) !== 'granted') throw new Error('The browser does not allow it. You can change that in its settings for this site.');
      localStorage.setItem('notifications', on ? 'on' : 'off');
      toast(on ? 'This browser shows notifications while Stewpot is open in it' : 'This browser shows no more notifications outside the page');
      refresh(true);
    };
    const to = d.webhook && (d.webhook.disabled ? `Sending to ${d.webhook.host} stopped, because the receiver wants no more.` : `Notifications are ${d.web ? 'also ' : ''}sent to ${d.webhook.host}.`);
    const sent = (n) => n.delivery && { pending: n.delivery.tries ? `Not sent yet, tried ${n.delivery.tries} times: ${n.delivery.error}` : 'Being sent', failed: `Could not be sent: ${n.delivery.error}`, delivered: 'Sent' }[n.delivery.state];
    return [
      head('Notifications'),
      el('p', null, d.web ? `This app tells you when an agent needs you, a scheduled run fails or a limit is reached${d.kinds.includes('agent_completed') ? ', and when longer work is over' : ''}.` : 'Notifications in the open app are off. To turn them on, run this on the computer that runs Stewpot:', to && ` ${to}`),
      el('br'),
      !d.web && el('pre', null, 'stewpot notifications app on'),
      d.web && 'Notification' in window && [desktop() ? button('Stop showing them outside this page', turn(false), '', 'outside') : button('Also show them outside this page', turn(true), 'main', 'outside'), el('br')],
      el('br'),
      pushPart(d.here),
      d.channels?.length && [
        el('h2', null, 'Channels of plugins'),
        el('p', { class: 'quiet' }, 'They get what is chosen for this app, with the names of sessions and agents.'),
        el('ul', { class: 'list' }, d.channels.map((c) => el('li', null,
          el('h3', null, c.name), c.about && el('p', null, c.about),
          el('p', { class: 'small quiet' }, c.on ? (c.problem ? `On, but the latest did not get there: ${c.problem}` : 'On') : 'Off'),
        ))),
        el('p', { class: 'quiet' }, 'To turn one on or off, run this on the computer that runs Stewpot:'),
        el('pre', null, `stewpot notifications channel ${d.channels[0].name} ${d.channels[0].on ? 'off' : 'on'}`),
        el('br'),
      ],
      d.notifications.length ? el('ul', { class: 'list' }, d.notifications.map((n) => el('li', null, el('a', { class: 'open', href: notificationLink(n) },
        el('h3', null, n.message), el('p', { class: 'small quiet' }, [ago(n.created_at), sent(n)].filter(Boolean).join('. ')))))) : el('p', { class: 'quiet' }, 'Nothing yet.'),
    ];
  },
};

/** Notifications that were there when the page opened are not news. */
let known = null;
/** Says which session the user has before them, so that nobody tells them it is done. */
let watching = null, saidAt = 0;
function sayWatching() {
  const [, name, id] = location.hash.split('/');
  const now = name === 'session' && id && !document.hidden && document.hasFocus() ? decodeURIComponent(id) : null;
  if (now) sawSession(now);
  if (now === watching && (!now || Date.now() - saidAt < 20000)) return;
  watching = now;
  saidAt = Date.now();
  raw('notification/watching', now ? { session_id: now } : {}).catch(() => { watching = null; });
}
async function news() {
  const d = await call('notification/list').catch(() => null);
  if (!d) return;
  const fresh = known && d.web ? d.notifications.filter((n) => !known.has(n.id) && (d.kinds.includes(n.notification_type) || n.notification_type === 'test')).reverse() : [];
  known = new Set(d.notifications.map((n) => n.id));
  const here = !document.hidden && document.hasFocus();
  for (const n of fresh) {
    if (here && location.hash === notificationLink(n)) continue;
    toast(n.message);
    // With Web Push, the browser shows it by itself.
    if (here || !desktop() || (canPush && await subscription().catch(() => null))) continue;
    // The same tag in every tab, so that the system shows it once. Chrome on Android refuses this.
    try {
      const shown = new Notification('Stewpot', { body: clean(n.message), tag: n.id, icon: '/mark.svg' });
      shown.onclick = () => { window.focus(); location.hash = notificationLink(n); shown.close(); };
    } catch { /* the toast is there */ }
  }
}

