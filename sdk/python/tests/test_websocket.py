"""WebSocket transport against a local fake core; skipped without `websockets`."""

import json
import unittest

import _support  # noqa: F401

from stewpot import Stewpot, StewpotError

try:
    from websockets.asyncio.server import serve  # websockets >= 13
except ImportError:  # pragma: no cover
    serve = None


@unittest.skipIf(serve is None, "websockets >= 13 not installed")
class WebSocketTests(unittest.IsolatedAsyncioTestCase):
    async def test_bearer_token_and_initialize(self):
        seen = {}

        async def handler(socket):
            seen["auth"] = socket.request.headers.get("Authorization")
            async for data in socket:
                msg = json.loads(data)
                if msg["method"] == "initialize":
                    seen["init"] = msg["params"]
                    await socket.send(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {
                        "protocol_version": "0.1", "server": {"name": "stewpot", "version": "0", "channel": "nightly"},
                        "scopes": ["read_events"], "flags": [], "methods": [], "client_id": "ws-1"}}))
                else:
                    await socket.send(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "error": {
                        "code": -32003, "message": "no", "data": {"code": "forbidden", "retryable": False}}}))

        async with serve(handler, "127.0.0.1", 0) as server:
            port = next(iter(server.sockets)).getsockname()[1]
            client = await Stewpot.connect(f"ws://127.0.0.1:{port}", "tok-123")
            self.assertEqual(client.info["client_id"], "ws-1")
            self.assertEqual(seen["auth"], "Bearer tok-123")
            self.assertEqual(seen["init"]["token"], "tok-123")
            with self.assertRaises(StewpotError) as cm:
                await client.request("session/create", {"workspace": "/x"})
            self.assertEqual(cm.exception.code, "forbidden")
            await client.close()


if __name__ == "__main__":
    unittest.main()
