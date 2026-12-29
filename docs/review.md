# Review and commit

A review shows all files that a session changed, in one place, for you to comment on, commit and push.

**Applies to:** the terminal, the web app and the desktop app. Commits and pushes need a Git repository and a sandbox, so they do not work on Windows. Pull requests need GitHub and its program [`gh`](https://cli.github.com).

## Review the changes

1. Show what the latest session in this folder changed.

   ```sh
   stewpot review
   ```

   ```text
   == list.txt (changed)
   --- a/list.txt
   +++ b/list.txt
   @@ -1,3 +1,3 @@
    one
   -two
   +TWO
    three
   ```

   `stewpot review last --file list.txt` shows one file. In the web app, open the session and choose **Changes**. In the terminal interface, type `/review`.

2. Comment on a line. Without a number, the comment is about the file. With `--old`, the number is the line before the change, for a line that was removed.

   ```sh
   stewpot review comment last list.txt:2 "Return it in lower case"
   ```

   ```text
   cm_01a2c380c376711482f64fe9837c5c85  list.txt:2
       > TWO
       Return it in lower case
   Not sent yet. Send all comments with: stewpot review send 01a2c380-c188-70c7-ab16-816749087b36
   ```

   In the web app, click the number of the line. In the terminal interface, look at the file in `/review` first, then type `/comment list.txt:2 Return it in lower case`. `list.txt:-2` is a removed line.

3. Send all comments as one message. A working agent gets it at its next step. Otherwise it starts a turn.

   ```sh
   stewpot review send last
   ```

Comments wait with the session until you send them, also on another device. Up to 200 can wait. `stewpot review remove` takes one back.

If a file changed since you commented, the review says so, and the agent is told that the line number is from before.

### What is shown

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

What you wrote goes to the agent as your words. File names and quoted lines go after it as data, as they may hold words that try to steer an agent. If a quoted file holds [untrusted content](untrusted-content.md), the session counts as having read some.

## Commit

1. In the web app, tick files and choose **Commit**. At a terminal on the computer with the project:

   ```sh
   stewpot review commit last src/parser.rs
   ```

2. Read what comes up: the branch, who the commit is by, and each file **compared with the last commit**. That can be more than the session changed, when you had other changes in the file.
3. Write a message, and confirm.

> **Caution:** Your Git hooks, such as `pre-commit`, do not run, and the commit is not signed. Run your [checks](checks.md) first. When Git is set to sign commits, Stewpot does not commit.

- **Only a person commits.** It takes a browser that is signed in, or a terminal. There is no tool, no method and no option that says yes for you. While the agent works, there is no commit.
- **The commit holds what you were shown.** If a file, the branch, the last commit or the author is another by then, nothing is committed and you look again.
- **Whole files only.** What else you staged stays staged. A file for which you staged something else is left out.
- **A key** in a file or the message, as [masking](masking.md) knows it, needs a clear yes.
- **Nothing of the repository runs**: no hooks, filters, file watchers or signing programs, as an agent may have written them. Git works in a new, empty repository in the sandbox, without network, that borrows the objects of the project.
- **Objects are checked.** Stewpot hashes each object that it reads again. If one is not what its ID says, there is no commit. Run `git fsck` then.
- **Left out, with the reason:** files that go through a filter (Git LFS), whose line ends or encoding Git would change, or that Git ignores.
- The project's folder has to be the top of its repository. Work in an [own copy](copies.md) is brought back first; commit it with Git then.

### States of a repository

What cannot be read, is not understood or is unusual is refused, before anything in your repository changes:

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

## Push and open a pull request

Pushing uses your own sign-in. Sign in before: push once with Git, or `gh auth login`.

1. Choose **Push** or **Push and open a pull request** in the Changes panel. At a terminal:

   ```sh
   stewpot review push
   stewpot review pr --draft
   ```

2. Read what comes up: the server, the repository, the branch, each commit with its author, and which programs run. For a pull request also title, text and the branch it is for, which you can change.
3. Confirm. Exactly what you saw is pushed. If something is another by then, nothing is, and you look again.

- **Only a person pushes**, as for a commit.
- **Never by force**, and never to a branch that others start from: the one the server or your repository names as such, `main`, `master` and names like them, and the one a pull request is for.
- **A key in any commit that goes** needs a clear yes, also one that a later commit takes out again.
- **Too much to look through is not pushed**: more than 500 commits, 100,000 new files or 1 GiB of them, or 90 seconds of looking. Push that with Git.

Your repository stays as it was. It has no upstream for the branch until you run `git push -u origin BRANCH` yourself.

### What runs, and with what

> **Warning: loss of protection.** `git`, `gh` and `ssh` run outside the sandbox, as you, because they need your sign-in. `git` then reads files in `.git/objects` that an agent may have written. A mistake in Git's own reading of them would count there, as whenever you use Git in that folder.

Nothing of the project may choose what these programs do:

- They work in a new repository in a private folder. No hook runs, `pre-push` neither.
- Your own settings of Git count, such as credential helpers and `core.sshCommand`. Settings of the project do not. If it has one that would run a program or send the push elsewhere, there is no push.
- Your settings of Git, ssh and `gh`, and the programs they name, may not lie where an agent can write, also through a link: in a project, a scratchpad, a copy, or a folder that your settings open. Then there is no push, and you are told which file it is.
- `git`, `gh` and `ssh` come from the folders of your `PATH` where no agent can write. You see the full path of each.
- `ssh` uses no connection that is open already.
- Addresses are `https://` or ssh, without a password in them. The [lists of hosts](network.md) hold.
- None of them may ask you something. A sign-in that is only in a variable such as `GH_TOKEN` does not work.

Stewpot reads the command lines in your settings and no further. What a script does in its turn, it does not know.

### Checks of a pull request

**Pull request and checks** in the Changes panel shows the state of the pull request and each check. Stewpot asks GitHub when you open it or press **Look again**, at most once in 15 seconds. At a terminal:

```sh
stewpot review checks
stewpot review checks --send "Please fix these"
```

`--send`, or **Give the failed checks to the agent**, sends your words, and after them the name and the end of the log of up to five failed checks. These are somebody else's words, so they go as untrusted content, and the session is marked.

### Turn it off

`no_push = true` in `config.toml` closes pushing, pull requests and checks. In the [administrator's file](administrator.md) it holds for everybody. A project cannot open it again. Commits stay possible.

## What is not there

- Pull requests at other servers than GitHub, or from a fork to the repository it came from. Reviewers, labels and merging.
- Pushes of files that Git LFS keeps, from a shallow clone, from an [own copy](copies.md), as the first branch of an empty repository, and on Windows. Use Git for those.
- The commit of single lines, and signed commits.
- A push to a real server has not been tried. The tests use a folder as the server, and a stand-in for `gh`.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `… has no line … that can be shown` | The line is not in the change or near it | Use a number that `stewpot review` shows, or comment on the file |
| `nothing was committed; this asks a person, so run it at a terminal` | A script or an agent started the command | Run it in a terminal |
| `nothing was done; this uses your own sign-in and asks a person, so run it at a terminal` | The same, for a push | Run it in a terminal |
| `… is a branch that others start from` | You are on `main` or a branch like it | Make a branch: `git switch -c NAME` |
| `… commits that yours does not have` | Somebody pushed to the branch | Bring them in with Git, then push again |
| `.git/index.lock` is left after a crash | Stewpot was ended in the middle of a commit | Look at `git status`, then remove the file |

## For programs

`review/get` needs the scope `read_events`. `review/comment`, `review/uncomment` and `review/send` need `send_turns`. To comment, a program says which `state` of the file it showed. No method commits or pushes.
