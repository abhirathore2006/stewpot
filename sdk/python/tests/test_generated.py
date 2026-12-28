"""The generated types import on the supported Pythons and describe the schema."""

import ast
import json
import os
import typing
import unittest

import _support  # noqa: F401

from stewpot import _generated as g

HERE = os.path.dirname(os.path.abspath(__file__))
SCHEMA = os.path.join(HERE, "..", "..", "..", "schema", "stewpot.schema.json")


class GeneratedTests(unittest.TestCase):
    def test_parses_as_python_3_9(self):
        with open(g.__file__) as f:
            ast.parse(f.read(), feature_version=(3, 9))

    def test_every_typed_dict_resolves(self):
        n = 0
        for name in dir(g):
            obj = getattr(g, name)
            if isinstance(obj, type) and issubclass(obj, dict) and name != "dict":
                typing.get_type_hints(obj)
                n += 1
        self.assertGreater(n, 50)

    def test_required_and_optional_keys(self):
        self.assertIn("workspace", g.SessionCreateParams.__required_keys__)
        self.assertIn("mode", g.SessionCreateParams.__optional_keys__)
        # A key that is a Python keyword still works (functional TypedDict part).
        self.assertIn("from", g.EventModeChanged.__required_keys__)
        self.assertIn("seq", g.EventModeChanged.__required_keys__)
        self.assertIn("turn_id", g.EventModeChanged.__optional_keys__)

    @unittest.skipUnless(os.path.exists(SCHEMA), "schema not found")
    def test_matches_schema(self):
        with open(SCHEMA) as f:
            schema = json.load(f)
        self.assertEqual(g.PROTOCOL_VERSION, schema["protocolVersion"])
        self.assertEqual(set(g.METHODS), set(schema["methods"]))
        self.assertEqual(list(g.EVENT_TYPES), schema["eventTypes"])
        for name, spec in g.METHODS.items():
            self.assertEqual(spec.scope, schema["methods"][name]["scope"])

    @unittest.skipUnless(os.path.exists(SCHEMA), "schema not found")
    def test_command_hooks_have_types(self):
        """What a command hook gets and prints, for each event of the schema (HOOK-6)."""
        with open(SCHEMA) as f:
            schema = json.load(f)
        defs = schema["$defs"]
        name = lambda ref: ref["$ref"].rsplit("/", 1)[1]
        for kind, tag, events in (("shared", "hook_event_name", 13), ("own", "event", 13)):
            made, printed = (name(schema["hooks"][kind][way]) for way in ("input", "output"))
            types = {}
            for t in typing.get_args(getattr(g, made)):
                t = getattr(g, t.__forward_arg__)
                (event,) = typing.get_args(typing.get_type_hints(t)[tag])
                types[event] = t
            self.assertEqual(len(types), events)
            for v in defs[made]["oneOf"]:
                t = types[v["properties"][tag]["const"]]
                self.assertEqual(t.__required_keys__, set(defs[made]["required"]) | set(v["required"]))
                self.assertEqual(set(typing.get_type_hints(t)), set(defs[made]["properties"]) | set(v["properties"]))
            answer = getattr(g, printed)
            self.assertEqual((answer.__required_keys__, answer.__optional_keys__), (frozenset(), set(defs[printed]["properties"])))


if __name__ == "__main__":
    unittest.main()
