# Sandbox

The sandbox confines every command that an agent runs: by Seatbelt on macOS, by Bubblewrap on Linux. In place of these, each command can get a
container, or a program of your own can confine it.

**Applies to:** macOS and Linux. Windows has no sandbox, and neither way works there yet. You choose one in your own `config.toml`, for
one start, or from an SDK. A project cannot choose one. An administrator can choose one for everybody.

| | A container for each command | A program of your own |
| --- | --- | --- |
| What you need | Docker or Podman, and an image | A program that turns a request into a confined run |
| Hosts | None, or all | None, some, or all, if your program supports it |
| For one start | `--sandbox-container IMAGE` or `STEWPOT_SANDBOX_CONTAINER` | `--sandbox-program PROGRAM` or `STEWPOT_SANDBOX_PROGRAM` |
| SDKs, when they start Stewpot | `sandboxContainer`, `sandbox_container` | `sandboxProgram`, `sandbox_program` |

You can name only one of the two.

## A container for each command

> **Note:** Containers are tried in automatic tests on Linux, with Docker, with Podman, and with Docker and gVisor. They have not been tried on
> macOS or with Kata Containers.

### Turn it on

1. Get the image. Stewpot fetches none by itself.

   ```sh
   docker pull node:22
   ```

2. Name it in `~/.stewpot/config.toml`.

   ```toml
   [sandbox.container]
   image = "node:22"
   program = "podman"              # optional: docker, podman, or the whole path of one
   runtime = "runsc"               # optional: gVisor or Kata Containers
   ```

   Without `program`, Stewpot takes the first of `docker` and `podman` that it finds.

3. Check that it is used.

   ```sh
   stewpot doctor
   ```

   When it cannot be used, `doctor` prints `Nothing runs now:` and the reason. Stewpot does not go back to the other sandbox by itself.

### What a command has

| Part | In the container |
| --- | --- |
| Files | Those of the image, read-only, and the command's own places such as the project and its scratch folder, each at the path that it has outside. Nothing else of this computer |
| Programs | Those of the image. That goes for compilers and `git`, and also for the programs of hooks and local MCP servers |
| `/tmp` | Empty at the start, and gone after the command |
| Network | None, or all of it with `network = ["*"]`. A command that may reach only some hosts is not started |
| Rights | No capabilities, and it cannot gain any. What it writes belongs to you |
| Limits | Memory, processes and processor time, when they are set |
| End | It ends with the command, also when Stewpot stops the command or is killed itself |

A usual container shares the kernel of this computer. With [gVisor](https://gvisor.dev) (`runsc`) a command talks to another kernel,
and with [Kata Containers](https://katacontainers.io) (`kata`) it runs in a small virtual machine. Install one of them for Docker or
Podman and name it as `runtime`.

Each command waits until its container has started. [Credentials](credentials.md) are not added, because no proxy is between.

## A program of your own

### Turn it on

1. Write the program, or copy the example `sdk/python/examples/sandbox.py` from the repository. It works on macOS and Linux.

2. Put it outside your projects, and make it executable.

   ```sh
   chmod +x ~/bin/my-sandbox
   ```

3. Name it in `~/.stewpot/config.toml`.

   ```toml
   [sandbox]
   program = "~/bin/my-sandbox"
   ```

4. Check that it is used.

   ```sh
   stewpot doctor
   ```

   It prints `Commands run in your own sandbox program instead. It was tried out, and held.`

### What it is told

Stewpot starts the program once for each command, hook, local MCP server and whatever else it confines. The request is JSON in the
variable `STEWPOT_SANDBOX_REQUEST`. The SDKs read it with `sandboxRequest` and `sandbox_request`.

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

| Field | Meaning |
| --- | --- |
| `read`, `write`, `closed` | Each path is in one of them, and the longest one that a file is or lies in decides. All are real paths without links. Patterns of deny rules are looked up before each command, so a file made while one runs is not covered until the next |
| `read_all` | Whether a path that no list covers can be read. When it is false, the command gets only what programs of the system need besides |
| `stay` | What must not be moved, deleted or replaced by a link, although it may be written. If `keys` could be renamed, the closed key in it would be open under its new name. On Linux it is enough to mount each of them onto itself |
| `network` | `none`: nothing, not even this computer. `proxy`: only that port of 127.0.0.1, where Stewpot decides about each host; `env` has the variables that programs need for it. `any`: everything. With `none` and `proxy`, close the sockets of other programs too, such as that of Docker |
| `cpu_secs`, `memory_bytes`, `processes` | There if they are limited. Stewpot watches its own processes. A program that runs the command elsewhere, as Docker does, has to see to these itself |

### What it has to do

- Run `command` in `cwd` with `env` as all of its environment.
- Give it its own standard input and output, and end with the same code.
- End the command when it is ended itself. Stewpot kills it, so it cannot clean up then.
- End with an error for a request that it cannot fulfil, such as a network it cannot limit. That command does not run then.
- Refuse a `version` it does not know.

> **Warning: loss of protection.** The program runs outside of any sandbox, as you. A mistake in it opens what it was meant to close.

It sees only the usual variables such as `PATH` and `HOME`, and no keys of Stewpot's.

## What Stewpot makes sure of

At each start Stewpot tries the container or the program with small commands. They try to:

- read, write and move what is closed;
- write to what may only be read, and to places outside;
- reach this computer and a socket on it, when there is `curl`.

If something gets through, or the trial takes more than 20 seconds, Stewpot does not start any command and says why. The trial cannot
find a mistake that shows only in other cases.

- **An agent cannot change the program.** When it lies in a folder that a command may write to, that command does not run. What the program
  itself loads is yours to look after.
- **Hosts that an administrator limited** hold only when the administrator chose the program too. With another program nothing runs then.

An administrator can lock `sandbox.program` or `sandbox.container`; each lock covers both. See also the
[known security limits](known-limits.md).

## If something goes wrong

| Message | Cause | Action |
| --- | --- | --- |
| `the container image … is not used. If it is not here yet, get it with …` | The image is missing, or Docker does not answer. The end of the message has what Docker said | Pull the image, or start Docker |
| `there is no docker or podman here to run containers with` | Neither is installed where Stewpot looks | Give the whole path as `program` |
| `a container cannot be held to some hosts, only to none, so nothing was started. …` | The network setting names hosts | Set none or all, or use the sandbox of the system |
| `the sandbox program … is not a file; give its whole path` | The path is not complete | Write the whole path |
| `the sandbox program … is not used, because …` | The trial failed. The rest names what got through | Correct the program |
| `the sandbox program … lies where commands may write, so it could be changed by one; move it` | It is in a project | Move it elsewhere |
