import asyncio
import os
import unittest

import _support  # noqa: F401
from _support import SID, ev, session_info, until

from stewpot import PROTOCOL_VERSION, Stewpot, StewpotError, ToolOutput, attachment, fold_messages, tool
from stewpot.testing import FakeCore, FakeRpcError, collect, replay_core


def core():
    c = FakeCore()
    c.on("session/create", lambda p: session_info())
    for m in ("session/close", "tool/register", "approval/respond", "tool/result"):
        c.on(m, lambda p: {})
    return c


def approval(request_id, tool_name):
    return ev({"type": "approval.requested", "request_id": request_id, "tool": tool_name, "summary": "",
               "input": {}, "reason": "", "timeout_ms": 1000})


class SessionTests(unittest.IsolatedAsyncioTestCase):
    async def test_initialize(self):
        c = core()
        client = await c.connect(client_name="test-client")
        (init,) = c.calls("initialize")
        self.assertEqual(init["protocol_version"], PROTOCOL_VERSION)
        self.assertEqual(init["client"]["name"], "test-client")
        self.assertEqual(init["capabilities"], {"approvals": True, "client_tools": True, "ui_formats": []})
        self.assertEqual(client.info["scopes"], ["administer"])
        self.assertEqual(Stewpot.protocol_version, PROTOCOL_VERSION)
        await client.close()

    async def test_version_mismatch(self):
        c = core()
        c.on("initialize", lambda p: {"protocol_version": "9.0", "server": {}, "scopes": [], "flags": [],
                                      "methods": [], "client_id": "x"})
        with self.assertRaises(StewpotError) as cm:
            await c.connect()
        self.assertEqual(cm.exception.code, "version_mismatch")

    async def test_create_defaults_workspace(self):
        c = core()
        async with await c.connect() as client:
            s = await client.session.create(mode="plan")
            self.assertEqual(s.id, SID)
            self.assertEqual(c.calls("session/create")[0], {"mode": "plan", "workspace": os.getcwd()})

    async def test_run_folds_and_returns_at_turn_finished(self):
        c = core()

        def send(p):
            self.assertEqual(len(c.subscriptions), 1, "subscribed before the turn was sent")
            self.assertEqual(next(iter(c.subscriptions.values()))["from_seq"], 2)
            self.assertEqual(p["output_schema"], {"type": "object"})

            def emit():
                t = {"turn_id": "t1"}
                c.emit(ev({"type": "turn.started", "text": p["text"]}, **t))
                c.emit(ev({"type": "model.delta", "text": "noise"}, turn_id="t0"))
                c.emit(ev({"type": "model.delta", "text": '{"ok":'}, **t))
                c.emit(ev({"type": "model.delta", "text": "true}"}, **t))
                c.emit(ev({"type": "model.message", "message": {"role": "assistant", "content": []},
                           "stop_reason": "end_turn", "model": "m"}, **t))
                c.emit(ev({"type": "turn.finished", "reason": "end_turn", "result": '{"ok":true}',
                           "structured": {"ok": True}}, **t))

            asyncio.get_running_loop().call_soon(emit)
            return {"turn_id": "t1"}

        c.on("turn/send", send)
        async with await c.connect() as client:
            s = await client.session.create()
            seen = []
            r = await s.run("go", output_schema={"type": "object"}, on_event=lambda e: seen.append(e["type"]))
            self.assertEqual((r.turn_id, r.reason, r.text, r.structured), ("t1", "end_turn", '{"ok":true}', {"ok": True}))
            self.assertEqual([m.text for m in r.messages], ['{"ok":true}'])
            self.assertEqual(seen, ["turn.started", "model.delta", "model.delta", "model.message", "turn.finished"])

    async def test_events_stream_ends_on_session_closed(self):
        c = core()
        async with await c.connect() as client:
            s = await client.session.create()
            stream = s.events()
            await until(lambda: len(c.subscriptions) == 1)
            c.emit(ev({"type": "input.added", "text": "a"}))
            c.emit(ev({"type": "from.the.future"}))
            c.emit(ev({"type": "session.closed"}))
            got = [e["type"] async for e in stream]
            self.assertEqual(got, ["input.added", "session.closed"])

    async def test_events_from_seq_replays(self):
        c = core()
        async with await c.connect() as client:
            s = await client.session.create()
            stream = s.events(from_seq=1)
            await until(lambda: len(c.subscriptions) == 1)
            sub_id, sub = next(iter(c.subscriptions.items()))
            self.assertEqual(sub["from_seq"], 1)
            c.emit(ev({"type": "turn.started", "text": "old"}), sub_id)
            c.emit(ev({"type": "turn.finished", "reason": "end_turn"}), sub_id)
            events = await collect(stream)
            self.assertEqual([e["type"] for e in events], ["turn.started", "turn.finished"])

    async def test_approval_handler(self):
        c = core()
        async with await c.connect() as client:
            s = await client.session.create()

            @s.on_approval
            async def decide(req, session):
                if req["tool"] == "core.shell":
                    raise RuntimeError("handler bug")
                return "allow_once" if req["tool"] == "core.read" else "maybe"

            await until(lambda: len(c.subscriptions) == 1)
            c.emit(approval("r1", "core.read"))
            c.emit(approval("r1", "core.read"))
            c.emit(approval("r2", "core.edit"))
            c.emit(approval("r3", "core.shell"))
            with self.assertLogs("stewpot", "ERROR") as logs:
                await until(lambda: len(c.calls("approval/respond")) == 3)
            self.assertEqual(len(logs.records), 2)  # "maybe", and the raised error
            await asyncio.sleep(0.02)
            got = sorted((p["request_id"], p["decision"], p["session_id"]) for p in c.calls("approval/respond"))
            self.assertEqual(got, [("r1", "allow_once", SID), ("r2", "reject", SID), ("r3", "reject", SID)])

    async def test_approval_handler_may_take_only_the_request(self):
        c = core()
        async with await c.connect() as client:
            s = await client.session.create()
            s.on_approval(lambda req: "allow_once" if req["tool"] == "x" else {"decision": "reject", "reason": "not here"})
            await until(lambda: len(c.subscriptions) == 1)
            c.emit(approval("r", "x"))
            await until(lambda: len(c.calls("approval/respond")) == 1)
            self.assertEqual(c.calls("approval/respond")[0]["decision"], "allow_once")
            c.emit(approval("r2", "y"))
            await until(lambda: len(c.calls("approval/respond")) == 2)
            self.assertEqual(c.calls("approval/respond")[1]["reason"], "not here")

    async def test_client_level_approval_handler(self):
        c = core()
        async with await c.connect(on_approval=lambda req, s: "allow_session") as client:
            await client.session.create()
            await until(lambda: len(c.subscriptions) == 1)
            c.emit(approval("r", "x"))
            await until(lambda: len(c.calls("approval/respond")) == 1)
            self.assertEqual(c.calls("approval/respond")[0]["decision"], "allow_session")

    async def test_client_side_tools(self):
        c = core()

        @tool(name="app.add", input_schema={"type": "object"}, capabilities={"effect": "read_only"})
        async def add(input, call):
            """Add two numbers."""
            self.assertEqual(call.call_id, "c1")
            return {"sum": input["a"] + input["b"]}

        @tool(name="app.fail", description="Always fails", capabilities={"effect": "read_only"})
        def fail(input, call):
            raise ValueError("nope")

        async with await c.connect() as client:
            s = await client.session.create()
            await s.register_tool(add)
            await s.register_tool(fail)

            @tool(name="app.show", description="Shows", capabilities={"effect": "read_only"})
            def show(input, call):
                return ToolOutput.blocks("two", [{"type": "heading", "text": "Two"}])

            await s.register_tool(show)
            reg = c.calls("tool/register")[0]
            self.assertEqual(reg["session_id"], SID)
            self.assertEqual(reg["spec"], {"name": "app.add", "description": "Add two numbers.",
                                           "input_schema": {"type": "object"},
                                           "capabilities": {"effect": "read_only"}, "kind": "client"})
            c.emit(ev({"type": "tool.requested", "tool": "app.add", "input": {"a": 2, "b": 3}, "client_side": True}, call_id="c1"))
            c.emit(ev({"type": "tool.requested", "tool": "app.add", "input": {"a": 2, "b": 3}}, call_id="c-builtin"))
            c.emit(ev({"type": "tool.requested", "tool": "app.fail", "input": {}, "client_side": True}, call_id="c2"))
            c.emit(ev({"type": "tool.requested", "tool": "app.show", "input": {}, "client_side": True}, call_id="c3"))
            await until(lambda: len(c.calls("tool/result")) == 3)
            results = sorted(c.calls("tool/result"), key=lambda p: p["call_id"])
            self.assertEqual(results, [
                {"session_id": SID, "call_id": "c1", "output": '{"sum": 5}', "is_error": False},
                {"session_id": SID, "call_id": "c2", "output": "nope", "is_error": True},
                {"session_id": SID, "call_id": "c3", "output": "two", "is_error": False,
                 "ui": [{"format": "stewpot.blocks", "payload": {"blocks": [{"type": "heading", "text": "Two"}]}}]},
            ])

    async def test_interrupt_steer_mode_close(self):
        c = core()
        c.on("turn/interrupt", lambda p: {})
        c.on("turn/steer", lambda p: {})
        c.on("mode/set", lambda p: session_info(mode=p["mode"]))
        async with await c.connect() as client:
            s = await client.session.create()
            await s.interrupt()
            await s.steer("focus on tests")
            await s.steer("see", attachments=[attachment("a.png", b"\x01\x02\xff")])
            info = await s.set_mode("plan")
            self.assertEqual((info["mode"], s.info["mode"]), ("plan", "plan"))
            await s.close()
            self.assertEqual(c.calls("turn/interrupt"), [{"session_id": SID}])
            self.assertEqual(c.calls("turn/steer"), [
                {"session_id": SID, "text": "focus on tests"},
                {"session_id": SID, "text": "see", "attachments": [{"name": "a.png", "data": "AQL/"}]},
            ])
            self.assertEqual(c.calls("session/close"), [{"session_id": SID}])

    async def test_errors_surface_typed(self):
        c = core()

        def deny(p):
            raise FakeRpcError(-32052, "policy_rejected", "denied")

        c.on("turn/send", deny)
        async with await c.connect() as client:
            s = await client.session.create()
            with self.assertRaises(StewpotError) as cm:
                await s.send("x")
            self.assertEqual((cm.exception.code, cm.exception.retryable), ("policy_rejected", False))
            with self.assertRaises(StewpotError) as cm:
                await client.request("schedule/list")
            self.assertEqual(cm.exception.code, "method_not_found")

    async def test_stream_errors_when_connection_drops(self):
        c = core()
        client = await c.connect()
        s = await client.session.create()
        stream = s.events()
        await until(lambda: len(c.subscriptions) == 1)
        c.peer.disconnect()
        with self.assertRaises(StewpotError):
            await stream.__anext__()

    async def test_replay_core_is_deterministic(self):
        t = {"turn_id": "rt1"}
        recording = {"session": session_info(), "events": [
            ev({"type": "session.started"}),
            ev({"type": "turn.started", "text": "hi"}, **t),
            ev({"type": "model.delta", "text": "hel"}, **t),
            ev({"type": "model.delta", "text": "lo"}, **t),
            ev({"type": "turn.finished", "reason": "end_turn", "result": "hello"}, **t),
        ]}
        for _ in range(2):
            client = await replay_core(recording).connect()
            s = await client.session.create()
            r = await s.run("hi")
            self.assertEqual(r.text, "hello")
            self.assertEqual([m.text for m in fold_messages(r.events)], ["hello"])
            with self.assertRaises(StewpotError) as cm:
                await s.send("again")
            self.assertEqual(cm.exception.code, "conflict")
            await client.close()


if __name__ == "__main__":
    unittest.main()
