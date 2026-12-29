# Managed settings

Managed settings are one file that holds settings for everybody on a computer. An administrator uses it to give defaults, and to set limits that nobody can loosen.

| System | File |
| --- | --- |
| macOS, Linux | `/etc/stewpot/config.toml` |
| Windows (not tried) | `stewpot\config.toml` in the ProgramData folder |

No option, variable or other setting can name another place.

**You need:** administrator rights on the computer.

## Put the file in place

1. Write the settings into a file, for example `new.toml`. [Settings](settings-reference.md) lists what it can hold.

   ```toml
   model = "anthropic/claude-sonnet-5-6"
   mode = "manual"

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

2. Look for mistakes. The answer begins with `new.toml has no mistakes.`

   ```sh
   stewpot config check new.toml
   ```

3. See what would count for you with this file. Nothing uses it yet.

   ```sh
   stewpot config show --with new.toml
   ```

   ```text
   model                            anthropic/claude-sonnet-5-6              administrator, locked
   mode                             manual                                   administrator, limited
   storage.scratch_max              2.0 GB                                   user, limited
   deny                             no-production                            administrator, limited
   mcp_servers                      not set                                  built-in, locked
   ```

4. Copy the file, and let only the administrator write to it.

   > **Caution:** Stewpot starts no session for anybody while the file has a mistake, cannot be read, or can be changed by others.

   ```sh
   sudo mkdir -p /etc/stewpot
   sudo cp new.toml /etc/stewpot/config.toml
   sudo chown -R root /etc/stewpot
   sudo chmod 755 /etc/stewpot
   sudo chmod 644 /etc/stewpot/config.toml
   ```

5. Check the file in its place.

   ```sh
   stewpot config check
   ```

New sessions use the file, also those of a running service. Open sessions keep the settings that they started with.

## Choose how strong a setting is

| How | Effect |
| --- | --- |
| Set it | A default. It counts until a user, an option or a client chooses otherwise |
| Name it in `limited` | Users can be stricter, never looser. For `mode`, `budgets`, `storage.scratch_max`, `storage.scratch_max_files` and `storage.scratch_total_max` |
| Name it in `locked` | Everybody has the value of this file, or the built-in one when the file has none |
| Nothing more | Some settings always hold, such as `deny`, `limits`, `masking`, `guardrails`, `network` and `approved`. Others can only add to them. [Settings](settings-reference.md) marks these with "Always holds" |

`locked` and `limited` take one setting, such as `"flags.tools.search"`, or a whole group, such as `"storage"`. A name that does not exist is a mistake.

What is locked or limited holds for the command line, the web app, SDKs, schedules and editors, and when an earlier session goes on. A new session that asks for something else is refused, with the
reason. A session of an SDK that names no settings gets the limits, not the defaults.

### What locking does for lists

- `allow`, `hooks`, `checks`, `setup`, `lsp_servers`, `tools`, `agents`, `external_agents` and `mcp_servers`: only entries of this file count. What users, projects, plugins and
  clients bring is left out.
- `sandbox.program` or `sandbox.container` without a value: only [the sandbox of the system](sandbox.md) can be used. Locking one covers both.
- `dictation` without a value: nobody can [dictate](dictation.md#choose-who-does-it).
- `budgets` without a value: files of users cannot set any. A limit that one session asks for still counts, because it only stops that session earlier.

## Common tasks

| Task | How |
| --- | --- |
| Forbid auto mode | `mode = "manual"`, and `"mode"` in `limited` |
| Allow only some providers, models, servers or plugins | [`[approved]`](approved.md) |
| Allow only some hosts | [`[network]`](network.md) |
| Make all sessions work in a copy of the project | `own_copy = true` |
| Forbid pushing and pull requests | [`no_push = true`](review.md#turn-it-off) |
| Send telemetry for everybody, or forbid it | [`[telemetry]`](telemetry.md#for-everybody-on-a-computer) |
| Keep projects from bringing rules, hooks and servers | `"allow"`, `"hooks"` and `"mcp_servers"` in `locked` |

## Limits

> **Warning:** this file binds people who use the installed program. Somebody who can run a program that they built can build one without these checks. To prevent that, manage which programs may run
> on the device, and control the network itself.

The file, its folder, each folder above and each link on the way must belong to root, and no group or other user may write to them. Access lists on macOS count too. On Windows they
must belong to the administrators or the system, and links are not followed.

## If something goes wrong

| Message | Cause | Action |
| --- | --- | --- |
| `[admin] names "…", which is not a setting` | A name with a mistake | Look it up in [Settings](settings-reference.md) |
| `[admin] limited names "…", which has no stricter and looser values; it can be locked` | The setting cannot be limited | Name it in `locked` |
| `setting model: locked by the administrator` below `Left out` in `config show` | A user's file sets a locked value | None. The administrator's value counts |
