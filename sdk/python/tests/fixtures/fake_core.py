"""A minimal stand-in for `stewpot serve --stdio`: records argv and environment,
then answers initialize and session/list."""

import json
import os
import sys
import time

if os.environ.get("FAKE_CORE_RECORD"):
    with open(os.environ["FAKE_CORE_RECORD"], "w") as f:
        json.dump({"argv": sys.argv[1:], "env": dict(os.environ)}, f)
sys.stderr.write("fake core: logs go to stderr\n")
for line in sys.stdin:
    msg = json.loads(line)
    if msg["method"] == "initialize":
        reply = {"jsonrpc": "2.0", "id": msg["id"], "result": {
            "protocol_version": msg["params"]["protocol_version"],
            "server": {"name": "stewpot", "version": "0.0.0", "channel": "nightly"},
            "scopes": ["administer"], "flags": [], "methods": ["initialize", "session/list"], "client_id": "stdio"}}
    elif msg["method"] == "session/list":
        reply = {"jsonrpc": "2.0", "id": msg["id"], "result": {"sessions": []}}
    else:
        reply = {"jsonrpc": "2.0", "id": msg["id"], "error": {
            "code": -32601, "message": "no", "data": {"code": "method_not_found", "retryable": False}}}
    text = json.dumps(reply) + "\n"
    # Split the write to exercise framing across chunks.
    sys.stdout.write(text[:7])
    sys.stdout.flush()
    time.sleep(0.002)
    sys.stdout.write(text[7:])
    sys.stdout.flush()
