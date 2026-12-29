# Network control

Two lists say which hosts Stewpot and everything it runs may reach. They can stand in [your settings](settings.md) and in the
administrator's, and both hold:

```toml
[network]
only = ["*.corp.example", "api.anthropic.com", "10.20.0.0/16"]  # nothing else; without it, every host
block = ["files.corp.example", "169.254.0.0/16"]                # never these
```

A block wins over everything. A host has to be on each `only` list there is, so your own can take away from the administrator's
and never add to it. An empty `only` allows nothing outside this computer. A project's configuration cannot have these lists,
and no rule, plugin, credential or option opens what they close.

```sh
stewpot network show                       # the lists that hold here, and whose they are
stewpot network check https://example.com  # whether it may be reached, and which setting decides; connects to nothing
```

## How an entry is written

| | |
| --- | --- |
| `api.example.com` | This host, in any letter case and with or without a dot at the end |
| `*.example.com` | `example.com` and everything in it |
| `192.0.2.1`, `10.0.0.0/8`, `2001:db8::/32` | An address or a range, also for every name that leads to it |
| `localhost` | This computer |
| `*` | Every host |

Without `https://`, port or path. Names outside ASCII are written as `xn--…`. An entry that could never fit is a mistake, and
`stewpot config check` names it.

**The name is judged first, then every address it leads to,** in the same lookup that the connection uses, so a name whose
address changes in between gains nothing. Each redirect is judged again. A host written as an address is refused if the
administrator blocks names and has no `only` list: nobody could say which name it stands for.

**This computer is not "outside".** `only` leaves it open, as local collectors, models and MCP servers need no way out. Block
`localhost` to close it.

## What asks

| | |
| --- | --- |
| Commands, tools and hooks in the sandbox, and local MCP servers | Through the proxy of the sandbox. `sandbox.network` has to open the host as well. A tool that you made of a command (`[tools.NAME]`) reaches of those only the hosts that its own `capabilities.network` names |
| Credentials for commands | Before a key is added |
| Model providers, and signing in to them | Each request |
| [Pushes, pull requests and their checks](review.md#push-and-open-a-pull-request) | Before `git` or `gh` starts. They look the name up again themselves, and `gh` follows redirects to where GitHub keeps logs; the usual hosts for that are checked too |
| The server for [dictation](dictation.md) | Each request |
| Remote MCP servers, and signing in to them | Each request |
| [External agents](external-agents.md) on this computer | Through the proxy of the sandbox. Neither the hosts Stewpot knows an agent needs nor `sandbox.network` opens what a list closes |
| External agents on other computers (A2A) | Each request |
| Webhooks and other notifications, Web Push, answers to A2A callers | Each request |
| Telemetry | Each request |
| Storage in a database or a bucket | Each connection |
| `--remote` and `stewpot connect` | Each connection |

If the administrator set a list, commands, hooks, local servers and external agents run only in a sandbox, since nothing else can
hold them to it. Without one they do not start, and `sandbox = { off = true }` for a server, hook or agent does not count.

## What has to stay reachable

Nothing is always open: an exception nobody wrote down would be a way out. With `only`, name what you use:

- the model provider: `api.anthropic.com`, `api.openai.com`, or your own gateway; for a ChatGPT sign-in also `auth.openai.com`
- the database or bucket, the collector, and the MCP servers with the hosts where people sign in to them
- the push services of browsers, if you use notifications there: `*.push.services.mozilla.com`, `fcm.googleapis.com`, `web.push.apple.com`

`stewpot config check new.toml` says before you put the file in place which of the models, storage and telemetry that are set up
on this computer it would cut off. Later, whatever fails says the host and the setting, such as `api.example.com is not on the
administrator's list of allowed hosts, network.only`.

**If a settings file is there and cannot be used, nothing outside this computer is reached.** No session starts either.

## Refusals are kept

A host that a command asked for and did not get is an event in the session, `network.refused`, with the setting: `network.only`,
`network.block …`, `deny`, or `sandbox.network`. Refusals of Stewpot's own connections are in the log of the program. If the
sandbox opens no host at all, there is no proxy and so nobody to notice an attempt.

## Which models and servers

In the administrator's file only:

```toml
[approved]
providers = ["anthropic", "openai"]
models = ["anthropic/*", "openai/gpt-5*"]
mcp_servers = [
  "https://mcp.corp.example/*",
  "npx -y @corp/files@2.1.0",
  { run = "npx -y @corp/tickets@1.4.2", env = ["TICKETS_TOKEN"] },
]
```

A list that is missing allows everything, an empty one nothing. A model is checked when a session starts or changes to it and
again at each request, which covers subagents, reviewers, summaries and fallbacks.

An [external agent](external-agents.md) counts as the model `external/NAME` of the provider `external`. So a list that does not name it
closes it, also as a subagent and for a session from before: add `"external"` to `providers`, and `"external/codex-acp"` or `"external/*"`
to `models`. That says which entry may be used, by its name, and nothing about its program or the models it asks. To decide
those as well, write the entry into the administrator's file, where no user can change it.

A server is compared by its address, or its command with the arguments. One that is not approved is left out, and the session says
so. Those in the administrator's own `[mcp_servers]` need no entry. What users, projects, plugins and clients bring along cannot
turn an approved server into another one:

- **Variables.** A server with anything in `env` is left out, unless the entry names it as above. `NODE_OPTIONS`, `LD_PRELOAD` or
  `npm_config_registry` would make an approved command start something else. The reason lists the names. `PATH` cannot be named.
- **Its program** is the one that is installed. It is looked up on the `PATH` of Stewpot without the folders of the project, the
  scratchpad and the plugin. A path has to be written out, without `..`, and not lead into those folders.
- **Its working folder** is one of its own, whatever its configuration says. In a project, `npx` would take what is in
  `node_modules` and read `.npmrc`.
- **Headers and what the sandbox opens** do not matter: neither changes which server it is, and a `Host` header is never sent.

Write commands out in full where you can. A `*` also fits spaces and `@`, so `npx -y @corp/*` lets arguments follow, and lets a
package name go on with an address of its own (`@corp/x@https://…`). In an address the host has to be written out.

An approved server keeps the folder of its own, in `~/.stewpot/servers`, that it had before under the same name and from the same
place in the configuration, with the downloads in it. To start clean when you first approve servers, delete their folders there.

The programs of the user are the user's: who can install programs or change `~/.npmrc` can change what an approved name starts.
That is up to the rights they have on the computer.

## Which plugins

In the administrator's file only. A list that is missing allows every [plugin](hooks-and-plugins.md#plugins), an empty one none:

```toml
[approved]
plugins = [
  "acme",                                          # any plugin of that name
  { name = "*", from = "/opt/corp/plugins/*" },    # any from that folder
  { name = "tools", hash = "…" },                  # only this content
  { name = "*", from = "git.example/acme/*" },     # any from those repositories
  { name = "*", catalogue = "git.example/team/plugins" },       # any that this catalogue lists
  { name = "*", publisher = "ed25519:…" },         # any that this key signed
]
required_plugins = [{ name = "guard", from = "git.example/acme/guard" }]
```

All that an entry has must fit. The hash is in `stewpot plugin list --json`. A plugin that is not in the list cannot be installed or turned
on, and one that was installed before does not load; the list says why. **A name alone is weak:** anybody can give a plugin that name. Use
`from` with a repository of yours or a folder that only the administrator can write to, `publisher`, or `hash`. The models and servers of
an approved plugin still have to be approved themselves.

A repository is written as `stewpot plugin show` has it after "From": the host and the path, with `#folder` for a plugin below the top. It
does not say how the user reached the host; the [address rewriting](https://git-scm.com/docs/git-config#Documentation/git-config.txt-urlltbasegtinsteadOf)
of their own Git settings is followed first, and the place it leads to is what counts. For an ssh user other than `git`, the name comes
before the host, as in `ada@git.example/acme/guard`. **What the user's own ssh settings make of a host name is not known here.** Where users
must not get around the list, use `publisher` or `hash`.

`from` and `catalogue` alone do not approve a commit that no branch or tag of the repository names, as it can be anybody's. With a `publisher` or
`hash` that fits, they do. A commit that an approved catalogue names is approved by `catalogue`.

**`required_plugins`** are approved, load in every session, also in one of an SDK that names no configuration, and cannot be turned off or
removed. Nor can anybody replace its servers and subagents, or turn off its servers, checks and
language servers, not even with a switch for all of them such as `[flags] checks = false`.
No session starts while one of these parts lacks a setting that it needs. Its skills can, with `skills.disabled`. Without one of them no session starts, and the message says which plugin to install. Stewpot does not install it by itself.
`plugins.disabled` in this file forbids plugins by name.

## What it does not do

- It holds the program you installed and what runs in its sandbox, not other programs. That is what a firewall is for.
- **With a proxy** (`HTTPS_PROXY`) for model providers and MCP servers, the proxy looks names up. Then only names can be judged:
  the proxy itself must be allowed, and a host that only an address range would allow or block is refused.
- The desktop app's own window, and programs that use the SDKs to connect to a Stewpot, are not covered.
- A new file counts from the next session a running service starts, for the whole service from then on.
