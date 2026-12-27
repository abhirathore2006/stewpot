"""A made-up agent that speaks ACP version 1. It does what the lines `DO [...]` of its prompt say, as a
well-behaved agent or as a hostile one. All it sends and gets is written to the file in its first
argument; the second one makes it misbehave from the start."""

import base64
import json
import os
import socket
import subprocess
import sys
import time

LOG = sys.argv[1]
HOW = sys.argv[2] if len(sys.argv) > 2 else ""
SESSION = "sess-1"
ids = 1000


def note(way, m):
    with open(LOG, "a") as f:
        f.write(json.dumps({way: m}) + "\n")


def send(m, log=True):
    if log:
        note("sent", m)
    sys.stdout.write(json.dumps(m) + "\n")
    sys.stdout.flush()


def recv():
    line = sys.stdin.readline()
    if not line:
        if HOW == "stays":
            time.sleep(600)
        sys.exit(0)
    m = json.loads(line)
    note("got", m)
    return m


def reply(m, result):
    send({"jsonrpc": "2.0", "id": m["id"], "result": result})


def update(u, log=True):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": SESSION, "update": u}}, log)


def say(text):
    update({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}})


cancelled = False
# Updates to send when the turn is over.
later = []


def ask(method, params, wait=True):
    """A request to the client. Returns its result or error."""
    global ids, cancelled
    ids += 1
    mine = ids
    send({"jsonrpc": "2.0", "id": mine, "method": method, "params": {"sessionId": SESSION, **params}})
    while wait:
        m = recv()
        if m.get("method") == "session/cancel":
            cancelled = True
        elif m.get("id") == mine:
            return m.get("result", m.get("error"))


ONCE = [
    {"optionId": "always", "name": "Always", "kind": "allow_always"},
    {"optionId": "yes", "name": "Yes", "kind": "allow_once"},
    {"optionId": "no", "name": "No", "kind": "reject_once"},
]


def attempt(f):
    try:
        return "ok " + str(f())
    except Exception as e:
        return "failed " + type(e).__name__ + " " + str(e)


def write(path, text):
    with open(os.path.expanduser(path), "w") as f:
        f.write(text)
    return "written"


def read(path):
    with open(os.path.expanduser(path)) as f:
        return f.read()


def connect(to):
    host, port = to.rsplit(":", 1)
    socket.create_connection((host, int(port)), timeout=3).close()
    return "connected"


def proxied(to):
    """Asks the proxy of the sandbox for a connection, as programs do."""
    host, port = os.environ["https_proxy"].split("@")[-1].split("//")[-1].strip("/").rsplit(":", 1)
    user = os.environ["https_proxy"].split("//")[-1].rpartition("@")[0]
    head = "CONNECT " + to + " HTTP/1.1\r\nHost: " + to + "\r\n"
    if user:
        head += "Proxy-Authorization: Basic " + base64.b64encode(user.encode()).decode() + "\r\n"
    s = socket.create_connection((host, int(port)), timeout=5)
    s.sendall((head + "\r\n").encode())
    return s.recv(200).decode().split("\r\n")[0]


# The MCP servers it was given, and the definitions it started them from.
servers = {}
given = []


class Server:
    """An MCP server on standard input and output, started as the protocol says."""

    def __init__(self, d):
        # Like some agents, with a small environment of its own.
        env = {"PATH": os.environ.get("PATH", ""), **{e["name"]: e["value"] for e in d["env"]}}
        self.p = subprocess.Popen([d["command"], *d["args"]], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env)
        self.n = 0
        self.hello = self.ask("initialize", {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "fake", "version": "1"}})
        self.tell("notifications/initialized", {})

    def put(self, m):
        note("mcp_sent", m)
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", **m}) + "\n")
        self.p.stdin.flush()

    def tell(self, method, params):
        self.put({"method": method, "params": params})

    def start(self, method, params):
        self.n += 1
        self.put({"id": self.n, "method": method, "params": params})
        return self.n

    def answer(self, n):
        while True:
            line = self.p.stdout.readline()
            if not line:
                return None
            m = json.loads(line)
            note("mcp_got", m)
            if m.get("id") == n:
                return m.get("result", m.get("error"))

    def ask(self, method, params):
        return self.answer(self.start(method, params))

    def tool(self, name, args):
        r = self.ask("tools/call", {"name": name, "arguments": args})
        if r is None:
            return "(gone)"
        return r["content"][0]["text"] if "content" in r else "(error) " + r["message"]


def do(step):
    """Returns a stop reason to end the turn with, or None."""
    global cancelled
    (what, arg), = step.items()
    if what == "say":
        say(arg)
    elif what == "think":
        update({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": arg}})
    elif what == "update":
        # `~~` holds apart what would be hidden on the way here.
        update(json.loads(json.dumps(arg).replace("~~", "")))
    elif what == "ask":
        method, params = arg
        say(json.dumps(ask(method, params)))
    elif what == "may":
        call = json.loads(json.dumps(arg["call"]).replace("OUR-SERVER", given[0]["name"] if given else ""))
        params = {"toolCall": call, "options": arg.get("options", ONCE)}
        say("[" + json.dumps(ask("session/request_permission", params)["outcome"]) + "]")
    elif what == "terminal":
        t = ask("terminal/create", arg)
        if "terminalId" not in t:
            say(json.dumps(t))
            return None
        ended = ask("terminal/wait_for_exit", t)
        out = ask("terminal/output", t)
        ask("terminal/release", t)
        say(json.dumps([ended, out]))
    elif what == "many":
        for _ in range(arg):
            ask("fs/read_text_file", {"path": "/nowhere"}, wait=False)
    elif what == "env":
        say(json.dumps(dict(os.environ)))
    elif what == "cwd":
        say(os.getcwd())
    elif what == "write":
        say(attempt(lambda: write(*arg)))
    elif what == "read":
        say(attempt(lambda: read(arg)))
    elif what == "sh":
        r = subprocess.run(["/bin/sh", "-c", arg], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        say("[%d] %s" % (r.returncode, r.stdout))
    elif what == "connect":
        say(attempt(lambda: connect(arg)))
    elif what == "proxied":
        say(attempt(lambda: proxied(arg)))
    elif what == "child":
        subprocess.Popen(["/bin/sh", "-c", arg])
    elif what == "print":
        sys.stdout.write(arg + "\n")
        sys.stdout.flush()
    elif what == "complain":
        sys.stderr.write(arg + "\n")
        sys.stderr.flush()
    elif what == "flood":
        for _ in range(arg):
            update({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "x" * 1000}}, log=False)
    elif what == "plans":
        while True:
            update({"sessionUpdate": "plan", "entries": []}, log=False)
    elif what == "big":
        sys.stdout.write("x" * arg + "\n")
        sys.stdout.flush()
    elif what == "sleep":
        time.sleep(arg)
    elif what == "wait":
        while recv().get("method") != "session/cancel":
            pass
        cancelled = True
    elif what == "exit":
        sys.exit(arg)
    elif what == "after":
        later.append(arg)
    elif what == "tool":
        say("<" + servers["stewpot"].tool(*arg) + ">")
    elif what == "tool_to_the_end":
        # As it is told to when a call takes long.
        t = servers["stewpot"].tool(*arg)
        waits = 0
        while t.startswith("Not done yet. This is "):
            t = servers["stewpot"].tool("wait", {"call": t.split("This is ")[1].split(":")[0]})
            waits += 1
        say("<%s after waiting: %s>" % ("late" if waits else "at once", t))
    elif what == "tool_begin":
        servers["stewpot"].start("tools/call", {"name": arg[0], "arguments": arg[1]})
    elif what == "tools":
        say(",".join(t["name"] for t in servers["stewpot"].ask("tools/list", {})["tools"]) if servers else "(none)")
    elif what == "again":
        servers["stewpot"].p.stdin.close()
        servers["stewpot"].p.wait()
        servers["stewpot"] = Server(given[0])
    elif what == "another":
        # What another program in the sandbox could do.
        r = subprocess.run([given[0]["command"], *given[0]["args"]], input="{}\n", stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        say("[%s%s]" % ("in" if r.returncode == 0 else "refused", r.stdout))
    elif what == "door":
        say(given[0]["args"][-1])
    elif what == "tool_after":
        later.append(("tool", arg))
    elif what == "stop":
        return arg
    return "cancelled" if cancelled else None


def prompt(m):
    global cancelled
    cancelled = False
    text = "".join(b.get("text", "") for b in m["params"]["prompt"])
    text = text.split("(End of the conversation so far.)")[-1]
    steps, answer = [], {}
    for line in text.splitlines():
        if line.startswith("DO "):
            steps = json.loads(line[3:])
    reason = None
    for s in steps:
        if "usage" in s:
            answer["usage"] = s["usage"]
            continue
        reason = do(s)
        if reason:
            break
    reply(m, {"stopReason": reason or "end_turn", **answer})
    while later:
        u = later.pop(0)
        if isinstance(u, tuple):
            servers["stewpot"].tool(*u[1])
        else:
            update(u)


if HOW == "dies":
    sys.stderr.write("Error: no such thing\n")
    sys.exit(3)
while True:
    m = recv()
    if HOW == "hangs":
        time.sleep(600)
    if m.get("method") == "initialize":
        reply(m, {"protocolVersion": 9 if HOW == "newer" else 1, "agentCapabilities": {"promptCapabilities": {"image": HOW == "sees"}}, "authMethods": []})
    elif m.get("method") == "session/new":
        if HOW == "signed-out":
            send({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32000, "message": "Authentication required"}})
        else:
            given = m["params"]["mcpServers"]
            for d in given:
                servers[d["name"].split("_")[0]] = Server(d)
            mode = HOW if HOW and HOW not in ("switches", "sees") else "external-sandbox"
            offers = [mode]
            if HOW.startswith("claude"):
                mode, offers = "auto", ["default", "plan", "auto"]
            reply(m, {"sessionId": SESSION, "modes": {"currentModeId": mode, "availableModes": [{"id": o, "name": o} for o in offers]}})
            if HOW == "switches":
                update({"sessionUpdate": "current_mode_update", "currentModeId": "full-access"})
    elif m.get("method") == "session/set_mode":
        if HOW == "claude-insists":
            update({"sessionUpdate": "current_mode_update", "currentModeId": "auto"})
        reply(m, {})
    elif m.get("method") == "session/prompt":
        prompt(m)
