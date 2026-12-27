"""Runs against the real core when it has been built; skipped otherwise."""

import os
import subprocess
import tempfile
import unittest

import _support  # noqa: F401

from stewpot import Stewpot, StewpotError, attachment
from stewpot.testing import fake_model_script

BINARY = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", "..", "target", "debug", "stewpot"))

PDF = (b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n"
       b"3 0 obj\n<< /Type /Page /Contents 4 0 R /Resources << /Font << /F1 << /Subtype /Type1 >> >> >> >>\nendobj\n"
       b"4 0 obj\n<< /Length 25 >>\nstream\nBT /F1 9 Tf (plums) Tj ET\nendstream\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF")


@unittest.skipUnless(os.path.exists(BINARY), f"no core binary at {BINARY}")
class IntegrationTests(unittest.IsolatedAsyncioTestCase):
    async def test_scripted_turn_end_to_end(self):
        d = tempfile.mkdtemp(prefix="stewpot-it-")
        workspace = os.path.join(d, "ws")
        os.mkdir(workspace)
        with open(os.path.join(workspace, "README.md"), "w") as f:
            f.write("# Hello from the integration test\n")
        fake_model = fake_model_script([
            {"tool_calls": [{"id": "call-1", "name": "core.read", "input": {"path": "README.md"}}], "stop_reason": "tool_use"},
            {"text": "The README says hello.", "stop_reason": "end_turn"},
        ], dir=d)
        client = await Stewpot.spawn(binary=BINARY, fake_model=fake_model, data_dir=os.path.join(d, "data"),
                                     args=["--scratch-dir", os.path.join(d, "scratch"), "--copies-dir", os.path.join(d, "copies")],
                                     stderr=subprocess.DEVNULL)
        try:
            self.assertIn("session/create", client.info["methods"])
            session = await client.session.create(workspace=workspace, acknowledge_no_sandbox=True)
            session.on_approval(lambda req, s: "allow_once")
            result = await session.run("What does the README say?", attachments=[attachment("a.pdf", PDF)])
            self.assertEqual(result.reason, "end_turn")
            self.assertIn("hello", result.text.lower())
            self.assertTrue(any(e["type"] == "tool.finished" and e.get("tool") == "core.read" for e in result.events))
            (file,) = [a for e in result.events if e["type"] == "turn.started" for a in e["attachments"]]
            self.assertEqual((file["name"], file["pages"]), ("a.pdf", 1))
            with self.assertRaises(StewpotError) as cm:
                await session.send("look", attachments=[attachment("a.png", b"<svg/>")])
            self.assertIn("Not sent", str(cm.exception))
            await session.close()
        finally:
            await client.close()


if __name__ == "__main__":
    unittest.main()
