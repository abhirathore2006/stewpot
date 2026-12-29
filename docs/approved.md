# Approved sources

An administrator can limit which models, MCP servers and plugins the users of a computer may use.

**Applies to:** all sessions of a computer. The lists count only in the [administrator's file](administrator.md), `/etc/stewpot/config.toml`. A list in a user's file approves nothing.

| Key under `[approved]` | Missing | Empty |
| --- | --- | --- |
| `providers`, `models` | All models | None |
| `mcp_servers` | All servers | Only those in the administrator's own `[mcp_servers]` |
| `plugins` | All plugins | Only required ones |
| `required_plugins` | None is required | None is required |

## Which models and servers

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

A model is checked when a session starts or changes to it and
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

### Plugins that every session must have

Plugins in `required_plugins` are approved, load in every session, also in one of an SDK that names no configuration, and cannot be turned off or
removed. Nor can anybody replace its servers and subagents, or turn off its servers, checks and
language servers, not even with a switch for all of them such as `[flags] checks = false`.
No session starts while one of these parts lacks a setting that it needs. Its skills can, with `skills.disabled`. Without one of them no session starts, and the message says which plugin to install. Stewpot does not install it by itself.

`plugins.disabled` in this file forbids plugins by name.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `… did not approve the model …` | The model or its provider is not in the lists | Choose another model, or ask your administrator |
| `… did not approve this server`, in the log of the session | The address, the command or an argument differs from the entry, or the server has a variable that the entry does not name | Compare it with the entry, letter by letter |
| `… requires the plugin … from …, which is not installed` | A required plugin is missing | Install it with `stewpot plugin install` |
