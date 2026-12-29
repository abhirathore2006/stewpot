# Installation

Stewpot is one program, `stewpot`, that you build from source or run in a container. **There is no release yet.** For a container, see
[Server deployment](https://abhirathore2006.github.io/stewpot/deploy.html).

| | |
| --- | --- |
| Systems | macOS and Linux, on ARM64 and x86-64. There is no build for Windows |
| Rights | Your own user. Do not install it as root |
| Linux needs | The package `bubblewrap` for the sandbox |
| To build | git, a C compiler and [Rust](https://rustup.rs) 1.89 or newer |

## Build and install

1. Get the source.

   ```sh
   git clone https://github.com/abhirathore2006/stewpot
   cd stewpot
   ```

2. On Linux, install `bubblewrap` with the package manager of your system, for example `sudo apt install bubblewrap`.

3. Build and install the program. Cargo puts it into `~/.cargo/bin`.

   ```sh
   cargo install --locked --path crates/stewpot-cli
   ```

4. Check the installation.

   ```sh
   stewpot doctor
   ```

   The line `Selected backend` names the sandbox: `seatbelt` on macOS, `bubblewrap` on Linux. The last lines name the model
   providers and say whether the current folder is trusted. On a new computer they are:

   ```text
   Selected backend: seatbelt

   providers  none: set ANTHROPIC_API_KEY or OPENAI_API_KEY, or run `stewpot login`
   cwd trust  not trusted (project config will not load; `stewpot trust`)
   ```

Next: [connect a model](models.md), then [run your first session](quick-start.md).

## Let the service start by itself

The service runs [schedules](schedules.md), [the work board](work-board.md) and [the web app](web.md) while no terminal is open. macOS starts it with
launchd, Linux with systemd. It runs as you.

**Before you start:** store the model key with `stewpot login`. The service does not get `ANTHROPIC_API_KEY` or `OPENAI_API_KEY` from your shell.

1. Look at the file that will be written. This changes nothing.

   ```sh
   stewpot service install --web 127.0.0.1:7343 --dry-run
   ```

   It ends with `Nothing was written.`

2. Install and start the service. Answer `y` to the question.

   ```sh
   stewpot service install --web 127.0.0.1:7343
   ```

   Stewpot writes `~/Library/LaunchAgents/io.github.abhirathore2006.stewpot.plist` on macOS and `~/.config/systemd/user/stewpot.service` on Linux. Then it
   prints `The service runs` with the number of the process.

3. Check it at any time.

   ```sh
   stewpot service status
   ```

   The line `state` says `runs`. The command ends with an error when the service does not run.

`stewpot service install` takes all [options of `stewpot service`](command-reference.md#service).

| Topic | What applies |
| --- | --- |
| Change options | Run `install` again with all options you want. Without options it keeps those from before |
| New model key | Counts after `stewpot service restart` |
| Variables | The file keeps `PATH`, `LANG`, `LC_ALL`, `LC_CTYPE`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME` and `STEWPOT_MODEL`. `install` names the others of Stewpot and of the model providers that it leaves out |
| After a crash | macOS starts it again, at most once in 30 seconds. Linux starts it after 5 seconds, then with longer pauses up to 5 minutes. Before systemd 254 the pause stays at 5 seconds |
| Log | `~/.stewpot/service.log`. Above 5 MB a new file begins, and one older file is kept |
| Sign-out | On Linux the service ends when you sign out. `loginctl enable-linger` keeps it running. On macOS it needs you to be signed in |
| Files that changed | A file that Stewpot did not make is left alone. If you changed its own file by hand, add `--discard-changes` to replace or remove it |

> **Warning: loss of protection.** Without a sandbox, commands of agents can do all that your user may do. For that reason the service does not
> start without one. `STEWPOT_REQUIRE_SANDBOX=0` in front of `stewpot service install` turns this check off.

## Update

1. Make a backup if you want to be able to go back.

   ```sh
   stewpot backup before-update.tar
   ```

2. Get the new source with `git pull`, and run `cargo install --locked --path crates/stewpot-cli` again.

3. Start the service again, if you installed it. Turns that run get 20 seconds to finish their step, and go on afterwards.

   ```sh
   stewpot service restart
   ```

`stewpot service status` says when the service still runs the old version, and when the program is no longer at its place. In the second
case, run `stewpot service install`. Nothing updates by itself.

## Remove

1. Remove the service while the program is still there.

   ```sh
   stewpot service uninstall
   ```

   It prints `It is not installed.` when there is none.

2. Remove the program.

   ```sh
   cargo uninstall stewpot-cli
   ```

Your data stays: sessions, settings and keys in `~/.stewpot`, scratchpads and own copies in `~/.local/share/stewpot`.
`stewpot doctor` shows the folders if you [chose others](settings.md#where-the-folders-are).

> **Warning: loss of data.** To delete the data too, delete these two folders. This cannot be undone. Own copies can hold work that was not
> brought back to its project.

## If something goes wrong

| Message or effect | Cause | Action |
| --- | --- | --- |
| `cannot start egress proxy` on Ubuntu 23.10 or newer | AppArmor does not let `stewpot` make the part of the sandbox for commands that may reach some hosts only | Allow `userns` for `stewpot` with an AppArmor profile, as in `docker/apparmor-stewpot`. `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0` allows it for **all** programs until the next start |
| `run this as the user whose agents it is for, not as root` | `stewpot service install` was run with `sudo` | Run it without `sudo` |
| `systemd does not answer for your user here` | You became this user with `sudo` or `su`, or the system has no systemd | Sign in as this user directly. Without systemd, let your system's own tools start `stewpot service` |
| `The service did not start` | The lines below the message say why | Correct the cause. The system keeps trying. `stewpot service uninstall` ends that |
| macOS refuses files in Documents, Desktop or Downloads | macOS guards these folders for each program | Keep projects in another folder, or allow `stewpot` in the settings of macOS |

## When there is a release

These ways are prepared and do not work before the first release.

`scripts/install.sh` gets the archive for your computer, compares it with `SHA256SUMS` and puts the program into `~/.local/bin`:

```sh
sh scripts/install.sh                                     # the latest release
sh scripts/install.sh --to ~/bin                          # into another folder
sh scripts/install.sh --from ~/Downloads/stewpot-files    # from archives you have, without the network
```

Before a release exists it ends with `If nothing has been released yet, build from source`. The Linux archives need glibc 2.35 or newer.

The checksums find a broken download. They do not find a forged release, because both files come from the same place. When a release says
that its files are attested, this command checks that the workflow of this repository built them:

```sh
gh attestation verify stewpot-*.tar.gz --repo abhirathore2006/stewpot
```

The programs are not signed with an Apple developer certificate. macOS blocks them when a browser downloaded them.
Each archive holds `THIRD-PARTY-LICENSES.txt` and a bill of materials in CycloneDX form, `stewpot.cdx.json`.
