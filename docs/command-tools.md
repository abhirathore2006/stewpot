# Tools made of a command

Give the agent a program of yours as a tool: with a name, a checked input and its own limits. The agent fills in the fields that you name. It cannot change
the program or add options, and no shell reads the command.

Applies to: macOS and Linux. On Windows there is no sandbox yet, so there the limits on files and hosts below are checked before a call, and do not hold
the program itself.

## Make one

1. Add this to `~/.stewpot/config.toml`:

   ```toml
   [tools.todo]
   description = "Finds TODO comments in one file of the project"
   command = ["/usr/bin/grep", "-n", "TODO", "{path}"]
   input_schema = { type = "object", properties = { path = { type = "string" } }, required = ["path"], additionalProperties = false }
   paths = { path = "read" }

   [tools.todo.capabilities]
   fs_read = ["workspace"]
   effect = "read_only"
   ```

2. Check the file. The last line ends in `has no mistakes`:

   ```sh
   stewpot config check
   ```

3. In the folder of a project, ask how a call would be decided. Nothing runs:

   ```sh
   stewpot explain cmd.todo '{"path":"main.rs"}'
   ```

   ```text
   decision  needs_user
   source    user
   effect    read_only
   reason    no allow rule matched; the user decides
   ```

4. To let the agent use it without a question, add a rule to the same file:

   ```toml
   [[allow]]
   id = "todo"
   match = "tool"
   tool = "cmd.todo"
   ```

   The command of step 3 now says `decision  approved`.

5. Check that a file outside the project is refused all the same:

   ```sh
   stewpot explain cmd.todo '{"path":"/etc/hosts"}'
   ```

   The decision is `rejected`, and the reason begins with `read outside declared scope`.

New sessions have the tool, under the name `cmd.todo`.

## Settings of a tool

In `[tools.NAME]`. `NAME` has at most 64 characters: lowercase letters, digits, `-` and `_`.

| Setting | Default | Meaning |
|---|---|---|
| `description` | required | What the model reads about the tool |
| `command` | required | The program and its arguments, as a list. The program is written out and cannot be a field |
| `input_schema` | no fields | JSON Schema of the input. Its type is `object` |
| `paths` | none | Fields that are paths, each `"read"` or `"write"`. They are checked against `fs_read` and `fs_write` before the call |
| `cwd` | `workspace` | Where the program starts: `workspace`, `scratch`, or a folder below one of them, such as `workspace/docs` |
| `timeout_ms` | 60000 | Time for one call, in milliseconds |
| `max_output` | 65536 | Output that is kept, in bytes |
| `allow_dash_values` | `false` | Lets a value that is a whole argument begin with `-`, as an option does |
| `role` | none | Takes the place of the built-in tool with that role |

In `[tools.NAME.capabilities]`:

| Setting | Default | Meaning |
|---|---|---|
| `fs_read` | not limited | Files and folders that the program can read. See below |
| `fs_write` | none | Files and folders that it can write |
| `network` | none | Hosts that it can reach. Your `sandbox.network` has to open each of them as well, by its name, with `*.` and its domain, or with `*` |
| `effect` | `mutating` | `read_only`, `mutating` or `destructive`: the most that it does |
| `idempotent` | `false` | It can be tried again after a failure |
| `parallel` | `false` | It can run beside other calls |

## Fields in the command

- `{path}` as a whole argument becomes one argument. A list becomes several, and a field that was left out takes the argument away.
- `{name}` inside an argument, as in `--name={name}`, puts the value there. If it was left out, the argument goes too.
- `{{` and `}}` stand for the braces themselves.

## What the program can read

**Warning:** without `fs_read`, the program can read every file that the agent's own commands can: all that no `deny` rule closes.

With `fs_read`, the sandbox opens these and nothing else:

- what `fs_read` and `fs_write` name (the folders of `[sandbox] write` are for the agent's own commands, so name one here if the tool needs it): `workspace`, `scratch`, a folder below one of them, `~/…` or a full path. Of a pattern such as `workspace/docs/*.md`,
  the folder that it begins in is opened, so all of `workspace/docs`. One that begins in no folder, such as `*.md`, is an error;
- the program, what is installed with it, the folders on your `PATH`, and in your own `config.toml` also files that `command` names by their full path.
  Of a program in the project, only the file and the folder that it is in, and not that folder if it is the project itself;
- the files of the system, and the folder for temporary files;
- if all of the project is named and it is a linked working tree of Git, the repository that it belongs to. In an [own copy](copies.md) of a project, also the
  Git objects of the project. If you work in a folder below the top of a repository, name its `.git` yourself, as in
  `fs_read = ["workspace", "~/code/shop/.git"]`.

`deny` rules close files also where `fs_read` names them. `fs_read = ["/"]` takes the limit away again.

A place in `fs_read` or `fs_write` that is a link out of the project, out of the scratchpad, out of a folder of `[sandbox] write` or out of
another folder that the tool can write is refused, because the agent could have made that link. The call ends with an error. Name the place that the link leads to instead.
For the same reason a folder of `[sandbox] write` opens nothing while it is a link in one of these places.

Tools of plugins have the same limits. One whose manifest has version 2 says what it needs in [`permissions`](hooks-and-plugins.md) instead.

## Tools of a project

A project can bring tools in `.stewpot/config.toml`. They load only when you [trust the project](settings.md). They cannot write outside the project and the
scratchpad, or name a host that your own settings do not open. One that asks for more is left out, and `stewpot config show` in that folder says why.

## If it does not work

| Message | Cause | What to do |
|---|---|---|
| `it starts in …, which its fs_read does not name` | The program would start in a folder that it cannot read | Add that folder to `fs_read`, or set `cwd` to one that is there |
| `this tool can only read what its fs_read names …` | The program failed, and its message speaks of a file that is closed or missing. Often it looks for its own settings | Add the file. On macOS, Git fails without `"~/.gitconfig"` if you have one. On Linux it goes on without your settings |
| `… is a link, or behind one, that leads to another place` | See the end of the part before this one | Name the place that the link leads to |
| `… does not say which folder it is in` | A pattern or name in `fs_read` begins in no folder | Begin it with `workspace/`, `scratch/`, `~/` or a full path |
| `read outside declared scope: …` | A field in `paths` names a file outside `fs_read` | Ask for another file, or add the folder |
| `value "…" may not start with '-'` | The value would be read as an option | Set `allow_dash_values = true` if the program takes any option safely |
