#!/usr/bin/env python3
"""The program of this plugin. Stewpot asks it in lines of JSON, and gets an answer for each.

It needs Python alone. With the SDKs for TypeScript, Python and Rust it is shorter: https://abhirathore2006.github.io/stewpot/sdks.html
What it prints to its error output is in the log: stewpot plugin logs {{name}}
"""
import json
import os
import sys

# What the user set, and a folder of its own to write in. Its files here are closed to it.
DATA = os.environ["PLUGIN_DATA"]
count = 0


def log(*words):
    print(*words, file=sys.stderr, flush=True)


def call(method, **params):
    """Ask Stewpot for something that `api` in the manifest allows. The answer has the same id."""
    global count
    count += 1
    print(json.dumps({"jsonrpc": "2.0", "id": count, "method": method, "params": params}), flush=True)

{{parts}}

# What does each part of the manifest: its kind and its name there.
PARTS = {{{table}}
}

call("initialize")
log("ready")
for line in sys.stdin:
    m = json.loads(line)
    if "error" in m:
        log("Stewpot says no:", m["error"]["message"])
    if m.get("method") != "program.asked":
        continue
    asked = m["params"]
    try:
        call("program/answer", id=asked["id"], output=PARTS[asked["part"], asked["name"]](asked["input"]))
    except Exception as e:
        # Whoever asked sees this as the reason.
        call("program/answer", id=asked["id"], error=f"{type(e).__name__}: {e}")
