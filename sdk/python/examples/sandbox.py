#!/usr/bin/env python3
"""A sandbox of your own: `stewpot --sandbox-program ~/bin/sandbox.py run …`

Stewpot starts this once for each command and puts what the command may touch into the environment. This one uses
what the system has, sandbox-exec on macOS and bwrap on Linux. One that starts a container or a virtual machine
looks the same: turn the request into its options, and run the command in it. Keep it outside of your projects.
"""

import json
import os
import platform
import struct
import sys

# Without these, few programs run. Each service that is added here can act for a command, outside of the sandbox.
SERVICES = ["system.opendirectoryd.libinfo", "system.notification_center", "system.logger", "logd", "diagnosticd"]
TLS = ["SecurityServer", "trustd", "trustd.agent", "ocspd", "SystemConfiguration.configd"]
NAMES = ["dnssd.service", "mDNSResponder", "networkd", "SystemConfiguration.DNSConfiguration", "nehelper"]
MAC = "/bin /sbin /usr /System /Library /private/etc /private/var/db/timezone /private/var/db/dyld /private/var/select /dev /opt/homebrew"
LINUX = "/usr /bin /sbin /lib /lib32 /lib64 /etc"


def main() -> None:
    q = json.loads(os.environ["STEWPOT_SANDBOX_REQUEST"])
    if q["version"] != 1:
        sys.exit("this sandbox knows only version 1 of the request")
    # The longest path decides, so it comes last.
    rules = sorted(((p, what) for what in ("write", "read", "closed") for p in q[what]), key=lambda r: len(r[0]))
    argv = mac(q, rules) if sys.platform == "darwin" else linux(q, rules)
    os.chdir(q["cwd"])
    # This process becomes the command, so its input, output, end and signals are those of the command.
    os.execve(argv[0], argv, q["env"])


def text(s):
    if any(ord(c) < 32 for c in s):
        sys.exit("this sandbox takes no control characters in paths")
    return json.dumps(s, ensure_ascii=False)


def services(names):
    return "(allow mach-lookup %s)" % " ".join('(global-name "com.apple.%s")' % n for n in names)


def mac(q, rules):
    p = "(version 1)(deny default)(allow process-exec)(allow process-fork)(allow signal (target same-sandbox))"
    p += "(allow process-info* (target same-sandbox))(allow sysctl-read)(deny sysctl-read (sysctl-name-prefix \"kern.procargs\"))"
    p += "(allow pseudo-tty)(allow ipc-posix-sem)" + services(SERVICES)
    if q["read_all"]:
        p += "(allow file-read*)"
    else:
        p += '(allow file-read-metadata)(allow file-read* (literal "/") %s)' % " ".join("(subpath %s)" % text(d) for d in MAC.split())
    p += '(allow file-write* file-ioctl (literal "/dev/null") (literal "/dev/zero") (literal "/dev/tty") (literal "/dev/ptmx")'
    p += ' (regex #"^/dev/(fd/|ttys)[0-9]+$"))'
    for path, what in rules:
        place = "(subpath %s)" % text(path)
        if what == "write":
            p += "(allow file-read* file-write* process-exec %s)" % place
        elif what == "read":
            p += "(allow file-read* process-exec %s)(deny file-write* %s)" % (place, place)
        else:
            p += "(deny file-read* file-write* process-exec %s)" % place
    if q["stay"]:
        stay = " ".join("(literal %s)" % text(s) for s in q["stay"])
        p += "(deny file-write-unlink %s)(deny file-write-create (require-all (vnode-type SYMLINK) (require-any %s)))" % (stay, stay)
    net = q["network"]
    if net["kind"] == "any":
        p += "(allow network*)(allow system-socket)" + services(TLS + NAMES)
    elif net["kind"] == "proxy":
        p += '(allow network-outbound (remote ip "localhost:%d"))' % net["port"] + services(TLS)
    return ["/usr/bin/sandbox-exec", "-p", p, "--", *q["command"]]


def linux(q, rules):
    argv = ["/usr/bin/bwrap", "--die-with-parent", "--new-session", "--unshare-all"]
    if q["read_all"]:
        argv += ["--ro-bind", "/", "/"]
    else:
        for d in LINUX.split():
            if os.path.islink(d):
                argv += ["--symlink", os.readlink(d), d]
            elif os.path.isdir(d):
                argv += ["--ro-bind", d, d]
    argv += ["--dev", "/dev", "--proc", "/proc"]
    kind = q["network"]["kind"]
    if kind == "proxy":
        sys.exit("this sandbox cannot limit the network to some hosts")
    if kind == "any":
        argv += ["--share-net"]
    else:
        argv += ["--seccomp", str(no_sockets())]
    listed = {p for p, _ in rules}
    # What is mounted on itself cannot be moved.
    for path, what in sorted(rules + [(p, "write") for p in q["stay"] if p not in listed], key=lambda r: len(r[0])):
        if not os.path.exists(path):
            continue
        if what != "closed":
            argv += ["--bind" if what == "write" else "--ro-bind", path, path]
        elif os.path.isdir(path):
            argv += ["--tmpfs", path]
        else:
            argv += ["--ro-bind", "/dev/null", path]
    return [*argv, "--chdir", q["cwd"], "--", *q["command"]]


def no_sockets():
    """A seccomp filter without Unix sockets: through them, the likes of Docker act for a command."""
    known = {"x86_64": (0xC000003E, 41), "aarch64": (0xC00000B7, 198)}
    if platform.machine() not in known:
        sys.exit("this sandbox does not know this processor")
    arch, socket = known[platform.machine()]
    load, equal, least, give = 0x20, 0x15, 0x35, 0x06
    # Another architecture, x32 and io_uring are ENOSYS, and a socket of the family AF_UNIX is EPERM.
    program = [(load, 0, 0, 4), (equal, 0, 7, arch), (load, 0, 0, 0), (least, 5, 0, 0x40000000), (equal, 4, 0, 425)]
    program += [(equal, 0, 2, socket), (load, 0, 0, 16), (equal, 2, 0, 1)]
    program += [(give, 0, 0, 0x7FFF0000), (give, 0, 0, 0x00050000 | 38), (give, 0, 0, 0x00050000 | 1)]
    fd = os.memfd_create("filter", 0)
    os.write(fd, b"".join(struct.pack("=HBBI", *line) for line in program))
    os.lseek(fd, 0, os.SEEK_SET)
    return fd


main()
