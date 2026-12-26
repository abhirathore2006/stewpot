# MCP servers

A session can use tools from [Model Context Protocol](https://modelcontextprotocol.io) servers. Name them in
`~/.stewpot/config.toml`, or in `.stewpot/config.toml` of a folder you trust:

```toml
[mcp_servers.files]           # a program on this computer
command = "my-files-server"
args = ["--readonly"]

[mcp_servers.docs]            # a server on the web
url = "https://mcp.example.com/mcp"
```

Their tools are called `mcp.<server>.<tool>`, and every call goes through the same rules and approvals as any other.
Only `trust = "trusted"` makes Stewpot believe a server that says a tool changes nothing.

## Signing in

```sh
stewpot mcp list              # the servers of this folder, and whether you are signed in
stewpot mcp login docs        # opens your browser
stewpot mcp logout docs
```

Sign-in follows the [authorization part of the 2026-07-28 revision][spec]. Only you can start it, in a terminal on the
computer that runs Stewpot; commands that agents run have no terminal. Before the browser opens, you see the server's
address, the sign-in service and the permissions it asks for. New sessions then use the sign-in, and Stewpot renews it.

When a server wants a permission you have not given, the call fails and says so. Run `stewpot mcp login docs` again:
it asks for the old and the new permissions together.

| Option | Use |
| --- | --- |
| `--paste` | Your browser is on another computer, for example when Stewpot runs on a server you reach over SSH. At the end the browser shows an address it cannot open; paste it in the terminal. |
| `--client-id ID`, `--client-secret` | You registered Stewpot at the sign-in service yourself. The secret is asked for. The ID is only used with that service. |
| `--client-document URL` | You host a [client metadata document][cimd] for Stewpot. Used when the service reads those. |
| `--port N` | Your registration names a port. |
| `--scope S` | Ask for one more permission. |
| `--allow-internal` | The server or its sign-in service is inside your network. |

Without `--client-id` or `--client-document`, Stewpot registers itself where the service allows it, and otherwise asks
you for an ID. Stewpot publishes no metadata document of its own yet.

The sign-in is a file for each server in `auth/mcp/` in Stewpot's data folder. Only you can read it, agents cannot, and
`stewpot backup` leaves it out unless you add `--with-secrets`. A token goes to the one address you signed in to, never
over unencrypted `http` except on this computer, and is taken out of what the server sends back. If the configuration
gives a server an `Authorization` header, that is used and signing in is refused.

[spec]: https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization
[cimd]: https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization/client-registration
