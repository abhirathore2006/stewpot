'use strict';
// Speaking instead of typing. Words go into the box, where somebody reads them; nothing is sent by itself.

const Dictation = (() => {
  /** What turns sound into words. A service of one's own can be another one of these: `where` says who
   *  gets the sound ('here', 'away' or why it cannot), and `start` gives words until it is stopped. */
  const browser = {
    async where(lang) {
      const SR = window.SpeechRecognition || window.webkitSpeechRecognition;
      if (!window.isSecureContext) return { no: 'A browser lets a page use the microphone only at an address that starts with https://, or on the computer itself.' };
      if (!SR) return { no: /StewpotDesktop\//.test(navigator.userAgent) ? 'The window of the desktop app cannot turn speech into text on this system. The dictation of the system works in the box: on a Mac press the microphone key, on Windows press the Windows key and H.' : 'This browser cannot turn speech into text. The dictation of your keyboard or system works in the box.' };
      try { if (await SR.available?.({ langs: [lang], processLocally: true }) === 'available') return { here: true }; } catch { /* it cannot say, so it is not taken for granted */ }
      return { away: true };
    },
    start(lang, here, { words, end }) {
      const SR = window.SpeechRecognition || window.webkitSpeechRecognition, r = new SR();
      let failed = null;
      r.lang = lang;
      r.continuous = true;
      r.interimResults = true;
      // Set only when the browser said that it can. It then fails instead of sending the sound away.
      if (here) r.processLocally = true;
      r.onresult = (e) => {
        let now = '';
        for (let i = e.resultIndex; i < e.results.length; i++) { const x = e.results[i]; if (x.isFinal) words(x[0].transcript, true); else now += x[0].transcript; }
        words(now, false);
      };
      r.onerror = (e) => { failed = e.error; };
      r.onend = () => end(failed);
      r.start();
      return () => r.stop();
    },
  };
  const WHY = {
    'not-allowed': 'The browser does not let this page use the microphone. You can change that in its settings for this site.',
    'service-not-allowed': 'This browser or its settings do not let a page turn speech into text. The dictation of your keyboard or system works in the box.',
    'audio-capture': 'No microphone was found.', network: 'The browser could not reach the service that turns speech into text.', 'language-not-supported': 'The browser cannot do that for this language.',
  };
  let running = null, round = 0, starting = 0;
  const lang = () => keep.get('dictation.lang', '') || navigator.language || 'en-US';

  /** Adds words where the cursor is, with one space between. */
  function put(box, text) {
    const at = box.selectionStart, before = box.value.slice(0, at), word = text.trim();
    if (!word) return;
    box.setRangeText(`${before && !/\s$/.test(before) ? ' ' : ''}${word}`, at, box.selectionEnd, 'end');
    box.dispatchEvent(new Event('input'));
  }

  function stop() { round++; running?.stop(); }
  /** Ends it, and waits a little for the last words. */
  function finish() {
    const me = running;
    stop();
    return me ? Promise.race([me.over, new Promise((r) => { setTimeout(r, 1500); })]) : Promise.resolve();
  }

  /** Begins or ends. `show` gets the words that are not certain yet, and null at the end. */
  async function toggle(box, btn, show, by = browser) {
    if (running) { stop(); return; }
    starting++;
    try { await begin(box, btn, show, by); } finally { starting--; }
  }
  async function begin(box, btn, show, by) {
    // Who leaves before it starts is not listened to.
    const mine = ++round, l = lang(), where = await by.where(l);
    if (mine !== round) return;
    if (where.no) { tell('Dictation', el('p', null, where.no)); return; }
    if (where.away && !keep.get('dictation.away', false)) {
      const yes = await ask({
        title: 'Let the browser listen?', action: 'Agree and start',
        body: el('p', null, 'This browser does not say that it can do this on your device. It may send the sound to a service of its maker, which turns it into text. Stewpot gets only the text, and nothing is sent to an agent before you press Send.'),
      });
      if (!yes || mine !== round) return;
      keep.set('dictation.away', true);
    }
    const me = { stop: () => {} };
    me.over = new Promise((r) => { me.done = r; });
    running = me;
    btn.setAttribute('aria-pressed', 'true');
    show('');
    const end = (failed) => {
      if (running === me) running = null;
      btn.setAttribute('aria-pressed', 'false');
      show(null);
      me.done();
      if (failed && !['aborted', 'no-speech'].includes(failed)) toast(WHY[failed] || `Dictation ended: ${failed}`);
      box.focus({ preventScroll: true });
    };
    try { me.stop = by.start(l, !!where.here, { words: (t, sure) => { if (sure) put(box, t); else show(t); }, end }); } catch (e) { end(e.message); }
  }
  // Nobody is listened to by a page that nobody looks at.
  document.addEventListener('visibilitychange', () => { if (document.hidden) stop(); });
  window.addEventListener('pagehide', stop);
  window.addEventListener('hashchange', stop);
  return { toggle, stop, finish, put, get on() { return !!running; }, get busy() { return !!running || starting > 0; }, browser };
})();
