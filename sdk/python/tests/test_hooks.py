"""Hooks that run in this program, against the real engine with the fake model (SDK-5). TypeScript and Rust run the same."""

import asyncio
import json
import unittest
from pathlib import Path

from stewpot import StewpotError
from test_reconnect import BINARY, Pot, websockets

GIVEN = json.loads((Path(__file__).resolve().parents[2] / "conformance" / "hooks.json").read_text())


@unittest.skipUnless(websockets and BINARY.exists(), "needs the core binary and the websockets package")
class Hooks(Pot):
    async def session(self):
        client = await self.connect()
        for name, text in GIVEN["files"].items():
            (self.ws / name).write_text(text)
        return await client.sessions.create(workspace=str(self.ws), acknowledge_no_sandbox=True, allow=GIVEN["allow"], deny=GIVEN["deny"])

    async def test_functions_of_a_program_decide_before_calls_and_are_told_after_them(self):
        await self.pot(GIVEN["model"])
        session = await self.session()
        reasons, asked, told = [], [], []

        @session.on_approval
        def no(request):
            reasons.append(request["reason"])
            return "reject"

        async def before(call, s):
            assert s is session
            asked.append(call["input"]["path"])
            says = dict(GIVEN["says"][call["input"]["path"]])
            if says.get("fail"):
                raise RuntimeError("a secret of this program")
            if says.get("stay_away"):
                self.relay.cut()
                while "lost" not in self.links:
                    await asyncio.sleep(0.01)
                return None
            return says

        def after(call):
            told.append([call["input"]["path"], call["outcome"], call["output"]])
            raise RuntimeError("nobody minds")

        await session.add_hook("guard", tools=["core.r*"], timeout_ms=20_000, before=before, after=after)
        with self.assertLogs("stewpot", "ERROR"):
            r = await session.run("read them")
            for _ in range(500):
                if len(told) >= len(GIVEN["told"]):
                    break
                await asyncio.sleep(0.01)
        self.assertEqual(r.text, "Done.")
        ended = [e for e in r.events if e["type"] == "tool.finished"]
        self.assertEqual([e["outcome"] for e in ended], [o[0] for o in GIVEN["outcomes"]])
        for e, (_, text) in zip(ended, GIVEN["outcomes"]):
            self.assertIn(text, e["output"])
        self.assertNotIn("a secret of this program", json.dumps(r.events))
        self.assertEqual(asked, GIVEN["asked"])
        self.assertEqual(len(reasons), 1)
        self.assertIn("look twice", reasons[0])
        # The first may have ended while the connection was away.
        self.assertEqual(told[-1][:2], GIVEN["told"][-1][:2])
        self.assertIn(GIVEN["told"][-1][2], told[-1][2])

        await session.remove_hook("guard")
        free = await session.run("again")
        self.assertTrue(any(e["type"] == "tool.finished" and e["outcome"] == "ok" for e in free.events))
        self.assertEqual(len(asked), len(GIVEN["asked"]))

    async def test_an_answer_that_is_none_and_a_hook_without_its_program_refuse_the_call(self):
        def read(id):
            return {"tool_calls": [{"id": id, "name": "core.read", "input": {"path": "a.txt"}}]}

        await self.pot([read("c1"), {"text": "one"}, read("c2"), {"text": "two"}, read("c3"), {"text": "three"}])
        session = await self.session()
        await session.add_hook("guard", timeout_ms=500, before=lambda call: "yes")
        with self.assertRaises(StewpotError) as bad:
            await session.add_hook("guard")
        self.assertEqual(bad.exception.code, "invalid_params")
        with self.assertLogs("stewpot", "ERROR"):
            r = await session.run("go")
        self.assertEqual([e["outcome"] for e in r.events if e["type"] == "tool.finished"], ["rejected"])
        # Another program has the session now, and does not know of the hook.
        await session.close()
        again = await self.client.sessions.resume(session.id)
        r = await again.run("go")
        self.assertEqual([e["outcome"] for e in r.events if e["type"] == "tool.finished"], ["rejected"])
        self.assertTrue(any(e["type"] == "hook.ran" and e["outcome"] == "failed" and "no answer" in e["message"] for e in r.events))
        # Two programs with a hook of the same name: only the later one is asked.
        asked = []
        await again.add_hook("guard", before=lambda call: asked.append(call))
        self.addAsyncCleanup(self.client.close)
        theirs = await (await self.connect()).sessions.resume(session.id)

        async def slow(call):
            await asyncio.sleep(0.2)
            return {"decision": "reject", "reason": "the later one"}

        await theirs.add_hook("guard", before=slow)
        r = await again.run("go")
        self.assertIn("the later one", next(e["output"] for e in r.events if e["type"] == "tool.finished"))
        self.assertEqual(asked, [])
