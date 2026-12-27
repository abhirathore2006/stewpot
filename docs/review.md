# Review: the changes of a session

All files a session changed, in one place. You read them, comment on lines, and send the comments to the agent as one message. What is good, you commit.

```sh
stewpot review                                   # what the latest session here changed
stewpot review last --file src/parser.rs
stewpot review comment last src/parser.rs:42 "Return an error here instead"
stewpot review send last                         # all comments, as one message
stewpot review commit last src/parser.rs         # shows the commit, then asks
```

In the terminal interface, `/review` lists the files. Choose one to see its change, then `/comment src/parser.rs:42 Return an error here instead`; `:-42` is a line
that was removed, and without a number the comment is about the file. `/review` then offers to send your comments. Commit with `stewpot review commit`.

In the web app and the desktop app, open a session and choose **Changes**. Open a file, and click the number of a line to comment on it,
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
[untrusted content](untrusted-content.md), the session counts as having read some.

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
What else you have staged stays staged and out of the commit. A file for which you staged something else is left out.
When a file or the message holds something that [masking](masking.md) knows as a key, you are warned and have to say yes to that.

**Only a person commits.** There is no method of the protocol and no tool for it, so no agent, project, plugin, editor or program with a token can. It takes
a browser that is signed in to the [web app](../README.md#the-web-app), on a page of the app, or `stewpot review commit` at a terminal on the computer with the project. That has
no option that says yes for you. While the agent works, there is no commit.

**Nothing of the repository runs.** Git runs programs that a repository names: hooks, filters, a file watcher, a signing program. The agent may have written
them. So Git does not work in the project's repository. Stewpot makes it a new, empty one for each commit, in the sandbox and without network, that borrows the
objects and sees the branches. There Git stores the files and moves your branch, with its own locks and its log. This has a price:

- **Your hooks do not run**, such as `pre-commit`, and **the commit is not signed**. Both the dialog and the terminal say so before you commit. Run your [checks](checks.md)
  first. When Git is set to sign commits (`commit.gpgsign`, yours or the project's), Stewpot does not commit at all.
- What Git would change or leave out on the way is left out here, with the reason: files that go through a filter (Git LFS), whose line ends or encoding would
  change, or that Git ignores. All of Git's settings count for this: the computer's, yours, those that are included for this folder, and the project's.
- The project folder has to be the top of its repository, with a branch checked out. Work in an [own copy](copies.md) is brought back first; commit it with Git then.

**What is stored is checked.** Git takes an object in `.git/objects` for what its name says. An agent that can write there could put another text in place of the last
commit's, and a line it added would not show as new. So Stewpot hashes again each object it reads, and reads back what it stored. If one is not what its ID says, there
is no commit, and you should run `git fsck` before you commit or push with Git.

**Only a file that is not there counts as empty.** What cannot be read, is not understood or is unusual is refused, before anything in your repository changes:

| The repository | A commit |
| --- | --- |
| Has no commit yet, or a new branch without one | Works. It says that it is the first of the branch |
| Is a linked working tree, also of a bare repository | Works, with its own index and branch |
| Uses SHA-256 | Works |
| Is a shallow clone, or borrows objects (`alternates`) | Works |
| Is a partial clone | Works if the objects on the way to the files are there. Nothing is fetched: otherwise refused |
| Has a sparse checkout or a sparse index | Works. The sparse index is written out in full, and Git makes it small again. A file that is outside of it is left out |
| Has a split index, one of version 4, with an untracked cache or a file watcher | Works. The split index becomes one file. The watcher is not asked, and Git asks it afresh |
| Is shared by a group, or keeps no reflog | Works, as those settings say |
| Has all branches packed, or names that are not UTF-8 in it | Works. Such a file itself cannot be picked |
| Has something else staged, only marked with `add -N`, or marked `assume-unchanged` or `skip-worktree` | Works, and all of it stays. A picked file with such a mark is left out |
| Has submodules | Works for other files. A file in a submodule or in another repository below is left out. In the folder of a submodule: refused |
| HEAD is detached | Refused |
| A merge, rebase, cherry-pick, revert or bisect is going on, or files have a conflict | Refused |
| Replaces objects (`git replace`) or has grafts | Refused, as Git would show other changes than you saw |
| Uses reftable, a newer format, or an extension that Stewpot does not know | Refused |
| `.git`, `HEAD`, the index, the branches or their logs are links, or `core.worktree` is set | Refused |
| The branch had commits by its log and names none, or names something else | Refused |
| `packed-refs`, the index or a setting is damaged or cannot be read, or the index is missing | Refused |
| An object is missing, damaged or not what its ID says | Refused |
| A picked file would push out another one: a file where the index has a folder | The picked file is left out |
| Two names differ only in upper and lower case, where the disk or Git's settings do not tell them apart | The new one is left out |
| The disk is full, or Git fails, at any step | Nothing changed, but for objects that nothing names |
| Stewpot is killed at any step | As above, and `.git/index.lock` can be left: remove it. Killed in the moment after the branch moved, the commit is there, and Git shows its files as staged the other way round: `git reset -- <files>` |
| The computer runs Windows | Refused for now: there is no sandbox for it, and links need a right of their own |

The tests make these with real Git, and compare branches, logs, index and files from before and after. Two have none: a full disk was tried by hand, and Windows not at all.
The tests ran on a Mac, not yet on Linux.

## What is not there

Stewpot does not push, open pull requests or read their checks. That takes your sign-in to GitHub. For that, `git` and `gh` would have to run with your keychain,
keys and network, outside of what the sandbox is for, and Stewpot does not take, keep or pass on the sign-ins of other programs.

After a commit it shows the commands instead, for you to copy into your own terminal: `git push -u origin <branch>`, and `gh pr create` when the server is GitHub. It
runs neither. There are none for the branch that others start from, without a remote called `origin`, or for a branch with a name that Git could read as an option. It says where the push goes.

In your terminal Git does what the repository's settings say, and an agent that could write into `.git` may have changed them. So there are no commands, and the reason is shown, when
the project's own settings would run a program for a push or send it elsewhere, such as `core.sshCommand`, `core.hooksPath` or `remote.origin.pushurl`. When there is a hook
`pre-push`, you are told to look at it first.
