# Credentials that agents use without having them

An agent's command can call a service that needs a key, and never holds the key. You store the key
once, for exact hosts. A session gets it only if you name it, and the first use asks you.

```sh
stewpot credentials add github-api --host api.github.com --path /repos/me/project --env GITHUB_TOKEN
stewpot credentials add github-git --host github.com --path /me/project --basic x-access-token
stewpot credentials list                # where each one goes, never a value
stewpot credentials remove github-api

stewpot run --credential github-git "Pull, fix the tests, push"
stewpot agents create builder --credential github-api
stewpot agents update builder --credential github-api --credential github-git   # all it may use from now on
stewpot agents update builder --no-credentials
```

`add` asks for the value without showing it, or reads it from a pipe. It is never an argument. The
command needs a terminal on the computer that runs Stewpot, and refuses to run inside an agent's command.

| Option | |
|---|---|
| `--host` | An exact name, with `:port` unless it is 443. No wildcards, no addresses in numbers. May be repeated |
| `--method`, `--path` | Only for these methods, and for this path with what is below it |
| `--header`, `--prefix` | Default `Authorization` with `Bearer `. Other headers get the value alone |
| `--basic USER` | Sent as that user's password (HTTP Basic). Git servers want this |
| `--env VARIABLE` | Holds a placeholder, for programs that do not start without a key |
| `--no-ask` | Do not ask at the first use in a session |
| `--allow-internal` | The host may be on this computer or in your network. Refused otherwise |
| `--ca-file` | Also trust these certificate authorities, for these hosts only. The server needs a certificate signed by it; one that is its own authority, as `openssl req -x509` makes, is refused |

**Give it as little as you can.** The best limit is a key that can do little at the service itself.

## Who can allow it

- Only you: in the session you start with `--credential`, or a client with the `administer` scope. The
  model, a project's configuration, hooks, webhooks, schedules and adapters cannot name one.
- Subagents and forks get none. Only the built-in shell tool does: not hooks, MCP servers or tools of plugins.
- "Yes, this once" is for the running command, "for the session" for every later one. A refusal holds until
  the command ends. A lead agent is never asked in your place. `--approve-all` answers yes here as everywhere.
- An agent with a credential keeps it in all its work, also work that a schedule, a webhook or another
  agent sent. So do not combine that with `--no-ask` unless the key may be used for anything they could write.
- After `remove` no request gets it any more, also in commands that run. End it at the service too.

Each use is in the session's log as `credential.used`: name, method, host and path, without the query.

## How it works

Each command that may use a credential gets a proxy of its own, with its own login, which ends with it.
The sandbox lets the command reach nothing else. For the credential's hosts the proxy ends the TLS
connection, checks the request, and makes a new one over verified TLS with the value in it. Every other
allowed host is tunnelled unopened, as before.

For that the proxy makes a certificate authority for each command. Its key is only in memory and dropped
once the certificates of these hosts are signed, and it is limited to their names. The command learns of it
through variables such as `SSL_CERT_FILE`, `CURL_CA_BUNDLE`, `GIT_SSL_CAINFO` and `NODE_EXTRA_CA_CERTS`.
**No trust store of the system or of yours is changed.**

The other way was a plain `http://` address at the proxy which it turns into TLS. It needs no certificates,
but every program, script and git remote would need another address, and links in answers would lead past it.
A wrong setting there sends a request unencrypted. With a certificate, a program that does not take part fails.

### What works

Tried on macOS with the sandbox on: `curl` (Apple's, and one with OpenSSL), `git` clone, fetch and push over
HTTPS, and Python's `urllib`. Programs that use these variables should work too, such as `requests`, `pip` and Cargo.

These do not work with a credential:

- Go programs on macOS, such as `gh`, and Swift programs: they ask the system which certificates to trust.
- Java, which has a store of its own, and programs that accept only certain certificates.
- `fetch` in Node before 22.21, and in 23: it ignores proxies. Libraries that use the proxy variables do work.
- HTTP/2 only, gRPC, WebSockets, and git over SSH.
- Signed requests, as for AWS: the value is a fixed header, not a signature.

They fail; they do not send the request without protection.

## What is refused

- A request whose `Host`, TLS name or full address differs from the host of the connection; another port;
  an address in numbers; `http://` (sent on without the value, if the host is allowed).
- A server without a valid certificate for the name, and a name that leads inside your network. The address
  is checked where the connection is made, so a DNS answer that changes later does not help.
- Paths written so that servers could read them differently (`..`, `%2e`, `%2f`, `//`, `;`), when the credential
  is for a path. A request two credentials fit equally.
- Requests with unclear length. Each request is built anew, one to a connection, so none can hide in another.
- Redirects are given to the command and not followed. Following one is a new request, checked like any other.
- Headers that ask for another method, path or host, and the command's own copy of the credential's header, are dropped.
- Compressed answers, when the server sends one although it was asked not to.

## What this cannot do

- **It does not limit what the key is used for.** A command that may use it can do all that the key can, on
  those hosts, methods and paths, and can show the model every answer.
- **Hiding the value in answers is not complete.** Exact copies, and copies in Base64, percent and JSON form,
  become asterisks. A service that returns it reversed, in pieces, shifted inside other Base64, or in a file it
  compresses can still give it away. So can one that lets the caller store headers and read them elsewhere.
- **A service can hand out new secrets**, such as an API that creates tokens. Those are ordinary answers. Use
  `--method` and `--path` to leave such addresses out. Cookies the service sets are dropped.
- **The value is in a file** (`auth/credentials.json`, owner-only). Agents are denied it, but programs that run
  as you without the sandbox are not: hooks, MCP servers, anything you start. Backups leave it out unless you
  use `--with-secrets`.
- **It needs a sandbox**, so it does not work on Windows. On Linux only the proxy is tested, in CI; a command in the
  sandbox that uses it has never been run there.
