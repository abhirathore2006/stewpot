# Give agents your instructions and skills

Instructions are text that agents follow in a project. Skills are instructions that an agent loads only when a task needs them.

**Applies to:** folders that you [trust](quick-start.md#trust-the-project). Your own skills count everywhere.

## Write instructions for a project

1. Create `AGENTS.md` at the top of the project.

   ```markdown
   Use tabs. Run `make test` before you say that something is done.
   ```

2. Trust the folder, if you did not do that before.

   ```sh
   stewpot trust
   ```

3. Start a session. `stewpot run` prints a line that begins with `skipped:` for each file that it does not use, with the reason.

`.stewpot/instructions.md` works in the same way. Use it for text that other programs should not read.

## Write instructions for a subfolder

Put an `AGENTS.md` into the subfolder. The agent gets it when it first reads or changes a file there or below. The session shows it:

```text
→ core.read web/a.css
✓ core.read (1 lines)
  Follows web/AGENTS.md
```

The agent gets each file once. It gets it again after a long conversation was summed up, and when you change the file.

## Add a skill

1. Create a folder with a file `SKILL.md`. For example `~/.stewpot/skills/release-notes/SKILL.md`:

   ```markdown
   ---
   name: release-notes
   description: How to write release notes for this company
   ---
   Write one line for each change. Begin with what the user can do now.
   ```

2. Start a new session. The agent sees the name and the description, and loads the text with the tool `core.skill` when it needs it. In manual mode you are asked, unless a
   rule allows it.

| Folder | Counts |
| --- | --- |
| `.stewpot/skills` in the project | In this project, once you trust it |
| `skills` in [your settings folder](settings.md#where-the-folders-are), usually `~/.stewpot/skills` | Everywhere |
| `skills` of a [plugin](plugins.md) | Where the plugin is on |

When two skills have the same name, the first in this table counts. A skill gives no permission: scripts that it names run through the same rules as other commands. A
`SKILL.md` can have 256 KiB, and a session can have 200 skills. To leave one out, name it in `disabled` below `[skills]`.

## Use files of other tools

```sh
stewpot run --import claude
```

| `--import` | Instructions | Skills, in the project and in your home folder |
| --- | --- | --- |
| `agents` | `AGENTS.md` | `.agents/skills`, also in folders above, up to the top of the repository |
| `claude` | `CLAUDE.md`, `.claude/CLAUDE.md`, `.claude/rules/**/*.md` | `.claude/skills` |
| `codex` | `AGENTS.md` | `.agents/skills` |
| `cursor` | `.cursorrules`, `.cursor/rules/**/*.md` and `.mdc` | `.cursor/skills` |

- The project has to be trusted.
- Deny rules of Claude Code count too. Allow rules of other tools never count.
- Hooks and MCP servers wait until you approve them: [hooks](hooks.md), [MCP servers](mcp.md).
- Stewpot writes nothing into the folders of other tools.

A rules file can name the files that it is for: `paths` for Claude Code, `globs` for Cursor. The agent gets it when it first reads or changes one of them:

```markdown
---
paths:
  - "src/api/**/*.{ts,tsx}"
---
Every endpoint checks its input.
```

A Cursor rule without files and without a description is left out. Rules files in subfolders, such as `web/.claude/rules`, and those in your home folder are not read.

### Turn all imports off

```toml
[flags]
"import.cross_harness" = false
```

Nothing of another tool is used then, also with `--import`. `AGENTS.md` at the top stays, because Stewpot reads it itself. A project cannot set this.

## Limits

- Of one file with instructions, 64 KiB are given; of all together, 256 KiB. A file of more than 1 MiB is not read.
- A file that a [deny rule](permissions.md#forbid-something) closes is not used. Nor is a link that leads out of the project.
- Other Git repositories inside the project, and folders such as `node_modules`, `vendor` and `third_party`, are left out.
- Stewpot does not give an agent instructions that the agent may have written: an `AGENTS.md` in a subfolder that this session or its subagents changed, or one on the list
  of files with [untrusted content](untrusted-content.md).
- [External agents](external-agents.md) read such files by their own rules.
