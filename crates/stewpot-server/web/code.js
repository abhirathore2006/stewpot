'use strict';
// How code and changes to files are shown: colours, line numbers, comparisons. Used by app.js, which
// comes after this and lends its small helpers. Everything here is text from models and tools, so it
// is only ever added as text nodes, and what cannot be seen in it gets a mark that can.

const Code = (() => {
  // ---------------------------------------------------------------- characters that cannot be seen
  // Controls, directions, joiners, blanks of odd widths, letters without a shape, tags.
  const ODD = '\\u0000-\\u0008\\u000b-\\u001f\\u007f-\\u00a0\\u00ad\\u034f\\u061c\\u115f\\u1160\\u1680\\u17b4\\u17b5\\u180b-\\u180f\\u2000-\\u200f\\u2028-\\u202f\\u205f-\\u206f\\u2800\\u3000\\u3164\\ufe00-\\ufe0f\\ufeff\\uffa0\\ufff0-\\ufffb\\u{1d173}-\\u{1d17a}\\u{e0000}-\\u{e0fff}';
  const hasOdd = new RegExp(`[${ODD}]`, 'u'), eachOdd = new RegExp(`[${ODD}]`, 'gu');
  const RTL = '\\u0590-\\u08ff\\ufb1d-\\ufdff\\ufe70-\\ufefc\\u{10800}-\\u{10fff}\\u{1e800}-\\u{1efff}';
  const hasRtl = new RegExp(`[${RTL}]`, 'u'), eachRun = new RegExp(`[${RTL}]+|[^${RTL}]+`, 'gu');
  const PICTURE = /\p{Extended_Pictographic}|\p{Emoji_Modifier}/u;
  const NAMED = { '\r': 'CR', '\u001b': 'ESC', '\u00a0': 'NBSP', '\ufeff': 'BOM' };
  const pointOf = (c) => `U+${c.codePointAt(0).toString(16).toUpperCase().padStart(4, '0')}`;

  /** What joins or colours a picture is a part of it. */
  function inPicture(text, at, c) {
    const before = [...text.slice(Math.max(0, at - 3), at)].pop() || '';
    if (c === '\ufe0f') return PICTURE.test(before) || (/[0-9#*]/.test(before) && text[at + 1] === '\u20e3');
    return c === '\u200d' && (PICTURE.test(before) || before === '\ufe0f') && PICTURE.test(String.fromCodePoint(text.codePointAt(at + 1) || 0));
  }

  /** Every odd character of a text: [where, which]. */
  function oddIn(text) {
    if (!hasOdd.test(text)) return [];
    return [...text.matchAll(eachOdd)].filter((m) => !inPicture(text, m.index, m[0])).map((m) => [m.index, m[0]]);
  }

  const make = (tag, cls, text) => {
    const n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text !== undefined) n.append(document.createTextNode(text));
    return n;
  };

  /** Add a text, with a mark in the place of what cannot be seen. */
  function put(to, text) {
    let at = 0;
    for (const [i, c] of oddIn(text)) {
      if (i > at) to.append(document.createTextNode(text.slice(at, i)));
      const mark = make('span', 'odd', NAMED[c] || pointOf(c));
      mark.title = `A character that cannot be seen: ${pointOf(c)}`;
      to.append(mark);
      at = i + c.length;
    }
    if (at < text.length) to.append(document.createTextNode(text.slice(at)));
    return to;
  }

  // ---------------------------------------------------------------- colours
  // Reads one line at a time, and keeps only what a line leaves open. So a file can be drawn from the
  // top as far as somebody looks. Repeats that could be tried again at every letter have a bound.
  const words = (s) => new Set(s.split(' '));
  const JS = 'as async await break case catch class const continue debugger default delete do else export extends finally for from function get if import in instanceof let new of return set static super switch this throw try typeof var void while with yield';
  const CLIKE = 'auto break case char const continue default do double else enum extern float for goto if inline int long register restrict return short signed sizeof static struct switch typedef union unsigned void volatile while';
  const LITERAL = words('true false null undefined None True False nil NULL nullptr NaN');
  const slash = { comment: '\\/\\/', open: { '/*': '*/' } };
  const LANGS = {
    js: { name: 'JavaScript', ...slash, open: { '/*': '*/', '`': '`' }, words: JS },
    ts: { name: 'TypeScript', ...slash, open: { '/*': '*/', '`': '`' }, words: `${JS} abstract any boolean declare enum implements interface is keyof namespace never number object private protected public readonly satisfies string symbol type unknown` },
    rust: { name: 'Rust', ...slash, open: { '/*': '*/', '"': '"' }, quote: '"', char: true, raw: true, words: 'as async await break const continue crate dyn else enum extern fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait type union unsafe use where while bool char f32 f64 i8 i16 i32 i64 i128 isize str u8 u16 u32 u64 u128 usize' },
    py: { name: 'Python', comment: '#', open: { '"""': '"""', "'''": "'''" }, words: 'and as assert async await break case class continue def del elif else except finally for from global if import in is lambda match nonlocal not or pass raise return self try while with yield' },
    go: { name: 'Go', ...slash, open: { '/*': '*/', '`': '`' }, words: 'any bool break byte case chan const continue default defer else error fallthrough float64 for func go goto if import int int64 interface iota map package range return rune select string struct switch type uint var' },
    java: { name: 'Java', ...slash, words: 'abstract assert boolean break byte case catch char class const continue default do double else enum extends final finally float for if implements import instanceof int interface long native new package private protected public record return short static super switch synchronized this throw throws transient try var void volatile while' },
    kotlin: { name: 'Kotlin', ...slash, open: { '/*': '*/', '"""': '"""' }, words: 'as break by class companion continue data do else enum extends final for fun if import in init interface internal is it lateinit object open override package private protected public return sealed super suspend this throw try typealias val var when while' },
    c: { name: 'C', ...slash, pre: true, words: CLIKE },
    cpp: { name: 'C++', ...slash, pre: true, words: `${CLIKE} bool catch class concept constexpr co_await co_return co_yield decltype delete explicit export final friend mutable namespace new noexcept operator override private protected public requires static_assert template this throw try typename using virtual` },
    cs: { name: 'C#', ...slash, words: 'abstract as async await base bool break byte case catch char class const continue decimal default delegate do double else enum event explicit extern finally fixed float for foreach get if implicit in init int interface internal is lock long namespace new object operator out override params private protected public readonly record ref required return sealed set short static string struct switch this throw try typeof uint unsafe using var virtual void while yield' },
    swift: { name: 'Swift', ...slash, open: { '/*': '*/', '"""': '"""' }, words: 'actor any as async await break case catch class continue default defer do else enum extension fileprivate final for func guard if import in init inout internal is let mutating nonisolated open operator override private protocol public repeat return self Self some static struct subscript super switch throw throws try typealias var weak where while' },
    php: { name: 'PHP', comment: '\\/\\/|#', open: { '/*': '*/' }, words: 'abstract and array as break callable case catch class clone const continue declare default do echo else elseif empty enum extends final finally fn for foreach function global if implements include instanceof interface isset list match namespace new or print private protected public readonly require require_once return static switch throw trait try unset use var while yield' },
    ruby: { name: 'Ruby', comment: '#', words: 'alias and begin break case class def do else elsif end ensure extend for if in include module next not or private protected public raise redo require require_relative rescue retry return self super then undef unless until when while yield' },
    lua: { name: 'Lua', comment: '--(?!\\[\\[)', open: { '--[[': ']]', '[[': ']]' }, words: 'and break do else elseif end for function goto if in local not or repeat return then until while' },
    sh: { name: 'Shell', comment: '#', spaced: true, open: { '"': '"', "'": "'" }, words: 'break case continue do done elif else esac eval exec exit export fi for function if in local read readonly return set shift source then trap unset until while alias cd echo printf sudo test' },
    ps: { name: 'PowerShell', comment: '#', open: { '<#': '#>' }, fold: true, words: 'begin break catch class continue data do dynamicparam else elseif end enum exit filter finally for foreach function if in param process return switch throw trap try until using while' },
    sql: { name: 'SQL', comment: '--', open: { '/*': '*/' }, fold: true, words: 'add all alter and as asc begin between by case check column commit constraint create cross default delete desc distinct drop else end exists foreign from full group having if in index inner insert into is join key left like limit not null offset on or order outer primary references returning right rollback select set table then transaction union unique update using values view when where with bigint boolean char date int integer numeric real serial text timestamp varchar' },
    css: { name: 'CSS', open: { '/*': '*/' }, words: '', key: '[\\w-]{1,60}(?=\\s{0,9}:)|@[\\w-]{1,60}' },
    json: { name: 'JSON', words: '', key: '"(?:[^"\\\\]|\\\\.)*"(?=\\s{0,9}:)' },
    yaml: { name: 'YAML', comment: '#', spaced: true, words: '', key: '[\\w./-]{1,80}(?=:(?:\\s|$))' },
    toml: { name: 'TOML', comment: '#', open: { '"""': '"""', "'''": "'''" }, words: '', key: '[\\w.-]{1,80}(?=\\s{0,9}=)' },
    ini: { name: 'INI', comment: '[#;]', spaced: true, words: '', key: '[\\w.-]{1,80}(?=\\s{0,9}=)' },
    docker: { name: 'Dockerfile', comment: '#', spaced: true, words: 'ADD ARG AS CMD COPY ENTRYPOINT ENV EXPOSE FROM HEALTHCHECK LABEL ONBUILD RUN SHELL STOPSIGNAL USER VOLUME WORKDIR' },
    make: { name: 'Makefile', comment: '#', spaced: true, words: 'define else endef endif export ifdef ifeq ifndef ifneq include override', key: '[\\w./%-]{1,80}(?=\\s{0,9}:(?!=))' },
    html: { name: 'HTML', tags: true }, xml: { name: 'XML', tags: true },
    md: { name: 'Markdown', by: (l) => (/^ {0,3}(#{1,6}\s|>|```)/.test(l) ? 'k' : '') },
    diff: { name: 'Diff', by: (l) => (/^(@@|diff |index |--- |\+\+\+ )/.test(l) ? 'k' : l[0] === '+' ? 'plus' : l[0] === '-' ? 'minus' : '') },
  };
  const SAME = {
    javascript: 'js', jsx: 'js', mjs: 'js', cjs: 'js', node: 'js', typescript: 'ts', tsx: 'ts', mts: 'ts', cts: 'ts', rs: 'rust', python: 'py', python3: 'py', pyi: 'py', golang: 'go', kt: 'kotlin', kts: 'kotlin',
    h: 'c', cc: 'cpp', cxx: 'cpp', hpp: 'cpp', hh: 'cpp', 'c++': 'cpp', m: 'c', csharp: 'cs', 'c#': 'cs', rb: 'ruby', bash: 'sh', zsh: 'sh', shell: 'sh', console: 'sh', fish: 'sh', ps1: 'ps', powershell: 'ps', scss: 'css', less: 'css',
    jsonc: 'json', json5: 'json', jsonl: 'json', webmanifest: 'json', yml: 'yaml', conf: 'ini', cfg: 'ini', env: 'ini', properties: 'ini', service: 'ini', dockerfile: 'docker', containerfile: 'docker', makefile: 'make', mk: 'make',
    htm: 'html', vue: 'html', svelte: 'html', svg: 'xml', xhtml: 'xml', plist: 'xml', markdown: 'md', patch: 'diff',
  };
  const known = (s) => { const k = String(s || '').toLowerCase(); return Object.hasOwn(LANGS, k) ? k : Object.hasOwn(SAME, k) ? SAME[k] : null; };
  /** The language of a file, by its name. */
  function langOf(path) {
    const name = String(path || '').split(/[\\/]/).pop();
    return known(name) || known(name.includes('.') ? name.split('.').pop() : '');
  }

  const literal = (s) => s.replace(/[.*+?^${}()|[\]\\/]/g, '\\$&');
  const built = new Map();
  function rules(lang) {
    if (built.has(lang)) return built.get(lang);
    const l = LANGS[lang], open = Object.keys(l.open || {}).sort((a, b) => b.length - a.length);
    const parts = [
      `(?<c>${l.comment || '[^\\s\\S]'})`,
      `(?<raw>${l.raw ? 'b?r#*"' : '[^\\s\\S]'})`,
      `(?<key>${l.key || '[^\\s\\S]'})`,
      `(?<open>${open.map(literal).join('|') || '[^\\s\\S]'})`,
      `(?<s>${l.char ? "'(?:\\\\[^']{1,10}|[^'\\\\])'" : `"(?:[^"\\\\]|\\\\.)*"?|'(?:[^'\\\\]|\\\\.)*'?`})`,
      `(?<n>${l.pre ? '#\\s*\\w+|' : ''}(?:0[xX][\\da-fA-F_]+|\\d[\\d_]*(?:\\.\\d+)?(?:[eE][+-]?\\d+)?)\\w*)`,
      '(?<w>[\\p{L}_$][\\p{L}\\p{N}_$]*)',
      '(?<o>\\s+|[^\\s])',
    ];
    const r = { ...l, words: words(l.words || ''), re: new RegExp(parts.join('|'), 'yu') };
    built.set(lang, r);
    return r;
  }

  /** Where what is open ends, or -1. A backslash takes the next character with it in a text. */
  function closes(line, from, end) {
    if (end === '*/' || end === ']]' || end === '#>' || end.endsWith('#') || end === '-->') { const i = line.indexOf(end, from); return i < 0 ? -1 : i + end.length; }
    for (let i = from; i < line.length; i++) {
      if (line[i] === '\\') i++;
      else if (line.startsWith(end, i)) return i + end.length;
    }
    return -1;
  }
  const isNote = (end) => end === '*/' || end === '#>' || end === '-->' || end === ']]';

  /** The pieces of a line, as [kind, text], and what it leaves open for the next one. */
  function scan(lang, line, state) {
    const l = lang && LANGS[lang];
    if (!l || line.length > LONG) return [[['', line]], null];
    if (l.by) return [[[l.by(line), line]], null];
    if (l.tags) return scanTags(line, state);
    const r = rules(lang), out = [];
    const add = (kind, text) => { const last = out.at(-1); if (last && last[0] === kind) last[1] += text; else out.push([kind, text]); };
    let at = 0;
    const through = (end, from) => {
      const to = closes(line, from, end);
      add(isNote(end) ? 'c' : 's', line.slice(at, to < 0 ? line.length : to));
      at = to < 0 ? line.length : to;
      return to < 0 ? end : null;
    };
    if (state) { state = through(state, 0); if (state) return [out, state]; }
    while (at < line.length) {
      r.re.lastIndex = at;
      const m = r.re.exec(line), g = m?.groups;
      if (!m) { add('', line[at]); at++; continue; }
      const before = line[at - 1] || ' ';
      if (g.raw && !/[\w]/.test(before)) state = through(`"${'#'.repeat(g.raw.split('#').length - 1)}`, at + g.raw.length);
      else if (g.c && !(r.spaced && !/\s/.test(before))) { add('c', line.slice(at)); at = line.length; }
      else if (g.key && !/[\w$.-]/.test(before)) { add('t', g.key); at += g.key.length; }
      // An apostrophe in a word begins nothing.
      else if (g.open && !(g.open === "'" && /\w/.test(before))) state = through(r.open[g.open], at + g.open.length);
      else if (g.s && !(g.s[0] === "'" && /\w/.test(before))) { add('s', g.s); at += g.s.length; }
      else if (g.n) { add('n', g.n); at += g.n.length; }
      else if (g.w) {
        const w = g.w, next = line[at + w.length];
        add(r.words.has(r.fold ? w.toLowerCase() : w) ? 'k' : LITERAL.has(w) ? 'n' : next === '(' ? 'f' : /^[A-Z].*[a-z]/.test(w) ? 't' : '', w);
        at += w.length;
      } else { const t = g.o || line[at]; add('', t); at += t.length; }
      if (state) break;
    }
    return [out, state || null];
  }

  function scanTags(line, state) {
    const out = [];
    let at = 0;
    while (at < line.length) {
      if (state === '-->') {
        const to = closes(line, at, '-->');
        out.push(['c', line.slice(at, to < 0 ? line.length : to)]);
        if (to < 0) return [out, state];
        at = to; state = null;
      } else if (state === '>') {
        const m = /("[^"]*"?|'[^']*'?)|([^\s"'>/=]+)|(>)|[\s/=]+/y;
        m.lastIndex = at;
        const f = m.exec(line);
        out.push([f[1] ? 's' : f[2] ? 't' : f[3] ? 'k' : '', f[0]]);
        at += f[0].length;
        if (f[3]) state = null;
      } else if (line.startsWith('<!--', at)) state = '-->';
      else {
        const f = /<[/!?]?[\w:-]*|[^<]+/y;
        f.lastIndex = at;
        const m = f.exec(line)[0];
        out.push([m[0] === '<' ? 'k' : '', m]);
        at += m.length;
        if (m[0] === '<' && m.length > 1) state = '>';
      }
    }
    return [out, state];
  }

  // ---------------------------------------------------------------- comparing
  const LONG = 2000; // characters of a line that are drawn at once
  const PIECE = 200; // lines that are drawn at once

  /** The shortest way from one list to the other: [' ' | '-' | '+', index in a, index in b]. Long ones
   *  are not looked for to the end: then everything goes, and everything comes. */
  function compare(a, b, most = 400) {
    let head = 0, tail = 0;
    while (head < a.length && head < b.length && a[head] === b[head]) head++;
    while (tail < a.length - head && tail < b.length - head && a[a.length - 1 - tail] === b[b.length - 1 - tail]) tail++;
    const out = [], n = a.length - head - tail, m = b.length - head - tail;
    for (let i = 0; i < head; i++) out.push([' ', i, i]);
    const steps = n && m ? middle(a, b, head, n, m, most) : null;
    if (steps) out.push(...steps);
    else { for (let i = 0; i < n; i++) out.push(['-', head + i, -1]); for (let i = 0; i < m; i++) out.push(['+', -1, head + i]); }
    for (let i = 0; i < tail; i++) out.push([' ', a.length - tail + i, b.length - tail + i]);
    return out;
  }
  /** Myers' algorithm, with what was reached after each step kept to walk back. */
  function middle(a, b, head, n, m, most) {
    const reach = new Map([[1, 0]]), kept = [];
    for (let d = 0; d <= Math.min(most, n + m); d++) {
      kept.push(new Map(reach));
      for (let k = -d; k <= d; k += 2) {
        let x = k === -d || (k !== d && (reach.get(k - 1) ?? -1) < (reach.get(k + 1) ?? -1)) ? reach.get(k + 1) : reach.get(k - 1) + 1;
        while (x < n && x - k < m && x - k >= 0 && a[head + x] === b[head + x - k]) x++;
        reach.set(k, x);
        if (x >= n && x - k >= m) return back(kept, head, n, m);
      }
    }
    return null;
  }
  function back(kept, head, x, y) {
    const out = [];
    for (let d = kept.length - 1; d >= 0; d--) {
      const v = kept[d], k = x - y;
      const from = k === -d || (k !== d && (v.get(k - 1) ?? -1) < (v.get(k + 1) ?? -1)) ? k + 1 : k - 1;
      const px = v.get(from), py = px - from;
      while (x > px && y > py && x > 0 && y > 0) out.push([' ', head + --x, head + --y]);
      if (d > 0) { if (from === k + 1) out.push(['+', -1, head + --y]); else out.push(['-', head + --x, -1]); }
    }
    return out.reverse();
  }

  /** Which parts of two lines differ, as [from, to] in each. Nothing when little is the same. */
  function wordMarks(a, b) {
    if (a.length > LONG || b.length > LONG) return null;
    const cut = (s) => s.match(/[\p{L}\p{N}_]+|\s+|[^\p{L}\p{N}_\s]/gu) || [];
    const x = cut(a), y = cut(b), marks = [[], []];
    let i = 0, j = 0, same = 0;
    const mark = (list, from, to) => { const last = list.at(-1); if (last && last[1] === from) last[1] = to; else list.push([from, to]); };
    for (const [kind, p, q] of compare(x, y, 100)) {
      if (kind === ' ') { if (x[p].trim()) same += x[p].length; i += x[p].length; j += y[q].length; }
      else if (kind === '-') { mark(marks[0], i, i + x[p].length); i += x[p].length; }
      else { mark(marks[1], j, j + y[q].length); j += y[q].length; }
    }
    // Two lines that differ in blanks alone are all but the same.
    return same * 3 < Math.min(a.trim().length, b.trim().length) ? null : marks;
  }

  // Rows of a comparison: { k: kind, t: text, a: old number, b: new number, m: the row it replaces }.
  /** Give lines that go and lines that come right after them to each other. */
  function pair(rows) {
    for (let i = 0; i < rows.length;) {
      if (rows[i].k !== '-') { i++; continue; }
      let gone = i, come;
      while (rows[gone]?.k === '-' || rows[gone]?.k === 'end') gone++;
      come = gone;
      while (rows[come]?.k === '+' || rows[come]?.k === 'end') come++;
      const a = rows.slice(i, gone).filter((r) => r.k === '-'), b = rows.slice(gone, come).filter((r) => r.k === '+');
      for (let n = 0; n < Math.min(a.length, b.length); n++) { a[n].m = b[n]; b[n].m = a[n]; }
      i = come;
    }
    return rows;
  }

  /** The rows of a unified diff of one file. What is no part of one is kept as a note. */
  function parse(text) {
    const rows = [], lines = String(text || '').split('\n');
    if (lines.at(-1) === '') lines.pop();
    let inside = false, a = 0, b = 0, ended = 0, hunk = null;
    // Something that was hidden can take line ends with it. Then the numbers after it would be wrong.
    const check = () => { if (hunk && (a !== hunk.a || b !== hunk.b)) for (const r of rows.slice(hunk.at)) r.a = r.b = undefined; };
    for (const l of lines) {
      const h = l.match(/^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/);
      if (h) {
        check();
        const [ca, cb] = [h[2] === undefined ? 1 : +h[2], h[4] === undefined ? 1 : +h[4]];
        a = +h[1] + (ca ? 0 : 1); b = +h[3] + (cb ? 0 : 1);
        if (a - ended > 1) rows.push({ k: 'gap', n: a - ended - 1 });
        inside = true;
        ended = a + ca - 1;
        hunk = { at: rows.length, a: a + ca, b: b + cb };
      } else if (!inside) { if (!/^(---|\+\+\+) /.test(l)) rows.push({ k: 'note', t: l }); }
      else if (l[0] === '+') rows.push({ k: '+', t: l.slice(1), b: b++ });
      else if (l[0] === '-') rows.push({ k: '-', t: l.slice(1), a: a++ });
      else if (l[0] === ' ') rows.push({ k: ' ', t: l.slice(1), a: a++, b: b++ });
      else if (l[0] === '\\') rows.push({ k: 'end' });
      else rows.push({ k: 'other', t: l });
    }
    check();
    return pair(rows);
  }

  /** The rows for two texts of which nobody knows where in the file they are. */
  function between(old, now) {
    const a = old ? old.split('\n') : [], b = now ? now.split('\n') : [];
    const rows = pair(compare(a, b).map(([k, i, j]) => ({ k, t: k === '+' ? b[j] : a[i] })));
    // Long parts that stay are folded, and can be opened.
    const out = [];
    for (let i = 0; i < rows.length;) {
      let j = i;
      while (rows[j]?.k === ' ') j++;
      const from = i === 0 ? i : i + 3, to = j === rows.length ? j : j - 3;
      if (to - from > 4) { out.push(...rows.slice(i, from), { k: 'fold', rows: rows.slice(from, to) }, ...rows.slice(to, j)); i = j; }
      else if (j > i) { out.push(...rows.slice(i, j)); i = j; }
      else out.push(rows[i++]);
    }
    return out;
  }

  // ---------------------------------------------------------------- drawing
  const stored = () => { try { return localStorage.getItem('diff'); } catch { return null; } };
  let split = stored() === 'split';
  const views = new WeakMap(); // node -> draw it again
  /** Two sides need this much room, in pixels. Each box looks for itself. */
  const ROOM = 720;
  const redrawAll = () => document.querySelectorAll('.lines').forEach((n) => views.get(n)?.());
  const setSplit = (on) => {
    split = on;
    try { localStorage.setItem('diff', split ? 'split' : 'one'); } catch { /* for this page only */ }
    redrawAll();
    document.querySelectorAll('.both-sides').forEach((b) => b.setAttribute('aria-pressed', split));
  };

  /** Fill in one line: its pieces, with the parts that changed marked, and nothing that cannot be seen left out. */
  function paint(cell, text, pieces, marks) {
    if (text.length > LONG) {
      put(cell, text.slice(0, LONG));
      const rest = text.length - LONG;
      const more = button(`Show the other ${rest.toLocaleString('en')} characters of this line`, () => { cell.replaceChildren(); put(cell, text); }, 'plain more');
      cell.append(' … ', more);
      return cell;
    }
    const rtl = hasRtl.test(text);
    let at = 0, next = 0;
    const one = (kind, part, marked) => {
      // Right-to-left letters would pull signs next to them to their other side.
      for (const run of rtl ? part.match(eachRun) : [part]) {
        let to = cell;
        if (marked) { to = make('mark'); cell.append(to); }
        if (kind || rtl) { const s = make('span', kind ? `t-${kind}` : 'run'); to.append(s); to = s; }
        put(to, run);
      }
    };
    for (const [kind, piece] of pieces) {
      const end = at + piece.length;
      while (at < end) {
        while (marks && next < marks.length && marks[next][1] <= at) next++;
        const m = marks && marks[next];
        const inside = m && m[0] <= at, to = Math.min(end, inside ? m[1] : m ? Math.max(at, m[0]) : end);
        one(kind, text.slice(at, to), inside);
        at = to;
      }
    }
    if (!text) cell.append(document.createTextNode('\n'));
    return cell;
  }

  const num = (n) => { const s = make('span', 'n'); if (n !== undefined) s.dataset.n = n; return s; };
  /** A number to press for a comment. Not a stop for the keyboard, there would be thousands: a button for the file is. */
  function press(n, side, talk) {
    if (n === undefined || !talk) return num(n);
    const b = make('button', 'n');
    b.type = 'button';
    b.tabIndex = -1;
    b.dataset.n = n;
    b.setAttribute('aria-label', `Comment on line ${n}${side === 'old' ? ' of the earlier text' : ''}`);
    b.addEventListener('click', () => talk.on(side, n));
    return b;
  }
  const SAID = { '+': ['+', 'added'], '-': ['\u2212', 'removed'], ' ': ['', ''] };
  const sign = (k) => {
    const s = make('span', 's', SAID[k][0]);
    if (SAID[k][1]) { s.setAttribute('aria-hidden', 'true'); return [s, make('span', 'said', `${SAID[k][1]}: `)]; }
    return [s];
  };
  /** Lines end in different ways. Of one that stays that is no news. */
  const ending = (r) => (r.k === ' ' && r.t.endsWith('\r') ? r.t.slice(0, -1) : r.t);

  /** Draws rows into a box: the first ones at once, the others when somebody gets there. `talk` lets
   *  people comment: `on(side, line)` when they press a number, `under(side, line)` for what is below a line.
   *  With `flow`, the box is as long as its lines, and that element is what scrolls. */
  function lines(rows, { lang, kind, label, two, talk, flow }) {
    const box = make('div', `lines ${kind}${flow ? ' flow' : ''}`);
    // Only what may need scrolling is a stop for the keyboard.
    if (rows.length > 12 && !flow) box.tabIndex = 0;
    box.setAttribute('role', 'group');
    box.setAttribute('aria-label', label);
    let watch = null, turn = 0, apart = false;
    const fits = () => !!two && split && box.clientWidth >= ROOM;
    const most = rows.reduce((n, r) => Math.max(n, r.a || 0, r.b || 0), 0);
    const total = rows.length;

    function begin() {
      watch?.disconnect();
      turn++;
      const mine = turn, side = fits();
      apart = side;
      box.replaceChildren();
      box.classList.toggle('two', side);
      box.classList.toggle('plain', !most);
      box.style.setProperty('--w', `${String(most).length + 1}ch`);
      let at = 0, was = null, is = null, all = false;
      const foot = make('p', 'rest small');

      const code = (r, cell, old) => {
        const text = ending(r);
        const [pieces, left] = scan(lang, text, old ? was : is);
        // A line that stays is in both. Side by side, each side comes here by itself.
        if (r.k === ' ' && !side) was = was === is ? left : scan(lang, text, was)[1];
        if (old) was = left; else is = left;
        const marks = r.m ? (r.w === undefined ? pairMarks(r) : r.w) : null;
        return paint(cell, text, pieces, marks);
      };
      const half = (r, old) => (r
        ? [press(old ? r.a : r.b, old ? 'old' : 'new', talk), ...sign(r.k), code(r, make('span', 'c'), old)]
        : [num(), make('span', 's'), make('span', 'c none')]);

      function row(r, i) {
        if (r.k === 'gap') { was = is = null; return make('div', 'gap', `${plural(r.n, 'line')} without a change ${r.n === 1 ? 'is' : 'are'} not shown`); }
        if (r.k === 'note') return put(make('div', 'gap'), r.t);
        if (r.k === 'end') return make('div', 'gap', 'The line above ends the file without a line break');
        if (r.k === 'fold') {
          const div = make('div', 'gap');
          for (const f of r.rows) is = scan(lang, f.t, is)[1];
          was = is;
          div.append(button(`Show ${plural(r.rows.length, 'line')} without a change`, () => {
            [was, is] = [null, null];
            div.replaceWith(...r.rows.map((f) => row(f)));
          }, 'plain more'));
          return div;
        }
        if (r.k === 'other') { const d = make('div', 'l'); d.append(num(), num(), make('span', 's', '?'), put(make('span', 'c'), r.t)); if (side) d.append(num(), make('span', 's'), make('span', 'c none')); return d; }
        if (r.k === 'code') { const d = make('div', 'l'); if (most) d.append(num(r.a)); d.append(code(r, make('span', 'c'), false)); return d; }
        const d = make('div', `l ${r.k === '+' ? 'add' : r.k === '-' ? 'del' : ''}`);
        if (side) {
          if (r.k === '+' && r.m) return null; // drawn with the one it replaces
          d.className = 'l pair';
          const [left, right] = r.k === ' ' ? [r, r] : r.k === '-' ? [r, r.m] : [null, r];
          const [x, y] = [make('div', `h ${left && r.k !== ' ' ? 'del' : ''}`), make('div', `h ${right && r.k !== ' ' ? 'add' : ''}`)];
          x.append(...half(left, true)); y.append(...half(right, false));
          d.append(x, y);
          return d;
        }
        if (kind === 'diff') d.append(press(r.a, 'old', talk), press(r.b, 'new', talk), ...sign(r.k)); else d.append(num(r.a));
        d.append(code(r, make('span', 'c'), r.k === '-'));
        return d;
      }

      const under = (r) => (!talk ? [] : [['old', r.a], ['new', r.b], ['new', side && r.k === '-' ? r.m?.b : undefined]].flatMap(([s, n]) => (n === undefined ? [] : talk.under(s, n))));

      function piece() {
        const part = make('div', 'piece'), to = Math.min(total, at + PIECE);
        for (; at < to; at++) { const n = row(rows[at], at); if (n) part.append(n, ...under(rows[at])); }
        foot.before(part);
        if (at >= total) { watch?.disconnect(); foot.remove(); return false; }
        foot.replaceChildren(`${(total - at).toLocaleString('en')} more ${total - at === 1 ? 'row' : 'rows'} below, not drawn yet. `, ...(all ? [] : [drawAll]));
        return true;
      }
      const drawAll = button('Draw all of them', () => {
        all = true;
        watch?.disconnect();
        // One piece, then the page gets its turn.
        const go = () => { if (mine === turn && piece()) setTimeout(go); };
        go();
      }, 'plain more');
      box.append(foot);
      if (!piece()) return;
      watch = new IntersectionObserver((seen) => {
        if (mine !== turn || all || !seen.some((e) => e.isIntersecting)) return;
        // Asked again, since it may still be in sight.
        if (piece()) { watch.unobserve(foot); watch.observe(foot); }
      }, { root: flow || box, rootMargin: '800px' });
      watch.observe(foot);
    }
    begin();
    if (two) {
      views.set(box, begin);
      if (typeof ResizeObserver !== 'undefined') new ResizeObserver(() => { if (fits() !== apart) begin(); }).observe(box);
    }
    return box;
  }

  function pairMarks(r) {
    const [del, add] = r.k === '-' ? [r, r.m] : [r.m, r];
    const marks = wordMarks(ending(del), ending(add));
    del.w = marks && marks[0];
    add.w = marks && marks[1];
    return r.w;
  }

  async function copyText(text) {
    try { await navigator.clipboard.writeText(text); } catch {
      const t = make('textarea', 'said');
      t.value = text;
      document.body.append(t);
      t.select();
      const done = document.execCommand('copy');
      t.remove();
      if (!done) throw new Error('The browser does not let this page copy. Select the text instead.');
    }
    toast('Copied');
  }
  const copyButton = (text) => button('Copy', () => copyText(text()), 'plain');

  /** Code, or any text: its language, a button that copies it, and the lines. `first` numbers them. */
  function block(text, { lang, name, first, label, flow } = {}) {
    const l = known(lang), all = String(text ?? '').split('\n');
    // The end of the last line begins no other one.
    if (all.length > 1 && all.at(-1) === '') all.pop();
    const rows = all.map((t, i) => ({ k: 'code', t: t.endsWith('\r') ? t.slice(0, -1) : t, a: first === undefined ? undefined : first + i }));
    const title = name || (l ? LANGS[l].name : String(lang || '').slice(0, 20));
    const bar = make('div', 'bar');
    bar.append(put(make('span', 'wrap'), title), copyButton(() => String(text ?? '')));
    const node = make('div', 'code');
    node.append(bar, lines(rows, { lang: l, kind: 'text', label: label || title || 'Code', flow }));
    return node;
  }

  const count = (rows, k) => rows.reduce((n, r) => n + (r.k === k), 0);
  /** "+3 −1", and in words for who cannot see it. */
  function counts(rows) {
    const [a, d] = [count(rows, '+'), count(rows, '-')], n = make('span', 'counts');
    const [x, y, said] = [make('span', 'plus', `+${a}`), make('span', 'minus', `\u2212${d}`), make('span', 'said', `${plural(a, 'line')} added, ${d} removed`)];
    x.setAttribute('aria-hidden', 'true'); y.setAttribute('aria-hidden', 'true');
    n.append(x, ' ', y, said);
    return n;
  }

  /** One file that changed or would change. `text` is a unified diff, or `rows` are given. With `flow`
   *  there are only the lines: the name is on what they are in. */
  function diff({ path, text, rows = parse(text), copy, talk, flow }) {
    if (flow) return lines(rows, { lang: langOf(path), kind: 'diff', label: `Changes in ${clean(path)}`, two: true, talk, flow });
    const node = make('div', 'code change-of'), bar = make('div', 'bar');
    const changed = rows.some((r) => r.k === '+' || r.k === '-');
    const both = button('Side by side', () => setSplit(!split), 'plain both-sides', `side-${path}`);
    both.setAttribute('aria-pressed', split);
    // The whole path is in the line above it, or shows when somebody points at the name.
    const name = put(make('strong', 'wrap path'), String(path || 'File').split('/').pop());
    name.title = clean(path);
    bar.append(name, ...(changed ? [counts(rows), both] : []), copyButton(() => copy ?? text ?? rows.map((r) => (r.k === 'fold' ? r.rows.map((f) => ` ${f.t}`).join('\n') : (r.k.length === 1 ? r.k : '') + (r.t ?? ''))).join('\n')));
    node.append(bar);
    if (rows.length) node.append(lines(rows, { lang: langOf(path), kind: 'diff', label: `Changes in ${clean(path || 'a file')}`, two: true, talk }));
    return node;
  }

  // ---------------------------------------------------------------- calls that change a file
  const text = (v) => typeof v === 'string';
  /** What a call says about the file it writes, when its input is exactly what is known. */
  function editOf(tool, input) {
    if (!input || typeof input !== 'object' || Array.isArray(input)) return null;
    const only = (...names) => Object.keys(input).every((k) => names.includes(k));
    if (tool === 'core.edit' && only('path', 'old_string', 'new_string', 'replace_all') && text(input.path) && text(input.new_string)
      && ['undefined', 'string'].includes(typeof input.old_string) && ['undefined', 'boolean'].includes(typeof input.replace_all)) return { path: input.path, old: input.old_string, now: input.new_string, all: input.replace_all };
    if (tool === 'external.write' && only('path', 'content') && text(input.path) && text(input.content)) return { path: input.path, now: input.content, whole: true };
    return null;
  }

  /** The input as JSON. What cannot be seen is written as JSON does it, so it stays exact. */
  const exact = (input) => String(JSON.stringify(input, null, 2)).replace(eachOdd, (c) => c.split('').map((u) => `\\u${u.charCodeAt(0).toString(16).padStart(4, '0')}`).join(''));
  const jsonBlock = (input) => block(exact(input), { lang: 'json', label: 'Everything it sends' });
  /** Drawn when somebody opens it. */
  function sent(input, key, open) {
    const node = make('details', 'small');
    if (key) node.dataset.key = key;
    node.append(make('summary', '', 'Everything it sends'));
    node.addEventListener('toggle', () => { if (node.open && node.childElementCount < 2) node.append(jsonBlock(input)); });
    if (open) node.open = true;
    return node;
  }

  const says = (t, bad) => put(make('p', bad ? 'problem wrap' : 'small wrap'), t);
  function oddNote(rows, path) {
    const n = rows.reduce((n, r) => n + (r.k === '+' ? oddIn(r.t).length : 0), 0) + oddIn(path).length;
    return n ? [says(`${n === 1 ? 'One character' : `${n.toLocaleString('en')} characters`} of what is new cannot be seen or ${n === 1 ? 'changes' : 'change'} how text reads. ${n === 1 ? 'It has a mark' : 'Each has a mark'} such as U+202E.`, true)] : [];
  }

  /** What an edit says it does, without the file. */
  function asked(edit) {
    const rows = between(edit.old, edit.now);
    return [...oddNote(rows, edit.path), diff({ path: edit.path, rows })];
  }

  /** What somebody is asked to allow, when it is a change of a file, or null. `seen` goes with the
   *  answer, so that nothing else than what is on the screen is written. */
  function approval(a) {
    const edit = editOf(a.tool, a.input);
    if (!edit) return null;
    const node = make('div', 'stack'), body = make('div', 'stack');
    let seen;
    body.append(says('Comparing with the file…'));
    node.append(body, sent(a.input, `d${a.request_id}`));

    const fill = (...nodes) => body.replaceChildren(...nodes);

    async function look(again) {
      const late = new Promise((_, no) => setTimeout(() => no(new Error('there was no answer in time')), 15000));
      let p, why;
      try { p = await Promise.race([call('approval/preview', { session_id: a.session_id, request_id: a.request_id }), late]); } catch (e) { why = e.message; }
      seen = p?.state;
      const news = again ? [says('This was compared again just now, because the answer was not taken. Look at it before you answer.', true)] : [];
      if (p && !p.problem) {
        const rows = parse(p.diff);
        fill(...news,
          ...(p.not_text ? [says('The file has bytes that are not text. The call replaces them, also in lines that are not shown here.', true)] : []),
          ...(p.hidden ? [says('Some values are hidden, with a mark such as [REDACTED …] in their place. The file has or gets the values themselves.')] : []),
          ...(p.diff ? oddNote(rows, p.path) : p.exists ? [says('Nothing would change: this is in the file already.')] : []),
          ...(!p.exists ? [says(p.diff ? 'This file is new. This is all of it.' : 'This file is new, and empty.')] : p.diff ? [says('Every line that changes is here, and of the others only those around them.')] : []),
          diff({ path: p.path, rows, text: p.diff }));
        return;
      }
      fill(...news,
        says(p ? `As the file is now, the call would fail and write nothing: ${p.problem}` : `This could not be compared with the file as it is now: ${why}`, true),
        says(edit.whole ? 'It wants the whole file to be:' : edit.old === undefined ? 'It wants to write a new file with:' : `It wants to replace this text${edit.all ? ' in every place where it is' : ''}, wherever in the file that is:`),
        ...asked(edit));
    }
    const first = look(false);
    return { node, ready: first, seen: () => seen, again: () => look(true) };
  }

  /** The inside of one step of a session. Drawn when it is open, and again when there is more to show. */
  function step(e) {
    const input = e.input && typeof e.input === 'object' ? e.input : {}, edit = editOf(e.tool, e.input);
    const node = make('div', 'stack'), total = make('span', 'small'), changes = [];
    let output = null, went = false, stale = true;
    function draw() {
      if (!stale) return;
      stale = false;
      const parts = [], more = () => parts.push(sent(e.input));
      if (changes.length) { parts.push(...changes.map((c) => diff({ path: c.path, text: c.diff }))); more(); }
      else if (edit) { parts.push(...asked(edit)); more(); }
      else if (e.tool === 'core.shell' && text(input.command)) { parts.push(block(input.command, { lang: 'sh', label: 'Command' })); if (Object.keys(input).length > 1) more(); }
      else if (e.tool === 'core.read' && went) more();
      else parts.push(jsonBlock(e.input));
      // The result of an edit is its change once more, and cut off.
      if (output && !(changes.length && edit)) parts.push(e.tool === 'core.read' && went ? readBlock(output, input.path) : block(output, { name: 'Result' }));
      node.replaceChildren(...parts);
    }
    return {
      node, total, draw,
      changed(c) { changes.push(c); stale = true; total.replaceChildren(counts(changes.flatMap((x) => parse(x.diff))), ' '); },
      done(said, ok) { output = said; went = ok; stale = true; },
    };
  }

  /** What `core.read` gives: lines with their numbers in front, and maybe a word about the rest. */
  function readBlock(output, path) {
    const all = output.split('\n'), code = [];
    let first;
    for (const l of all) {
      const m = l.match(/^ *(\d+)\t([^]*)$/);
      if (!m || (first !== undefined && +m[1] !== first + code.length)) break;
      first ??= +m[1];
      code.push(m[2]);
    }
    const rest = all.slice(code.length).join('\n').trim();
    if (!code.length) return block(output, { name: 'Result' });
    const lang = langOf(path), node = block(code.join('\n'), { lang, name: path, first, label: `Lines of ${clean(path)}` });
    if (rest) node.append(put(make('p', 'small wrap'), rest));
    return node;
  }

  /** Nodes that are taken out of the page and put back begin at their top again. */
  function keepPlace(node) {
    const was = [...node.querySelectorAll('.lines')].map((n) => [n, n.scrollTop]).filter(([, y]) => y);
    if (was.length) requestAnimationFrame(() => was.forEach(([n, y]) => { n.scrollTop = y; }));
  }

  return { block, diff, approval, step, sent, langOf, keepPlace, counts, parse, copyText, setSplit, get split() { return split; }, inside: { scan, parse, compare, wordMarks, between, oddIn, editOf, exact } };
})();
