# Web app

The web app shows sessions, changes, requests, schedules and settings in a browser, on a computer or a phone. It is part of the `stewpot` program and loads
nothing from elsewhere. The [desktop app](desktop.md) shows the same pages.

**Applies to:** macOS and Linux. The page answers only while the service runs.

## Open the app on this computer

1. Start the service. Leave it running.

   ```sh
   stewpot service --web 127.0.0.1:7343
   ```

   ```text
   web app on http://127.0.0.1:7343; sign a browser in with: stewpot web login
   stewpot service running (schedules and timers active); Ctrl-C to stop
   ```

2. In another terminal, print a sign-in link. With `--open`, the browser of this computer opens it.

   ```sh
   stewpot web login
   ```

3. Open the link in the browser that you want to sign in, and press **Sign in**. The link works once, for 10 minutes.

   The page asks **What should be done?** The browser stays signed in for 30 days, at the address that the link has.

4. Choose the folder, write a request, and press **Send**.

To let the system start the service, see [Run the service](install.md#let-the-service-start-by-itself).

## Open the app from another device

> **Warning: loss of protection.** Whoever is signed in can give agents work on your computer. Do not open the port to a network without HTTPS.

Stewpot refuses an address that other computers can reach when there is no TLS. Choose one:

- **Behind a proxy with HTTPS.** Name the address that people open. The proxy has to pass on the `Host` header and WebSockets.

  ```sh
  stewpot service --web 127.0.0.1:7343 --web-url https://pot.example.com
  ```

- **With a certificate of your own.**

  ```sh
  stewpot service --web 0.0.0.0:7343 --web-url https://pot.example.com:7343 --tls-cert cert.pem --tls-key key.pem
  ```

[Server deployment](deploy.md) has a complete setup.

## See and sign out browsers

```sh
stewpot web devices          # ID, name, last use
stewpot web revoke tok_…     # one browser; --all for all of them
```

Open pages of a browser that was signed out stop within seconds.

## Find your way

| Where | What is there |
| --- | --- |
| Left | **Needs you** with all that waits for an answer, then the sessions of each project. Below are Team, Board, Schedules, Artifacts, Memory, Usage, Notifications and Settings |
| **More** | Attempts, Measure, Copies, Snapshots, Plugin panels, Untrusted content, Devices, and the list of keys |
| Middle | The conversation. The steps between a request and its answer are folded into one line, such as `Worked for 16 s, 1 call`. Press it to see them |
| Right | The panel of the open session. On a phone it is a page of its own |

The panel has these tabs:

| Tab | What it shows |
| --- | --- |
| **Changes** | All files that the session changed, in one column or side by side. Press the number of a line to comment on it. You can [commit, push and open a pull request](review.md) here |
| **Files** | The folder of the session, or its own copy. Files that a deny rule closes are not in the list |
| **Calls** | Each turn, model call, tool call, hook and policy decision, as a list or a timeline, with time, tokens and cost |
| **Agents** | [Subagents](subagents.md), with what each does |
| **Plugins** | What [plugins](plugins.md) show for this session |
| **Details** | Model, mode, limits, use and sandbox. From here you can [go back](rewind.md), go on in a second session, [run it again](replay.md), [make a test of it](evaluation.md), change limits and rules, close it, or delete it |

## Answer a request

A request shows the whole command or the change, and why you are asked.

| Button | Effect |
| --- | --- |
| **Allow once** | This call runs |
| **Reject** | It does not run. What you wrote in the field above the buttons goes to the agent, such as why, or what to do instead |
| **Allow for this session** | This call and calls like it run without asking, until the session ends |

**Everything it sends** shows the exact input. The app shows requests of agents that run in this service, not those of a `stewpot` in a terminal.

## The message box

- `/` at the start lists the commands. `@` finds a file and puts its name in.
- The plus adds [pictures and PDFs](attachments.md). You can also paste or drop them.
- The mode and the model are below the text. They count from the next request on.
- The microphone [dictates](#dictate). Nothing is sent before you press **Send**.
- While the agent works, the button is **Stop**. Text that you send then is added to its work.

For a new session, **Stop at $** ends its work when it has cost that much. You can also tick **Work in its own copy**, which keeps the folder [as it is](copies.md), and **Several attempts**, which gives the task to
[several models](attempts.md).

### Dictate

With [a program or server of yours](dictation.md), the page records and your Stewpot turns the sound into text. Otherwise the browser does it.

> **Caution:** some browsers send the sound to a service of their maker. The app asks before the first time. **Settings** takes your yes back.

The microphone needs an `https` address, or a browser on the computer itself.

## Settings

**Settings** shows what counts and where it comes from. To change something, press **Allow changes** and paste the code of `stewpot web settings`:
[Change settings in the web app](settings.md#in-the-web-app).

The browser keeps these for itself: theme, colour vision, text size, the key that sends, and the language you dictate in.

### Themes

| Theme | What it is |
| --- | --- |
| As the system has it | Light or dark, with high contrast when the system asks for it |
| Light, Dark | |
| Light and Dark, high contrast | |
| Your own | [A file with colours](themes.md) |

| Colour vision | Added and removed lines |
| --- | --- |
| All colours | Green and red |
| Red and green look alike | Blue and orange |
| Blue and yellow look alike | Teal and magenta |
| No colours | Light and dark grey |

Changed lines also have + and −.

## Calls and telemetry

Calls have the names of the [spans that Stewpot sends](telemetry.md#what-is-sent). A line above says whether telemetry is sent and where to. **Save the trace** writes the
session as OTLP JSON: names, times, counts and cost, without messages, inputs, outputs or file names.

## Keys

On a Mac, press ⌘ in place of Ctrl.

| Key | What it does |
| --- | --- |
| Ctrl+K | Finds sessions, files and commands |
| Ctrl+, | Opens the settings |
| Ctrl+B | Folds the left side |
| Ctrl+J | Opens or closes the panel |
| Alt+up, Alt+down | The session before or after |
| N | New session |
| ? | Lists the keys |
| / | Goes to the message box |
| 1 to 6 | Changes, Files, Calls, Agents, Plugins, Details |
| 0 | Closes the panel |
| Enter, Shift+Enter | Sends, new line. **Settings** can change that to Ctrl+Enter and Enter. On a phone only the button sends |
| Esc | Closes what is open, or ends dictation |

## Limits

- Pages that agents made are shown as source until you [publish](artifacts.md) them.
- There is no terminal in the browser. Commands run through the agent and its sandbox.
- Model keys cannot be typed into the browser. Use [`stewpot login`](models.md).
- There are no passkeys.

## If something goes wrong

| What you see | Cause | Action |
| --- | --- | --- |
| `This browser is not signed in.` | Never signed in, signed out, 30 days have passed, or the browser deleted the data of the page | `stewpot web login`, and open the new link here |
| `refusing to bind non-loopback address … without TLS` | `--web` names an address that other computers can reach | See [Open the app from another device](#open-the-app-from-another-device) |
| `… must start with https://, or anyone on the way could take over your sign-in` | `--web-url` is not HTTPS | Put a proxy with HTTPS in front |
| 403 on each page | The browser used a name that is not that of `--web-url` | Open the address that `--web-url` names |
