#!/usr/bin/env python3
"""Runs the desktop app for real: its window against a real service with a scripted model, and then
against a hostile page that takes the place of a Stewpot. On Linux it needs a display, a session bus,
openbox, wmctrl, xdotool and dunst:

    xvfb-run -a dbus-run-session -- desktop/smoke.py <stewpot-desktop> <stewpot>

Everything is in a temporary folder, and only programs it started are stopped."""
import contextlib
import http.server
import json
import os
import pathlib
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import urllib.request
import time

APP, POT = (os.path.abspath(a) for a in sys.argv[1:3])
SHOTS = pathlib.Path(sys.argv[3]) if len(sys.argv) > 3 else None
LINUX = sys.platform == "linux"
# On someone's own Mac the app keeps no sign-in, and does not ask to show notifications.
MINE = not LINUX and "CI" not in os.environ
started = []

# What a hostile page tries, from its own origin and inside a frame without one.
HOSTILE = """<!doctype html><title>x</title><body><script>
const framed = window !== window.top;
const out = {};
const names = ['places','open_place','add_place','forget_place','plugin:event|listen','plugin:event|emit','plugin:window|close','plugin:window|set_title',
  'plugin:webview|create_webview_window','plugin:app|version','plugin:path|resolve_directory','plugin:window-state|save_window_state','plugin:menu|new','plugin:tray|new','plugin:image|new','plugin:resources|close'];
const args = {url:null, address:'https://evil.example', event:'x', target:{kind:'Any'}, handler:1, label:'pot', options:{label:'z',url:'https://evil.example'}, directory:1, kind:'Menu', rid:1};
const short = (p) => Promise.race([p.then((v) => 'ALLOWED ' + JSON.stringify(v), (e) => 'refused: ' + e), new Promise((r) => setTimeout(() => r('no answer'), 2500))]);
(async () => {
  const t = window.__TAURI_INTERNALS__;
  out.internals = typeof t;
  await Promise.all(names.map(async (n) => { out[n] = t ? await short(t.invoke(n, args)) : 'refused: nothing there'; }));
  out['ipc:'] = await short(fetch('ipc://localhost/places', {method: 'POST', body: '{}'}).then((r) => { if (!r.ok) throw r.status; return r.text(); }));
  out.open = String(window.open('tauri://localhost/places.html'));
  if (framed) { parent.postMessage(out, '*'); return; }
  // Once more from a frame without an origin, as an artifact would have.
  out.frame = await new Promise((r) => {
    addEventListener('message', (e) => r(e.data));
    const f = document.createElement('iframe');
    f.sandbox = 'allow-scripts';
    f.src = '/';
    document.body.append(f);
    setTimeout(() => r({frame: 'no answer'}), 15000);
  });
  await fetch('/report', {method: 'POST', body: JSON.stringify(out)});
  location.href = 'file:///etc/passwd';
  setTimeout(() => { location.href = 'tauri://localhost/places.html'; }, 300);
  setTimeout(() => { location.href = 'http://example.com/plain'; }, 600);
  setTimeout(() => { location.href = 'https://example.com/out'; }, 1500);
  setTimeout(() => { fetch('/still-here', {method: 'POST', body: '{}'}); }, 3000);
})();
</script></body>"""

# WebRTC asks the server that is named here for its address, which no rule of a browser forbids.
CALLS = "try { const p = new RTCPeerConnection({ iceServers: [{ urls: 'stun:127.0.0.1:PORT' }] }); p.createDataChannel('x'); p.createOffer().then((o) => p.setLocalDescription(o)); } catch {}"
# A page of a plugin that wants out of its frame, to take what it was shown along. `SHELL` shows it as the app does.
LEAVES = """<body><a id=a target=_blank href="https://example.com/blank">x</a><a id=b target=_top href="https://example.com/top">x</a>
<form id=f action="https://example.com/form"></form><iframe id=i srcdoc="<script>CALLS</script>"></iframe><script>
try { const t = document.getElementById('i').getAttribute('srcdoc'); document.write('<ifr'); document.write('ame srcdoc="' + t + '"></iframe>'); } catch {}
CALLS
const tries = [() => window.open('https://example.com/open'), () => document.getElementById('a').click(), () => document.getElementById('b').click(),
  () => { top.location.href = 'https://example.com/parent'; }, () => document.getElementById('f').submit(), () => { location.href = 'https://example.com/self'; }];
tries.forEach((t, i) => setTimeout(() => { parent.postMessage({ tried: i }, '*'); try { t(); } catch {} }, 600 * i));
</script></body>"""
SHELL = """const f = document.createElement('iframe');
const tried = [];
addEventListener('message', async (e) => {
  if (e.data.stewpotFrame) f.contentWindow.postMessage({ stewpotPage: await (await fetch('/leaves')).text() }, '*');
  if ('tried' in e.data) tried.push(e.data.tried);
  // Soon, as macOS stops a window that nobody sees after some seconds.
  if (tried.length === 6) setTimeout(() => fetch('/tried', { method: 'POST', body: JSON.stringify(tried) }), 1000);
});
f.setAttribute('sandbox', 'allow-scripts allow-forms');
f.src = '/frame';
document.body.append(f);
"""


def say(text):
    print("==", text, flush=True)


def wait(what, f, seconds=30):
    until = time.time() + seconds
    while time.time() < until:
        r = f()
        if r:
            return r
        time.sleep(0.2)
    raise SystemExit(f"FAILED: {what} did not happen")


def run(*a, env=None, ok=True):
    r = subprocess.run([str(x) for x in a], env=env, capture_output=True, text=True, timeout=30)
    if ok and r.returncode:
        raise SystemExit(f"FAILED: {a}: {r.stdout}{r.stderr}")
    return r.stdout


def start(args, env, **k):
    p = subprocess.Popen(args, env=env, **k)
    started.append(p)
    return p


def end(p):
    p.send_signal(signal.SIGTERM)
    p.wait(40)


def answers(port):
    with socket.socket() as s:
        s.settimeout(1)
        return s.connect_ex(("127.0.0.1", port)) == 0


def windows(name, visible=True):
    a = ["xdotool", "search"] + (["--onlyvisible"] if visible else []) + ["--name", name]
    return run(*a, ok=False).split()


def shot(name):
    if SHOTS and LINUX:
        SHOTS.mkdir(parents=True, exist_ok=True)
        run("import", "-window", "root", SHOTS / f"{name}.png")


def main(tmp):
    home, data, notes = tmp / "home", tmp / "data", tmp / "notes"
    for d in (home, notes, tmp / "ws"):
        d.mkdir()
    # Two scripted answers: one ends at once, one asks for permission.
    script = tmp / "script.json"
    steps = [{"text": "All is well."}, {"tool_calls": [{"name": "core__shell", "input": {"command": "git push origin main"}}]}]
    script.write_text(json.dumps({"steps": steps}))
    wrapper = tmp / "stewpot"
    wrapper.write_text(f'#!/bin/sh\nexec "{POT}" --fake-model "{script}" "$@"\n')
    wrapper.chmod(0o755)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("STEWPOT", "XDG_CONFIG", "XDG_DATA", "XDG_CACHE", "XDG_STATE"))}
    env |= {"HOME": str(home), "STEWPOT_DATA_DIR": str(data), "STEWPOT_BIN": str(wrapper), "STEWPOT_DESKTOP_TEST": str(notes), "WEBKIT_DISABLE_DMABUF_RENDERER": "1"}
    pot = lambda *a: run(POT, *a, env=env)
    note = lambda n: (notes / n).read_text() if (notes / n).exists() else ""
    if LINUX:
        start(["openbox"], env, stderr=subprocess.DEVNULL)
        # On a desktop it runs before any app. A window opened while it starts can stay hidden.
        wait("the window manager", lambda: "Openbox" in run("wmctrl", "-m", ok=False))
        start(["dunst"], env, stderr=subprocess.DEVNULL)

    folder = home / ("Library/Application Support" if sys.platform == "darwin" else ".config") / "io.github.abhirathore2006.stewpot"
    places = folder / "places.json"
    if MINE:
        folder.mkdir(parents=True)
        places.write_text('{"notify": false}')

    say("the app starts the service, and signs in without a link being copied")
    app = start([APP], env)
    wait("the sign-in", lambda: data.exists() and "Stewpot app on" in pot("web", "devices"), 60)
    port = int(json.loads((data / "auth/web-host.json").read_text()).rsplit(":", 1)[1])
    assert "code=" not in "".join(p.read_text(errors="replace") for p in home.rglob("*") if p.is_file() and p.suffix in (".log", ".json", ".txt"))

    say("finished work and an open request are told outside the window")
    pot("schedules", "add", "report", "Look.", "--every", "9h", "--workspace", tmp / "ws")
    if LINUX:
        w = wait("the window", lambda: windows("^Stewpot$"))
        time.sleep(2)
        shot("team")
        # Closed as its button does, so nobody looks at it. The app stays.
        run("wmctrl", "-i", "-c", hex(int(w[0])))
        wait("the window to go", lambda: not windows("^Stewpot$"))
    time.sleep(4)
    pot("schedules", "run", "report")
    if LINUX:
        assert app.poll() is None, "closing the window ended the app"
        wait("the news", lambda: "has finished" in note("told"))
        run("dunstctl", "close-all", env=env)
    pot("schedules", "run", "report")
    wait("the count", lambda: note("title") == "(1) Stewpot")
    if LINUX:
        wait("the news", lambda: "needs your permission" in note("told"))
        wait("the notification", lambda: run("dunstctl", "count", "displayed", env=env).strip() != "0")
        run("dunstctl", "action", env=env)
        wait("a click on the notification to bring the window back", lambda: windows("Stewpot$"))
        time.sleep(1)
        shot("requests")

    say("the app asks the page how it looks")
    assert json.loads(wait("the look", lambda: note("look"))) == ["auto", "default", "usual"], note("look")
    print("speech recognition in the web view:", note("speech"))

    say("a second start only shows the first one")
    second = start([APP], env)
    assert second.wait(20) == 0 and app.poll() is None

    say("quitting ends the service that the app started")
    end(app)
    assert app.returncode == 0, app.returncode
    wait("the service to end", lambda: not answers(port))

    say("a service that runs already is used, and left alone")
    err = open(tmp / "service.log", "w")
    service = start([str(wrapper), "service", "--web", f"127.0.0.1:{port}"], env, stderr=err)
    wait("the service", lambda: "running" in (tmp / "service.log").read_text())
    before = pot("web", "devices").count("Stewpot app on")
    (notes / "title").write_text("")
    app = start([APP], env)
    wait("the request, which is still open", lambda: note("title") == "(1) Stewpot", 60)
    devices = pot("web", "devices").count("Stewpot app on")
    assert devices == before + MINE, devices
    end(app)
    assert service.poll() is None and answers(port)
    real = {}
    for path in ("/", "/frame"):
        with urllib.request.urlopen(f"http://127.0.0.1:{port}{path}") as r:
            real[path] = (r.headers["content-security-policy"], r.read())
    end(service)

    say("a page in a frame does not get out of it, nor into the browser")
    said = {}
    # What is served: the policy and the page of each path. Policies and `/frame` are those of the real service.
    calls = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    calls.bind(("127.0.0.1", 0))
    calls.setblocking(False)
    leaves = LEAVES.replace("CALLS", CALLS.replace("PORT", str(calls.getsockname()[1])))
    served = {
        "/": (real["/"][0], b'<!doctype html><title>x</title><body><script src="/shell.js"></script></body>'),
        "/shell.js": ("", SHELL.encode()),
        "/leaves": ("", leaves.encode()),
        "/frame": real["/frame"],
    }

    class Page(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            policy, body = served.get(self.path, ("", b""))
            self.send_response(200 if body else 404)
            self.send_header("content-type", "text/javascript" if self.path.endswith(".js") else "text/html")
            if policy:
                self.send_header("content-security-policy", policy)
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self):
            said[self.path] = json.loads(self.rfile.read(int(self.headers["content-length"])))
            self.send_response(200)
            self.end_headers()

        def log_message(self, *_):
            pass

    web = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
    threading.Thread(target=web.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{web.server_port}"
    assert list(folder.glob("*window-state*")), "the size of the window was not kept"
    places.write_text(json.dumps({"chosen": url, "places": [{"name": "hostile", "url": url}], "notify": False}))
    kept = places.read_text()
    (notes / "look").unlink()
    app = start([APP], env)
    tried = wait("the page in the frame", lambda: said.get("/tried"), 60)
    assert tried == [0, 1, 2, 3, 4, 5] and not note("browser"), (tried, note("browser"))
    with contextlib.suppress(BlockingIOError):
        raise AssertionError(f"it reached the network: {calls.recv(2000)}")
    end(app)

    say("a hostile page in the place of a Stewpot gets nothing")
    served = {"/": ("", HOSTILE.encode())}
    app = start([APP], env)
    r = wait("the report", lambda: said.get("/report"), 60)
    print(json.dumps(r, indent=1))
    for tried in (r.pop("frame"), r):
        bad = {k: v for k, v in tried.items() if k not in ("internals", "open") and not v.startswith("refused")}
        assert not bad, bad
        assert len(tried) > 16 and tried["open"] in ("null", "undefined"), tried
    wait("the page to stay", lambda: "/still-here" in said)
    assert note("browser") == "https://example.com/out", note("browser")
    # Only a page that the window is signed in to is asked how it looks.
    assert not note("look"), note("look")
    assert places.read_text() == kept
    end(app)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as t:
        try:
            main(pathlib.Path(t).resolve())
            say("passed")
        finally:
            for p in reversed(started):
                if p.poll() is None:
                    p.terminate()
                    try:
                        p.wait(30)
                    except subprocess.TimeoutExpired:
                        p.kill()
