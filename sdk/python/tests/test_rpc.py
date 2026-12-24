import asyncio
import unittest

import _support  # noqa: F401  (sets sys.path)
from _support import ev

from stewpot import EventRouter, RpcConnection, StewpotError, TransportError
from stewpot.testing import MemoryTransport


class RpcTests(unittest.IsolatedAsyncioTestCase):
    async def test_framing_and_out_of_order_responses(self):
        t = MemoryTransport()
        rpc = RpcConnection(t, lambda m, p: None)
        a = asyncio.ensure_future(rpc.request("session/get", {"session_id": "a"}))
        b = asyncio.ensure_future(rpc.request("session/get", {"session_id": "b"}))
        await _support.until(lambda: len(t.peer.sent) == 2)
        for m in t.peer.sent:
            self.assertEqual(m["jsonrpc"], "2.0")
        self.assertNotEqual(t.peer.sent[0]["id"], t.peer.sent[1]["id"])
        t.peer.push({"jsonrpc": "2.0", "id": t.peer.sent[1]["id"], "result": "B"})
        t.peer.push({"jsonrpc": "2.0", "id": t.peer.sent[0]["id"], "result": "A"})
        self.assertEqual(await asyncio.gather(a, b), ["A", "B"])
        await rpc.close()

    async def test_missing_params_are_an_empty_object(self):
        t = MemoryTransport()
        rpc = RpcConnection(t, lambda m, p: None)
        f = asyncio.ensure_future(rpc.request("flags/list"))
        await _support.until(lambda: t.peer.sent)
        self.assertEqual(t.peer.sent[0]["params"], {})
        t.peer.push({"jsonrpc": "2.0", "id": t.peer.sent[0]["id"], "result": {}})
        await f
        await rpc.close()

    async def test_typed_errors(self):
        t = MemoryTransport()
        rpc = RpcConnection(t, lambda m, p: None)
        f = asyncio.ensure_future(rpc.request("turn/send", {}))
        await _support.until(lambda: t.peer.sent)
        t.peer.push({"jsonrpc": "2.0", "id": t.peer.sent[0]["id"], "error": {
            "code": -32029, "message": "slow down",
            "data": {"code": "rate_limited", "retryable": True, "retry_after_ms": 50}}})
        with self.assertRaises(StewpotError) as cm:
            await f
        self.assertEqual((cm.exception.code, cm.exception.retryable, cm.exception.rpc_code, cm.exception.retry_after_ms),
                         ("rate_limited", True, -32029, 50))
        await rpc.close()

    async def test_error_without_data_uses_numeric_code(self):
        t = MemoryTransport()
        rpc = RpcConnection(t, lambda m, p: None)
        f = asyncio.ensure_future(rpc.request("nope", {}))
        await _support.until(lambda: t.peer.sent)
        t.peer.push({"jsonrpc": "2.0", "id": t.peer.sent[0]["id"], "error": {"code": -32601, "message": "no"}})
        with self.assertRaises(StewpotError) as cm:
            await f
        self.assertEqual(cm.exception.code, "method_not_found")
        self.assertFalse(cm.exception.retryable)
        await rpc.close()

    async def test_notifications_junk_and_core_requests(self):
        t = MemoryTransport()
        seen = []
        rpc = RpcConnection(t, lambda m, p: seen.append((m, p)))
        t.peer.push("this is not json")
        t.peer.push({"jsonrpc": "2.0", "method": "event", "params": {"x": 1}})
        t.peer.push({"jsonrpc": "2.0", "id": 99, "method": "client/do", "params": {}})
        await _support.until(lambda: t.peer.sent)
        self.assertEqual(seen, [("event", {"x": 1})])
        self.assertEqual(t.peer.sent[-1]["id"], 99)
        self.assertEqual(t.peer.sent[-1]["error"]["code"], -32601)
        await rpc.close()

    async def test_disconnect_rejects_pending_with_transport_error(self):
        t = MemoryTransport()
        rpc = RpcConnection(t, lambda m, p: None)
        f = asyncio.ensure_future(rpc.request("session/list", {}))
        await _support.until(lambda: t.peer.sent)
        t.peer.disconnect()
        with self.assertRaises(TransportError) as cm:
            await f
        self.assertTrue(cm.exception.retryable)
        self.assertEqual(cm.exception.code, "unavailable")
        with self.assertRaises(TransportError):
            await rpc.request("session/list", {})


class RouterTests(unittest.TestCase):
    def test_routes_buffers_and_skips_unknown(self):
        r = EventRouter()
        a, b = [], []
        r.register("a", lambda e: a.append(e["seq"]))
        r.dispatch({"subscription": "a", "event": ev({"type": "turn.started", "text": "hi"}, seq=1)})
        r.dispatch({"subscription": "b", "event": ev({"type": "turn.started", "text": "early"}, seq=2)})
        r.dispatch({"subscription": "a", "event": ev({"type": "from.the.future"}, seq=3)})
        r.dispatch({"subscription": "a"})
        r.dispatch(None)
        self.assertEqual(a, [1])
        r.register("b", lambda e: b.append(e["seq"]))
        self.assertEqual(b, [2])
        r.unregister("b")
        r.dispatch({"subscription": "b", "event": ev({"type": "session.closed"}, seq=4)})
        self.assertEqual(b, [2])


if __name__ == "__main__":
    unittest.main()
