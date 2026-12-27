'use strict';
// Shows notifications while the web app is closed. It holds no page and no data, and does nothing for the
// user but open the app: what needs an answer is answered there, by someone who is signed in.

self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (e) => e.waitUntil(self.clients.claim()));

self.addEventListener('push', (e) => {
  let said = {};
  try { said = e.data.json(); } catch { /* shown all the same: browsers end a subscription that shows nothing */ }
  e.waitUntil(self.registration.showNotification('Stewpot', {
    body: String(said.text || 'Open Stewpot to see what is new'),
    tag: String(said.id || 'notification'),
    icon: '/icon-192.png',
    data: { page: page(said.page) },
  }));
});

/** A page of this app and of no other. */
const page = (p) => (typeof p === 'string' && p.startsWith('#/') ? p : '#/notifications');

self.addEventListener('notificationclick', (e) => {
  e.notification.close();
  const to = page(e.notification.data && e.notification.data.page);
  e.waitUntil((async () => {
    const [open] = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
    if (!open) { await self.clients.openWindow(`/${to}`); return; }
    open.postMessage({ page: to });
    await open.focus();
  })());
});
