# Review: the changes of a session

All files a session changed, in one place. You read them, comment on lines, and send the comments to the agent as one message. What is good, you commit.

```sh
stewpot review                                   # what the latest session here changed
stewpot review last --file src/parser.rs
stewpot review comment last src/parser.rs:42 "Return an error here instead"
stewpot review send last                         # all comments, as one message
stewpot review commit last src/parser.rs         # shows the commit, then asks
```

In the web app and the desktop app, open a session and choose **Review**. Open a file, and click the number of a line to comment on it,
or use **Comment** above its lines.

## What is shown

| The session works in | Shown is |
| --- | --- |
| [Its own copy](copies.md) | What is different in the copy from the project as it is now |
| The project folder | Each file from before the session's first change to it, against now. From the [checkpoints](rewind.md), so it works without Git and also for what commands changed |

What a fork got from the session it was forked from belongs to it too, and so does what subagents did in the same folder. A subagent with
a copy of its own has a review of its own.

Stewpot does not guess. The review says so when

- **somebody else changed the file too**: you, your editor, another session, or a command of one that ran at the same time. Its difference then has their
  changes as well, and nobody can tell them apart;
- **it cannot show a file**: its earlier content was not kept, it is too large, a deny rule closes it, or nobody looked there, such as in `node_modules`.
  These are listed under "Not covered", with the reason. The same goes for sessions with checkpoints turned off.

A file that is again as it was before is not listed. Values that [masking](masking.md) hides are hidden here too, line by line, so that line numbers stay right.

## Comments

A comment belongs to a line before or after the change, or to a file as a whole. Comments wait with the session until you send them: they are there after a
reload, a restart and on another device, and go when the session is deleted. Up to 200 can wait.

**What the agent gets** is one message. Your comments are your words, each with a number. File, line and the quoted line come right after it as data,
marked as such for the model, because a project's text, its file names included, may hold words that try to steer an agent. So what is in a file never
counts as said by you: not for the agent, not for the reviewer of auto mode, and not in the log. If a quoted file holds
[text from outside](outside-text.md), the session counts as having read some.

While the agent works, it gets the message at its next step. Otherwise it starts a turn. If a hook or a guardrail refuses your words, the quotes do not go either.

**When the file changed since** you wrote a comment, the review says so at the comment, and the agent is told that the line number is from before and that it
is not known where the line is now. Stewpot does not move a comment to a line that looks alike.

Clients use `review/get`, which needs the scope to read, and `review/comment`, `review/uncomment` and `review/send`, which need the one to send turns. Limited to some
sessions, a client sees and comments on those only. To comment, a client says which `state` of the file it showed. If the file is no longer like that, nothing is written down.

## Commit

Tick files, choose **Commit**, and read what comes up: the branch, who the commit is by, and each file **compared with the last commit**. That can be more
than the session changed, when you had other changes in the file before. Whole files only. Stewpot suggests a message from the names of the files; write a
better one.

The commit holds exactly what you were shown. If a file, the branch, the last commit or the author is another by then, nothing is committed and you look again.
What else you have staged stays staged and out of the commit. A file for which you staged something else is left out, and so is one with a merge conflict.
When a file or the message holds something that [masking](masking.md) knows as a key, you are warned and have to say yes to that.

**Only a person commits.** There is no method of the protocol and no tool for it, so no agent, project, plugin, editor or program with a token can. It takes
a browser that is signed in to the [web app](../README.md#the-web-app), on a page of the app, or `stewpot review commit` at a terminal on the computer with the project. That has
no option that says yes for you. While the agent works, there is no commit.

**Nothing of the repository runs.** Git runs programs that a repository names: hooks, filters, a file watcher, a signing program. The agent may have written
them. So Git does not get to see the project's settings: Stewpot makes it a new, empty repository for each commit, in the sandbox and without network, that only borrows the
objects. Then it moves your branch and updates your index itself, under Git's own locks. This has a price:

- Your hooks do not run, such as `pre-commit`, and the commit is not signed. Run your [checks](checks.md) first.
- Files that Git passes through a program (Git LFS), or whose line ends it would change, are left out. Commit them with Git.
- `user.name` and `user.email` come from the project's settings or your own `~/.gitconfig`. A name that depends on the folder (`includeIf`) is not found, so look at who it is by.
- The project folder has to be the top of its repository, with a branch checked out. Work in an [own copy](copies.md) is brought back first; commit it with Git then.

## What is not there

Stewpot does not push, open pull requests or read their checks. That takes your sign-in to GitHub. For that, `git` and `gh` would have to run with your keychain,
keys and network, outside of what the sandbox is for, and Stewpot does not take, keep or pass on the sign-ins of other programs. Do it yourself, for example with
`git push` and `gh pr create`.
