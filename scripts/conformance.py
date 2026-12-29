#!/usr/bin/env python3
"""Run the official conformance kits on Stewpot: MCP as a client and as a server, A2A as a server (ADP-10).

    scripts/conformance.py [FOLDER]

FOLDER has the kit of A2A, https://github.com/a2aproject/a2a-tck, after `uv sync --frozen`; without it only MCP is run. Needs `npm ci --ignore-scripts` in scripts/conformance (Node 22 or later), and `cargo build -p stewpot-cli` and
`cargo build -p stewpot-mcp --example conformance`. It fails when a check fails that is not named below, and also when one
that is named does not fail any more, so that this list and docs/standards.md stay true.
"""
import http.client
import http.server
import json
import os
import pathlib
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
KIT = ROOT / "scripts/conformance/node_modules/@modelcontextprotocol/conformance/dist/index.js"
BUILT = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "debug"

EXTENSION = "an optional extension that Stewpot does not have"
FIXTURE = "needs a tool that only the kit's own test server has"
SCHEMAS = "the program that is tested does not send schemas back"
# How many scenarios the kit runs, with those that do not count.
SCENARIOS = {"2026-07-28": 39, "2025-11-25": 25}
# Scenario: why it fails, and, unless none of it is built, which checks. All else has to pass.
CLIENT = {
    "2026-07-28": {
        "request-metadata": ("Stewpot speaks one revision without a handshake, so it has no second one to try", {"sep-2575-client-retry-supported-version"}),
        "auth/client-credentials-jwt": EXTENSION,
        "auth/client-credentials-basic": EXTENSION,
        "auth/enterprise-managed-authorization": EXTENSION,
        "auth/dpop": EXTENSION,
        "auth/dpop-nonce": EXTENSION,
        "auth/wif-jwt-bearer": EXTENSION,
        "json-schema-2020-12-preservation": SCHEMAS,
    },
    "2025-11-25": {
        "elicitation-sep1034-client-defaults": "servers of older revisions cannot ask the user",
        "sse-retry": ("a stream that ends without an answer is not taken up again", {"client-sse-graceful-reconnect"}),
        "auth/client-credentials-jwt": EXTENSION,
        "auth/client-credentials-basic": EXTENSION,
        "auth/enterprise-managed-authorization": EXTENSION,
        "auth/dpop": EXTENSION,
        "auth/dpop-nonce": EXTENSION,
        "auth/wif-jwt-bearer": EXTENSION,
        "json-schema-2020-12-preservation": SCHEMAS,
    },
}
# The other scenarios for servers want tools, resources and prompts of the kit's own test server. Scenario: {check: why it fails}.
SERVER = {
    "2026-07-28": {
        "server-stateless": {
            "sep-2575-server-rejects-undeclared-capability": FIXTURE,
            "sep-2575-missing-capability-http-400": FIXTURE,
            "sep-2575-http-server-no-independent-requests-on-stream": FIXTURE,
            "sep-2575-server-no-log-without-loglevel": FIXTURE,
        },
        "tools-list": {},
        "caching": {
            "sep-2549-prompts-list-caching-hints": "there are no prompts",
            "sep-2549-resources-list-caching-hints": "there are no resources",
            "sep-2549-resources-templates-list-caching-hints": "there are no resources",
        },
        "dns-rebinding-protection": {
            "localhost-host-valid-accepted": "a page in a browser is refused, also one of this computer, unless the user names it",
        },
    },
    "2025-11-25": {"server-initialize": {}, "ping": {}, "tools-list": {}},
}
# Test of the A2A kit: why it fails.
FILES = "wants an agent that answers with files the kit has prepared; this one answers with text"
A2A_PASS = 69
A2A = {
    "TestTextArtifact::test_task_has_text_artifact": FILES,
    "TestFileArtifact::test_task_has_file_artifact": FILES,
    "TestFileUrlArtifact::test_task_has_file_url_artifact": FILES,
    "TestDataArtifact::test_task_has_data_artifact": FILES,
    "TestMessageResponse::test_returns_message_with_text_part": "Stewpot always makes a task",
    "test_must_requirement[CORE-MULTI-002a": "it wants an unknown contextId refused, and counts the refusal as a failure",
}


def kit(out, *args):
    """Run it, and return the checks of each scenario, and what the kit says of each when it runs several."""
    shutil.rmtree(out, ignore_errors=True)
    done = subprocess.run([os.environ.get("NODE", "node"), KIT, *args, "-o", out], capture_output=True, text=True, timeout=600)
    found = {}
    for f in pathlib.Path(out).rglob("checks.json"):
        name = str(f.parent.relative_to(out)).removeprefix("server-")
        name = re.sub(r"-\d{4}-\d\d-\d\dT.*", "", name)
        found[name] = json.loads(f.read_text())
    if not found:
        sys.exit(f"the kit did not run:\n{done.stdout[-2000:]}\n{done.stderr[-2000:]}")
    said = {name: mark == "✓" for mark, name in re.findall(r"^(?:\x1b\[\d+m)*([✓✗])(?:\x1b\[\d+m)* (\S+): \d+ passed", done.stdout, re.M)}
    return found, said


def failed(checks):
    bad = {c["id"] for c in checks if c["status"] in ("FAILURE", "WARNING")}
    return bad or (set() if any(c["status"] == "SUCCESS" for c in checks) else {"nothing passed"})


def relay(to, token):
    """The kit cannot send a token, so this adds it. Returns the port."""
    class One(http.server.BaseHTTPRequestHandler):
        def pass_on(self):
            body = self.rfile.read(int(self.headers.get("content-length", 0)))
            # The guard of Stewpot looks at the port too.
            mine = {k: v.replace(f":{port}", f":{to}") if k.lower() in ("host", "origin") else v for k, v in self.headers.items()}
            c = http.client.HTTPConnection("127.0.0.1", to, timeout=60)
            # The kit of A2A puts a slash behind the address.
            c.putrequest(self.command, self.path.rstrip("/"), skip_host=True, skip_accept_encoding=True)
            for k, v in {**mine, "Authorization": f"Bearer {token}"}.items():
                c.putheader(k, v)
            c.endheaders(body)
            r = c.getresponse()
            self.send_response(r.status)
            for k, v in r.getheaders():
                if k.lower() not in ("transfer-encoding", "content-length", "connection", "date", "server"):
                    self.send_header(k, v)
            # The end of the connection is the end of the answer.
            self.end_headers()
            while data := r.read1():
                # The agent card names the address to use.
                self.wfile.write(data.replace(f":{to}/".encode(), f":{port}/".encode()) if self.path.endswith("card.json") else data)
                self.wfile.flush()

        do_GET = do_POST = do_DELETE = do_OPTIONS = pass_on

        def log_message(self, *_):
            pass

    s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), One)
    port = s.server_address[1]
    threading.Thread(target=s.serve_forever, daemon=True).start()
    return port


def free():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def a2a(folder, at):
    """Run the A2A kit, and return the tests that failed and how many passed."""
    python = pathlib.Path(folder).resolve() / ".venv/bin/python"
    with tempfile.TemporaryDirectory() as tmp:
        # A fast computer would send more than the 20 requests a second that Stewpot takes from one client.
        pathlib.Path(tmp, "stewpot_pace.py").write_text("import time\n\ndef pytest_runtest_teardown():\n    time.sleep(0.2)\n")
        env = {**os.environ, "PYTHONPATH": tmp, "PYTEST_ADDOPTS": "-p stewpot_pace"}
        done = subprocess.run([python, "run_tck.py", "--sut-host", at, "--transport", "jsonrpc"], cwd=folder, env=env, capture_output=True, text=True, timeout=600)
    text = re.sub(r"\x1b\[[0-9;]*m", "", done.stdout)
    total = re.search(r"(\d+) passed", text)
    if not total:
        sys.exit(f"the kit of A2A did not run:\n{text[-2000:]}\n{done.stderr[-2000:]}")
    return re.findall(r"^(?:FAILED|ERROR) (tests.+)", text, re.M), int(total[1])


def main():
    wrong, passed = [], 0
    with tempfile.TemporaryDirectory() as tmp:
        tmp = pathlib.Path(tmp).resolve()
        for revision, known in CLIENT.items():
            found, said = kit(tmp / "out", "client", "--command", str(BUILT / "examples/conformance"), "--requirements", revision)
            if len(said) != SCENARIOS[revision] or known.keys() - said.keys():
                wrong.append(f"client, {revision}: {len(said)} scenarios ran, not {SCENARIOS[revision]}, or one of the list is not there")
            for name, well in sorted(said.items()):
                bad = failed(found.get(name, []))
                why = known.get(name)
                # The kit also counts it when the program ends with an error where it should not.
                if well != (why is None) or bool(bad) == well or (isinstance(why, tuple) and bad != why[1]):
                    wrong.append(f"client, {revision}, {name}: {', '.join(sorted(bad)) or ('passes now; take it off the list' if well else 'the program failed')}")
                passed += well

        (tmp / "ws").mkdir()
        (tmp / "model.json").write_text(json.dumps({"steps": [{"text": "Hello from TCK"}] * 600}))
        env = {**os.environ, "STEWPOT_DATA_DIR": str(tmp / "data")}
        port = free()
        own = [f"--{n}=127.0.0.1:{free()}" for n in ("ws", "health")]
        service = subprocess.Popen([BUILT / "stewpot", "service", "--mcp", "--a2a", "--workspace", tmp / "ws", f"--adapter-bind=127.0.0.1:{port}", *own, "--fake-model", tmp / "model.json"], env=env, stdout=subprocess.DEVNULL)
        try:
            for _ in range(100):
                with socket.socket() as s:
                    if s.connect_ex(("127.0.0.1", port)) == 0:
                        break
                time.sleep(0.1)
            token = subprocess.run([BUILT / "stewpot", "token", "issue", "--preset", "automation", "--ttl", "1h"], env=env, capture_output=True, text=True, check=True).stdout.split()[-1]
            base = f"http://127.0.0.1:{relay(port, token)}"
            for revision, scenarios in SERVER.items():
                for name, known in scenarios.items():
                    bad = failed(next(iter(kit(tmp / "out", "server", "--url", f"{base}/mcp", "--scenario", name, "--spec-version", revision)[0].values())))
                    wrong += [f"server, {revision}, {name}: {c} {'fails' if c in bad else 'passes now; take it off the list'}" for c in sorted(bad ^ known.keys())]
                    passed += bad <= known.keys()
            if len(sys.argv) > 1:
                bad, good = a2a(sys.argv[1], base)
                wrong += [f"A2A: fails: {t}" for t in bad if not any(k in t for k in A2A)]
                wrong += [f"A2A: {k} passes now, or did not run; take it off the list" for k in A2A if not any(k in t for t in bad)]
                if good != A2A_PASS:
                    wrong.append(f"A2A: {good} tests passed, not {A2A_PASS}; others may have been left out")
                print(f"A2A: {good} tests passed")
        finally:
            service.terminate()
            service.wait()
    print(f"MCP: {passed} scenarios as they should be")
    if wrong:
        sys.exit("\n".join(wrong))


main()
