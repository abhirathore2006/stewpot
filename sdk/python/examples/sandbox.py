#!/usr/bin/env python3
"""A sandbox of your own: `stewpot --sandbox-program ./sandbox.py run …`

Stewpot starts this once for each command and puts what the command may touch into the environment. This one uses
what the system has, sandbox-exec on macOS and bwrap on Linux. One that starts a container or a virtual machine
looks the same: turn the request into its options, and run the command in it.
"""

import json
import os
import sys


def main() -> None:
    q = json.loads(os.environ["STEWPOT_SANDBOX_REQUEST"])
    if q["version"] != 1:
        sys.exit("this sandbox knows only version 1 of the request")
    if q.get("read") is not None:
        sys.exit("this sandbox cannot limit what is read to some folders")
    # The longest path decides, so it comes last.
    rules = [(p, "write") for p in q["write"]] + [(p, "closed") for p in q["closed"]] + [(p, "read") for p in q["read_only"]]
    rules += [(o["path"], "write" if o["write"] else "read") for o in q["open"]]
    rules.sort(key=lambda r: len(r[0]))
    argv = mac(q, rules) if sys.platform == "darwin" else linux(q, rules)
    os.chdir(q["cwd"])
    # This process becomes the command, so its input, output, end and signals are those of the command.
    os.execve(argv[0], argv, q["env"])


def mac(q, rules):
    text = '(version 1)(allow default)(deny file-write*)(allow file-write* (subpath "/dev"))'
    for path, what in rules:
        place = "(subpath %s)" % json.dumps(path, ensure_ascii=False)
        text += {
            "write": "(allow file-read* file-write* %s)",
            "read": "(allow file-read* %s)(deny file-write* %s)" % (place, "%s"),
            "closed": "(deny file-read* file-write* %s)",
        }[what] % place
    if q["network"]["kind"] != "any":
        text += "(deny network*)"
    if q["network"]["kind"] == "proxy":
        text += '(allow network-outbound (remote ip "localhost:%d"))' % q["network"]["port"]
    return ["/usr/bin/sandbox-exec", "-p", text, "--", *q["command"]]


def linux(q, rules):
    argv = ["/usr/bin/bwrap", "--die-with-parent", "--new-session", "--unshare-all", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]
    if q["network"]["kind"] == "proxy":
        sys.exit("this sandbox cannot limit the network to some hosts")
    if q["network"]["kind"] == "any":
        argv += ["--share-net"]
    for path, what in rules:
        if not os.path.exists(path):
            continue
        if what != "closed":
            argv += ["--bind" if what == "write" else "--ro-bind", path, path]
        elif os.path.isdir(path):
            argv += ["--tmpfs", path]
        else:
            argv += ["--ro-bind", "/dev/null", path]
    return [*argv, "--chdir", q["cwd"], "--", *q["command"]]


main()
