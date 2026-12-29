# Settings for everybody on a computer

`/etc/stewpot/config.toml`, or `stewpot\config.toml` in the ProgramData folder on Windows. It has the same settings. Each is a
default, unless `[admin]` says more:

```toml
model = "anthropic/claude-sonnet-5-6"
mode = "auto"

[storage]
scratch_max = "2 GB"

[[deny]]
id = "no-production"
match = "host"
host = "*.prod.example.com"

[admin]
locked = ["model", "mcp_servers"]
limited = ["mode", "storage.scratch_max"]
```

- **A default** counts until a user, an option or a client chooses otherwise.
- **`locked`** gives everybody the value of this file, or the built-in one if the file has none. For `allow`, `hooks`, `checks`, `setup`, `lsp_servers`, `tools`,
  `agents`, `external_agents` and `mcp_servers` it means that only those in this file count, also when a plugin or a client brings others. For
  `sandbox.allow` it covers what a server, hook, setup command or part of a plugin says about itself too. A new session that asks for something else is refused
  with the reason; flags and budgets it asks for do not count instead.
  `sandbox.program` or `sandbox.container` that is locked without a value leaves only [the sandbox of the system](sandbox.md); locking one covers both.
  `dictation` that is locked without a value [forbids it](dictation.md#choose-who-does-it).
- **`limited`** lets users be stricter and never looser: `mode`, `budgets`, `storage.scratch_max`, `storage.scratch_max_files`
  and `storage.scratch_total_max`.
- **Always limits,** without being named: `deny`, `limits`, [`masking`](masking.md), [`guardrails`](guardrails.md),
  [`attachments`](attachments.md#forbid-them), `after_untrusted`, `review_all`, `own_copy`, [`no_push`](review.md#turn-it-off), `skills.disabled` and `plugins.disabled`, `[network]` and `[approved]`
  ([network control](network.md)), and in `[telemetry]` `forbid`, `only` and `forbid_content`. Users can still add their own
  masking rules and guardrails, unless you lock them; what one session asks for can then only be stricter. An address for
  [telemetry](telemetry.md#for-everybody-on-a-computer) is used besides the user's. With `own_copy = true` every new session
  works in an own copy; one that began before stays where it is.

- **[Checks](checks.md)** of this file run besides those of users, who may replace or turn off one of the same name unless you
  lock it. A locked one runs in every session. The same holds for the commands that [prepare a copy](copies.md#setup-install-what-a-copy-lacks). The same goes for [language servers](language-servers.md).

There is no built-in budget. So if you lock `budgets` without setting one, users' files cannot set any either, and what one session
asks for still counts, because it can only stop that session earlier. A locked mode is the same for every new session; a subagent
may still be stricter.

A name can be a whole group, such as `"storage"` or `"budgets"`, or one entry, such as `"flags.tools.search"`. A name that is no
setting is a mistake, so that a typing error does not leave something open. `locked_flags` still works.

What is locked or limited holds for every session: from the command line, the web app, an SDK, a schedule or an editor, and also
when an earlier session goes on. A session that names no configuration gets the limits, and no defaults, hooks or servers. A
locked `model` is also used by subagents.

### Who can change it

The file counts only if nobody but the administrator can change it. The file, its folder, every folder above and every link on
the way must belong to root and not be writable by a group or by others; a Mac's access lists count too. On Windows they must
belong to the administrators or the system, and nobody else may change them; links are not followed there.

```sh
sudo mkdir -p /etc/stewpot && sudo cp new.toml /etc/stewpot/config.toml
sudo chown -R root /etc/stewpot && sudo chmod 755 /etc/stewpot && sudo chmod 644 /etc/stewpot/config.toml
stewpot config check
```

**If the file is there but is not protected, cannot be read or has a mistake, Stewpot starts no session and says exactly why.** It
never goes on without the limits. A running service reads the file again for every new session. Sessions that are open keep what
they started with.

No option, environment variable, data folder or setting names another place for it.

### What it does not do

It binds people who use the program you installed. Somebody who can run a program they built themselves can build one without
these checks. Only the management of the device, which decides what may run, and the network itself hold that.
