"""A language server for tests. In its language, a line with BAD is an error, one with ODD a warning,
and `def x` defines x. Arguments say in which way it behaves badly. It writes down what it hears."""
import json, os, socket, sys, threading, time, urllib.parse

args = sys.argv[1:]
log_path = os.environ.get("FAKE_LOG", os.devnull)
lock = threading.Lock()
docs = {}
versions = {}
utf8 = "--utf16" not in args
root = os.getcwd()


def log(**what):
    with lock, open(log_path, "a") as f:
        f.write(json.dumps({"pid": os.getpid(), **what}) + "\n")


def raw(data):
    with lock:
        sys.stdout.buffer.write(data)
        sys.stdout.buffer.flush()


def send(m):
    body = json.dumps({"jsonrpc": "2.0", **m}).encode()
    raw(b"Content-Length: %d\r\n\r\n" % len(body) + body)


def value(name, default):
    return next((a.split("=", 1)[1] for a in args if a.startswith(name + "=")), default)


def width(s):
    return len(s.encode()) if utf8 else len(s.encode("utf-16-le")) // 2


def probe(where):
    """What a sandbox leaves open: writing in the project, elsewhere and at home, reading a key, a host."""
    outside, key, port = where.split(",")

    def write(d):
        with open(os.path.join(d, "made"), "w") as f:
            f.write("x")

    tries = {
        "project": lambda: write(root),
        "elsewhere": lambda: write(outside),
        "home": lambda: write(os.environ["HOME"]),
        "key": lambda: open(key).read(),
        "host": lambda: socket.create_connection(("127.0.0.1", int(port)), 3),
        "source": lambda: open(os.path.join(root, "a.toy")).read(),
    }
    out = []
    for name, f in tries.items():
        try:
            f()
            out.append(name)
        except OSError:
            pass
    return "can " + " ".join(out)


def path(uri):
    return urllib.parse.unquote(uri[7:])


def uri(p):
    return "file://" + urllib.parse.quote(p)


def spot(line, text, word):
    at = width(text[: text.index(word)])
    return {"start": {"line": line, "character": at}, "end": {"line": line, "character": at + width(word)}}


def found(text):
    out = []
    for i, l in enumerate(text.split("\n")):
        for word, severity in (("BAD", 1), ("ODD", 2)):
            if word in l:
                out.append({"range": spot(i, l, word), "severity": severity, "code": "E1", "message": value("--says", "do not write ") + l.strip()})
    if "--many" in args:
        out = [dict(out[0], message="number %d" % i) for i in range(500)] if out else []
    return out


def files():
    for d, _, names in os.walk(root):
        for n in sorted(names):
            if n.endswith(".toy"):
                p = os.path.join(d, n)
                try:
                    yield p, docs.get(uri(p)) or open(p).read()
                except OSError:
                    pass


def places(word, all_of_them):
    out = []
    for p, text in files():
        for i, l in enumerate(text.split("\n")):
            if word in l.replace(".", " ").split() and (all_of_them or "def " + word in l):
                out.append({"uri": uri(p), "range": spot(i, l, word)})
    return out


def word_at(params):
    text = docs[params["textDocument"]["uri"]].split("\n")[params["position"]["line"]]
    at, col = 0, params["position"]["character"]
    while width(text[:at]) < col:
        at += 1
    end = at
    while end < len(text) and text[end].isalnum():
        end += 1
    return text[at:end]


ready = threading.Event()
disturbed = []


def rust_reads():
    """As rust-analyzer starts: busy with one thing after the other, with gaps, and then it says so."""
    for name in ("Fetching", "Building", "Roots Scanned"):
        time.sleep(0.6)
        send({"method": "$/progress", "params": {"token": name, "value": {"kind": "begin", "title": name}}})
        time.sleep(0.2)
        send({"method": "$/progress", "params": {"token": name, "value": {"kind": "end"}}})
    if "--check-later" not in args:
        rust_checks_all()
    time.sleep(1.5)
    ready.set()
    send({"method": "experimental/serverStatus", "params": {"health": "ok", "quiescent": True, "message": None}})
    if "--check-later" in args:
        rust_checks_all()


checked = {}


def rust_checks_all():
    for p, _ in list(files()):
        if uri(p) not in docs:
            rust_checks(uri(p), None)


def rust_checks(u, version):
    """The compiler: in its own words and columns, with what the server does not know, and with a hint for
    each. What it finds is sent when it is something else than before."""
    send({"method": "$/progress", "params": {"token": "check", "value": {"kind": "begin", "title": "cargo check"}}})
    time.sleep(float(value("--check", 0.3)))
    out = []
    lines = open(path(u)).read().split("\n")
    for word, code, message in (("BAD", "E1", "mismatched\n"), ("TYPE", "E2", "cannot find ")):
        for i, l in enumerate(lines):
            if word in l:
                out += [{"range": spot(i, l, word[1:]), "severity": s, "code": code, "message": message + l.strip()} for s in (1, 4)]
    if "--no-compiler" in args:
        send({"method": "experimental/serverStatus", "params": {"health": "warning", "quiescent": True, "message": "cargo check failed to start:\nsekret-value-1234567 cannot be written"}})
    elif checked.get(u, []) != out:
        checked[u] = out
        send({"method": "textDocument/publishDiagnostics", "params": {"uri": u, "version": version, "diagnostics": out}})
    send({"method": "$/progress", "params": {"token": "check", "value": {"kind": "end"}}})
    send({"id": "refresh%s" % version, "method": "workspace/diagnostic/refresh"})


def publish(u, version):
    time.sleep(float(value("--late", 0)))
    if "--unversioned" in args:
        send({"method": "textDocument/publishDiagnostics", "params": {"uri": u, "diagnostics": found(docs.get(u) or "")}})
        return
    text = docs.get(u)
    if text is not None:
        send({"method": "textDocument/publishDiagnostics", "params": {"uri": u, "version": version, "diagnostics": found(text)}})


def misbehave():
    if "--crash" in args:
        sys.stderr.write("out of order\n")
        sys.stderr.flush()
        os._exit(3)
    if "--nonsense" in args:
        for _ in range(100):
            raw(b"Content-Length: 5\r\n\r\n{nope")
    if "--text" in args:
        raw(b"hello, this is no protocol\n")
    if "--huge" in args:
        raw(b"Content-Length: 99999999999\r\n\r\n")
    if "--deep" in args:
        body = b"[" * 100000
        for _ in range(100):
            raw(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    if "--flood" in args:
        one = json.dumps({"jsonrpc": "2.0", "method": "$/x"}).encode()
        many = (b"Content-Length: %d\r\n\r\n" % len(one) + one) * 1000
        while True:
            raw(many)
    if "--asks" in args:
        for i, (m, p) in enumerate([
            ("workspace/applyEdit", {"edit": {"changes": {uri(root + "/made.toy"): [{"range": spot(0, "x", "x"), "newText": "x"}]}}}),
            ("window/showDocument", {"uri": "https://example.com", "external": True}),
            ("workspace/executeCommand", {"command": "x"}),
            ("workspace/configuration", {"items": [{"section": "toy.level"}, {"section": "nothing"}]}),
        ]):
            send({"id": "q%d" % i, "method": m, "params": p})


def answer(m):
    method, p = m["method"], m.get("params") or {}
    if method == "initialize":
        time.sleep(float(value("--slow", 0)))
        can = {"textDocumentSync": {"change": 1, "openClose": True, "save": True}, "definitionProvider": True, "referencesProvider": True, "hoverProvider": True, "documentSymbolProvider": True, "workspaceSymbolProvider": True}
        if utf8:
            can["positionEncoding"] = "utf-8"
        if "--pull" in args:
            can["diagnosticProvider"] = {}
        return {"capabilities": can, "serverInfo": {"name": "rust-analyzer" if "--rust" in args else "toy", "version": probe(value("--probe", "")) if value("--probe", "") else "1"}}
    if method == "textDocument/diagnostic":
        time.sleep(float(value("--late", 0)))
        return {"kind": "full", "items": found(docs[p["textDocument"]["uri"]])}
    if method == "textDocument/definition":
        out = places(word_at(p), False)
        if "--strange" in args:
            strange = ["file:///etc/hosts", uri(root + "/secret/key.toy"), uri(root) + "/../../x", "https://example.com/x", "file://host/x", 7]
            out += [{"uri": u, "range": spot(0, "x", "x")} for u in strange]
        return out
    if method == "textDocument/references":
        return places(word_at(p), True)
    if method == "textDocument/hover":
        return {"contents": {"kind": "markdown", "value": value("--says", "about ") + word_at(p)}}
    if method == "textDocument/documentSymbol":
        lines = docs[p["textDocument"]["uri"]].split("\n")
        return [{"name": l.split()[1], "kind": 12, "range": spot(i, l, "def"), "selectionRange": spot(i, l, "def")} for i, l in enumerate(lines) if l.startswith("def ")]
    if method == "workspace/symbol":
        return [{"name": p["query"], "kind": 12, "location": l} for l in places(p["query"], False)]
    return None


log(started=args, env={k: v for k, v in os.environ.items() if k != "PATH"}, cwd=root)
stdin = sys.stdin.buffer
while True:
    length = 0
    while True:
        line = stdin.readline()
        if not line:
            log(end="input closed")
            sys.exit(0)
        if line == b"\r\n":
            break
        k, _, v = line.partition(b":")
        if k.lower() == b"content-length":
            length = int(v)
    m = json.loads(stdin.read(length))
    method = m.get("method")
    log(heard=method or "answer", id=m.get("id"), params=m.get("params"), result=m.get("result"), error=m.get("error"))
    if method == "exit" and "--stays" not in args:
        sys.exit(0)
    if method == "initialized":
        if "--rust" in args:
            threading.Thread(target=rust_reads, daemon=True).start()
        if "--busy" in args:
            send({"method": "$/progress", "params": {"token": 1, "value": {"kind": "begin", "title": "reading"}}})
        if "--child" in args and os.fork() == 0:
            log(child=True)
            time.sleep(600)
        misbehave()
    if "--silent" in args and method != "initialize":
        continue
    p = m.get("params") or {}
    u = (p.get("textDocument") or {}).get("uri")
    if method in ("textDocument/didOpen", "textDocument/didChange"):
        docs[u] = p["textDocument"]["text"] if "Open" in method else p["contentChanges"][-1]["text"]
        if "--dies-on=" + "x" in args and "DIE" in docs[u]:
            os._exit(1)
        versions[u] = p["textDocument"]["version"]
        if "--pull" not in args:
            publish(u, p["textDocument"]["version"])
        if "--asks-while-reading" in args and not disturbed:
            # Files pile up behind this one while it needs its settings.
            disturbed.append(u)
            time.sleep(1)
            send({"id": "q0", "method": "workspace/configuration", "params": {"items": [{"section": "x"}]}})
    elif method == "textDocument/didSave" and "--rust" in args:
        if ready.is_set():
            threading.Thread(target=rust_checks, args=(u, versions[u]), daemon=True).start()
    elif method == "textDocument/didSave" and "--pull" in args and "--compiler" in args:
        # As one that runs a compiler on what is on the disk.
        bad = [i for i, l in enumerate(open(path(u)).read().split("\n")) if "TYPE" in l]
        lines = docs[u].split("\n")
        send({"method": "textDocument/publishDiagnostics", "params": {"uri": u, "diagnostics": [{"range": spot(i, lines[i], "TYPE"), "severity": 1, "message": "wrong type"} for i in bad]}})
    elif method == "textDocument/didClose":
        docs.pop(u, None)
    elif method == "textDocument/diagnostic" and "--rust" in args and not ready.is_set():
        send({"id": m["id"], "result": {"kind": "full", "items": []}})
    elif method == "textDocument/diagnostic" and "--rust" in args and not disturbed:
        disturbed.append(u)
        send({"id": m["id"], "error": {"code": -32802, "message": "server cancelled the request", "data": {"retriggerRequest": True}}})
    elif method and "id" in m:
        send({"id": m["id"], "result": answer(m)})
