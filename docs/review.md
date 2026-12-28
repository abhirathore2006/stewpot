# Review: the changes of a session

All files a session changed, in one place. You read them, comment on lines, and send the comments to the agent as one message. What is good, you commit, push and open a pull request for.

```sh
stewpot review                                   # what the latest session here changed
stewpot review last --file src/parser.rs
stewpot review comment last src/parser.rs:42 "Return an error here instead"
stewpot review send last                         # all comments, as one message
stewpot review commit last src/parser.rs         # shows the commit, then asks
stewpot review pr                                # pushes and opens a pull request, asks first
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

## Push and open a pull request

After a commit, choose **Push** or **Push and open a pull request**. Both are also at the button **Push** of the Changes panel. In a terminal:

```sh
stewpot review push                      # shows where to and which commits, then asks
stewpot review pr --draft                # the same, and a pull request at GitHub
stewpot review checks                    # its state and its checks
stewpot review checks --send "Please fix these"
```

You see it before it happens: the server, the repository and the address, the branch, each commit that goes with its first line and its author, and which programs run. For a
pull request also title, text, the branch it is for, and whether it is a draft; all of that you can change. Title and text are suggested from the commits. Exactly what you saw is
pushed. If your branch, the one on the server, the address or the commits are others by then, nothing is, and you look again.

**Only a person pushes**, in the same places as for a commit, and not while the agent works. No option says yes for you. Agents, tools, plugins, and programs with a token have no way there.

**Never by force, and never to the branch that others start from.** That is the one the server names, the one this repository knows as `origin/HEAD`, `main`, `master` and names
like them, and the one a pull request is for. If the server's branch has commits that yours does not have, you are told so; bring them in with Git. The push holds only while
the branch there is as you saw it: one that somebody reset or deleted a moment ago does not get its commits back.

**A key in any commit that goes** needs a clear yes, also one that a later commit takes out again, as does one in the title or the text. [Masking](masking.md) decides what looks like one.
Stewpot looks at each new file, at the names of new files and folders, and at everything a commit says: its message, who wrote and who committed it, and lines that Git does not show.
What is too much to look through is not pushed, and you are told: more than 100,000 new files or 1 GB of them, commits that come after more than 1,000 others, or more than 90 seconds of looking. Push that with Git.

### What runs, and with what

Pushing needs your sign-in, so `git` and [`gh`](https://cli.github.com) run **outside the sandbox**, as you. Therefore nothing of the project may choose what they do:

- They never work in the project's repository. For each time Stewpot makes a new one in a private folder, which only borrows the project's objects. From there Git gets one full
  commit ID, one full branch name and the address that you saw. No hook runs, so `pre-push` does not either; your [checks](checks.md) are the place for that.
- Your own settings of Git count: credential helpers, `core.sshCommand`, `insteadOf`, and what you include for this folder. Settings of the project do not. If it has one
  that would run a program for a push or send it elsewhere, there is no push, and the reason is shown. - Files of your own settings may not be where an agent can write, also through a link, as with dotfiles that you keep in a project. Then there is no push, whatever is in them now,
  and you are told which file it is and what opens its place. This holds for what Git reads, for `~/.ssh/config`, both with all they include, and for the settings of `gh`.
- An agent can write in this project and in that of every other session, in scratchpads and copies, in Stewpot's own folder, and wherever your settings let it: `write` below
  `[sandbox]`, for a server, a hook or an external agent, and rules that allow to write. If you open your whole home folder like that, Stewpot does not push.
- Nor may a program or file be there that these settings name: a credential helper, `core.sshCommand`, and in ssh `ProxyCommand`, `Match exec` and others that start
  something. Stewpot reads the command line and no further. What a script does in its turn, or which file a variable names, it does not know.
- `ssh` uses no connection that is open already. When your `core.sshCommand` starts something else than `ssh`, that cannot be made sure, and a `ControlPath` where an agent can write
  stops the push.
- Addresses are `https://` or ssh. Without encryption, with a password in it, or of another kind: refused.
- `git`, `gh` and `ssh` come from the folders of your `PATH` where no agent can write, and you see the full path of those that run. The first one there counts, as in a shell: if
  it is a link to a place where an agent can write, there is no push. The same goes for every program that these settings name without a folder, such as a credential helper. Your own `core.sshCommand` is shown instead of `ssh`.
- The commits, folders and new files that go are hashed again first, as for a commit. One that is not what its ID says is not pushed.
- Neither may ask you something. Sign in before, in a terminal: push once, or `gh auth login`. Stewpot does not read, store or pass on a token. So a sign-in that is only in a
  variable such as `GH_TOKEN` does not work here.
- The [lists of hosts](network.md) hold for the server, before anything starts.

What is left: `git` reads files in `.git/objects` outside the sandbox that an agent may have written. A mistake in Git's own reading of them would count there.
The same happens whenever you use Git in that folder.

### Afterwards

Your repository stays as it was. It has no upstream for the branch and no `origin/<branch>` until your next `git fetch`, and `git status` says nothing about the push.
`git push -u origin <branch>` in your terminal sets both. The session's log says what was pushed where, by which client, and which pull request was opened.

### Its checks

**Pull request and checks** in the Changes panel shows the pull request of the branch that the session pushed, or else of the one that is checked out: its state, and each check with its
state and a link. Stewpot asks GitHub when you open this or press **Look again**, and at most once in 15 seconds. Nothing asks in the background.

**Give the failed checks to the agent** sends one message: your words, and after them the name of each check and the end of its log, for up to five. Those are somebody else's words, so
they go as [untrusted content](untrusted-content.md), limited and masked, and the session is marked. A link is shown only if it leads to the server of the repository.

### Turn it off

`no_push = true` in `config.toml` closes pushing, pull requests and checks. In the [administrator's file](settings.md#for-everybody-on-a-computer) it holds for everybody. A project cannot
open it again. Commits stay possible.

### When you do it yourself

After a commit Stewpot also shows the commands to copy: `git push -u origin <branch>`, and `gh pr create` when the server is GitHub. In your terminal Git does what the repository's
settings say, and your hooks run. So there are no commands when the project's own settings would run a program for a push or send it elsewhere, or when a file of your own settings is where an agent can write. When there is a hook
`pre-push`, you are told to look at it first.

## What is not there

- Pull requests at other servers than GitHub. The push works, and the address that the server gives is shown.
- A pull request from a fork to the repository it came from, reviewers, labels and merging.
- Pushes of files that Git LFS keeps, from a shallow clone, from an [own copy](copies.md), of more than 500 commits at once, as the first branch of an empty repository, and on Windows. Use Git for those.
- The commit of single lines, and signed commits.

The tests use real Git with a folder as the server, and a stand-in for `gh`. Nothing was tried with a real server yet.
