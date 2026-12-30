# Desktop app

The desktop app shows Stewpot in a window of its own, and starts it when it does not run.

**Applies to:** macOS and Linux. It has not been tried on Windows.

It contains the [web app](web.md) as it is, and adds what a browser tab cannot do:

- It signs in to the Stewpot on your computer without a link to copy.
- It shows a notification when an agent needs you, has finished or has failed. A click opens the page.
- It shows how many requests are open: in the title of the window, in the menu bar on a Mac, and on the icon where the desktop can do that.
- It opens Stewpots on other computers, and switches between them.

## Build it

There is nothing to download yet. You need [Rust](https://rustup.rs) 1.95 or newer, which is newer than Stewpot itself needs.

1. In the folder with the source, build Stewpot and the app.

   ```sh
   cargo build --release -p stewpot-cli
   cargo build --release --manifest-path desktop/Cargo.toml
   ```

   On Linux, install the web view and a compiler first. On Debian and Ubuntu:

   ```sh
   sudo apt install libwebkit2gtk-4.1-dev build-essential
   ```

2. **On a Mac,** put both into an app. The command prints its path. Move the app where you like.

   ```sh
   desktop/bundle.sh desktop/target/release/stewpot-desktop target/release/stewpot .
   ```

   **On Linux,** copy

   | File | To |
   | --- | --- |
   | `desktop/target/release/stewpot-desktop` and `target/release/stewpot` | The same folder of your `PATH` |
   | `desktop/stewpot.desktop` | `~/.local/share/applications` |
   | `desktop/icons/icon.png` | `~/.local/share/icons/stewpot.png` |

3. Start the app. The window shows the web app, signed in.

> **Warning: loss of protection.** The app is not signed by a developer and not notarized, so your system cannot tell you who made it. macOS stops a copy that came from another computer. Do not go around that: build it yourself.

## Which Stewpot it opens

**This computer.** If your service with the web app runs, the app uses it and never stops it. If not, it starts `stewpot service --web` on this computer only, and stops it when you quit.

- Closing the window does not quit. The agents and the notifications go on. Work that is under way when you quit is resumed the next time.
- It takes the `stewpot` beside the app, or else the one in your `PATH`, `~/.cargo/bin`, `~/.local/bin`, `/opt/homebrew/bin` or `/usr/local/bin`. `STEWPOT_BIN` names another one, and `STEWPOT_DATA_DIR` another data folder.
- If you last ran the service with an `https` address for other devices, the app opens that address and does not start another service.

> **Caution:** A program started from the desktop does not have the variables of your shell. Store the key of your model with `stewpot login`, not in a variable.

**Another computer.**

1. In the menu, choose **Choose a Stewpot…**.
2. Choose one that [`stewpot connect`](remote.md) knows, or run `stewpot web login` there and paste the link. Only `https` is accepted, with a certificate that your system trusts.

The app is then a device of that Stewpot. `stewpot web devices` lists it there, and `stewpot web revoke` ends it. **Forget** takes the place off the list, but does not sign out: do that on the page Devices.

## Menus

- **In the menu bar or tray:** Open, New session, Pause all agents, Show notifications, Choose a Stewpot, Quit.
- **The menu of the app, on a Mac:**

| Key | Command |
| --- | --- |
| ⌘, | Settings |
| ⌘N | New session |
| ⇧⌘F | Search sessions |
| ⌘K | Find everything |
| ⌥↑, ⌥↓ | Previous session, next session |
| ⌘B, ⌘J | Show or hide the sessions, the panel |
| ⌘R, ⌘W, ⌘Q | Reload, close the window, quit |

On Linux the page takes most of the [same keys](web.md#keys).

The title bar follows the [theme](web.md#themes) that you choose in the web app. For [one of your own](themes.md), it has the built-in theme that yours is based on.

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

## Limits

- After a crash of the app, the service that it started goes on. The next start uses it, but does not stop it.
- Only one copy of the app runs at a time, also with another data folder.
- The app shows requests of agents in the service, not of `stewpot` in a terminal.
- On Linux, notifications need a program that shows them, and the icon needs a tray, which GNOME has only with an extension. Without it, start the app again to bring the window back.
- **[Dictation](dictation.md)** uses your own program or server if you set one up, and otherwise what the web view has. On a Mac that is Apple's speech recognition, and Apple may get the sound. On Linux the web view has none. This was not tried with a real microphone.
- After each new build, macOS may ask again whether the app may show notifications.
