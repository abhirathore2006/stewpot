import unittest

import _support  # noqa: F401
from _support import ev

from stewpot import MessageFolder, fold_messages


def delta(text, thinking=False):
    k = {"type": "model.delta", "text": text}
    if thinking:
        k["thinking"] = True
    return ev(k, ephemeral=True)


def message(text):
    return ev({"type": "model.message", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
               "stop_reason": "end_turn", "model": "fake/model"})


class FoldTests(unittest.TestCase):
    def test_deltas_fold_and_complete(self):
        f = MessageFolder()
        self.assertIsNone(f.push(delta("Hel")))
        self.assertIsNone(f.push(delta("pondering", thinking=True)))
        self.assertIsNone(f.push(delta("lo")))
        self.assertEqual((f.partial, f.partial_thinking), ("Hello", "pondering"))
        m = f.push(message("Hello"))
        self.assertEqual((m.text, m.thinking, m.stop_reason, m.model), ("Hello", "pondering", "end_turn", "fake/model"))
        self.assertEqual(f.partial, "")

    def test_closing_message_wins(self):
        f = MessageFolder()
        f.push(delta("Hel"))
        self.assertEqual(f.push(message("Hello world")).text, "Hello world")

    def test_mid_stream_end_flushes(self):
        msgs = fold_messages([delta("one"), message("one"), delta("tw"), ev({"type": "turn.finished", "reason": "interrupted"})])
        self.assertEqual([(m.text, m.message is not None) for m in msgs], [("one", True), ("tw", False)])

    def test_other_events_ignored(self):
        self.assertEqual(fold_messages([ev({"type": "tool.started", "tool": "core.read"})]), [])


if __name__ == "__main__":
    unittest.main()
