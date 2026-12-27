"""What the web app shows of a session, worked out from its events, as in the other SDKs."""

import dataclasses
import json
import unittest
from pathlib import Path

import _support  # noqa: F401

from stewpot import ActivityFolder

SHARED = json.loads((Path(__file__).resolve().parents[2] / "conformance" / "activity.json").read_text())


class ActivityTests(unittest.TestCase):
    maxDiff = None

    def test_events_come_to_the_same_as_in_the_other_sdks(self):
        f = ActivityFolder()
        for n, e in enumerate(SHARED["events"], 1):
            f.push(e)
            if n == SHARED["open_after"]:
                self.assertEqual([dataclasses.asdict(w) for w in f.activity.waiting], SHARED["waiting"])
        self.assertEqual(dataclasses.asdict(f.activity), SHARED["activity"])


if __name__ == "__main__":
    unittest.main()
