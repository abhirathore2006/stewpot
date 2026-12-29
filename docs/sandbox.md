# A sandbox of your own

Every command that an agent runs is confined: by Seatbelt on macOS, by Bubblewrap on Linux. You can put a program of your own in their place, such as one that
starts a container.

```toml
[sandbox]
program = "~/bin/my-sandbox"    # in ~/.stewpot/config.toml
```

Or for one start, with `--sandbox-program PROGRAM` or `STEWPOT_SANDBOX_PROGRAM`, and from an SDK with `sandboxProgram` of `spawn`. A project cannot choose one.
There is a working one for both systems in [sdk/python/examples/sandbox.py](../sdk/python/examples/sandbox.py). `stewpot doctor` says whether yours is used.

## What it is told

Stewpot starts the program once for each command, hook, local MCP server and whatever else it confines. The request is JSON in the variable
`STEWPOT_SANDBOX_REQUEST`, and each SDK has a function that reads it:

```json
{
  "version": 1,
  "command": ["/bin/sh", "-c", "npm test"],
  "cwd": "/home/me/shop",
  "env": { "PATH": "/usr/bin:/bin" },
  "write": ["/home/me/shop"],
  "closed": ["/home/me/.ssh"],
  "read_only": ["/home/me/shop/package-lock.json"],
  "open": [{ "path": "/home/me/.ssh/known_hosts", "write": false }],
  "network": { "kind": "proxy", "port": 50123 }
}
```

- **Paths.** The longest listed path that a file is or lies in decides. What no path covers can be read, or, with a `read` list, cannot. All are real paths
  without links. Patterns of deny rules are looked up before each command, so a file made while one runs is not covered until the next.
- **Network.** `none` is not even this computer. `proxy` is only that port of 127.0.0.1, where Stewpot decides about each host; `env` has the variables that
  programs need for it. `any` is everything.
- **`cpu_secs`, `memory_bytes` and `processes`** are there if they are limited. Stewpot watches its own processes, so a program that runs the command elsewhere,
  as Docker does, has to see to these itself.

## What it has to do

- Run `command` in `cwd` with `env` as all of its environment, so that it can do no more than this.
- Give it its own standard input and output, and end with the same code.
- End the command when it is ended itself. Stewpot kills it, so it cannot clean up then: let the container end with it.
- Refuse a `version` it does not know.

It runs outside of any sandbox, as you, and sees only the usual variables such as `PATH` and `HOME`, no keys of Stewpot's.

## What Stewpot makes sure of

- **It is tried out at each start.** A small command in it tries to read and write what is closed, to write elsewhere, and to reach this computer (if there is
  `curl`). If something gets through, or the program does not work, Stewpot does not start and says why. It does not go back to the other sandbox by itself.
- **A command cannot change it.** When the program lies in a folder that a command may write to, that command does not run.
- **The administrator** can choose one for everybody, and lock `sandbox.program`. When they limited which hosts may be reached, only one that they chose runs
  anything: Stewpot cannot be sure of another.

It is still as good as you make it: see [the threat model](threat-model.md#known-holes-and-limits).
