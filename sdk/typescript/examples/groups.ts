// A short example for each group of functions. The parts are in docs/sdk-reference.md, and the tests run all of it.
// `node examples/dist/groups.js wss://pot.example.com:7341 /work/shop` runs it against your own service, with a
// token in STEWPOT_TOKEN. It makes a session, an agent and a schedule, and removes them.
import { readFileSync } from "node:fs";
import { Extension, Parts, Stewpot, attachment, foldActivity, type EventQuestionRequested, type MemoryKeeper, type Message, type ModelHandler } from "@stewpot/sdk";

/** `ask` puts a yes-or-no question to a person. */
export async function groups(client: Stewpot, workspace: string, ask: (what: string) => Promise<boolean>): Promise<void> {
  // -- sessions
  const session = await client.sessions.create({ workspace, mode: "manual", name: "greeting" });
  const turn = await session.run("Say hello");
  console.log(turn.text);
  // -- approvals
  session.onApproval(async (request) => {
    // What an edit would change, and the state of the file that this is about.
    const shown = request.tool === "core.edit" ? await session.approvals.preview(request.request_id) : undefined;
    const yes = await ask(shown?.diff ?? request.summary);
    return { decision: yes ? "allow_once" : "reject", seen: shown?.state };
  });
  // -- a tool of yours
  await session.registerTool<{ fruit: string }>({
    name: "app.price",
    description: "Price of a kilo of fruit",
    inputSchema: { type: "object", properties: { fruit: { type: "string" } }, required: ["fruit"] },
    capabilities: { effect: "read_only" },
    handler: ({ fruit }) => ({ fruit, euros: 3 }),
  });
  // -- a hook of yours
  await session.addHook({
    name: "careful",
    tools: ["core.shell", "app.*"],
    before: (call) => {
      const { command = "" } = call.input as { command?: string };
      if (command.includes("rm -r")) return { decision: "reject", reason: "delete files one by one" };
      if (command.startsWith("git push")) return { decision: "ask", reason: "this leaves the computer" };
      return "continue";
    },
    after: (call) => console.log(call.tool, call.outcome),
  });
  // --
  await session.run("Change the greeting, and keep what you learned");
  // -- activity
  const activity = foldActivity((await session.readEvents()).events);
  for (const c of activity.calls) console.log(`${c.tool}: ${c.state} after ${c.ms} ms, ${c.decided?.source}`);
  for (const m of activity.modelCalls) console.log(m.model, m.usage.output_tokens, m.usage.cost_usd);
  for (const w of activity.waiting) console.log("waits for you:", w.text);
  // -- commands
  for (const c of (await session.commands.list()).commands) console.log(`/${c.name} ${c.hint ?? ""}: ${c.description}`);
  // `client.sessions.send({ session_id, command: "release", text: "1.4" })` starts one.
  // -- files
  const { paths } = await session.files.find("notes");
  const file = await session.files.read({ path: paths[0]! });
  console.log(file.content);
  // -- attachments
  const look = await session.run("What does this say?", { attachments: [attachment("menu.pdf", pdf)] });
  for (const e of look.events) {
    if (e.type === "turn.started") for (const a of e.attachments ?? []) console.log((await session.attachment(a.id)).content.length);
  }
  // -- review
  const { files } = await session.review.get();
  for (const file of files) console.log(file.path, file.diff);
  await session.review.comment({ path: files[0]!.path, line: 1, side: "new", state: files[0]!.state, text: "Is this polite?" });
  await session.review.send({ text: "Please look at my comments." });
  // -- questions
  const answer = (e: EventQuestionRequested) =>
    session.questions.respond({ request_id: e.request_id, action: "accept", content: { size: "large" } });
  // --
  await answer({ request_id: "none" } as EventQuestionRequested).catch(() => undefined);
  // -- tasks
  for (const task of (await session.tasks.list()).tasks) {
    if (task.state === "working") await session.tasks.cancel(task.task_id);
  // Three subagents at once, without a model that decides it. The result is in the scratchpad when the task is done.
  await session.tasks.startTeam({ pattern: "fan_out", tasks: ["Check the tests", "Check the docs", "Check the licences"] });
  }
  // -- timers
  for (const timer of (await session.timers.list()).timers) {
    console.log(timer.fires_at, timer.note);
    await session.timers.cancel(timer.timer_id);
  }
  // -- context
  const context = await session.context.get();
  for (const p of context.parts) console.log(p.kind, p.name, p.tokens);
  // -- scratch
  const notes = await session.scratch.read("notes.md");
  console.log(notes.content);
  // -- tools
  const { tools } = await session.tools.list();
  console.log(tools.map((t) => `${t.name}: ${t.capabilities.effect}`));
  // -- policy
  const why = await session.policy.explain({ tool: "core.read", input: { path: ".env" } });
  console.log(why.decision, why.reason);
  const other = await session.policy.simulate({ allow: [{ id: "reads", match: "tool", tool: "core.read" }] });
  console.log(`${other.changed} of ${other.calls} earlier calls would end differently`);
  // -- config
  const { items, skipped } = await session.config.explain();
  console.log(`${items.length} rules, skills and servers loaded, ${skipped.length} not`);
  // -- copies
  const own = await client.sessions.create({ workspace, own_copy: true });
  const { changes, copy } = await client.copies.diff(own.info.copy!.copy_id);
  // Bring the changes back, and drop the copy.
  if (changes.length && (await ask(`Take over ${changes.length} files?`))) await client.copies.apply(copy.copy_id);
  await own.close();
  await client.copies.discard({ copy_id: copy.copy_id, unmerged: true });
  // -- snapshots
  const kept = await client.snapshots.create({ workspace, name: "before the move" });
  // Later: what going back would change. The present is kept too, so going back can be undone.
  const back = (await client.snapshots.diff(kept.snapshot_id)).changes;
  if (back.length && (await ask(`Go back? ${back.length} files change.`))) console.log("undo with", (await client.snapshots.restore(kept.snapshot_id)).undo);
  await client.snapshots.delete(kept.snapshot_id);
  // -- artifacts
  const { artifacts } = await client.artifacts.list({ workspace });
  for (const a of artifacts) {
    const page = await client.artifacts.read(a.id);
    console.log(a.title, atob(page.content));
  }
  // -- memory
  const { entries } = await client.memory.list({ workspace, query: "greeting" });
  for (const e of entries) await client.memory.erase({ workspace, scope: e.scope, id: e.id });
  // -- agents
  await client.agents.create({ name: "gardener", description: "looks after the plums", session: { workspace }, daily: { max_tokens: 100_000 } });
  const { members } = await client.agents.team();
  console.log(members.map((m) => `${m.name}: ${m.activity}`));
  await client.agents.delete("gardener");
  // -- messages
  await client.messages.send({ to: session.id, text: "The plums are ripe." });
  // -- shared_tasks
  const todo = await client.sharedTasks.add({ workspace, title: "Pick the plums", details: "The ripe ones." });
  await client.sharedTasks.remove(todo.id);
  // -- boards
  await client.boards.set({ workspace, slots: 1 });
  const next = await client.sharedTasks.add({ workspace, title: "Water the plums", details: "All three trees.", queue: true });
  for (const t of (await client.boards.get({ workspace })).tasks) console.log(t.title, t.column, t.why);
  await client.boards.moveTask({ id: next.id, to: "done" });
  // -- schedules
  await client.schedules.create({ name: "nightly", when: "cron:0 7 * * *", time_zone: "Europe/Berlin", prompt: "Look for dead links.", workspace });
  await client.schedules.pause("nightly");
  for (const s of (await client.schedules.list()).schedules) console.log(s.spec.name, s.next_fire, s.history?.length);
  await client.schedules.delete("nightly");
  // -- notifications
  const { notifications } = await client.notifications.list();
  for (const n of notifications) console.log(n.created_at, n.message);
  // -- inbox
  const inbox = (await client.inbox.list()).items;
  for (const i of inbox) console.log(i.kind, i.session.title, i.reason ?? "waits for you");
  await client.inbox.seen({ sessions: inbox.map((i) => i.session.session_id) });
  // -- dictation
  const speech = await client.dictation.get();
  console.log(speech.why ?? `The sound goes to ${speech.to}, through ${speech.computer}`);
  if (!speech.why) console.log((await client.dictation.transcribe({ data: readFileSync("note.wav").toString("base64"), to: speech.to })).text);
  // -- usage
  const used = await client.usage.get({ workspace });
  for (const r of used.rows) console.log(r.day, r.model, r.purpose, r.usage.output_tokens, r.usage.cost_usd);
  // -- models
  const { models, default: usual } = await client.models.list();
  console.log(usual, models.map((m) => m.model));
  // -- masking
  const hidden = await client.masking.check({ text: "Write to anna@plums.org", masking: { kinds: { email: "hide" } } });
  console.log(hidden.text);
  // -- guardrails
  const guardrails = { rule: [{ name: "no-prices", at: ["answer" as const], words: ["price"], then: "refuse" as const }] };
  const tried = await client.guardrails.check({ text: "The price is secret", at: "answer", guardrails });
  console.log(tried.tried);
  // -- mcp
  for (const server of (await client.mcp.list()).servers) console.log(server.name, server.state);
  // -- external_agents
  const { agents } = await client.externalAgents.list();
  console.log(agents.filter((a) => a.enabled).map((a) => a.name));
  // -- changes
  for (const c of (await client.changes.list({ limit: 20 })).changes) console.log(c.ts, c.user, c.action, c.kind, c.name, c.hash);
  // -- plugins
  for (const p of (await client.plugins.list()).plugins) console.log(p.name, p.enabled, p.does, p.problem);
  // -- panels
  for (const p of (await client.panels.list()).panels) {
    const { blocks = [] } = await client.panels.show({ plugin: p.plugin, name: p.name });
    console.log(`${p.title}, from the plugin ${p.plugin}:`, blocks.map((b) => (b.type === "text" ? b.text : b.type)));
  }
  // -- telemetry
  for (const to of (await client.telemetry.get()).to) console.log(to.host, to.signals, to.content);
  // -- settings
  const settings = await client.settings.list({ workspace });
  for (const s of settings.changeable) console.log(s.key, s.now, s.from);
  // -- themes
  const { themes } = await client.themes.list();
  const { theme, colors } = await client.themes.get(themes[0].id);
  console.log(`${theme.name} is ${theme.base}: ${colors.text} on ${colors.ground}`);
  // -- flags
  const { flags } = await client.flags.list();
  console.log(flags.filter((f) => f.stage === "experimental").map((f) => f.name));
  // -- untrusted
  const { files: marked } = await client.untrusted.list({ workspace });
  if (marked.length && (await ask(`Trust ${marked.join(", ")}?`))) await client.untrusted.forget({ workspace, files: marked });
  // -- attempts
  const { attempts_id } = await client.attempts.start({ session: { workspace }, text: "Say hello", attempts: [{ model: usual! }, { model: usual! }] });
  for (const a of (await client.attempts.get(attempts_id)).attempts) {
    const { files } = await client.attempts.diff({ attempts_id, session_id: a.session.session_id });
    console.log(`attempt ${a.nth} with ${a.model}: ${files.length} files changed`);
    // `client.copies.apply` would bring its changes back. Here all of them go.
    await client.sessions.close(a.session.session_id);
    await client.copies.discard({ copy_id: a.session.copy!.copy_id, unmerged: true });
  }
  // -- evaluations
  const test = await session.evaluations.addTask({ name: "says-hello", checks: [{ command: "test ! -e hello.tmp" }] });
  const plan = await client.evaluations.start({ tasks: [test.name], models: [usual!], attempts: 5, preview: true });
  console.log(`${plan.runs} runs, at most $${plan.max_cost_usd}`);
  // Without `preview` it begins, and `client.evaluations.get(run)` has the results so far.
  await client.evaluations.delete({ task: test.name });
  // --
  await session.interrupt();
  await session.delete();
}

const sumUp = (messages: Message[]) => `${messages.length} messages about fruit`;

/** What a connected program serves. The tests of the parts run the same with a model. */
export async function serves(client: Stewpot, workspace: string, ask: ModelHandler, keeper: MemoryKeeper): Promise<void> {
  // -- models, memory and a reviewer
  const parts = new Parts()
    .provider("mine", async (request, stream) => ask(request, stream), { models: ["small"] })
    .memory("shelf", keeper)
    .summarizer("short", (conversation) => sumUp(conversation.messages))
    .reviewer("careful", ({ proposed_action }) =>
      proposed_action.effect === "read_only" ? { verdict: "allow" } : { verdict: "escalate", reason: "it changes something" });
  await client.serve(parts);
  await client.sessions.create({ workspace, mode: "auto", model: "client.mine/small", memory: "shelf", reviewer: "careful", summarizer: "short" });
  // --
}

/** The program of a plugin. Stewpot starts it, so it is not run from here. */
export async function program(): Promise<void> {
  // -- the program of a plugin
  const pot = new Extension();
  pot.command("status", async ({ text }) => `Look at the release ${text} and say what is missing.`);
  await pot.run();
  // --
}

export async function tell(pot: Extension): Promise<void> {
  // -- programs
  // For the program of a plugin alone, inside of what it serves. `Extension` answers and streams by itself.
  await pot.call("program/notify", { message: "Version 1.4 is out" });
  // --
}

const pdf = Buffer.from(
  "%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n" +
    "3 0 obj\n<< /Type /Page /Contents 4 0 R /Resources << /Font << /F1 << /Subtype /Type1 >> >> >> >>\nendobj\n" +
    "4 0 obj\n<< /Length 25 >>\nstream\nBT /F1 9 Tf (plums) Tj ET\nendstream\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF",
);

if (process.argv[2]?.startsWith("ws")) {
  const client = await Stewpot.connect(process.argv[2], process.env.STEWPOT_TOKEN ?? "");
  await groups(client, process.argv[3] ?? process.cwd(), async () => false);
  await client.close();
}
