"""The program of a plugin (PLG-15): what it answers, and the same as a real plugin of the real core."""

import asyncio
import contextlib
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

import _support
from _support import ev

from stewpot import Extension, RetryLater, Stewpot, TransportError
from stewpot.testing import MemoryTransport, fake_model_script

BINARY = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", "..", "target", "debug", "stewpot"))
PACKAGE = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "stewpot"))

MAIN = """
import asyncio, sys
sys.path.insert(0, sys.path[0] + "/lib")
from stewpot import Extension

pot = Extension()

print("and this, before it runs")

@pot.command("status")
async def status(call):
    print("this goes to the log")
    sessions = (await pot.call("session/list"))["sessions"]
    return f"Report on {call.text}, {len(sessions)} session, {sessions[0]['session_id'] == call.session_id}"

asyncio.run(pot.run())
"""

MANIFEST = """api_version = 2
name = "acme"
version = "1"
[program]
command = "python3"
args = ["${PLUGIN_ROOT}/main.py"]
api = ["sessions.read"]
[commands.status]
served = true
description = "Shows the state"
"""


def asked(id, name, text):
    return {"jsonrpc": "2.0", "method": "program.asked", "params": {
        "id": id, "part": "command", "name": name, "input": {"text": text}, "session_id": "s1"}}


class ExtensionTests(unittest.IsolatedAsyncioTestCase):
    async def test_hears_which_flags_are_on(self):
        t, said, ready = MemoryTransport(), {}, []

        def answer(m):
            if m["method"] == "program/answer":
                said[m["params"]["id"]] = m["params"]["output"]["text"]
            t.peer.push({"jsonrpc": "2.0", "id": m["id"], "result": {}})

        t.peer.on_message = answer
        pot = Extension(t)

        @pot.command("status")
        async def status(call):
            before = pot.flag("fast")
            await asyncio.sleep(0.02)
            return f"{before} {pot.flag('fast')} {pot.flag('other')}"

        over = asyncio.ensure_future(pot.run(lambda: ready.append(1)))
        while not ready:
            await asyncio.sleep(0.001)
        for i, flags in enumerate([{"fast": True}, {"fast": False}, None]):
            q = asked(str(i), "status", "")
            if flags is not None:
                q["params"]["flags"] = flags
            t.peer.push(q)
        while len(said) < 3:
            await asyncio.sleep(0.001)
        self.assertEqual(said, {"0": "True True False", "1": "False False False", "2": "False False False"})
        self.assertFalse(pot.flag("fast"))
        t.peer.disconnect()
        await over

    async def test_answers_what_it_is_asked(self):
        t = MemoryTransport()
        t.peer.on_message = lambda m: t.peer.push({"jsonrpc": "2.0", "id": m["id"], "result": {"sessions": []}})
        pot, events, ready = Extension(t), [], []
        pot.on_event(lambda e: events.append(e["type"]))

        @pot.command("status")
        async def status(call):
            return f"Report on {call.text} in {call.session_id}"

        @pot.command("broken")
        def broken(call):
            raise ValueError("no soup")

        @pot.tool("page")
        async def page(given):
            return given["url"] + "!"

        pot.hook("careful")(lambda e: {"decision": "reject", "reason": "no"} if e["tool"] == "core.shell" else None)
        pot.guardrail("words")(lambda g: "secret" in g.text and f"a secret in the {g.at}")

        paged = []

        @pot.channel("pager")
        async def pager(n):
            paged.append((n["message"], n["url"]))

        @pot.channel("mute")
        def mute(n):
            raise ValueError("nobody is on duty")

        pot.speech("scribe")(lambda c: f"{c.data!r} of {c.media_type} in {c.language}")

        pot.panel("status")(lambda c: [{"type": "text", "text": f"{c.act} {c.values}"}])
        pot.panel("slow")(lambda c: {"blocks": [], "again_secs": 60})

        with self.assertRaises(TransportError):
            await pot.call("session/list")

        async def begin():
            ready.append(await pot.call("session/list"))

        with contextlib.redirect_stderr(io.StringIO()):
            over = asyncio.ensure_future(pot.run(begin))
            await _support.until(lambda: ready)
            for q in (asked("a", "status", "soup"), asked("b", "broken", ""), asked("c", "other", "")):
                t.peer.push(q)
            for id, part, name, given in (
                ("d", "tool", "page", {"call_id": "c1", "input": {"url": "soup"}}),
                ("e", "hook", "careful", {"tool": "core.shell"}), ("f", "hook", "careful", {"tool": "core.read"}),
                ("g", "guardrail", "words", {"text": "a secret", "at": "request"}), ("h", "guardrail", "words", {"text": "hello", "at": "request"}),
                ("i", "channel", "pager", {"message": "A session finished", "url": "http://x/"}), ("j", "channel", "mute", {"message": "m"}),
                ("k", "speech", "scribe", {"data": "UklGRg==", "media_type": "audio/wav", "language": "en"}),
                ("l", "panel", "status", {}), ("m", "panel", "status", {"act": "go", "values": {"a": "1"}}), ("n", "panel", "slow", {}),
            ):
                t.peer.push({"jsonrpc": "2.0", "method": "program.asked", "params": {"id": id, "part": part, "name": name, "input": given}})
            t.peer.push({"jsonrpc": "2.0", "method": "event", "params": {"event": ev({"type": "turn.started"})}})
            answers = lambda: {m["params"]["id"]: m["params"] for m in t.peer.sent if m["method"] == "program/answer"}
            await _support.until(lambda: len(answers()) == 14 and events)
        self.assertEqual([answers()[i]["output"]["blocks"][0]["text"] for i in "lm"], [" {}", "go {'a': '1'}"])
        self.assertEqual(answers()["n"]["output"], {"blocks": [], "again_secs": 60})
        self.assertEqual(answers()["a"], {"id": "a", "output": {"text": "Report on soup in s1"}})
        self.assertEqual(answers()["b"]["error"], "no soup")
        self.assertIn("does not serve the command other", answers()["c"]["error"])
        self.assertEqual([answers()[i]["output"] for i in "defgh"], [
            {"text": "soup!"}, {"decision": "reject", "reason": "no"}, None, {"found": True, "why": "a secret in the request"}, {"found": False}])
        self.assertEqual((paged, answers()["i"], answers()["j"]["error"]), ([("A session finished", "http://x/")], {"id": "i", "output": None}, "nobody is on duty"))
        self.assertEqual(answers()["k"]["output"], {"text": "b'RIFF' of audio/wav in en"})
        self.assertEqual(events, ["turn.started"])
        t.peer.disconnect()
        await asyncio.wait_for(over, 5)

    async def test_answers_for_a_model_piece_by_piece(self):
        t = MemoryTransport()
        t.peer.on_message = lambda m: t.peer.push({"jsonrpc": "2.0", "id": m["id"], "result": {}})
        pot, left = Extension(t), []

        @pot.provider("own")
        async def own(request, stream):
            if request["model"] == "busy":
                raise RetryLater("too many")
            if request["model"] == "slow":
                try:
                    await asyncio.sleep(60)
                finally:
                    left.append(True)
            await stream.thinking("hm")
            await stream.text("hel")
            return "hello"

        with contextlib.redirect_stderr(io.StringIO()):
            over = asyncio.ensure_future(pot.run())
            for id, model in (("a", "m"), ("b", "busy"), ("c", "slow")):
                t.peer.push({"jsonrpc": "2.0", "method": "program.asked", "params": {"id": id, "part": "provider", "name": "own", "input": {"model": model}}})
            sent = lambda method: [m["params"] for m in t.peer.sent if m["method"] == method]
            await _support.until(lambda: len(sent("program/answer")) == 2)
            t.peer.push({"jsonrpc": "2.0", "method": "program.dropped", "params": {"id": "c"}})
            await _support.until(lambda: left)
        self.assertEqual(sent("program/stream"), [{"id": "a", "thinking": "hm"}, {"id": "a", "text": "hel"}])
        by = {a["id"]: a for a in sent("program/answer")}
        self.assertEqual(by["a"]["output"], {"message": {"role": "assistant", "content": [{"type": "text", "text": "hello"}]}, "stop_reason": "end_turn"})
        self.assertEqual(by["b"], {"id": "b", "error": "too many", "retry": True})
        t.peer.disconnect()
        await asyncio.wait_for(over, 5)
        self.assertNotIn("c", by)

    async def test_keeps_memory_and_takes_telemetry(self):
        t = MemoryTransport()
        t.peer.on_message = lambda m: t.peer.push({"jsonrpc": "2.0", "id": m["id"], "result": {}})
        pot, got = Extension(t), []
        kept = [{"space": "user", "id": "a", "text": "tea", "origin": "agent", "created_at": ""}]

        class Plain:
            def list(self, spaces):
                return [e for e in kept if e["space"] in spaces]

            async def search(self, spaces, query, limit):
                return [e for e in kept if query in e["text"]][:limit]

            def write(self, entry):
                kept.append(entry)

            def delete(self, space, id):
                return id == "a"

        class Full(Plain):
            def undo(self, space, id):
                return True

            async def erase(self, space, id):
                return False

        pot.memory("plain", Plain())
        pot.memory("full", Full())

        @pot.telemetry("tap")
        def tap(signal, body):
            if signal == "logs":
                raise RetryLater("full")
            got.append((signal, body))

        one = {"space": "user", "id": "a"}
        asks = [
            ("memory", "plain", {"op": "list", "spaces": ["user"]}), ("memory", "plain", {"op": "search", "spaces": ["user"], "query": "te", "limit": 0}),
            ("memory", "plain", {"op": "write", "entry": {**kept[0], "id": "b"}}), ("memory", "plain", {"op": "delete", **one}),
            ("memory", "plain", {"op": "erase", **one}), ("memory", "plain", {"op": "undo", **one}),
            ("memory", "full", {"op": "undo", **one}), ("memory", "full", {"op": "erase", **one}),
            ("telemetry", "tap", {"signal": "traces", "body": {}}), ("telemetry", "tap", {"signal": "logs", "body": {}}),
        ]
        with contextlib.redirect_stderr(io.StringIO()):
            over = asyncio.ensure_future(pot.run())
            for i, (part, name, given) in enumerate(asks):
                t.peer.push({"jsonrpc": "2.0", "method": "program.asked", "params": {"id": i, "part": part, "name": name, "input": given}})
            answers = lambda: {m["params"]["id"]: m["params"] for m in t.peer.sent if m["method"] == "program/answer"}
            await _support.until(lambda: len(answers()) == 10)
        by = answers()
        self.assertEqual((by[0]["output"]["entries"][0]["text"], by[1]["output"]["entries"], len(kept)), ("tea", [], 2))
        self.assertEqual([by[i]["output"]["done"] for i in (2, 3, 4, 6, 7)], [True, True, True, True, False])
        self.assertIn("has no undo", by[5]["error"])
        self.assertEqual((got, by[8]["output"], by[9]), ([("traces", {})], None, {"id": 9, "error": "full", "retry": True}))
        t.peer.disconnect()
        await asyncio.wait_for(over, 5)

    @unittest.skipIf(sys.platform == "win32", "programs of plugins need the sandbox")
    @unittest.skipUnless(os.path.exists(BINARY), f"no core binary at {BINARY}")
    async def test_runs_as_a_plugin(self):
        d = os.path.realpath(tempfile.mkdtemp(prefix="stewpot-ext-"))
        at = lambda *p: os.path.join(d, *p)
        os.mkdir(at("ws"))
        shutil.copytree(PACKAGE, at("kit", "lib", "stewpot"), ignore=shutil.ignore_patterns("__pycache__"))
        for name, text in (("main.py", MAIN), ("stewpot-plugin.toml", MANIFEST)):
            with open(at("kit", name), "w") as f:
                f.write(text)
        places = ["--scratch-dir", at("scratch"), "--copies-dir", at("copies")]
        subprocess.run([BINARY, "--data-dir", at("data"), *places, "plugin", "install", "--yes", at("kit")], check=True, capture_output=True)
        client = await Stewpot.spawn(binary=BINARY, fake_model=fake_model_script([{"text": "done"}], dir=d), data_dir=at("data"),
                                     args=places, stderr=subprocess.DEVNULL)
        try:
            session = await client.session.create(workspace=at("ws"), config_sources=[{"kind": "plugin", "name": "acme"}])
            await session.send("soup", command="acme.status")
            log = ""
            for _ in range(400):
                log = json.dumps((await client.request("events/read", {"session_id": session.id}))["events"])
                if "turn.finished" in log:
                    break
                await asyncio.sleep(0.05)
            self.assertIn("Report on soup, 1 session, True", log)
        finally:
            await client.close()


if __name__ == "__main__":
    unittest.main()
