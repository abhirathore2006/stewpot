'use strict';
// Speaking instead of typing. Words go into the box, where somebody reads them; nothing is sent by itself.

const Dictation = (() => {
  /** What turns sound into words. `where` says who gets the sound: 'here', 'away' to the browser's maker, or
   *  `to` a place that the settings name, or why it cannot. `start` gives words until it is stopped. One that
   *  gives them only at the end can also drop what was said. */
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
  /** The program or server that the settings of this Stewpot name. This page records, and gets text back. */
  const own = (d) => ({
    async where() {
      if (!window.isSecureContext) return browser.where('');
      if (!navigator.mediaDevices?.getUserMedia || !window.AudioWorkletNode) return { no: 'This browser does not let a page record sound. The dictation of your keyboard or system works in the box.' };
      // The page cannot tell where that is: also `localhost` can lead to another computer, through a tunnel.
      const at = `the Stewpot on ${clean(d.computer || location.host)}`;
      return d.local ? { to: at, says: ['The recording goes to ', el('b', null, at), ', and becomes text there. That can be this computer or another one.'] }
        : { to: `${clean(d.to)}, through ${at}`, says: ['The recording goes to ', el('b', null, clean(d.to)), d.model && `, to the model ${clean(d.model)}`, `, and becomes text there. It gets there through ${at}.`] };
    },
    start(_, __, { words, end, now }) {
      let state = 'starting', stream = null, sound = null, clock = null, n = 0;
      const parts = [];
      const shut = () => { clearInterval(clock); stream?.getTracks().forEach((t) => t.stop()); sound?.close().catch(() => {}); };
      const over = (why) => { if (state !== 'over') { state = 'over'; shut(); end(why); } };
      const stop = async () => {
        // Asked for the microphone, and not there yet: then nothing was said.
        if (state === 'starting') over('dropped');
        if (state !== 'listening') return;
        state = 'writing';
        shut();
        now('Writing it down.');
        const wav = Logic.wav(parts, sound.sampleRate);
        if (wav.quiet) { over(wav.seconds < 0.3 ? 'dropped' : wav.zero ? 'The microphone gave no sound at all. Is it switched off, or is another one chosen in the browser?' : 'Nothing was heard.'); return; }
        try {
          const language = keep.get('dictation.lang', '');
          const r = await call('dictation/transcribe', { data: Logic.base64(wav.bytes), to: d.to, ...(language && { language }) });
          if (state === 'over') return;
          if (r.text) words(r.text, true);
          over(r.text ? null : 'Nothing was heard.');
        } catch (e) { over(clean(e.message)); }
      };
      // What is said before it listens would be lost.
      now('Waiting for the microphone.');
      (async () => {
        stream = await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1 } });
        if (state !== 'over') {
          sound = new AudioContext();
          await sound.audioWorklet.addModule('/recorder.js');
        }
        if (state === 'over') { shut(); return; }
        const from = sound.createMediaStreamSource(stream), to = new AudioWorkletNode(sound, 'recorder');
        to.port.onmessage = (e) => { if (state === 'listening') { parts.push(e.data); n += e.data.length; if (n >= d.max_seconds * sound.sampleRate) stop(); } };
        // It gives no sound itself, but some browsers run only what leads to the loudspeaker.
        from.connect(to).connect(sound.destination);
        await sound.resume();
        // Somebody unplugged the microphone or took the permission back.
        stream.getTracks().forEach((t) => { t.onended = stop; });
        state = 'listening';
        const tell = () => now('Listening', Math.floor(n / sound.sampleRate));
        tell();
        clock = setInterval(tell, 500);
      })().catch((e) => over(({ NotAllowedError: 'not-allowed', SecurityError: 'not-allowed', NotFoundError: 'audio-capture' })[e.name] || clean(e.message)));
      return Object.assign(stop, { drop: () => over('dropped') });
    },
  });
  /** What the settings of this Stewpot say, and the browser only when they say nothing. The browser's own service
   *  is no way around an administrator who forbids dictation, nor around a choice that does not work now. */
  async function usual() {
    if (!knows('dictation/get') || !may('send_turns')) return browser;
    const no = (why) => ({ where: async () => ({ no: sentence(why) }) });
    let d;
    try { d = await call('dictation/get'); } catch (e) { return no(e.message); }
    if (d.forbidden || (d.by !== 'nobody' && d.why)) return no(d.why || 'Dictation is not possible now');
    if (d.by !== 'nobody') return own(d);
    return { ...browser, async where(l) { const w = await browser.where(l); return w.no ? { no: `${w.no} ${sentence(d.why)}` } : w; } };
  }
  const sentence = (s) => { const t = clean(s); return `${t[0].toUpperCase()}${t.slice(1)}${/[.!?]$/.test(t) ? '' : '.'}`; };

  const WHY = {
    'not-allowed': 'The browser does not let this page use the microphone. You can change that in its settings for this site.',
    'service-not-allowed': 'This browser or its settings do not let a page turn speech into text. The dictation of your keyboard or system works in the box.',
    'audio-capture': 'No microphone was found.', network: 'The browser could not reach the service that turns speech into text.', 'language-not-supported': 'The browser cannot do that for this language.',
  };
  /** What to call when somebody did something after a recording that ended by itself. `late`: its words were not
   *  to be seen before that. */
  let unseen = null;
  let running = null, round = 0, starting = 0;
  const lang = () => keep.get('dictation.lang', '') || navigator.language || 'en-US';

  /** Adds words where the cursor is, with one space between. At the start of the box they never become a command. */
  function put(box, text) {
    const at = box.selectionStart, before = box.value.slice(0, at), word = before.trim() ? text.trim() : text.replace(/^[\s/]+/, '').trim();
    if (!word) return;
    box.setRangeText(`${before && !/\s$/.test(before) ? ' ' : ''}${word}`, at, box.selectionEnd, 'end');
    box.dispatchEvent(new Event('input'));
  }

  function stop() { round++; if (running) running.asked = true; running?.stop(); }
  /** Ends it and throws away what is not in the box yet. */
  function drop() { round++; if (running) running.asked = true; running?.drop(); seen(); }
  function seen() { const u = unseen; unseen = null; u?.show(null); }
  /** Whether a press to send means that the person is done speaking. Then it sends nothing: they have not read the
   *  words yet. Also when the recording ended by itself a moment before. */
  function done() {
    if (running?.late) { stop(); return true; }
    const was = !!unseen?.late;
    seen();
    return was;
  }
  /** Ends it, and waits a little for the last words. */
  function finish() {
    const me = running;
    stop();
    return me ? Promise.race([me.over, new Promise((r) => { setTimeout(r, 1500); })]) : Promise.resolve();
  }

  /** Begins or ends. `show` gets the words that are not certain yet, and null at the end, with what goes on now
   *  and for how many seconds. */
  async function toggle(box, btn, show, by) {
    if (running) { stop(); return; }
    // Meant for the recording that ended by itself: the microphone does not go on again.
    if (unseen) { seen(); return; }
    starting++;
    // Who leaves before it starts is not listened to.
    const mine = ++round;
    try {
      const how = by || await usual();
      if (mine === round) await begin(box, btn, show, how, mine);
    } finally { starting--; }
  }
  async function begin(box, btn, show, by, mine) {
    const l = lang(), where = await by.where(l);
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
    if (where.to && keep.get('dictation.to', null) !== where.to) {
      const yes = await ask({
        title: 'Send what you say?', action: 'Agree and start',
        body: el('p', null, 'This page records what you say. ', where.says, ' Only text comes back, into the message box, and nothing is sent to an agent before you press Send.'),
      });
      if (!yes || mine !== round) return;
      keep.set('dictation.to', where.to);
    }
    const me = { stop: () => {}, drop: () => {} };
    me.over = new Promise((r) => { me.done = r; });
    running = me;
    btn.setAttribute('aria-pressed', 'true');
    show('');
    const end = (failed) => {
      if (running === me) running = null;
      btn.setAttribute('aria-pressed', 'false');
      show(null);
      me.done();
      if (me.heard && !me.asked) { unseen = { show, late: me.late }; show('', 'The recording ended by itself.'); }
      if (failed && !['aborted', 'no-speech', 'dropped'].includes(failed)) toast(WHY[failed] || (me.late ? failed : `Dictation ended: ${failed}`));
      box.focus({ preventScroll: true });
    };
    try {
      me.stop = by.start(l, !!where.here, { words: (t, sure) => { me.heard = true; if (sure) put(box, t); else show(t); }, end, now: (what, s) => { if (s !== undefined) me.heard = true; if (running === me) { btn.setAttribute('aria-pressed', String(s !== undefined)); show('', what, s); } } });
      // Its words come at the end, so nobody has read them yet.
      me.late = !!me.stop.drop;
      me.drop = me.stop.drop || me.stop;
    } catch (e) { end(e.message); }
  }
  // Nobody is listened to by a page that nobody looks at.
  document.addEventListener('visibilitychange', () => { if (document.hidden) { round++; running?.stop(); } });
  window.addEventListener('pagehide', drop);
  window.addEventListener('hashchange', drop);
  return { toggle, stop, drop, done, seen, finish, put, usual, own, get late() { return !!running?.late; }, get on() { return !!running; }, get busy() { return !!running || starting > 0; }, browser };
})();
