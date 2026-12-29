# Quickstart

In this procedure an agent changes one file in a project, asks you first, and you undo the change.

**Applies to:** macOS and Linux.

**Before you start:** [install Stewpot](install.md) and [connect a model](models.md). `stewpot doctor` has to name a sandbox and a provider. Use a project where a
wrong change does no harm.

## Give an agent a task

1. Go to the project, and start Stewpot.

   ```sh
   cd ~/my-project
   stewpot
   ```

   The first lines show the model, the folder, the mode and the sandbox. `Skipped config: … not trusted` is normal in a new folder: Stewpot does not
   use the settings of a project before you [trust it](#trust-the-project).

2. Type a task and press Enter.

   ```text
   Copy README.md to COPY.md
   ```

   Stewpot starts in manual mode. In this mode it asks before each step that no rule allows, also before it reads a file:

   ```text
   ╭──────────────────────────────────────────── needs your answer ─╮
   │ Run this command?                                              │
   │   cp README.md COPY.md                                         │
   │ Why you are asked: no allow rule matches this call             │
   │                                                                │
   │ ❯ y  Yes, this once                                            │
   │   s  Yes, and calls like it for the rest of this session       │
   │   n  No (esc)                                                  │
   ╰────────────────────────────────────────────────────────────────╯
   ```

3. Read the whole request, then press `y` to allow this one call, or `n` to refuse it.

   The step appears in the conversation, with `you said yes` beside it. When the agent is done, a line such as
   `Done in 10s, 502 tokens in and 15 out` follows.

4. Type `/quit` and press Enter. Stewpot prints the command that continues this session:

   ```text
   To go on later: stewpot resume 01a2c34b-b53c-71bd-ba7b-780647298cf2
   ```

## See and undo the change

1. Show what the latest session in this folder changed.

   ```sh
   stewpot review
   ```

   ```text
   == COPY.md (new)
   --- a/COPY.md
   +++ b/COPY.md
   @@ -0,0 +1,3 @@
   +# Hello
   +
   +A small project.
   ```

2. List the points that you can go back to.

   ```sh
   stewpot rewind
   ```

   Each line starts with the ID of a checkpoint, such as `cp_01a2c34bee4a73449e474c610dc399a0`, and names the files that the call changed.

3. Go back to before that call. Use the session and the checkpoint from the output of step 2.

   ```sh
   stewpot rewind SESSION CHECKPOINT
   ```

   Stewpot shows what will happen, and asks. A file that somebody else changed after the agent stays as it is. The conversation goes on in a new session,
   and the output has the command that undoes the rewind.

## Continue a session

```sh
stewpot resume                      # the latest session in this folder
stewpot sessions                    # all sessions, with their IDs
stewpot resume SESSION "And now?"   # one session, with the next request
```

## Do one task without the interface

```sh
stewpot run "Summarise this project"
```

`stewpot run` with a task does this task, prints the result and ends. The exit code is 0 when the agent finished its turn, and 2 when the turn ended in
another way, for example because the model could not be reached.

> **Caution:** exit code 0 does not mean that every step was allowed. Without a terminal nobody can answer, so Stewpot refuses what it would ask, prints
> `no input: rejecting`, and the agent goes on. Set [rules](permissions.md) before you use Stewpot in a script.

## Trust the project

Trust lets Stewpot use `.stewpot/config.toml` and `AGENTS.md` of a project.

> **Warning: loss of protection.** The settings of a trusted project can allow calls without asking, and start hooks and servers. Read them before you trust a
> folder that others wrote.

```sh
stewpot trust            # the current folder
stewpot trust --list     # what you trust
stewpot trust --remove   # take trust back
```

> **Warning: loss of protection.** Do not write `stewpot trust .` with a dot. In this version it trusts **every** folder. Use `stewpot trust` without a path, or the full path. If
> `stewpot trust --list` shows an empty line, every folder is trusted: `stewpot trust --remove .` takes that back.

## Next steps

- [Modes and permissions](permissions.md), so that Stewpot asks less often for what you always allow
- [Terminal](terminal.md) or [the web app](web.md)
- [Give agents your instructions](instructions.md)
- [Separate copies](copies.md) of the project
