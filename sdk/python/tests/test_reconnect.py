"""A real service, and a relay in between that can cut the connection or lose what the service says."""

import asyncio
import os
import re
import socket
import subprocess
import tempfile
import unittest
from pathlib import Path

from _support import until

from stewpot import ClientTool, Stewpot, StewpotError, WebSocketTransport
from stewpot.testing import fake_model_script

try:
    import websockets.asyncio.client  # noqa: F401
except ImportError:  # pragma: no cover
    websockets = None

BINARY = Path(__file__).resolve().parents[3] / "target" / "debug" / "stewpot"
EDIT = {"tool_calls": [{"id": "c1", "name": "core.edit", "input": {"path": "new.txt", "new_string": "once"}}]}


class Relay:
    def __init__(self, target):
        self.target, self.deaf, self.refuse, self.writers = target, False, False, set()

    async def start(self):
        self.server = await asyncio.start_server(self._accept, "127.0.0.1", 0)
        self.port = self.server.sockets[0].getsockname()[1]
        return self

    async def _accept(self, r, w):
        if self.refuse:
            return w.close()
        sr, sw = await asyncio.open_connection("127.0.0.1", self.target)
        self.writers |= {w, sw}

        async def pump(src, dst, down):
            try:
                while data := await src.read(65536):
                    if not down:
                        # The service only answers to its own address.
                        data = data.replace(b"127.0.0.1:%d" % self.port, b"127.0.0.1:%d" % self.target)
                    if not (down and self.deaf):
                        dst.write(data)
            except OSError:
                pass
            dst.close()

        await asyncio.gather(pump(r, sw, False), pump(sr, w, True))
        self.writers -= {w, sw}

    def cut(self):
        for w in list(self.writers):
            w.transport.abort()


class Pot(unittest.IsolatedAsyncioTestCase):
    """A service with a relay before it."""

    child = client = relay = None

    async def pot(self, steps, *args):
        tmp = tempfile.TemporaryDirectory(prefix="stewpot-re-", ignore_cleanup_errors=True)
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.ws = self.dir / "ws"
        self.ws.mkdir()
        self.args = args
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            self.port = s.getsockname()[1]
        await self.serve(steps)
        self.relay = await Relay(self.port).start()
        self.token = re.search(r"\S{30,}", self.cli("token", "issue", "--preset", "admin"))[0]
        self.links = []

    def base(self):
        return ["--data-dir", str(self.dir / "data"), "--scratch-dir", str(self.dir / "scratch"), "--copies-dir", str(self.dir / "copies")]

    def cli(self, *args):
        return subprocess.run([str(BINARY), *args, *self.base()], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, check=True).stdout

    async def serve(self, steps):
        await self.stop()
        script = fake_model_script(steps, dir=self.dir)
        self.child = await asyncio.create_subprocess_exec(
            str(BINARY), "service", "--ws", f"127.0.0.1:{self.port}", "--fake-model", script, *self.args, *self.base(),
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        while b"service running" not in (line := await asyncio.wait_for(self.child.stderr.readline(), 15)):
            assert line, "the service did not start"
        self.drain = asyncio.ensure_future(self.child.stderr.read())

    async def stop(self):
        if self.child is not None:
            if self.child.returncode is None:
                self.child.kill()
            await self.child.wait()
            await self.drain
            self.child = None

    async def connect(self, **opts):
        self.client = await Stewpot.connect(f"ws://127.0.0.1:{self.relay.port}", self.token, on_link=self.links.append, **opts)
        return self.client

    async def asyncTearDown(self):
        if self.client is not None:
            await self.client.close()
        await self.stop()
        if self.relay is not None:
            self.relay.server.close()
            self.relay.cut()

    async def stored(self, session):
        return (await self.client.request("events/read", {"session_id": session.id}))["events"]

    def complete(self, seen, stored):
        """The stored events a client was given are all of them from the first on, in order."""
        seqs = [e["seq"] for e in seen if not e.get("ephemeral")]
        self.assertEqual(seqs, [e["seq"] for e in stored if seqs[0] <= e["seq"] <= seqs[-1]])

    async def lose_answers(self, seconds=0.3):
        self.relay.deaf = True
        await asyncio.sleep(seconds)
        self.relay.deaf = False
        self.relay.cut()


@unittest.skipIf(websockets is None, "websockets >= 13 not installed")
@unittest.skipUnless(BINARY.exists(), f"no core binary at {BINARY}")
class ReconnectTests(Pot):
    async def test_an_approval_is_answered_over_a_new_connection(self):
        await self.pot([EDIT, {"text": "written"}])
        client = await self.connect()
        session = await client.session.create(workspace=str(self.ws))
        asked = []

        async def approve(req):
            asked.append(req)
            self.relay.cut()
            await until(lambda: not client.connected)
            return "allow_once"

        session.on_approval(approve)
        r = await session.run("write it")
        self.assertEqual((r.reason, r.text, len(asked)), ("end_turn", "written", 1))
        self.assertEqual((self.ws / "new.txt").read_text(), "once")
        self.complete(r.events, await self.stored(session))
        self.assertEqual(self.links, ["lost", "back"])

    async def test_a_rejection_still_means_no_after_its_answer_was_lost(self):
        await self.pot([EDIT, {"text": "fine"}])
        session = await (await self.connect()).session.create(workspace=str(self.ws))

        def reject(req):
            self.losing = asyncio.ensure_future(self.lose_answers())
            return "reject"

        session.on_approval(reject)
        self.assertEqual((await session.run("write it")).text, "fine")
        self.assertFalse((self.ws / "new.txt").exists())

    async def test_a_turn_whose_acceptance_was_lost_is_not_started_twice(self):
        await self.pot([{"text": "one"}, {"text": "two"}])
        session = await (await self.connect()).session.create(workspace=str(self.ws))
        await session.run("first")
        second, _ = await asyncio.gather(session.run("second"), self.lose_answers(0.5))
        self.assertEqual(second.text, "two")
        started = [e["text"] for e in await self.stored(session) if e["type"] == "turn.started"]
        self.assertEqual(started, ["first", "second"])

    async def test_a_changing_call_whose_answer_was_lost_happens_once(self):
        await self.pot([{"text": "one"}])
        client = await self.connect()
        session = await client.session.create(workspace=str(self.ws))
        copy, _ = await asyncio.gather(client.request("session/fork", {"session_id": session.id}), self.lose_answers())
        listed = [s["session_id"] for s in (await client.session.list())["sessions"]]
        self.assertEqual(sorted(listed), sorted([session.id, copy["session_id"]]))
        # A key of one's own works too, and stands for one thing only.
        again = {"session_id": session.id, "idempotency_key": "mine"}
        own = await client.request("session/fork", again)
        self.assertEqual((await client.request("session/fork", again))["session_id"], own["session_id"])
        with self.assertRaises(StewpotError) as e:
            await client.request("session/fork", {**again, "session_id": own["session_id"]})
        self.assertEqual(e.exception.code, "conflict")

    async def test_a_call_not_safe_to_repeat_says_its_outcome_is_unknown(self):
        await self.pot([{"text": "one"}])
        client = await self.connect()
        session = await client.session.create(workspace=str(self.ws))
        client.info["keyed_methods"] = []  # As with a service from before the keys.
        fork, listed, _ = await asyncio.gather(
            client.request("session/fork", {"session_id": session.id}), client.session.list(), self.lose_answers(),
            return_exceptions=True)
        self.assertIsInstance(fork, StewpotError)
        self.assertIn("may or may not have happened", fork.message)
        self.assertFalse(fork.retryable)
        # It did, once. Reading is safe to repeat, so that call just took longer.
        self.assertGreaterEqual(len(listed["sessions"]), 1)
        self.assertEqual(len((await client.session.list())["sessions"]), 2)

    async def test_a_killed_service_asks_again_and_the_turn_goes_on(self):
        await self.pot([EDIT])
        session = await (await self.connect()).session.create(workspace=str(self.ws))
        asked = []

        async def approve(req):
            asked.append(req)
            await self.serve([{"text": "after the restart"}])
            return "allow_once"

        session.on_approval(approve)
        r = await asyncio.wait_for(session.run("write it"), 60)
        self.assertEqual((r.reason, r.text, len(asked)), ("end_turn", "after the restart", 1))
        self.assertEqual((self.ws / "new.txt").read_text(), "once")
        stored = await self.stored(session)
        self.complete(r.events, stored)
        self.assertEqual(sum(e["type"] == "tool.started" for e in stored), 1)

    async def test_a_tool_runs_once_and_not_for_a_call_that_is_over(self):
        def call(i):
            return {"tool_calls": [{"id": i, "name": "app.pay", "input": {}}]}

        await self.pot([call("c1"), {"text": "paid"}, call("c2")])
        client = await self.connect()
        session = await client.session.create(workspace=str(self.ws), allow=[{"id": "pay", "match": "tool", "tool": "app.pay", "after_untrusted": True}])
        paid = []

        async def pay(input, call):
            paid.append(call.call_id)
            self.relay.cut()
            await until(lambda: not client.connected)
            return "ok"

        await session.register_tool(ClientTool("app.pay", "Pay", {"type": "object"}, {"effect": "mutating"}, pay))
        self.assertEqual((await session.run("pay")).text, "paid")
        self.assertEqual(paid, ["c1"])
        # Asked for while nobody was connected, by a service that then died: that call is over.
        events = session.events()
        other = await Stewpot.connect(f"ws://127.0.0.1:{self.port}", self.token)
        await until(lambda: client.connected, 5)
        self.relay.refuse = True
        self.relay.cut()
        await until(lambda: not client.connected)
        await (await other.session.resume(session.id)).send("pay again")
        await asyncio.sleep(0.7)
        await other.close()
        await self.serve([{"text": "gave up"}])
        self.relay.refuse = False
        async for e in events:
            if e["type"] == "turn.finished" and e.get("result") == "gave up":
                break
        await asyncio.sleep(0.3)
        self.assertEqual(paid, ["c1"])

    async def test_a_revoked_token_ends_it_for_good(self):
        await self.pot([{"text": "one"}])
        client = await self.connect()
        session = await client.session.create(workspace=str(self.ws))
        events = session.events()
        self.cli("token", "revoke", re.search(r"tok_\w+", self.cli("token", "list"))[0])
        with self.assertRaises(StewpotError) as cm:
            async for _ in events:
                pass
        self.assertEqual(cm.exception.code, "unauthenticated")
        with self.assertRaises(StewpotError) as cm:
            await client.session.list()
        self.assertEqual(cm.exception.code, "unauthenticated")

    async def test_reconnecting_can_be_turned_off_or_given_up(self):
        await self.pot([{"text": "one"}])
        for opts in ({"reconnect": False}, {"give_up": 1.0}):
            self.relay.refuse = False
            client = await self.connect(**opts)
            self.relay.refuse = True
            self.relay.cut()
            await until(lambda: not client.connected)
            with self.assertRaises(StewpotError) as cm:
                await client.session.list()
            self.assertEqual(cm.exception.code, "unavailable")

    async def test_the_certificate_is_checked(self):
        with tempfile.TemporaryDirectory() as d:
            cert, key = os.path.join(d, "cert.pem"), os.path.join(d, "key.pem")
            try:
                subprocess.run(
                    ["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-days", "2",
                     "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost", "-addext", "basicConstraints=critical,CA:FALSE",
                     "-keyout", key, "-out", cert], check=True, capture_output=True)
            except (OSError, subprocess.CalledProcessError):
                self.skipTest("no openssl")
            await self.pot([{"text": "one"}], "--tls-cert", cert, "--tls-key", key)
            url = f"wss://localhost:{self.port}"
            with self.assertRaises(StewpotError) as cm:
                await Stewpot.connect(url, self.token)
            self.assertEqual(cm.exception.code, "unavailable")
            self.client = await Stewpot.connect(url, self.token, ca=cert)
            self.assertEqual((await self.client.session.list())["sessions"], [])


class AddressTests(unittest.IsolatedAsyncioTestCase):
    async def test_tokens_only_go_over_safe_connections(self):
        for url in ("ws://pot.example.com:7341", "ws://127.0.0.1.example.com", "ws://192.168.1.5:7341", "http://127.0.0.1:1", "pot"):
            with self.subTest(url), self.assertRaises(StewpotError) as cm:
                await WebSocketTransport.open(url, "secret")
            self.assertEqual(cm.exception.code, "invalid_params")
            self.assertNotIn("secret", cm.exception.message)


if __name__ == "__main__":
    unittest.main()
