# Other sandboxes

Every command that an agent runs is confined: by Seatbelt on macOS, by Bubblewrap on Linux. In their place each command can get a container, or a program of
your own can confine it.

## A container for each command

```toml
[sandbox.container]             # in ~/.stewpot/config.toml
image = "node:22"
program = "podman"              # optional: docker, podman, or the whole path of one
runtime = "runsc"               # optional: gVisor or Kata Containers
```

Or for one start, with `--sandbox-container IMAGE` or `STEWPOT_SANDBOX_CONTAINER`, and from an SDK with `sandboxContainer` of `spawn`. A project cannot choose one.

A command then sees the files of the image and its own places, such as the project and its scratchpad, each at the path that it has outside. Nothing else of
this computer is there, so what the command needs has to be in the image: compilers, `git`, and also the programs of hooks and local MCP servers. The image is
read-only, and what a command leaves in `/tmp` is gone after it.

- **Get the image first,** with `docker pull` or `docker build`. Stewpot fetches none by itself.
- **A stronger wall.** A container shares the kernel of this computer. With [gVisor](https://gvisor.dev) (`runsc`) a command talks to another kernel, and with
  [Kata Containers](https://katacontainers.io) (`kata`) it runs in a small virtual machine. Install one of them for Docker or Podman and name it as `runtime`.
- **The network is all or nothing.** A command has none, or all of it with `network = ["*"]`. One that may reach only some hosts is not started, because a
  container would not hold it to them.
- **It takes longer.** Each command waits for a container to start, usually less than a second, and more with a virtual machine.
- **It ends with the command,** also when Stewpot stops the command or is killed itself.

It is tried out at each start like [a program of your own](#what-stewpot-makes-sure-of), and nothing runs if it does not hold.

## A program of your own

```toml
[sandbox]
program = "~/bin/my-sandbox"    # in ~/.stewpot/config.toml
```

Or for one start, with `--sandbox-program PROGRAM` or `STEWPOT_SANDBOX_PROGRAM`, and from an SDK with `sandboxProgram` of `spawn`. A project cannot choose one.
There is a working one for both systems in [sdk/python/examples/sandbox.py](../sdk/python/examples/sandbox.py). `stewpot doctor` says whether yours is used.

### What it is told

Stewpot starts the program once for each command, hook, local MCP server and whatever else it confines. The request is JSON in the variable
`STEWPOT_SANDBOX_REQUEST`, and each SDK has a function that reads it:

```json
{
  "version": 1,
  "command": ["/bin/sh", "-c", "npm test"],
  "cwd": "/home/me/shop",
  "env": { "PATH": "/usr/bin:/bin" },
  "read_all": true,
  "read": ["/home/me/.ssh/known_hosts", "/home/me/shop/package-lock.json"],
  "write": ["/home/me/shop"],
  "closed": ["/home/me/.ssh", "/home/me/shop/keys/live.key"],
  "stay": ["/home/me/shop", "/home/me/shop/keys"],
  "network": { "kind": "proxy", "port": 50123 }
}
```

- **Paths.** Each is in one of `read`, `write` and `closed`, and the longest one that a file is or lies in decides. What none covers can be read, unless
  `read_all` is false: then the command gets only what programs of the system need besides. All are real paths without links. Patterns of deny rules are
  looked up before each command, so a file made while one runs is not covered until the next.
- **`stay`** has what must not be moved, deleted or replaced by a link, although it may be written. If `keys` could be renamed, the closed key in it would be
  open under its new name. On Linux it is enough to mount each of them onto itself.
- **Network.** `none` is not even this computer. `proxy` is only that port of 127.0.0.1, where Stewpot decides about each host; `env` has the variables that
  programs need for it. `any` is everything. With the first
  two, close the sockets of other programs too, such as that of Docker, which would do for a command what it cannot do itself.
- **`cpu_secs`, `memory_bytes` and `processes`** are there if they are limited. Stewpot watches its own processes, so a program that runs the command elsewhere,
  as Docker does, has to see to these itself.

### What it has to do

- Run `command` in `cwd` with `env` as all of its environment, so that it can do no more than this.
- Give it its own standard input and output, and end with the same code.
- End the command when it is ended itself. Stewpot kills it, so it cannot clean up then: let the container end with it.
- Refuse a `version` it does not know.

It runs outside of any sandbox, as you, and sees only the usual variables such as `PATH` and `HOME`, no keys of Stewpot's.

### What Stewpot makes sure of

- **It is tried out at each start.** Small commands in it try to read, write and move what is closed, to write elsewhere, and to reach this computer and a socket
  on it (if there is `curl`). If something gets through, or the program does not work, Stewpot does not start and says why. It does not go back to the other
  sandbox by itself.
- **It may refuse.** One that cannot limit the network to a proxy, or what is read, ends with an error for such a request, and that command does not run. The
  example does so for the proxy on Linux.
- **An agent cannot change it.** Its file tools may not write to the program. When it lies in a folder that a command may write to, that command does not run, so
  keep it outside of your projects. What the program itself loads is yours to look after.
- **The administrator** can choose one for everybody, and lock `sandbox.program` or `sandbox.container`; each lock covers both. When they limited which hosts may be reached, only one that they chose runs
  anything: Stewpot cannot be sure of another.

It is still as good as you make it: see [the threat model](threat-model.md#known-holes-and-limits).
