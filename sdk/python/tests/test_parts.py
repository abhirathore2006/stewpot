"""Models, memory, a reviewer and summaries of this program, against the real engine (SDK-8, CTX-2). TypeScript and Rust run the same."""

import asyncio
import unittest

from stewpot import Parts, StewpotError
from test_reconnect import BINARY, Pot, websockets


class Shelf:
    def list(self, spaces):
        return [{"space": s, "id": "m1", "text": "likes plums", "origin": "", "created_at": ""} for s in spaces if s.endswith("/user")]

    def search(self, spaces, query, limit):
        return self.list(spaces)[:limit]

    def write(self, entry):
        raise RuntimeError("the shelf is full")

    async def delete(self, space, id):
        return False


@unittest.skipUnless(websockets and BINARY.exists(), "needs the core binary and the websockets package")
class ServedParts(Pot):
    async def test_a_session_uses_the_models_memory_and_reviewer_of_a_program(self):
        await self.pot([])
        client = await self.connect()
        parts, seen, judged = Parts(), [], []

        @parts.provider("mine", models=["small"], pictures=True)
        async def answer(request, stream):
            seen.append(request)
            if len(seen) == 1:
                # Its answer is lost. It is asked again when the client is back.
                self.relay.cut()
                await asyncio.sleep(60)
            if len(request["messages"]) == 1:
                call = {"type": "tool_use", "id": "c1", "name": "core__shell", "input": {"command": "echo soup > made"}}
                return {"message": {"role": "assistant", "content": [call]}, "stop_reason": "tool_use"}
            await stream.text("Done.")
            return "Done."

        @parts.reviewer("careful")
        def judge(review):
            judged.append((review["user_requests"], review["proposed_action"]["tool"]))
            return "reject", "not in my kitchen"

        @parts.summarizer("short")
        def sum_up(conversation):
            return f"IN MY WORDS, {len(conversation['messages'])}"

        parts.memory("shelf", Shelf())
        await client.serve(parts)
        self.assertIn("client.mine/small", [m["model"] for m in (await client.models.list())["models"]])
        session = await client.sessions.create(
            workspace=str(self.ws), acknowledge_no_sandbox=True, mode="auto", model="client.mine/small", memory="shelf", reviewer="careful"
        )
        r = await session.run("cook")
        self.assertEqual((r.text, judged), ("Done.", [(["cook"], "core.shell")]))
        self.assertIn("likes plums", str(seen[0]))
        ended = [e for e in r.events if e["type"] == "tool.finished"]
        self.assertTrue(len(ended) == 1 and ended[0]["outcome"] == "rejected" and "not in my kitchen" in ended[0]["output"], ended)
        self.assertFalse((self.ws / "made").exists())
        # They belong to one client, and what is refused changes nothing.
        other = await self.connect()
        self.client = client
        with self.assertRaises(ValueError):
            await other.serve(parts)
        await other.close()
        bad = Parts()
        bad.memory("a/b", Shelf())
        with self.assertRaises(StewpotError) as e:
            await client.serve(bad)
        self.assertEqual(e.exception.code, "invalid_params")
        # What was refused or has a closed client can go to another one.
        other = await self.connect()
        self.client = client
        with self.assertRaises(StewpotError):
            await other.serve(bad)
        good = Parts()
        good.memory("spare", Shelf())
        await other.serve(good)
        with self.assertRaises(ValueError):
            await client.serve(good)
        await other.close()
        third = await self.connect()
        self.client = client
        await third.serve(good)
        await third.close()
        self.assertEqual((await session.run("more")).text, "Done.")
        # A conversation that is too long goes on with the summary of the program.
        (self.dir / "data" / "config.toml").write_text("compact_at = 20000\n")
        long = await client.sessions.create(
            workspace=str(self.ws), acknowledge_no_sandbox=True, mode="dangerous", model="client.mine/small", summarizer="short",
            config_sources=[{"kind": "user"}],
        )
        compacted = [e for e in (await long.run("plum " * 20_000)).events if e["type"] == "context.compacted"][0]
        self.assertEqual((compacted["by"], compacted["summary"][:14]), ("short", "IN MY WORDS, 3"))
        self.assertIn("IN MY WORDS", str(seen[-1]))
        await client.serve(Parts())
        with self.assertRaises(StewpotError):
            await client.sessions.create(workspace=str(self.ws), model="client.mine/small")
