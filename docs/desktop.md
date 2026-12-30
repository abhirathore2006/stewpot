# The desktop app

Stewpot in a window of its own, for someone who runs it at home. It shows the [web app](../README.md#the-web-app) as it is, and
adds what a browser tab cannot do:

- It uses the Stewpot that runs on your computer, or starts one, and signs in without a link to copy.
- It shows a notification when an agent needs you, has finished or has failed. A click opens the right page.
- It shows how many requests are open: in the title of the window, in the menu bar on a Mac, and on the icon where the desktop
  can do that.
- Its menu in the menu bar or tray has Open, New session, Pause all agents, Show notifications, Choose a Stewpot and Quit.
- On a Mac, the menu of the app has the commands of the web app: settings (⌘,), new session (⌘N), search (⇧⌘F), find everything (⌘K), the
  session before or after (⌥↑ ⌥↓), and showing or hiding the sessions (⌘B) and the panel (⌘J). On Linux the page takes most of the
  [same keys](web.md#keys).
- Its title bar and its own page follow the [theme](web.md#themes) you choose in the web app. For [one of your own](themes.md), they
  have the built-in theme it is based on.
- It remembers the size and place of its window.
- It opens Stewpots on other computers, and switches between them.

It runs on macOS and Linux. It is not tried on Windows.

## Build it

There is nothing to download yet. You need Rust 1.95 or newer; Stewpot itself needs less, so the app is apart from its workspace.

```sh
cargo build --release -p stewpot-cli                          # Stewpot itself
cargo build --release --manifest-path desktop/Cargo.toml      # the app
```

**On a Mac**, put both into an app. Move it where you like:

```sh
desktop/bundle.sh desktop/target/release/stewpot-desktop target/release/stewpot .
```

**On Linux**, install the web view and a compiler first, on Debian and Ubuntu with
`sudo apt install libwebkit2gtk-4.1-dev build-essential`. Then put `stewpot-desktop` and `stewpot` in the same folder of your
`PATH`, `desktop/stewpot.desktop` in `~/.local/share/applications`, and `desktop/icons/icon.png` in `~/.local/share/icons` as
`stewpot.png`.

### Builds are unsigned

No developer has signed or notarized the app, so your system cannot tell you who made it. One you built yourself starts normally.
macOS stops a copy that came from another computer. Do not go around that for a copy from someone else: build it.
After each new build, macOS may ask again whether the app may show notifications.

## Which Stewpot it opens

**This computer.** If your service with the web app runs, the app uses it, and never stops it. If not, it starts
`stewpot service --web` on this computer only, and stops it when you quit. Closing the window does not quit: the agents go on,
and so do notifications. Work that is under way at the end is resumed the next time.

It takes the `stewpot` beside the app, or else the one in your `PATH`, `~/.cargo/bin`, `~/.local/bin`, `/opt/homebrew/bin` or
`/usr/local/bin`. `STEWPOT_BIN` names another one, and `STEWPOT_DATA_DIR` another data folder.

A program started from the desktop does not have the variables of your shell. Store the key of your model with `stewpot login`
rather than in a variable, or start the service in a terminal.

If you last ran the service with an `https` address, for other devices, the app opens that address and does not start another
service, which would take its place.

**Another computer.** Choose one that `stewpot connect` knows, or run `stewpot web login` there and paste the link. Only `https`
is accepted, with a certificate that your system trusts. The app is one of the devices of that Stewpot, listed by
`stewpot web devices` and ended by `stewpot web revoke`. **Forget** takes the place off the list, but does not sign out: do that on
the page Devices.

## Security

- **The page can do nothing outside its window.** The window with a Stewpot has no commands of the app at all, whether it is
  yours or on another computer. The app asks the service for news itself. Only the list of places, which is part of the app, has
  four commands: list, open, add and forget.
- **Only the chosen Stewpot opens in the window.** Links to other places, and published artifacts, open in your browser if they
  are `https`, or `http` on this computer. All others are refused. Downloads come only from the chosen Stewpot, go to your
  Downloads folder, and never replace a file.
- **Signing in** uses the same link as `stewpot web login`: it works once. Before the app sends it, your service has to prove that
  it runs with your data folder, so another program on the port gets nothing. The sign-in is a cookie that pages cannot read, and a key of
  its page. The cookie alone opens nothing. The app writes no tokens to logs. Both are kept by the system's web view in the app's own folder, which is closed to
  agents. The key is text there, unlike in a browser: to keep one that no page can read, macOS would ask for your keychain after each update of the app.
- **What a page can ask the system for** is the microphone, and then you are asked. The camera, your location and the screen are refused.
- **The menu and the theme** work without commands: the app tells the page which menu item was chosen, and asks it for the theme, which
  counts only if it is one of the fixed names. It takes no colours from a page.
- There are no developer tools in release builds.

The [threat model](threat-model.md) has the rest.

## Dictation

The [microphone button](web.md#the-message-box) uses [your own program or server](dictation.md) if you set one up, and otherwise what the
web view of the system has. On a Mac that is Apple's speech recognition:
macOS asks for the microphone and for speech recognition the first time, and Apple may get the sound. On Linux the web view has none, and
without a setting the button says so. The dictation of the system works in the box everywhere. This was not tried with a real microphone.

## Limits

- After a crash of the app, the service it started goes on. The next start uses it, but does not stop it.
- Only one copy of the app runs at a time, also with another data folder.
- The app shows approval requests of agents in the service, not of `stewpot` in a terminal, as does the web app.
- On Linux, notifications need a program that shows them, and the icon needs a tray, which GNOME has only with an extension.
  Without it, start the app again to bring the window back.
- A service with a certificate of your own needs that certificate in your system's store.

## Why Tauri

[Tauri 2](https://v2.tauri.app) is written in Rust, like the rest, and uses the web view the system has. So the app is about
16 MB and does not bring a browser, whose security fixes would be ours to ship. Its commands are refused unless a window and an
origin are allowed to use them, which is what this app needs most. The cost: pages are drawn by WebKit on macOS and Linux, in the
version the system has.

`desktop/smoke.py` runs the app for real, in CI on both systems: it starts and signs in, tells the news, quits, and meets a hostile
page in the place of a Stewpot.
