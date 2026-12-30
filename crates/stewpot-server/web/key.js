'use strict';
// The half of a sign-in that is no cookie. Browsers send a cookie to every port of a host, so also to whatever else runs on
// this computer. This key belongs to this address with its port, and the browser gives it to nobody, not even to this page.

const PageKey = (() => {
  const open = () => new Promise((resolve, reject) => {
    const r = indexedDB.open('stewpot', 1);
    r.onupgradeneeded = () => r.result.createObjectStore('key');
    r.onsuccess = () => resolve(r.result);
    r.onerror = () => reject(r.error);
  });
  async function kept(mode, work) {
    const db = await open();
    try {
      return await new Promise((resolve, reject) => {
        const t = db.transaction('key', mode);
        const r = work(t.objectStore('key'));
        t.oncomplete = () => resolve(r.result);
        t.onerror = t.onabort = () => reject(t.error);
      });
    } finally { db.close(); }
  }
  const text = (b) => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  const KIND = { name: 'ECDSA', namedCurve: 'P-256' };
  // Set by the desktop app. To store a key that nobody can read, its window would ask for the keychain, after each update
  // again. So there the key is kept as text, in a folder that is closed to agents.
  const asText = window.stewpotKeepsText === true;
  let said = null, at = 0;

  /** Signs what the service made up a moment ago. Null when this browser has to sign in again. */
  async function proof(fresh) {
    if (!fresh && said && Date.now() - at < 5 * 60000) return said;
    const r = await fetch('/auth/nonce');
    if (r.status === 401) return null;
    if (!r.ok) throw new Error('Stewpot did not answer.');
    const { nonce } = await r.json();
    const key = await kept('readonly', (s) => s.get('it'));
    if (!key) {
      // The cookie alone opens nothing. Without it, the sign-in page comes.
      await fetch('/auth/sign-out', { method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}' });
      return null;
    }
    const it = key instanceof CryptoKey ? key : await crypto.subtle.importKey('jwk', key, KIND, false, ['sign']);
    const words = new TextEncoder().encode(`stewpot page\n${location.origin}\n${nonce}`);
    [said, at] = [`${nonce}~${text(await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, it, words))}`, Date.now()];
    return said;
  }

  let asked = 0;
  return {
    proof,
    /** For the desktop app, which asks again and again and cannot wait: what it signs in with, or null for now. */
    shown() {
      if (!said || Date.now() - at > 4 * 60000) {
        if (Date.now() - asked > 10000) { asked = Date.now(); proof(true).catch(() => {}); }
        return null;
      }
      return said;
    },
    /** A new key: its public half as text, and how to keep the other one once the service took the first. */
    async make() {
      if (!window.crypto?.subtle) throw new Error('This browser gives no keys to a page at this address. Open Stewpot at an address that starts with https:// or http://127.0.0.1.');
      const { publicKey, privateKey } = await crypto.subtle.generateKey(KIND, asText, ['sign', 'verify']);
      const it = asText ? await crypto.subtle.exportKey('jwk', privateKey) : privateKey;
      return { shown: text(await crypto.subtle.exportKey('raw', publicKey)), keep: () => kept('readwrite', (s) => s.put(it, 'it')) };
    },
    forget: () => { said = null; return kept('readwrite', (s) => s.delete('it')).catch(() => {}); },
    /** `fetch` for whoever is signed in. */
    async ask(path, how = {}) {
      for (let fresh = false; ; fresh = true) {
        const p = await proof(fresh);
        if (!p) { location.replace('/'); throw new Error('This browser is not signed in any more.'); }
        const r = await fetch(path, { ...how, headers: { ...how.headers, 'x-stewpot-page': p } });
        // The service started again, and knows its last words no more.
        if (r.status !== 401 || fresh) return r;
      }
    },
  };
})();
