# Commands of your own

A command is a prompt that you keep in a file and start by its name: `/release 1.4`. It works in the terminal, the web app, the desktop app,
in editors and in every SDK.

## Make one

Put a Markdown file into `commands` in Stewpot's settings folder (`~/.stewpot/commands/release.md`). Its name is the name of the command: small
letters, digits and `-`, at most 40.

```markdown
---
description: Makes a release
argument-hint: VERSION
---
Make release $1. Run all tests first, and stop when one fails.
Then write the notes: $ARGUMENTS
```

- `description` says in one line what it does. Without it the file is not used.
- `argument-hint` shows what to type after the name.
- `$ARGUMENTS` becomes all that you typed, `$1` to `$9` the single words of it. Quotes keep words together: `/release "1.4 beta"`.
- Other fields, such as `model` or `allowed-tools`, are not used, and the session says so. A command runs nothing by itself and changes no
  mode and no rule. What the agent then does goes through your rules as always.

A file can be 64 KB, and a folder can have 200 of them. A new session sees what changed. What could not be used, and why, stands in the list of what
the session loaded.

## Where they come from

| From | Where | Name |
| --- | --- | --- |
| You | `commands/NAME.md` in Stewpot's settings folder | `/NAME` |
| A project | `.stewpot/commands/NAME.md`, once you [trust](settings.md) the project | `/NAME` |
| A [plugin](hooks-and-plugins.md#plugins) | `[commands.NAME]` with `file = "…"` in its manifest | `/PLUGIN.NAME` |

Stewpot's own commands come first, then yours, then those of the project. So a project cannot change what a name means that you use. A plugin
always has its own name in front.

## Whose words they are

Your message is what you typed, `/release 1.4`. The text of the command goes after it, and says who wrote it:

- **Yours** counts as your words.
- **That of a project or a plugin** does not. The agent reads that it was written by somebody else and gives no permission, and the reviewer of
  calls in auto mode does not take it for something you asked for.
- **That of a plugin** also counts as [untrusted content](untrusted-content.md), so risky calls after it are checked more strictly. So does a
  file that was changed after a session had read such content.

## Start one

| In | How |
| --- | --- |
| The terminal | Type `/` and choose. Enter puts the name into the box, and once more sends it |
| The web and desktop app | The same in the message box. For the first message of a new session, type the whole name |
| A script | `stewpot run --command release "1.4"`, also with `resume` |
| An editor | `stewpot acp --config`: the editor lists them. Without `--config` its sessions load only your limits |
| A program | `command/list`, then `turn/send` with `command` and the `text` after the name: see the [SDK reference](sdk-reference.md#commands) |

A command starts a turn of its own. While the agent works, wait for it or stop it first.
