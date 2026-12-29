'use strict';
// What the app works out from sessions and events, without a page: tests/logic.test.mjs runs it as it is.

const Logic = (() => {
  const at = (ts) => { const t = Date.parse(ts); return Number.isNaN(t) ? null : t; };
  const plain = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});
  const first = (s) => String(s ?? '').split('\n').find((l) => l.trim())?.trim() || '';
  const folder = (path) => String(path).split(/[\\/]/).filter(Boolean).pop() || String(path);

  /** A time that passed, short: "0.4 s", "12 s", "2m 14s", "3h 05m". */
  function lasted(ms) {
    if (ms === null || ms === undefined || Number.isNaN(ms)) return '';
    if (ms < 995) return `${Math.max(0, Math.round(ms))} ms`;
    if (ms < 9950) return `${(ms / 1000).toFixed(1)} s`;
    const s = Math.round(ms / 1000);
    if (s < 60) return `${s} s`;
    if (s < 3600) return `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, '0')}s`;
    return `${Math.floor(s / 3600)}h ${String(Math.floor((s % 3600) / 60)).padStart(2, '0')}m`;
  }

  // ---------------------------------------------------------------- the list of sessions
  const isSub = (s) => s.parent?.kind === 'subagent';
  const lastUsed = (s) => s.active_at || s.created_at;
  /** Whether the line about a command has all of it, and nothing in it that cannot be seen. */
  const isWhole = (summary, input) => typeof input?.command === 'string' && String(summary).endsWith(`$ ${input.command}`) && !/[\p{C}\p{Z}]/u.test(input.command.replace(/[ \n\t]/g, ''));
  /** What is left in a box of which `sent` went away: what was added after it, or all when it was changed. */
  const rest = (now, sent) => (now.startsWith(sent) ? now.slice(sent.length).trimStart() : now);
  const titleOf = (s) => s.name || s.title || s.agent || folder(s.workspace);

  /** What the log of a lead agent says of a subagent: how it was started last, and how that ended, if it has. */
  function lastWork(events, id) {
    const of = (type) => events.findLast((e) => e.type === type && e.subagent === id), begun = of('subagent.started'), over = of('subagent.finished');
    return { begun, over: over && !(begun?.seq > over.seq) ? over : undefined };
  }

  /** Every word has to be somewhere in what is known of the session. */
  function matches(s, query) {
    const text = [titleOf(s), s.agent, s.workspace, s.model, s.external_agent?.name, s.session_id].join(' ').toLowerCase();
    return String(query || '').toLowerCase().split(/\s+/).every((w) => text.includes(w));
  }

  /** "Needs you" first, then a group for each project, with the one used last on top. Subagents are
   *  below their session, and one that is found or waits brings its session along. */
  function groupSessions(all, query = '') {
    const byId = new Map(all.map((s) => [s.session_id, s])), below = new Map();
    for (const s of all) if (isSub(s) && byId.has(s.parent.session_id)) below.set(s.parent.session_id, [...(below.get(s.parent.session_id) || []), s]);
    const newest = (a, b) => lastUsed(b).localeCompare(lastUsed(a));
    const seen = new Set();
    const node = (s) => {
      seen.add(s.session_id);
      const subagents = (below.get(s.session_id) || []).filter((x) => !seen.has(x.session_id)).sort((a, b) => a.created_at.localeCompare(b.created_at)).map(node);
      return { session: s, subagents };
    };
    const waits = (n) => n.session.state === 'waiting' || n.subagents.some(waits);
    const found = (n) => matches(n.session, query) || n.subagents.some(found);
    const roots = all.filter((s) => !isSub(s) || !byId.has(s.parent.session_id)).sort(newest).map(node).filter(found);
    const groups = [], need = roots.filter(waits);
    if (need.length) groups.push({ key: 'needs', title: 'Needs you', nodes: need });
    const projects = new Map();
    for (const n of roots) if (!need.includes(n)) projects.set(n.session.workspace, [...(projects.get(n.session.workspace) || []), n]);
    const names = [...projects.keys()].map(folder);
    for (const [path, nodes] of projects) {
      const name = folder(path), parts = String(path).split(/[\\/]/).filter(Boolean);
      // Two folders of one name are told apart by the folder they are in.
      groups.push({ key: path, title: names.filter((n) => n === name).length > 1 && parts.length > 1 ? parts.slice(-2).join('/') : name, path, nodes });
    }
    return groups;
  }

  // ---------------------------------------------------------------- calls, in words
  const VERBS = {
    'core.read': 'Read', 'core.edit': 'Edit', 'core.shell': 'Run', 'core.search': 'Search', 'core.agent': 'Subagent', 'core.skill': 'Load skill', 'core.lsp': 'Look up',
    'core.artifact': 'Artifact', 'core.memory_write': 'Remember', 'core.memory_read': 'Recall', 'core.message': 'Write to', 'core.shared_tasks': 'Shared tasks', 'core.board': 'Shared tasks',
    'core.timer': 'Timer', 'core.schedule': 'Schedule', 'core.tool_search': 'Find tools', 'core.team': 'Team', 'core.history': 'Look back', 'core.decide': 'Decide', 'core.tasks': 'Background tasks',
    'external.permission': 'Its own tool', 'external.reported': 'Did by itself', 'external.read': 'Read', 'external.write': 'Edit', 'external.send': 'Send words',
  };
  const verbOf = (tool) => VERBS[tool] || String(tool).replace(/^core\./, '');
  /** What a call is about, on one line. A path is shown from the folder the session works in. */
  function targetOf(tool, input, root) {
    const i = plain(input), inside = (p) => (root && String(p).startsWith(`${root}/`) ? String(p).slice(root.length + 1) : String(p));
    if (i.title && String(tool).startsWith('external.')) return [first(i.title), ...(Array.isArray(i.paths) ? i.paths : []).filter((p) => !String(i.title).includes(folder(p))).map(inside)].join(' ');
    if (typeof i.command === 'string') return first(i.command);
    if (typeof i.path === 'string') return [inside(i.path), i.pattern].filter((x) => typeof x === 'string').join(' ');
    const v = [i.pattern, i.query, i.url, i.name, i.title, i.task, i.prompt, i.to, i.text, i.question, i.action].find((x) => typeof x === 'string' && x.trim());
    return first(v ?? '');
  }
  const OUTCOMES = { ok: 'done', error: 'failed', timeout: 'took too long', rejected: 'not allowed', cancelled: 'stopped', unknown: 'interrupted', task: 'runs in the background' };
  const SOURCES = {
    deny_rule: 'a deny rule', capability_check: 'a check of what the tool may do', hook: 'a hook', allow_rule: 'an allow rule', plan_mode: 'plan mode', static_check: 'a fixed check', read_only_auto: 'it only reads',
    reviewer: 'the second model', user: 'you', dangerous_mode: 'dangerous mode',
  };

  // ---------------------------------------------------------------- the conversation
  /** Adds up "+3 −1" from a unified diff, without keeping its lines. */
  function countDiff(diff) {
    let plus = 0, minus = 0, inside = false;
    for (const l of String(diff ?? '').split('\n')) {
      if (l.startsWith('@@')) inside = true;
      else if (inside && l[0] === '+') plus++;
      else if (inside && l[0] === '-') minus++;
    }
    return { plus, minus };
  }

  /** The turns of a session, made from its events one after the other. Each has what was asked, its
   *  steps in order, the answer, and the files it changed. `note` gives the words for other events. */
  function conversation(note = () => null) {
    const turns = [], calls = new Map();
    let turn = null;
    const open = (e, start) => { turn = { id: e.turn_id || `before-${e.seq}`, asked: [], steps: [], answer: null, start: start ? at(e.ts) : null, end: null, state: start ? 'working' : 'none', files: new Map(), streaming: '' }; turns.push(turn); return turn; };
    /** What a page of an MCP server asks for belongs to the turn that the page is in, whatever goes on now. */
    const home = new Map();
    const now = (e) => home.get(e.call_id) || turn || open(e, false);
    const say = (e, text, look, more) => { if (text) now(e).steps.push({ kind: 'note', key: `n${e.seq}-${now(e).steps.length}`, text, look, at: at(e.ts), ...more }); };
    /** What was taken for the answer was not the last word. */
    const demote = () => { if (turn?.answer) { turn.steps.push(turn.answer); turn.answer = null; } };
    function add(e) {
      switch (e.type) {
        case 'turn.started':
          open(e, true);
          // The message itself was shown when it arrived.
          if (e.cause?.startsWith('message:')) break;
          if (e.provenance === 'user' && !e.cause) turn.asked.push({ text: e.text, files: e.attachments, at: at(e.ts) }); else say(e, e.text, 'from');
          break;
        case 'input.added':
          if (e.provenance === 'user') { demote(); now(e).steps.push({ kind: 'you', key: `u${e.seq}`, text: e.text, files: e.attachments, at: at(e.ts) }); } else if (e.provenance === 'command') say(e, e.text, 'from', { fold: 'The text of the command, which you did not write' }); else if (e.provenance !== 'other_session') say(e, e.text);
          break;
        case 'model.delta': if (!e.thinking) now(e).streaming += e.text; break;
        case 'model.message': {
          const t = now(e), text = (e.message?.content || []).filter((b) => b.type === 'text').map((b) => b.text).join('');
          t.streaming = '';
          if (text.trim()) { demote(); t.answer = { kind: 'says', key: `s${e.seq}`, text, at: at(e.ts) }; }
          break;
        }
        case 'tool.requested': {
          const of = e.cause === 'mcp_page' && turns.findLast((t) => t.steps.some((s) => s.kind === 'call' && e.call_id.startsWith(`${s.id}.`)));
          if (of) home.set(e.call_id, of); else demote();
          const c = { from: e.cause === 'mcp_page' ? 'asked by a page' : '', kind: 'call', key: `c${e.call_id}`, id: e.call_id, tool: e.tool, input: e.input, state: 'waiting', at: at(e.ts), started: null, ms: null, plus: 0, minus: 0, changes: [], event: e };
          calls.set(e.call_id, c);
          now(e).steps.push(c);
          break;
        }
        case 'tool.started': { const c = calls.get(e.call_id); if (c) { c.state = 'running'; c.started = at(e.ts); } break; }
        case 'tool.output': { const c = calls.get(e.call_id); if (c) c.live = ((c.live || '') + e.chunk).slice(-20000); break; }
        case 'tool.finished': {
          const c = calls.get(e.call_id);
          if (!c) break;
          Object.assign(c, { state: e.outcome, ms: e.duration_ms || (c.started ? at(e.ts) - c.started : null), output: e.output, output_ref: e.output_ref, page: !!e.page, live: '' });
          break;
        }
        case 'file.changed': {
          const c = calls.get(e.call_id), n = countDiff(e.change.diff), t = now(e), f = t.files.get(e.change.path) || { plus: 0, minus: 0 };
          t.files.set(e.change.path, { plus: f.plus + n.plus, minus: f.minus + n.minus });
          if (c) { c.changes.push(e.change); c.plus += n.plus; c.minus += n.minus; }
          break;
        }
        case 'approval.resolved': {
          const c = calls.get(e.call_id);
          if (c && !e.reason && !e.timed_out) c.by = `${e.decision === 'reject' ? 'rejected' : 'allowed'} by ${e.by || 'you'}`;
          else { const n = note(e); if (n) say(e, n.text, n.look); }
          break;
        }
        case 'turn.finished': {
          const t = now(e);
          t.end = at(e.ts);
          t.streaming = '';
          t.state = e.reason === 'end_turn' ? 'done' : e.reason;
          // A call that was cut off has no end of its own.
          for (const c of t.steps) if (c.kind === 'call' && ['waiting', 'running'].includes(c.state)) c.state = 'unknown';
          const last = t.steps.at(-1);
          if (e.reason !== 'end_turn' && !(last?.kind === 'note' && last.look === 'bad')) say(e, e.result || (e.reason === 'interrupted' ? 'Stopped before it was done' : `Ended: ${e.reason}`), e.reason === 'error' ? 'bad' : 'loud');
          turn = null;
          break;
        }
        default: { const n = note(e); if (n) say(e, n.text, n.look, n.more); }
      }
    }
    return { turns, calls, add };
  }

  const FAILED = new Set(['error', 'timeout', 'rejected']);
  /** The steps that are seen while the work of a turn is folded: what failed, what somebody has to
   *  know, and while it goes on what is done now. */
  function inSight(turn) {
    const keep = turn.steps.filter((s) => s.kind === 'you' || (s.kind === 'note' && (s.look === 'bad' || s.look === 'loud')) || (s.kind === 'call' && (s.page || FAILED.has(s.state) || s.state === 'waiting' || s.state === 'running')));
    if (turn.state !== 'working') return keep;
    const said = turn.steps.findLast((s) => s.kind === 'says'), last = turn.steps.findLast((s) => s.kind === 'call');
    return turn.steps.filter((s) => keep.includes(s) || s === said || s === last);
  }
  /** "Worked for 2m 14s, 14 calls", or nothing when there is nothing to fold. */
  function workText(turn, now) {
    const calls = turn.steps.filter((s) => s.kind === 'call'), going = turn.state === 'working';
    if (!turn.steps.length) return '';
    const time = turn.start === null ? '' : lasted((turn.end ?? now) - turn.start), bad = calls.filter((c) => FAILED.has(c.state)).length;
    const n = `${calls.length} ${calls.length === 1 ? 'call' : 'calls'}`;
    return [time ? `${going ? 'Working' : 'Worked'} for ${time}` : 'Work', calls.length > 0 && n, bad > 0 && `${bad} not done`].filter(Boolean).join(', ');
  }

  // ---------------------------------------------------------------- calls as spans
  const KINDS = { turn: 'Turns', model: 'Model', tool: 'Tools', policy: 'Policy', hook: 'Hooks', guardrail: 'Guardrails', other: 'Checks and setup' };

  /** Everything a session did as spans, named as in docs/telemetry.md. Only what the log says: a start or
   *  an end that is not in it stays null, and `unclear` says so. */
  function spans() {
    const list = [], turns = new Map(), calls = new Map(), about = new Map(), under = new Map(), totals = new Map(), open = new Map();
    const make = (e, s) => {
      const span = { id: `${e.session_id}/${e.seq}`, session: e.session_id, seq: e.seq, turn: e.turn_id, parent: null, depth: 0, start: null, end: null, ms: null, state: 'ok', what: '', ...s };
      list.push(span);
      return span;
    };
    const inTurn = (e) => turns.get(`${e.session_id}/${e.turn_id}`);
    const child = (e, s) => { const t = inTurn(e); return make(e, { parent: t?.id || null, depth: t ? t.depth + 1 : 0, ...s }); };
    const callOf = (e) => calls.get(`${e.session_id}/${e.call_id}`);
    function add(e) {
      const now = at(e.ts);
      switch (e.type) {
        case 'session.started': about.set(e.session_id, { ...about.get(e.session_id), agent: e.agent || about.get(e.session_id)?.agent, model: e.model, root: e.workspace, tools: e.tools?.length }); break;
        case 'turn.started': {
          const from = under.get(e.session_id), a = about.get(e.session_id);
          const t = make(e, { kind: 'turn', name: a?.agent ? `invoke_agent ${a.agent}` : 'invoke_agent', what: first(e.text), start: now, state: 'running', parent: from?.id || null, depth: from ? from.depth + 1 : 0, input: e.text });
          turns.set(`${e.session_id}/${e.turn_id}`, t);
          break;
        }
        case 'turn.finished': {
          const t = inTurn(e);
          if (!t) break;
          Object.assign(t, { end: now, ms: now - t.start, state: e.reason === 'end_turn' ? 'ok' : ['error', 'stuck', 'budget'].includes(e.reason) ? 'failed' : 'stopped', reason: e.reason, output: e.result });
          for (const c of calls.values()) if (c.parent === t.id && c.state === 'running') Object.assign(c, { state: 'stopped', unclear: 'The log has no end of this call. The turn ended before it.' });
          break;
        }
        case 'model.message':
          open.set(e.session_id, child(e, { kind: 'model', name: `chat ${e.model}`, end: now, output: (e.message?.content || []).map((b) => (b.type === 'text' ? b.text : b.type === 'tool_use' ? `[asks for ${b.name}]` : '')).filter(Boolean).join('\n'), reason: e.stop_reason, unclear: 'The log of this session does not say when this call started.' }));
          break;
        case 'usage.updated': {
          totals.set(e.session_id, e.total);
          const m = open.get(e.session_id), i = e.model_call;
          if (m && (!i || i.purpose === 'turn')) { m.usage = e.call; open.delete(e.session_id); if (i) time(m, i); break; }
          if (i) time(child(e, { kind: 'model', name: `chat ${i.model}`, usage: e.call }), i);
          break;
        }
        case 'tool.requested':
          calls.set(`${e.session_id}/${e.call_id}`, child(e, { kind: 'tool', name: `execute_tool ${e.tool}`, tool: e.tool, call: e.call_id, what: targetOf(e.tool, e.input, about.get(e.session_id)?.root), state: 'running', asked: now, input: e.input, unclear: 'It has not started yet.' }));
          break;
        case 'tool.started': { const c = callOf(e); if (c) Object.assign(c, { start: now, unclear: null }); break; }
        case 'tool.finished': {
          const c = callOf(e);
          if (!c) break;
          const state = { ok: 'ok', task: 'ok', rejected: 'refused', cancelled: 'stopped', unknown: 'stopped' }[e.outcome] || 'failed';
          // Without a start in the log, the time that was measured tells it.
          const start = c.start ?? (e.outcome !== 'rejected' && e.duration_ms > 0 ? now - e.duration_ms : null);
          Object.assign(c, { end: now, start, ms: start === null ? null : e.duration_ms || now - start, state, outcome: e.outcome, output: e.output, output_ref: e.output_ref, task: e.task_id, unclear: start === null ? (e.outcome === 'rejected' ? 'It was not allowed, so it never started.' : 'The log does not say when it started.') : null });
          break;
        }
        case 'policy.decided': {
          const c = callOf(e), from = c?.checked ?? c?.asked ?? null;
          const p = child(e, { kind: 'policy', name: 'stewpot.policy', tool: e.tool, call: e.call_id, start: from, end: now, ms: from === null ? null : now - from, what: `${verbOf(e.tool)} ${{ approved: 'allowed', rejected: 'not allowed', needs_user: 'goes to you', needs_review: 'goes to the second model' }[e.decision] || e.decision}`, state: e.decision === 'rejected' ? 'refused' : 'ok', policy: e, unclear: from === null ? 'The log does not say when this was asked.' : null });
          if (c) { c.checked = now; c.policy = e; p.of = c.id; }
          break;
        }
        case 'approval.requested': { const c = callOf(e); if (c) c.waits = now; break; }
        case 'approval.resolved': { const c = callOf(e); if (c) { c.approval = e; c.checked = now; if (c.waits) c.waited = now - c.waits; } break; }
        case 'file.changed': { const c = callOf(e); if (c) (c.changes ||= []).push(e.change); break; }
        case 'hook.ran': child(e, { kind: 'hook', name: 'stewpot.hook', what: `${e.hook} at ${e.event}`, start: now - e.duration_ms, end: now, ms: e.duration_ms, state: e.outcome === 'failed' ? 'failed' : /block|refus|reject|deny/.test(e.outcome) ? 'refused' : 'ok', reason: e.outcome, output: e.message }); break;
        case 'guardrail.checked': {
          const hit = e.results.filter((r) => r.outcome !== 'passed'), worst = hit.find((r) => ['refused', 'failed'].includes(r.outcome));
          child(e, { kind: 'guardrail', name: 'guardrail', tool: e.tool || undefined, call: e.call_id, what: `${e.results.map((r) => r.name).join(', ')} at ${String(e.at).replaceAll('_', ' ')}`, end: now, state: worst ? (worst.outcome === 'refused' ? 'refused' : 'failed') : 'ok', guards: e.results, usage: e.usage, unclear: 'The log says when a guardrail was done, not how long it took.' });
          break;
        }
        case 'checks.started': case 'setup.started': open.set(`${e.session_id} ${e.type.split('.')[0]}`, now); break;
        case 'checks.finished': case 'setup.finished': {
          const of = e.type.split('.')[0], start = open.get(`${e.session_id} ${of}`) ?? null;
          open.delete(`${e.session_id} ${of}`);
          if (!e.results.length) break;
          child(e, { kind: 'other', name: of, what: e.results.map((r) => r.name).join(', '), start, end: now, ms: start === null ? null : now - start, state: e.results.every((r) => ['passed', 'succeeded'].includes(r.outcome)) ? 'ok' : 'failed', results: e.results });
          break;
        }
        case 'subagent.started': {
          about.set(e.subagent, { ...about.get(e.subagent), agent: e.name });
          const c = callOf(e) || inTurn(e);
          if (c) { under.set(e.subagent, c); if (c.kind === 'tool') c.subagent = e.subagent; }
          break;
        }
        case 'error': { const t = inTurn(e); child(e, { kind: 'other', name: 'error', what: e.message, end: now, state: 'failed', unclear: 'An error is one moment, and has no length.' }); if (t) t.failed = e.message; break; }
        default:
      }
    }
    function time(s, i) {
      const start = at(i.started);
      Object.assign(s, { name: `chat ${i.model}`, provider: i.provider, purpose: i.purpose, start, ms: i.duration_ms, end: start === null ? s.end : start + i.duration_ms, unclear: start === null ? s.unclear : null });
    }
    return { list, add, totals };
  }

  /** The order of a trace: what belongs to a span is below it, by time. */
  function nest(list) {
    const below = new Map(), known = new Set(list.map((s) => s.id)), when = (s) => s.start ?? s.asked ?? s.end ?? 0;
    for (const s of list) { const p = known.has(s.parent) ? s.parent : null; if (!below.has(p)) below.set(p, []); below.get(p).push(s); }
    for (const l of below.values()) l.sort((a, b) => when(a) - when(b) || (a.session === b.session ? a.seq - b.seq : 0));
    const out = [], stack = [...(below.get(null) || [])].reverse();
    while (stack.length) { const s = stack.pop(); out.push(s); const kids = below.get(s.id); if (kids) for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]); }
    return out;
  }

  /** Spans that pass the filters. In the timeline, what they are in stays, to show where they belong. */
  function pick(list, { kinds = null, failed = false, tool = '', text = '', parents = false } = {}) {
    const words = text.toLowerCase().split(/\s+/).filter(Boolean);
    const all = (s) => { const t = `${s.name} ${s.what} ${s.outcome || ''} ${s.reason || ''}`.toLowerCase(); return words.every((w) => t.includes(w)); };
    const hit = list.filter((s) => (!kinds || kinds.has(s.kind)) && (!failed || s.state === 'failed' || s.state === 'refused') && (!tool || s.tool === tool) && all(s));
    if (!parents || hit.length === list.length) return hit;
    const byId = new Map(list.map((s) => [s.id, s])), keep = new Set(hit);
    for (const s of hit) for (let p = byId.get(s.parent); p && !keep.has(p); p = byId.get(p.parent)) keep.add(p);
    return list.filter((s) => keep.has(s));
  }

  /** What a session took in all. Turns that overlap, such as those of subagents, are counted once. */
  function sums(list, totals, root) {
    const turns = list.filter((s) => s.kind === 'turn' && s.start !== null).map((s) => [s.start, s.end ?? null]).sort((a, b) => a[0] - b[0]);
    let ms = 0, to = -Infinity, open = false;
    for (const [a, b] of turns) { if (b === null) { open = true; continue; } if (b > to) { ms += b - Math.max(a, to); to = b; } }
    const u = totals.get(root) || null;
    return { ms, open, tools: list.filter((s) => s.kind === 'tool').length, models: list.filter((s) => s.kind === 'model').length, failed: list.filter((s) => s.kind === 'tool' && (s.state === 'failed' || s.state === 'refused')).length, usage: u };
  }

  /** How much of the model's context the last call of a turn filled, if the log and the list of models say both. */
  function contextOf(events, models) {
    const e = events.findLast((x) => x.type === 'usage.updated' && x.model_call?.purpose === 'turn');
    if (!e) return null;
    const used = e.call.input_tokens + e.call.cache_read_tokens + e.call.cache_write_tokens + e.call.output_tokens;
    const { provider, model } = e.model_call, known = (models || []).find((m) => m.model === `${provider}/${model}`);
    const after = events.findLast((x) => x.type === 'context.compacted');
    if (after && after.seq > e.seq) return null;
    return { used, most: known?.context || null, model: `${provider}/${model}` };
  }

  // ---------------------------------------------------------------- finding things
  /** How well letters fit a text in their order, or null. Whole words and beginnings count more. */
  function score(text, query) {
    const t = String(text).toLowerCase(), q = String(query).toLowerCase().replace(/\s+/g, '');
    if (!q) return 0;
    const whole = t.indexOf(String(query).toLowerCase().trim());
    if (whole >= 0) return 1000 - whole - t.length / 100 + (whole === 0 || /[\s/\\._-]/.test(t[whole - 1]) ? 200 : 0);
    let i = 0, points = 0, run = 0;
    for (let j = 0; j < t.length && i < q.length; j++) {
      if (t[j] === q[i]) { run++; points += run * 2 + (j === 0 || /[\s/\\._-]/.test(t[j - 1]) ? 8 : 0); i++; } else run = 0;
    }
    return i === q.length ? points - t.length / 100 : null;
  }
  const search = (list, query, textOf, most = 50) => list.map((x, i) => [x, score(textOf(x), query), i]).filter(([, s]) => s !== null).sort((a, b) => b[1] - a[1] || a[2] - b[2]).slice(0, most).map(([x]) => x);

  /** The models to choose from: the usual one and those used lately first, then by provider. */
  function modelsFor({ models = [], default: usual }, lately = [], query = '', now = '') {
    const known = new Map(models.map((m) => [m.model, m]));
    const top = [...new Set([now, usual, ...lately].filter(Boolean))].map((m) => ({ model: m, ...known.get(m), usual: m === usual, now: m === now }));
    const rest = models.filter((m) => !top.some((t) => t.model === m.model));
    if (query.trim()) return search([...top, ...rest], query, (m) => `${m.model} ${m.name || ''}`, 100);
    return [...top, ...rest.sort((a, b) => a.model.localeCompare(b.model))];
  }

  /** The command made of a prompt that a message starts, and what comes after its name. The app's own `names` come first. */
  function commandOf(text, commands, names = []) {
    const [, name, rest] = text.match(/^\/([a-z0-9][a-z0-9_.-]*)(?:\s+([^]*))?$/) || [];
    return name && !names.includes(name) && commands.some((c) => c.name === name) ? { command: name, text: (rest || '').trim() } : null;
  }
  const commandAbout = (c) => `${c.hint ? `${c.hint}: ` : ''}${c.description}${c.from === 'plugin' ? ` (plugin ${c.plugin})` : c.from === 'project' ? ' (project)' : ''}`;

  /** What is typed at the cursor when it begins with `/` or `@`: the sign, what follows, and where it begins. */
  function typed(text, cursor) {
    const before = text.slice(0, cursor);
    const slash = before.match(/^\/([\w.-]*)$/), file = before.match(/(?:^|\s)@([^\s@]*)$/);
    if (slash) return { sign: '/', word: slash[1], from: 0 };
    if (file) return { sign: '@', word: file[1], from: cursor - file[1].length - 1 };
    return null;
  }

  /** Paths as a tree, for a list of files that changed. Folders with one folder in them are one line. */
  function tree(paths) {
    const root = { name: '', folders: new Map(), files: [] };
    for (const p of paths) {
      const parts = p.split('/');
      let at = root;
      for (const f of parts.slice(0, -1)) { if (!at.folders.has(f)) at.folders.set(f, { name: f, folders: new Map(), files: [] }); at = at.folders.get(f); }
      at.files.push({ name: parts.at(-1), path: p });
    }
    const short = (n) => {
      const folders = [...n.folders.values()].map(short).sort((a, b) => a.name.localeCompare(b.name));
      if (n.name && !n.files.length && folders.length === 1) return { ...folders[0], name: `${n.name}/${folders[0].name}` };
      return { name: n.name, folders, files: n.files.sort((a, b) => a.name.localeCompare(b.name)) };
    };
    return short(root);
  }

  // ---------------------------------------------------------------- times of schedules
  const DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];
  const UNITS = { s: 'second', m: 'minute', h: 'hour', d: 'day' };
  const two = (n) => String(n).padStart(2, '0');
  /** Take the time of a schedule apart, as the form shows it. What the form has no fields for stays `cron`. */
  function readWhen(when) {
    const i = when.indexOf(':'), rest = when.slice(i + 1).trim();
    const cron = rest.match(/^(\d{1,2}) +(\d{1,2}) +\* +\* +(\*|1-5|[0-7])$/), every = rest.match(/^(\d+)([smhd]?)$/);
    switch (when.slice(0, i)) {
      case 'once': return { kind: 'once', at: rest };
      case 'every': return every ? { kind: 'every', n: Number(every[1]), unit: every[2] || 's' } : { kind: 'cron', cron: rest };
      default: return cron ? { kind: { '*': 'day', '1-5': 'weekdays' }[cron[3]] || 'week', time: `${two(cron[2])}:${two(cron[1])}`, day: Number(cron[3]) % 7 || 0, cron: rest } : { kind: 'cron', cron: rest };
    }
  }
  function writeWhen(f) {
    const [h, m] = (f.time || '0:0').split(':').map(Number);
    switch (f.kind) {
      case 'once': return `once:${new Date(f.at).toISOString()}`;
      case 'every': return `every:${f.n}${f.unit}`;
      case 'cron': return `cron:${String(f.cron || '').trim()}`;
      default: return `cron:${m} ${h} * * ${{ day: '*', weekdays: '1-5' }[f.kind] || f.day}`;
    }
  }

  /** Settings that fit what somebody looks for, in their sections. */
  function findSettings(sections, query) {
    const words = String(query).toLowerCase().split(/\s+/).filter(Boolean);
    if (!words.length) return sections;
    const fits = (text) => words.every((w) => text.toLowerCase().includes(w));
    return sections.map((s) => (fits(`${s.title} ${s.about || ''}`) ? s : { ...s, rows: s.rows.filter((r) => fits(`${s.title} ${r.name} ${r.key || ''} ${r.about || ''} ${r.words || ''}`)) })).filter((s) => s.rows.length || fits(`${s.title} ${s.about || ''}`));
  }

  // ---------------------------------------------------------------- use
  /** Rows of use added up by what `name` says, dearest first. */
  function sumUse(rows, name) {
    const sums = new Map();
    for (const r of rows) {
      const n = name(r), s = sums.get(n) || { name: n, usage: { input_tokens: 0, output_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0, cost_usd: null }, calls: 0, unpriced: 0 };
      for (const k of ['input_tokens', 'output_tokens', 'cache_read_tokens', 'cache_write_tokens']) s.usage[k] += r.usage[k] || 0;
      if (typeof r.usage.cost_usd === 'number') s.usage.cost_usd = (s.usage.cost_usd || 0) + r.usage.cost_usd;
      s.calls += r.calls; s.unpriced += r.unpriced;
      sums.set(n, s);
    }
    const all = (s) => s.usage.input_tokens + s.usage.output_tokens + s.usage.cache_read_tokens + s.usage.cache_write_tokens;
    return [...sums.values()].sort((a, b) => (b.usage.cost_usd || 0) - (a.usage.cost_usd || 0) || all(b) - all(a));
  }
  /** Every one of the last days, also those without use. In dollars only when the price of each call is known. */
  function byDay(rows, days, now) {
    const unit = rows.length && rows.every((r) => !r.unpriced) ? 'cost' : 'tokens', sums = new Map(), list = [];
    for (const r of rows) {
      const u = r.usage, v = unit === 'cost' ? u.cost_usd || 0 : u.input_tokens + u.output_tokens + u.cache_read_tokens + u.cache_write_tokens;
      sums.set(r.day, (sums.get(r.day) || 0) + v);
    }
    for (let i = days - 1; i >= 0; i--) {
      const d = new Date(now.getFullYear(), now.getMonth(), now.getDate() - i), day = `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())}`;
      list.push({ day, value: sums.get(day) || 0 });
    }
    return { unit, list, most: Math.max(0, ...list.map((d) => d.value)) };
  }

  // ---------------------------------------------------------------- attempts at one task
  const ATTEMPT_ENDS = { end_turn: 'Done', budget: 'Stopped at its limit', interrupted: 'Stopped', error: 'Ended with an error', stuck: 'Went in circles', paused: 'Stopped after refused calls', shutdown: 'Interrupted by a restart' };
  /** What an attempt does or how it ended. The class is that of a session's state. */
  function attemptState(a) {
    if (a.problem) return { cls: 'bad', text: `Did not begin: ${a.problem}` };
    if (a.session.state === 'waiting') return { cls: 'waiting', text: 'Waiting for you' };
    if (a.session.state === 'running') return { cls: 'running', text: 'Working' };
    const e = a.result?.ended;
    return { cls: e && e !== 'end_turn' ? 'bad' : 'idle', text: e ? (Object.hasOwn(ATTEMPT_ENDS, e) ? ATTEMPT_ENDS[e] : `Ended: ${e}`) : 'Did not begin' };
  }
  const fileDid = (f, other) => ({ create: other ? 'only here' : 'new', replace: other ? 'differs' : 'changed', remove: other ? 'only in the other' : 'removed' })[f.action] || 'changed';
  const changedLines = (files) => files.reduce((n, f) => ({ plus: n.plus + (f.added || 0), minus: n.minus + (f.removed || 0) }), { plus: 0, minus: 0 });
  /** A check in a word or two. One that failed before the changes says so. */
  const checkWord = (c) => (({ passed: 'passed', failed: 'failed', timeout: 'took too long', refused: 'not allowed', cancelled: 'stopped', error: 'could not run' })[c.outcome] || String(c.outcome)) + (c.failed_before && c.outcome !== 'passed' ? ', as before the changes' : '');
  /** Its cost. What nobody knows the price of is said, so that no attempt looks cheaper than it was. */
  function attemptCost(r, dollars) {
    const c = r.figures.usage.cost_usd;
    if (c === undefined || c === null) return r.unpriced || r.figures.turns ? 'not known' : '$0.00';
    return dollars(c) + (r.unpriced ? ` and ${r.unpriced} ${r.unpriced === 1 ? 'call' : 'calls'} at an unknown price` : '');
  }

  // ---------------------------------------------------------------- sound
  const RATE = 16000;
  /** What a microphone gave, as one WAV file with the 16,000 samples a second that speech models want. Each new
   *  sample is the middle of the old ones it stands for, so high notes do not come back as low ones. */
  function wav(parts, rate) {
    const len = parts.reduce((n, p) => n + p.length, 0), all = new Float32Array(len), step = Math.max(1, rate / RATE), out = Math.floor(len / step);
    let at = 0, loud = 0;
    for (const p of parts) { all.set(p, at); at += p.length; }
    const bytes = new Uint8Array(44 + out * 2), v = new DataView(bytes.buffer), text = (i, s) => [...s].forEach((c, k) => { bytes[i + k] = c.charCodeAt(0); });
    text(0, 'RIFF'); v.setUint32(4, 36 + out * 2, true); text(8, 'WAVEfmt '); v.setUint32(16, 16, true); v.setUint16(20, 1, true); v.setUint16(22, 1, true);
    const real = Math.round(rate / step);
    v.setUint32(24, real, true); v.setUint32(28, real * 2, true); v.setUint16(32, 2, true); v.setUint16(34, 16, true); text(36, 'data'); v.setUint32(40, out * 2, true);
    for (let i = 0; i < out; i++) {
      const from = Math.floor(i * step), to = Math.min(len, Math.max(from + 1, Math.floor((i + 1) * step)));
      let sum = 0;
      for (let k = from; k < to; k++) sum += all[k];
      const x = Math.max(-1, Math.min(1, sum / (to - from)));
      loud = Math.max(loud, Math.abs(x));
      v.setInt16(44 + i * 2, Math.round(x * 32767), true);
    }
    const seconds = out / real;
    return { bytes, seconds, zero: loud === 0, quiet: loud < 0.003 || seconds < 0.3 };
  }
  function base64(bytes) {
    let s = '';
    for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
    return btoa(s);
  }

  /** An MCP server of a session ended or runs again. */
  function serverNote(c) {
    if (!c) return null;
    if (c.state === 'back') return { text: `MCP server ${c.name} runs again`, look: 'loud' };
    return { text: `MCP server ${c.name} ended and ${c.restarting ? 'is started again' : 'stays off until it is used'}${c.reason ? `: ${c.reason}` : ''}`, look: 'bad' };
  }

  /** A change to a plugin or hook: what was done, and what it can do. */
  function changeText(c) {
    const approved = { hook: 'Hook on', mcp_server: 'MCP server' }[c.kind];
    const did = approved ? `${approved} ${c.name} ${c.action === 'revoked' ? 'no longer approved' : c.action}` : `Plugin ${c.name}${c.version ? ` ${c.version}` : ''} ${c.action}`;
    const can = [['Runs', 'exec'], ['Contacts', 'network'], ['Reads files in', 'fs_read'], ['Changes files in', 'fs_write']].filter(([, k]) => c.capabilities[k]?.length).map(([w, k]) => `${w} ${c.capabilities[k].join(', ')}.`);
    return { did, by: c.by === 'user' ? c.user : `client ${c.by}`, can: can.join(' ') };
  }

  /** A rule in one line, such as `command:cargo test`. */
  const ruleText = (r) => `${r.match}:${{ command: () => [r.program, ...(r.args || [])].join(' '), mcp: () => `${r.server}/${r.tool}`, tool: () => r.tool, host: () => r.host }[r.match]?.() ?? r.path}`;

  /** The rules of a text with one in each line. Those that were there stay as they are, with all they say. */
  function rulesOf(text, old, others = []) {
    const rules = [], taken = new Set([...old, ...others].map((r) => r.id));
    for (const line of text.split('\n').map((l) => l.trim()).filter(Boolean)) {
      const same = old.find((r) => ruleText(r) === line && !rules.includes(r));
      if (same) { rules.push(same); continue; }
      const kind = line.slice(0, Math.max(0, line.indexOf(':'))), what = line.slice(kind.length + 1).trim(), words = what.split(/\s+/);
      const rest = { command: { program: words[0], args: words.slice(1) }, tool: { tool: what }, host: { host: what }, path: { path: what }, read: { path: what }, write: { path: what } };
      if (!what || !Object.hasOwn(rest, kind)) throw new Error(`“${line}” is not a rule. Write one like command:cargo test or read:workspace/*.env.`);
      let n = 1;
      while (taken.has(`session.${n}`)) n++;
      taken.add(`session.${n}`);
      rules.push({ id: `session.${n}`, match: kind, ...rest[kind] });
    }
    return rules;
  }

  return {
    ruleText, rulesOf, serverNote, changeText, wav, base64, attemptState, fileDid, changedLines, checkWord, attemptCost,
    lasted, first, folder, isSub, isWhole, rest, titleOf, lastUsed, lastWork, matches, groupSessions, verbOf, targetOf, OUTCOMES, SOURCES, countDiff, conversation, inSight, workText, FAILED,
    sumUse, byDay, KINDS, spans, nest, pick, sums, contextOf, score, search, modelsFor, typed, commandOf, commandAbout, tree, DAYS, UNITS, two, readWhen, writeWhen, findSettings,
  };
})();
