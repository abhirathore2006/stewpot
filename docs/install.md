# Installing, updating, removing

**There is no release yet**, so today Stewpot is [built from source](#from-source). The archives, the install script and the
Homebrew formula below are made and tried by a workflow, and wait for the first release.

Stewpot is one program, `stewpot`, for macOS and Linux. It needs no root. On Linux it needs the package `bubblewrap` for the
sandbox, and glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36). On a server you can use
[Docker](https://abhirathore2006.github.io/stewpot/deploy.html) instead. There is no build for Windows.

Ubuntu 23.10 and newer lets `bubblewrap` make the sandbox, but not Stewpot the part of it for commands and plugins that may
reach some hosts and no others. Those then say "cannot start egress proxy". `sudo sysctl -w
kernel.apparmor_restrict_unprivileged_userns=0` allows it until the next start, for all programs. An AppArmor profile for
`stewpot` that has `userns,` allows it for Stewpot alone.

## From source

You need git and [Rust](https://rustup.rs) 1.89 or newer.

```sh
git clone https://github.com/abhirathore2006/stewpot && cd stewpot
cargo install --locked --path crates/stewpot-cli     # into ~/.cargo/bin
stewpot doctor                                       # sandbox, model keys, folders
```

## From a release

```sh
sh install.sh                          # the latest release, into ~/.local/bin
sh install.sh --to ~/bin               # somewhere else
sh install.sh --from ~/Downloads/pot   # from archives you already have, without the network
```

Read the script first; it is short. It takes the archive for your computer, compares it with `SHA256SUMS`, and puts one file in
place. It starts nothing and changes no settings of your shell. By hand, unpack the archive and move `stewpot` to a folder on
your PATH.

**Who built it.** The checksums find a broken download. They do not find a forged release, since both come from the same place.
If the release says that its files are attested, [GitHub's command](https://cli.github.com) checks that they were built by this
repository's workflow:

```sh
gh attestation verify stewpot-*.tar.gz --repo abhirathore2006/stewpot
```

**macOS** blocks programs that a browser downloaded and that Apple has not checked. These are not signed by a registered
developer, so use the script or Homebrew, which do not run into this.

Each archive also has the licences of all it is made of (`THIRD-PARTY-LICENSES.txt`) and a bill of materials in CycloneDX form
(`stewpot.cdx.json`).

## Start it when you sign in

```sh
stewpot login anthropic                              # once: the service does not see keys in your shell
stewpot service install --web 127.0.0.1:7343         # takes all options of `stewpot service`
stewpot service status
```

`install` shows the file it is going to write, and asks. The file is `~/Library/LaunchAgents/io.github.abhirathore2006.stewpot.plist` on
macOS (launchd) and `~/.config/systemd/user/stewpot.service` on Linux (systemd).

- **It runs as you**, never as root.
- **A new key** is found after `stewpot service restart`. Without a model, the web app says so on its first screen, with the command.
- **The options are kept** as you give them, with whole paths. To change them, run `install` again with all the options you
  want. Without any it keeps those from before.
- **No keys are in the file.** From your shell it takes over `PATH`, which agents need to find your tools, the language, the
  folders in `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_STATE_HOME`, and `STEWPOT_MODEL`. It names other variables of Stewpot's that it leaves out.
- **After a crash it starts again**: on macOS at most every 30 seconds, on Linux after 5 seconds and then with longer pauses, up
  to 5 minutes. Before systemd 254 the pause stays at 5 seconds. Unfinished turns go on.
- **It does not start without a sandbox**, since nobody would see the warning. `STEWPOT_REQUIRE_SANDBOX=0` in front of the
  command allows that.
- **The log** is `~/.stewpot/service.log`. At 5 MB it starts anew, and one older file is kept.
- **On Linux it ends when you sign out.** `loginctl enable-linger` keeps it running, also from the start of the computer. On a Mac
  it needs you to be signed in, and it rests while the Mac sleeps.
- **macOS guards some folders**, such as Documents, Desktop and Downloads. It may ask you whether `stewpot` may use them, or
  refuse without asking. Projects in other folders are not affected.

It never replaces or removes a file it did not make. If you changed its own file by hand, it says so and leaves it alone unless
you add `--discard-changes`.

## Updating

Install the new version the same way as the old one, then:

```sh
stewpot backup before-update.tar      # if you want to be able to go back
stewpot service restart               # turns get 20 seconds to finish their step, and go on afterwards
```

`stewpot service status` says when the service still runs the old version, and when the program is not where it was. In that
case run `stewpot service install` again with the new one. Nothing updates by itself.

## Removing

```sh
stewpot service uninstall      # first, while the program is still there. Stops it and removes its file
rm ~/.local/bin/stewpot        # or: cargo uninstall stewpot-cli, brew uninstall stewpot
```

Your sessions, settings and keys stay in `~/.stewpot`, scratchpads and own copies in `~/.local/share/stewpot`. Delete those two
folders if you want them gone, or those [you chose instead](settings.md#where-the-folders-are). That cannot be undone, and own copies may hold work that was not brought back.
