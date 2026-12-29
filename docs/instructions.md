# Instructions of a project

In a folder you trust, `AGENTS.md` and `.stewpot/instructions.md` at the top are given to every agent from the start. A subfolder can have an `AGENTS.md` of
its own. An agent gets it when it first reads or changes a file in that folder or below, with those of the folders above, and the session shows
`Follows web/AGENTS.md`. If its first call there is a change, the instructions come right after it.

- **Each is given once.** After a long conversation was summed up, it is given again when the agent comes back to the folder. If you change it, the
  new text is given the next time the agent reads or changes something there.
- **What an agent may have written is no instruction.** An `AGENTS.md` that this session changed is not given to it, nor one that its lead agent
  or another subagent of that changed, nor any while a command of theirs runs in the background. The same goes for one on the list of
  [files with untrusted content](untrusted-content.md). With `checkpoints` turned off, nobody knows what commands changed, so nothing is given after the
  first command that is not read-only.
- **Your rules hold.** Deny rules, masking and trust are the same as for the file at the top. A link may lead to another file in the project, and
  not out of it.
- **Folders of others are left out:** other Git repositories inside the project, such as submodules, and what tools install or
  a project keeps of others: `node_modules`, `vendor`, `third_party`, `site-packages`, `Carthage` and the like.
- **At most 64 KiB of each** and 256 KiB of all are given between two summaries.

The files at the top keep to these rules too: a deny rule closes them, a link leads to a file in the project or is left out, and one of more than
1 MiB is not read. The same holds for the project's settings and skills; a skill may also be a link to one of your own. A rule that only forbids
writing leaves them all readable. All that are given from the start have 256 KiB together. What is left out is said when `stewpot run` starts.

External agents read such files by their own rules.

### Rules of Claude Code and Cursor

`stewpot run --import claude` and `--import cursor` also read the rules files of these harnesses, `.claude/rules/**/*.md` and `.cursor/rules/**/*.mdc`
or `.md`. A file that names the files it is for is given when the agent first reads or changes one of them, and all said above
counts for it too. The others are given from the start.

```markdown
---
paths:
  - "src/api/**/*.{ts,tsx}"
---
Every endpoint checks its input.
```

- **Each is read as its own harness reads it.** Claude Code's `paths: "*.md"` is for such files in every folder, Cursor's `globs: *.md` only for those
  at the top.
- **A Cursor rule with only a description** is given from the start. One with neither files nor a description is left out, as Cursor gives it
  only when somebody names it.
- **What is left out and why** is printed when `stewpot run` starts. The protocol's `config/explain` also names the files each rule is for.
- Rules files in subfolders, such as `web/.claude/rules`, and those in your home folder are not read.

### Turn all imports off

```toml
[flags]
"import.cross_harness" = false
```

Then nothing of another harness is used, also with `--import`: no instructions, rules, deny rules, skills, hooks or MCP servers. What would have been
read is listed as left out, with this reason. `AGENTS.md` at the top of the project is Stewpot's own format too, and stays. A project
cannot set this one, because deny rules go with it. An administrator can lock the feature in the file for the computer. [Plugins](plugins.md) are not imports.
