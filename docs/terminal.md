# Terminal

The terminal interface is where you work with an agent in a terminal window. `stewpot` opens a session in the current folder. `stewpot run "TASK"` does one task and ends.

**Applies to:** a terminal for input and output. In pipes, with `TERM=dumb` and with `--plain`, Stewpot prints plain lines instead.

## What you see

- Finished steps go into the normal scrollback of the terminal. Scrolling, searching and copying work as in any other program.
- Each step shows what ran, its result or the change, and who allowed it, for example `you said yes`.
- When Stewpot needs an answer, a box shows the whole call. Characters that cannot be seen are spelled out.
- [Subagents](subagents.md) have a line each. Their questions come to you too.
- The line below the message box shows the folder, the model and the tokens. The frame of the box shows the mode.

## Answer a request

| Key | Answer |
| --- | --- |
| `y` | Yes, this once |
| `s` | Yes, and calls like it for the rest of this session |
| `n` or `esc` | No |
| up, down, then enter | The line that is marked |

`y`, `s` and enter do not count in the first 0.6 seconds after the box appears or after another key. So a key that you meant for the message box does not allow a call.

## Keys

| Key | What it does |
| --- | --- |
| enter | Sends the message. While Stewpot works, it is added to what it is doing |
| alt+enter, ctrl+j, or `\` before enter | New line |
| shift+tab | Next mode: plan, manual, auto |
| esc | Stops the current turn. Clears the box when nothing runs |
| up, down | Earlier messages |
| ctrl+v | Adds the picture in the clipboard. You can also drop files into the terminal |
| ctrl+t | [Dictates](dictation.md). Press it again when you are done; esc throws it away |
| ctrl+o | Shows all output of the last step |
| ctrl+c | Stops the turn, clears the box, or leaves when you press it twice within two seconds |
| ctrl+d | Leaves, when the box is empty |

## Commands

Type `/` to see the commands, and go on typing to narrow the list. [Your own commands](commands.md) are in it too.

| Command | What it does |
| --- | --- |
| `/help` | Lists commands and keys |
| `/attach shot.png` | Adds a [picture or a PDF](attachments.md) |
| `/dictate` | The same as ctrl+t |
| `/mode`, `/mode plan` | Chooses the [mode](permissions.md#choose-a-mode): `plan`, `manual`, `auto` or `dangerous` |
| `/model`, `/model provider/name` | Chooses the model from the next turn on |
| `/limits`, `/limits cost=5 tokens=200000` | Shows or changes the [limits](limits.md#limits-for-a-session) of this session. `none` lifts one |
| `/rules` | Shows the [rules](permissions.md) of this session, with numbers |
| `/rules deny read:workspace/*.env`, `/rules allow command:cargo test`, `/rules remove 1` | Adds or removes a rule of this session |
| `/btw why this library?` | Asks something on the side, also while the agent works. The agent does not see the question or the answer. It counts for the limits of the session |
| `/review` | Shows [what the session changed](review.md), file by file |
| `/comment a.rs:12 text` | Comments on a line that `/review` showed. `a.rs:-12` means a line that was removed |
| `/rewind` | Goes [back to before a change](rewind.md), with files and conversation |
| `/copies` | Shows, brings back or deletes [own copies](copies.md) of the project |
| `/fork`, `/fork copy` | Goes on in a new session that knows all until here; with `copy`, in an own copy of the project |
| `/usage` | Shows tokens, cost, and how full the context is |
| `/context` | Shows what fills the context: instructions, descriptions of tools, messages and results, each with its size |
| `/inbox` | Lists the sessions of all projects that wait for you, failed or are done |
| `/theme`, `/vision` | Chooses [colours](themes.md), also for colour blindness |
| `/sessions` | Changes to another session in this folder, or to a subagent |
| `/status` | Shows session, folder, model, mode, sandbox and use |
| `/tasks` | Shows work in the background |
| `/board`, `/team` | Shows the [work board](work-board.md) and your [named agents](agents.md) |
| `/panel acme.status` | Shows what a [plugin](plugins.md) offers beside the session |
| `/output` | The same as ctrl+o |
| `/quit` | Leaves. The session can be resumed |

`/rewind` and `/fork` need a turn that is not running. Press esc first. Stewpot sums up long conversations by itself.

## Colours and plain output

`stewpot theme` shows and sets the colours. `NO_COLOR=1` turns them off. `--plain` prints lines without boxes, for screen readers and simple terminals.

While the full interface is open, log messages go to `stewpot.log` in the data folder.
