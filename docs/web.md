# The web app

A workbench for sessions: what was said, what changed, which calls were made, and what needs you. It is part of the
`stewpot` binary, loads nothing from elsewhere, and works on a computer and on a phone. The [desktop app](desktop.md) shows the
same pages. How to start it and sign in is in the [README](../README.md#the-web-app).

## The three columns

**Sessions**, on the left. What waits for you comes first, then the sessions of each project. Subagents are below their session
while they work, or while it is open. The pot at the top cooks while anything runs. Below are the other pages: Team, Tasks,
Schedules, Artifacts, Memory, Notifications and Settings; **More** has the rest.

**The conversation**, in the middle. The steps between a request and its answer are folded into one line, such as "Worked for
12 s, 4 calls". Open it to see them. An approval request is a ticket with all that would happen; **Allow once** is always as
easy to see as anything wider.

**The panel**, on the right, about the open session:

| Tab | Shows |
| --- | --- |
| **Changes** | All files the session changed, in one column or side by side. Press the number of a line to comment on it, send the comments together, commit the files you tick, push, open a pull request and see its checks: [review](review.md) |
| **Files** | The folder the session works in, or its own copy: folders, text files, and a search by name. What a deny rule closes is not named, and values that [masking](masking.md) hides stay hidden |
| **Calls** | Every turn, model call, tool call, hook and policy decision, as a list or on a timeline, with time, tokens and cost |
| **Agents** | Subagents, with what each does and how it ended. Open one to follow it, and write to it: [subagents](../README.md#subagents) |
| **Details** | Model, mode, limits and use, and [Go back](rewind.md), Go on in a second session, [Run it again](replay.md), [Make a test of it](evaluation.md#in-the-web-app-and-the-desktop-app), Close and Delete |

The address names the session, the tab and the file, so a link opens the same view. On a phone the columns are pages.

## The message box

- The mode and the model are below the text, and count from the next request on. Browsers signed in with fewer rights see only
  what they may choose: a mode that asks less needs a right of its own.
- Below the modes is the second model, which decides in auto mode, for this session or the new one. It counts from the next call on.
- `/` at the start lists the commands, and `@` finds a file and puts its name in.
- While the agent works, the button stops it. With text in the box, it adds what you wrote to the work under way.
- Add [pictures and PDFs](attachments.md) with the plus, or paste or drop them.
- What you typed and did not send is kept for each session, in this browser. Files wait
  with it until the page is loaded again.
- The ring shows how full the model's context is, where the log says so.

**Dictation.** The microphone turns speech into text in the box, where you can correct it. Nothing is sent before you press Send.
If you [set up a program or server](dictation.md) for it, the page records and your Stewpot turns it into text. Otherwise the browser
does it: some send the sound to a service of their maker. Before sound leaves the page for the first time, the app asks and says
where it goes, and **Settings** takes the yes back. It ends when you press the button again, leave the session or hide the page.
It needs an `https` address or the computer itself. Where it cannot be done the button says why, and the dictation of your
keyboard works there. Only the app's own page may ask for the microphone; artifacts cannot.

## Several attempts

Tick **Several attempts** under **New session** to give a task to two to six models or agents at once. The page that opens has
them side by side, with time, cost, checks, files and answer. Below, compare one with the start or with another. **Keep this one**
leads to its copy, where you bring the changes back. See [attempts](attempts.md).

## Measuring models

**More**, then **Measure**, has the tests you made from sessions. It shows how often each model gets them done, with time, tokens and
cost, and which check did not hold. See [measuring agents](evaluation.md#in-the-web-app-and-the-desktop-app).

## Calls and telemetry

The names are those of the [spans that Stewpot sends](telemetry.md#what-is-sent), such as `chat` and `execute_tool`, so a call here
is easy to find in a collector. Pick turns, kinds, tools or what failed. A line says whether telemetry is sent, where to, and
whether it holds content.

**Save the trace** writes the session as OTLP JSON, which Jaeger and others can read. It holds names, times, counts and cost, but
no messages, inputs, outputs or file names. A hook without a name appears by its program. The IDs of the spans are made anew each time, so load a file only once. Sessions of
earlier versions have no start time for model calls, and the list says so.

## Themes

Under **Settings**, **Appearance and keys**, with a small preview. You can add [your own](themes.md). The choice stays in this browser. The terminal has
the same names with `/theme` and `/vision`, chosen there on its own.

| Theme | |
| --- | --- |
| As the system has it (`auto`) | Light or dark, and high contrast when the system asks for it |
| Light, Dark | |
| Light, high contrast and Dark, high contrast | Text at 7:1 or more, borders and focus at 3:1 or more |
| Your own, and those of others | [A file with colours](themes.md). The settings for contrast and colour vision count more |

| Colour vision | Added and removed |
| --- | --- |
| All colours (`default`) | Green and red |
| Red and green look alike (`red-green`) | Blue and orange |
| Blue and yellow look alike (`blue-yellow`) | Teal and magenta |
| No colours (`monochrome`) | Light and dark grey, and no meaning in any colour |

Colour never says anything alone, in any of them: changed lines have + and −, states a word or a shape, errors a text. Artifacts
keep the colours their agent gave them.

## Settings

One page with sections and a search. It shows every setting that counts, where it comes from, and what the administrator locked.
Some can be changed there [with a code from the computer](settings.md#in-the-web-app); a change that protects less says so first. For
all others the page shows the line for `config.toml` or the command to copy. **Masking** and **Guardrails** have a field to try a text
or a command on the rules, without a model and without keeping it.

## Schedules, agents and the rest

- **Schedules:** make, change, pause, run and delete them, with the next five times as you type, the time zone, the tools a run may
  use, and past runs with their result and cost.
- **Team:** named agents, their daily limits and who leads them; pause, stop and delete them.
- **Tasks**, **Memory**, **Artifacts** and **Notifications** do what the commands of the same names do. Where notifications
  go is set on the computer only.

## Keys

`?` lists them. **Ctrl+K**, or **⌘K** on a Mac, finds sessions, pages, files and commands. **Ctrl+,** opens the settings, **Ctrl+B** folds
the sessions, **Ctrl+J** opens and closes the panel, and **Alt+↑** and **Alt+↓** go to the session before or after. Enter sends, or
Ctrl+Enter if you choose that.

## Limits

- What a client may not do is not offered. One that may only read sees conversations, calls and use, but no files.
- Text from models, tools and files is shown as text, never as a page. Pages made by agents are shown as source until you
  [publish](publishing.md) them.
- Not offered, because Stewpot cannot do it yet: shortening a session on demand, limits for one schedule, another mode or model
  for a named agent after it was made, and typing model keys into the browser.
- There is no terminal in the browser. Commands run through the agent and its [sandbox](threat-model.md).
- Approval requests of agents in other Stewpot processes, such as `stewpot` in a terminal, are not shown.
- There are no passkeys yet.
