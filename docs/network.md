# Network access

Network access is set by two lists of hosts that Stewpot and all that it runs may or may not reach. They can be in [your settings](settings.md) and in [those of the administrator](administrator.md). Both hold.

## Set the lists

1. Add them to `config.toml`.

   ```toml
   [network]
   only = ["*.example.com", "api.anthropic.com", "10.20.0.0/16"]   # nothing else
   block = ["files.example.com"]                                   # never these
   ```

   > **Caution:** with `only`, name all that you use: the model provider, the database or bucket, the telemetry collector, MCP servers and the hosts where you sign in to them. For a ChatGPT sign-in
   > also `auth.openai.com`. For notifications in browsers also `*.push.services.mozilla.com`, `fcm.googleapis.com` and `web.push.apple.com`.

2. Look for mistakes, and see the lists.

   ```sh
   stewpot config check
   stewpot network show
   ```

   ```text
   network.only     you            *.example.com, api.anthropic.com, 10.20.0.0/16
   network.block    you            files.example.com
   ```

3. Ask about an address. This looks the name up and connects to nothing.

   ```sh
   stewpot network check files.example.com
   ```

   The answer says whether it may be reached, and names the setting that decides.

> **Note:** these lists only close hosts. For commands of agents, [`sandbox.network`](permissions.md#what-is-always-closed) has to open a host as well.

## How the lists work

- Without `only`, each host is allowed. An empty `only` allows none outside this computer.
- `block` counts more than `only`. A host has to be on each `only` list that there is.
- `only` leaves this computer open. To close it, add `localhost` to `block`.
- A project cannot have these lists. No rule, plugin, credential or option opens what they close.
- The name is judged first, then each address that it leads to, and each redirect again.
- A host written as an address is refused if the administrator blocks names and has no `only` list.

| Entry | Meaning |
| --- | --- |
| `api.example.com` | This host |
| `*.example.com` | `example.com` and everything in it |
| `192.0.2.1`, `10.0.0.0/8`, `2001:db8::/32` | An address or a range, also for each name that leads to it |
| `localhost` | This computer |
| `*` | Each host |

Write no `https://`, port or path. Write names outside ASCII as `xn--…`.

## What asks the lists

| What | When |
| --- | --- |
| Commands, tools, hooks, local MCP servers and local external agents | Through the proxy of the sandbox. A tool made of a command (`[tools.NAME]`) reaches only hosts that its own `capabilities.network` names too |
| Credentials for commands | Before a key is added |
| Model providers, sign-ins, remote MCP servers, remote agents, dictation, webhooks, notifications, telemetry | Each request |
| Pushes, pull requests and their checks | Before `git` or `gh` starts. They look the name up again themselves |
| Postgres, S3, `--remote` and `stewpot connect` | Each connection |

When the administrator set a list, commands, hooks, local servers and external agents run only in a sandbox. Without one they do not start.

## See what was refused

The session shows it, and its log has an event `network.refused` with the setting:

```text
A command could not reach api.anthropic.com: closed by network.only.
```

When `sandbox.network` opens no host at all, there is no proxy, and an attempt is not noticed.

## Limits

- The lists hold the installed Stewpot and what runs in its sandbox, not other programs. For those, use a firewall.
- With a proxy (`HTTPS_PROXY`) for model providers and MCP servers, the proxy looks names up. Then only names can be judged, and the proxy itself has to be allowed.
- The window of the desktop app, and programs that use an SDK to connect to a Stewpot, are not covered.
- When `config.toml` is there and cannot be used, nothing outside this computer is reached.

## If something goes wrong

| Message | Cause | Action |
| --- | --- | --- |
| `… is not on your list of allowed hosts, network.only` | `only` does not name it | Add the host, if it should be reached |
| `… is blocked by your setting network.block` | `block` names it | Remove the entry, if it should be reached |
| `[network] "…" is not a host: write only the host, …` | An entry with `https://` or a path | Write only the host |
