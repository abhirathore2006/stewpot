"""The shared scenarios of ``sdk/conformance``, against the real core with the fake model (SDK-14)."""

import asyncio
import base64
import contextlib
import inspect
import io
import json
import runpy
import subprocess
import tempfile
import unittest
from pathlib import Path

import _support  # noqa: F401
from test_integration import PDF
from test_reconnect import Pot, websockets

from stewpot import METHODS, Session, Stewpot, StewpotError
from stewpot._api import FUNCTIONS, LEFT_OUT
from stewpot.testing import fake_model_script

ROOT = Path(__file__).resolve().parents[3]
BINARY = ROOT / "target" / "debug" / "stewpot"
SCENARIOS = json.loads((ROOT / "sdk" / "conformance" / "scenarios.json").read_text())["scenarios"]


def find(root, path):
    for name in path.split("."):
        root = getattr(root, name)
    return root


def fill(v, kept):
    if isinstance(v, dict):
        return {k: fill(x, kept) for k, x in v.items()}
    if isinstance(v, list):
        return [fill(x, kept) for x in v]
    return kept[v[1:]] if isinstance(v, str) and v.startswith("$") else v


def fits(want, got):
    """Whether what is wanted is in what came."""
    if isinstance(want, dict):
        return isinstance(got, dict) and all(fits(v, got.get(k)) for k, v in want.items())
    if isinstance(want, list):
        return isinstance(got, list) and (bool(want) or not got) and all(any(fits(w, g) for g in got) for w in want)
    if isinstance(want, str) and want.startswith("~"):
        return isinstance(got, str) and want[1:] in got
    return want == got


def at(v, path):
    for k in path.split("."):
        v = v[int(k)] if isinstance(v, list) else v[k]
    return v


class FunctionTests(unittest.TestCase):
    def test_every_method_has_a_function(self):
        # From the schema, so that a method counts as soon as the protocol has it.
        schema = json.loads((ROOT / "schema" / "stewpot.schema.json").read_text())["methods"]
        self.assertEqual({m for m in schema}, set(FUNCTIONS) | set(LEFT_OUT))
        self.assertEqual(set(METHODS), set(schema))
        client = Stewpot.__new__(Stewpot)
        client._groups(client)
        client.sessions = client.session = __import__("stewpot").Sessions(client)
        session = Session.__new__(Session)
        session._groups(client, "s")
        for method, (on_client, on_session) in FUNCTIONS.items():
            self.assertTrue(inspect.iscoroutinefunction(find(client, on_client)), method)
            if on_session is not None:
                self.assertTrue(inspect.iscoroutinefunction(find(session, on_session)), method)

    def test_the_scenarios_use_every_function(self):
        used = {s["do"] for x in SCENARIOS for s in x["steps"] if "do" in s}
        every = {"client." + c for c, _ in FUNCTIONS.values()} | {"session." + s for _, s in FUNCTIONS.values() if s}
        self.assertEqual(every - used, set())


@unittest.skipUnless(BINARY.exists(), f"no core binary at {BINARY}")
class ConformanceTests(Pot):
    async def test_scenarios(self):
        for s in SCENARIOS:
            if s.get("service") and websockets is None:
                continue  # pragma: no cover
            with self.subTest(s["name"]):
                await self.run_scenario(s)

    @unittest.skipIf(websockets is None, "websockets >= 13 not installed")
    async def test_the_examples_of_the_reference_run(self):
        example = runpy.run_path(str(ROOT / "sdk" / "python" / "examples" / "groups.py"))["groups"]
        given = json.loads((ROOT / "sdk" / "conformance" / "examples.json").read_text())
        await self.pot(given["model"])
        for name, text in given["files"].items():
            (self.ws / name).write_text(text)
        asked, out = [], io.StringIO()

        async def ask(what):
            asked.append(what)
            return True

        client = await self.connect()
        with contextlib.redirect_stdout(out):
            await example(client, str(self.ws.resolve()), ask)
        # What an edit would do was shown, and what each group gave was printed.
        self.assertIn("+good morning", asked[0])
        for part in ("Hello.", "app.price: ok", "+good morning", "menu.pdf", "look again", "Greeting <h1>good morning</h1>", "gardener: idle", "nightly", "attempt 2 with fake/fake-model: 0 files changed", "[REDACTED email]"):
            self.assertIn(part, out.getvalue())
        self.assertEqual([x for x in (await client.sessions.list())["sessions"] if x.get("name") == "greeting"], [])

    async def start(self, s, d):
        if s.get("service"):
            await self.pot(s["model"])
            return await self.connect(), self.ws
        ws = d / "ws"
        ws.mkdir()
        args = ["--scratch-dir", str(d / "scratch"), "--copies-dir", str(d / "copies")]
        model = fake_model_script(s["model"], dir=d)
        return await Stewpot.spawn(binary=BINARY, fake_model=model, data_dir=d / "data", args=args, stderr=subprocess.DEVNULL), ws

    async def run_scenario(self, s):
        with tempfile.TemporaryDirectory(prefix="stewpot-conf-", ignore_cleanup_errors=True) as d:
            client, ws = await self.start(s, Path(d).resolve())
            for name, text in s["files"].items():
                (ws / name).write_text(text)
            try:
                await self.steps(s, client, {"workspace": str(ws), "pdf": base64.b64encode(PDF).decode()})
            finally:
                await client.close()

    async def steps(self, s, client, kept):
        session, seen = None, 0
        for step in s["steps"]:
            why = f"{s['name']}: {json.dumps(step)}"
            if "wait" in step:
                got = None
                for _ in range(1500):
                    events = (await session.read_events(from_seq=seen + 1))["events"]
                    got = next((e for e in events if e["type"] == step["wait"]), None)
                    if got:
                        break
                    await asyncio.sleep(0.02)
                self.assertIsNotNone(got, why)
                seen = got["seq"]
            else:
                where, path = step["do"].split(".", 1)
                function = find(client if where == "client" else session, path)
                params = fill(step.get("with", {}), kept)
                call = function(**params) if isinstance(params, dict) else function(params)
                if "fails" in step:
                    with self.assertRaises(StewpotError, msg=why) as cm:
                        await call
                    self.assertEqual(cm.exception.code, step["fails"], why)
                    continue
                got = await call
                if isinstance(got, Session):
                    if path != "sessions.fork" and where == "client":
                        session, seen = got, 0 if session is None else seen
                    got = got.info
            if "get" in step:
                self.assertTrue(fits(fill(step["get"], kept), got), f"{why}\n{json.dumps(got)[:2000]}")
            for name, path in step.get("keep", {}).items():
                kept[name] = at(got, path)


if __name__ == "__main__":
    unittest.main()
