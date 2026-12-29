"""A short example for each group of functions.

The parts are in docs/sdk-reference.md, and the tests run all of it.
``python groups.py wss://pot.example.com:7341 /work/shop`` runs it against your own service, with a token in
``STEWPOT_TOKEN``. It makes a session, an agent and a schedule, and removes them.
"""

import asyncio
import base64
import os
import sys
from typing import Awaitable, Callable

from stewpot import Extension, Parts, Stewpot, StewpotError, attachment, fold_activity, tool

PDF = (b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n"
       b"3 0 obj\n<< /Type /Page /Contents 4 0 R /Resources << /Font << /F1 << /Subtype /Type1 >> >> >> >>\nendobj\n"
       b"4 0 obj\n<< /Length 25 >>\nstream\nBT /F1 9 Tf (plums) Tj ET\nendstream\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF")


async def groups(client: Stewpot, workspace: str, ask: Callable[[str], Awaitable[bool]]) -> None:
    """``ask`` puts a yes-or-no question to a person."""
    # -- sessions
    session = await client.sessions.create(workspace=workspace, mode="manual", name="greeting")
    turn = await session.run("Say hello")
    print(turn.text)

    # -- approvals
    @session.on_approval
    async def decide(request):
        if request["tool"] != "core.edit":
            return "allow_once" if await ask(request["summary"]) else "reject"
        # What the edit would change, and the state of the file that this is about.
        shown = await session.approvals.preview(request["request_id"])
        return {"decision": "allow_once" if await ask(shown["diff"]) else "reject", "seen": shown["state"]}

    # -- a tool of yours
    @tool(
        name="app.price",
        description="Price of a kilo of fruit",
        input_schema={"type": "object", "properties": {"fruit": {"type": "string"}}, "required": ["fruit"]},
        capabilities={"effect": "read_only"},
    )
    async def price(input, call):
        return {"fruit": input["fruit"], "euros": 3}

    await session.register_tool(price)

    # -- a hook of yours
    def before(call):
        command = call["input"].get("command", "")
        if "rm -r" in command:
            return {"decision": "reject", "reason": "delete files one by one"}
        if command.startswith("git push"):
            return {"decision": "ask", "reason": "this leaves the computer"}
        return None

    def after(call):
        print(call["tool"], call["outcome"])

    await session.add_hook("careful", tools=["core.shell", "app.*"], before=before, after=after)
    # --
    await session.run("Change the greeting, and keep what you learned")
    # -- activity
    activity = fold_activity((await session.read_events())["events"])
    for c in activity.calls:
        print(f"{c.tool}: {c.state} after {c.ms} ms, {c.decided and c.decided['source']}")
    for m in activity.model_calls:
        print(m.model, m.usage["output_tokens"], m.usage.get("cost_usd"))
    for w in activity.waiting:
        print("waits for you:", w.text)
    # -- commands
    for c in (await session.commands.list())["commands"]:
        print(f"/{c['name']} {c.get('hint', '')}: {c['description']}")
    # `session.send("1.4", command="release")` starts one.
    # -- files
    found = await session.files.find("notes")
    file = await session.files.read(path=found["paths"][0])
    print(file.get("content"))
    # -- attachments
    look = await session.run("What does this say?", attachments=[attachment("menu.pdf", PDF)])
    for e in look.events:
        for a in e.get("attachments", []) if e["type"] == "turn.started" else []:
            info, content = await session.attachment(a["id"])
            print(info["name"], len(content))
    # -- review
    changed = (await session.review.get())["files"]
    for f in changed:
        print(f["path"], f.get("diff"))
    await session.review.comment("Is this polite?", path=changed[0]["path"], line=1, side="new", state=changed[0]["state"])
    await session.review.send(text="Please look at my comments.")

    # -- questions
    async def answer(e):
        await session.questions.respond(request_id=e["request_id"], action="accept", content={"size": "large"})

    # --
    try:
        await answer({"request_id": "none"})
    except StewpotError:
        pass
    # -- tasks
    for task in (await session.tasks.list())["tasks"]:
        if task["state"] == "working":
            await session.tasks.cancel(task["task_id"])
    # Three subagents at once, without a model that decides it. The result is in the scratchpad when the task is done.
    await session.tasks.start_team(pattern="fan_out", tasks=["Check the tests", "Check the docs", "Check the licences"])
    # -- timers
    for timer in (await session.timers.list())["timers"]:
        print(timer["fires_at"], timer["note"])
        await session.timers.cancel(timer["timer_id"])
    # -- context
    for p in (await session.context.get())["parts"]:
        print(p["kind"], p.get("name"), p["tokens"])
    # -- scratch
    notes = await session.scratch.read("notes.md")
    print(notes["content"])
    # -- tools
    for t in (await session.tools.list())["tools"]:
        print(t["name"], t["capabilities"]["effect"])
    # -- policy
    why = await session.policy.explain(tool="core.read", input={"path": ".env"})
    print(why["decision"], why["reason"])
    tried = await session.policy.simulate(allow=[{"id": "reads", "match": "tool", "tool": "core.read"}])
    print(tried["changed"], "of", tried["calls"], "earlier calls would end differently")
    # -- config
    loaded = await session.config.explain()
    print(len(loaded["items"]), "rules, skills and servers loaded,", len(loaded["skipped"]), "not")
    # -- copies
    own = await client.sessions.create(workspace=workspace, own_copy=True)
    copy_id = own.info["copy"]["copy_id"]
    changes = (await client.copies.diff(copy_id))["changes"]
    # Bring the changes back, and drop the copy.
    if changes and await ask(f"Take over {len(changes)} files?"):
        await client.copies.apply(copy_id)
    await own.close()
    await client.copies.discard(copy_id, unmerged=True)
    # -- snapshots
    kept = await client.snapshots.create(workspace=workspace, name="before the move")
    # Later: what going back would change. The present is kept too, so going back can be undone.
    changes = (await client.snapshots.diff(kept["snapshot_id"]))["changes"]
    if changes and await ask(f"Go back? {len(changes)} files change."):
        print("undo with", (await client.snapshots.restore(kept["snapshot_id"])).get("undo"))
    await client.snapshots.delete(kept["snapshot_id"])
    # -- artifacts
    for a in (await client.artifacts.list(workspace=workspace))["artifacts"]:
        page = await client.artifacts.read(a["id"])
        print(a["title"], base64.b64decode(page["content"]).decode())
    # -- memory
    for m in (await client.memory.list(workspace, query="greeting"))["entries"]:
        await client.memory.erase(workspace=workspace, scope=m["scope"], id=m["id"])
    # -- agents
    await client.agents.create(name="gardener", description="looks after the plums", session={"workspace": workspace}, daily={"max_tokens": 100_000})
    for member in (await client.agents.team())["members"]:
        print(f"{member['name']}: {member['activity']}")
    await client.agents.delete("gardener")
    # -- messages
    await client.messages.send(to=session.id, text="The plums are ripe.")
    # -- shared_tasks
    todo = await client.shared_tasks.add(workspace=workspace, title="Pick the plums", details="The ripe ones.")
    await client.shared_tasks.remove(todo["id"])
    # -- boards
    await client.boards.set(workspace, slots=1)
    task = await client.shared_tasks.add(workspace=workspace, title="Water the plums", details="All three trees.", queue=True)
    for t in (await client.boards.get(workspace))["tasks"]:
        print(t["title"], t["column"], t.get("why"))
    await client.boards.move_task(id=task["id"], to="done")
    # -- schedules
    await client.schedules.create(name="nightly", when="cron:0 7 * * *", time_zone="Europe/Berlin", prompt="Look for dead links.", workspace=workspace)
    await client.schedules.pause("nightly")
    for s in (await client.schedules.list())["schedules"]:
        print(s["spec"]["name"], s.get("next_fire"), len(s.get("history", [])))
    await client.schedules.delete("nightly")
    # -- notifications
    for n in (await client.notifications.list())["notifications"]:
        print(n["created_at"], n["message"])
    # -- inbox
    items = (await client.inbox.list())["items"]
    for i in items:
        print(i["kind"], i["session"].get("title"), i.get("approvals", 0) + i.get("questions", 0))
    await client.inbox.seen(sessions=[i["session"]["session_id"] for i in items])
    # -- dictation
    speech = await client.dictation.get()
    print(speech.get("why") or f"The sound goes to {speech['to']}, through {speech.get('computer')}")
    if not speech.get("why"):
        with open("note.wav", "rb") as f:
            data = base64.b64encode(f.read()).decode()
        print((await client.dictation.transcribe(data=data, to=speech["to"]))["text"])
    # -- usage
    for r in (await client.usage.get(workspace=workspace))["rows"]:
        print(r["day"], r["model"], r.get("purpose"), r["usage"]["output_tokens"], r["usage"].get("cost_usd"))
    # -- models
    models = await client.models.list()
    print(models.get("default"), [m["model"] for m in models["models"]])
    # -- masking
    hidden = await client.masking.check(text="Write to anna@plums.org", masking={"kinds": {"email": "hide"}})
    print(hidden["text"])
    # -- guardrails
    rules = {"rule": [{"name": "no-prices", "at": ["answer"], "words": ["price"], "then": "refuse"}]}
    tried = await client.guardrails.check(text="The price is secret", at="answer", guardrails=rules)
    print(tried["tried"])
    # -- mcp
    for server in (await client.mcp.list())["servers"]:
        print(server["name"], server["state"])
    # -- external_agents
    print([a["name"] for a in (await client.external_agents.list())["agents"] if a["enabled"]])
    # -- changes
    for change in (await client.changes.list(limit=20))["changes"]:
        print(change["ts"], change["user"], change["action"], change["kind"], change["name"], change["hash"])
    # -- plugins
    for plugin in (await client.plugins.list())["plugins"]:
        print(plugin["name"], plugin["enabled"], plugin["does"], plugin.get("problem"))
    # -- panels
    for p in (await client.panels.list())["panels"]:
        shown = await client.panels.show(plugin=p["plugin"], name=p["name"])
        print(p["title"], "from the plugin", p["plugin"], [b["text"] if b["type"] == "text" else b["type"] for b in shown.get("blocks", [])])
    # -- telemetry
    for to in (await client.telemetry.get())["to"]:
        print(to["host"], to["signals"], to.get("content"))
    # -- settings
    for setting in (await client.settings.list(workspace=workspace))["changeable"]:
        print(setting["key"], setting["now"], setting["from"])
    # -- themes
    themes = (await client.themes.list())["themes"]
    look = await client.themes.get(themes[0]["id"])
    print(f"{look['theme']['name']} is {look['theme']['base']}: {look['colors']['text']} on {look['colors']['ground']}")
    # -- flags
    print([f["name"] for f in (await client.flags.list())["flags"] if f["stage"] == "experimental"])
    # -- untrusted
    marked = (await client.untrusted.list(workspace=workspace))["files"]
    if marked and await ask(f"Trust {', '.join(marked)}?"):
        await client.untrusted.forget(workspace, files=marked)
    # -- attempts
    usual = models["default"]
    started = await client.attempts.start(session={"workspace": workspace}, text="Say hello", attempts=[{"model": usual}, {"model": usual}])
    for a in (await client.attempts.get(started["attempts_id"]))["attempts"]:
        session_id = a["session"]["session_id"]
        differs = await client.attempts.diff(attempts_id=started["attempts_id"], session_id=session_id)
        print(f"attempt {a['nth']} with {a['model']}: {len(differs['files'])} files changed")
        # `client.copies.apply` would bring its changes back. Here all of them go.
        await client.sessions.close(session_id)
        await client.copies.discard(a["session"]["copy"]["copy_id"], unmerged=True)
    # -- evaluations
    test = await session.evaluations.add_task(name="says-hello", checks=[{"command": "test ! -e hello.tmp"}])
    plan = await client.evaluations.start(tasks=[test["name"]], models=[usual], attempts=5, preview=True)
    print(f"{plan['runs']} runs, at most ${plan['max_cost_usd']}")
    # Without `preview` it begins, and `client.evaluations.get(run)` has the results so far.
    await client.evaluations.delete(task=test["name"])
    # --
    await session.interrupt()
    await session.delete()


async def sum_up(messages) -> str:
    return f"{len(messages)} messages about fruit"


async def serves(client: Stewpot, workspace: str, ask, keeper) -> None:
    """What a connected program serves. The tests of the parts run the same with a model."""
    # -- models, memory and a reviewer
    parts = Parts()

    @parts.provider("mine", models=["small"])
    async def answer(request, stream):
        return await ask(request, stream)

    @parts.reviewer("careful")
    def judge(review):
        if review["proposed_action"]["effect"] == "read_only":
            return "allow"
        return "escalate", "it changes something"

    @parts.summarizer("short")
    async def shorter(conversation):
        return await sum_up(conversation["messages"])

    parts.memory("shelf", keeper)
    await client.serve(parts)
    named = {"memory": "shelf", "reviewer": "careful", "summarizer": "short"}
    await client.sessions.create(workspace=workspace, mode="auto", model="client.mine/small", **named)
    # --


def program() -> None:
    """The program of a plugin. Stewpot starts it, so it is not run from here."""
    # -- the program of a plugin
    pot = Extension()

    @pot.command("status")
    async def status(call):
        return f"Look at the release {call.text} and say what is missing."

    asyncio.run(pot.run())
    # --


async def tell(pot: Extension) -> None:
    # -- programs
    # For the program of a plugin alone, inside of what it serves. `Extension` answers and streams by itself.
    await pot.call("program/notify", {"message": "Version 1.4 is out"})
    # --


async def main() -> None:
    async def no(what: str) -> bool:
        return False

    client = await Stewpot.connect(sys.argv[1], os.environ["STEWPOT_TOKEN"])
    try:
        await groups(client, sys.argv[2] if len(sys.argv) > 2 else os.getcwd(), no)
    finally:
        await client.close()


if __name__ == "__main__":
    asyncio.run(main())
