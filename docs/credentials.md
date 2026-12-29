# Credentials that agents use without having them

An agent's command can call a service that needs a key without holding the key. You store the key once, for exact hosts. A session
gets it only if you name it, and the first use asks you.

**Applies to:** commands of the built-in shell tool, over HTTPS, on macOS and Linux, with a sandbox on. It does not work on Windows, or
with the sandbox off. On Linux only the part that adds the key is tested. A command in the Linux sandbox that uses a credential has not
been run.

> **Warning: exposure of secrets.** A command that may use a credential can do all that the key can, on the hosts, methods and paths
> you allow, and can show every answer to the model. Create a key at the service that can do as little as possible.

## Before you start

You need a terminal on the computer that runs Stewpot. `add` and `remove` refuse to run without a terminal, over `--remote`, and
inside a command that an agent runs.

## Store and use one

1. Store the key. Stewpot asks for the value without showing it, or reads it from a pipe. The value is never an argument.

   ```sh
   stewpot credentials add github-api --host api.github.com --path /repos/me/project --env GITHUB_TOKEN
   ```

   For a git server, send it as the password of a user:

   ```sh
   stewpot credentials add github-git --host github.com --path /me/project --basic x-access-token
   ```

2. Check where it goes. The list never shows a value.

   ```sh
   stewpot credentials list
   ```

3. Give it to a session or to an agent.

   ```sh
   stewpot run --credential github-git "Pull, fix the tests, push"
   stewpot agents create builder --credential github-api
   ```

4. Answer the question at the first use. "Once" is for the command that runs, "for this session" for every later one. A refusal holds
   until the command ends.

| To | Command |
| --- | --- |
| Change what an agent may use | `stewpot agents update builder --credential github-api --credential github-git`. These replace the earlier ones |
| Take all away from an agent | `stewpot agents update builder --no-credentials` |
| Remove one | `stewpot credentials remove github-api`. No request gets it any more, also in commands that run. End the key at the service too |

Each use is in the session's log as `credential.used`, with name, method, host and path, without the query and without the value.

## Options of `add`

| Option | Meaning |
| --- | --- |
| `--host` | An exact name, with `:port` unless it is 443. No wildcards, no addresses in numbers. Can be repeated |
| `--method` | Only for this method. Can be repeated. Absent: all methods |
| `--path` | Only for this path and what is below it. Absent: all paths |
| `--header`, `--prefix` | The header and the text before the value. Absent: `Authorization` with `Bearer `. Other headers get the value alone |
| `--basic USER` | Sent as that user's password (HTTP Basic) |
| `--env VARIABLE` | Set this variable to a placeholder, for programs that do not start without a key |
| `--no-ask` | Do not ask at the first use in a session |
| `--allow-internal` | The host may be on this computer or in your network. Refused otherwise |
| `--ca-file` | Also trust the certificate authorities in this file, for these hosts only |

The value has at least 8 characters, on one line, without spaces. A session can have up to 16 credentials. When two fit a request, the
one with the longer path counts. When both have the same path, the request is refused.

## Who can allow it

- You, in the session you start with `--credential`, or a client with the scope `administer`.
- The model cannot name one. Subagents and forks get none.
- Only the built-in shell tool uses them: not hooks, MCP servers or tools of plugins.
- A lead agent is never asked in your place.

> **Warning: exposure of secrets.** An agent with a credential keeps it in all its work, also work that a schedule, a webhook or another
> agent sent. Do not combine that with `--no-ask` unless the key may be used for anything they could write. `--approve-all` answers yes
> here as everywhere.

## How it works

1. Each command that may use a credential gets a proxy of its own, with its own login. The sandbox lets the command reach nothing else.
2. For the credential's hosts the proxy ends the TLS connection and checks the request. It makes a new one over verified TLS, with the
   value in it. Every other allowed host is tunnelled unopened.
3. When the command ends, its proxy, login and certificate files are gone.

The proxy makes a certificate authority for each command, limited to the names of these hosts. Its key stays in memory and is dropped
once the certificates are signed. The command learns of it through variables: `SSL_CERT_FILE`, `CURL_CA_BUNDLE`, `GIT_SSL_CAINFO`,
`REQUESTS_CA_BUNDLE`, `PIP_CERT`, `AWS_CA_BUNDLE`, `CARGO_HTTP_CAINFO`, `DENO_CERT` and `NODE_EXTRA_CA_CERTS`. No trust store of the
system or of yours is changed.

### Which programs work

A program has to follow the proxy variables and these certificate variables. No automatic test runs real programs with a credential, and
no real service has been used. Try yours with a key that can do little.

These cannot work:

- Programs that ask the system which certificates to trust, such as Go and Swift programs on macOS. `gh` is one.
- Programs with a certificate store of their own, such as Java, and those that accept only certain certificates.
- HTTP/2 only, gRPC, WebSockets, and git over SSH.
- Signed requests, as for AWS: the value is a fixed header, not a signature.

## What is refused

| What | What happens |
| --- | --- |
| A request whose `Host`, TLS name or full address differs from the host of the connection | Refused |
| Another port, or an address in numbers | Refused, unless the host is allowed anyway. It never gets the value |
| `http://` | Sent on without the value if the host is allowed, refused otherwise |
| Another method or path than the credential is for | Refused, or sent on without the value if the host is allowed anyway |
| A path that servers could read differently: `..`, `%2e`, `%2f`, `//`, `;` | Never gets the value of a credential with a path |
| A server without a valid certificate for the name | Nothing is sent |
| A name that leads inside your network, without `--allow-internal` | Nothing is sent. The address is checked where the connection is made |
| A request with unclear length | Refused, or built anew with one length. No second request can hide in it |
| Headers that ask for another method, path or host, and the command's own copy of the credential's header | Dropped |
| A redirect | Given to the command, not followed. A new request is checked like any other |
| A compressed answer | Refused, because it cannot be searched for the value |
| Cookies that the service sets | Dropped |

A host that a deny rule closes gets no request, also with a credential for it.

The program's tests try each row against a server on the same computer, with a made-up value.

## Limits

- **Hiding the value in answers is not complete.** Exact copies, and copies in Base64, percent and JSON form, become asterisks. A service
  that returns it reversed, in pieces, or inside other Base64 can still give it away. So can one that lets the caller store headers and
  read them elsewhere.
- **A service can hand out new secrets**, such as an API that creates tokens. Those are ordinary answers. Use `--method` and `--path` to
  leave such addresses out.
- **The value is in a file**, `~/.stewpot/auth/credentials.json`, that only you can read. Agents are denied it. Programs that run as you
  without the sandbox are not: hooks, MCP servers, anything you start. [Backups](backup.md) leave it out unless you use `--with-secrets`.

## If something goes wrong

| Message | Cause | Action |
| --- | --- | --- |
| `changing credentials needs you at a terminal; run it there yourself` | No terminal, as in a script | Run the command in a terminal |
| `there is no credential named "…"; add it with: stewpot credentials add` | The name is wrong, or it was removed | Look at `stewpot credentials list` |
| `credentials need a sandbox: without one a command could do anything with them` | The sandbox is off, or there is none | Turn it on |
| `… is not a host; give its name, such as api.example.com or api.example.com:8443` | `--host` has a wildcard, a path or an address in numbers | Give the exact name |
| `… has no domain; use --allow-internal if it is inside your network` | A name such as `localhost` | Add `--allow-internal` if you want that |
| `stewpot: no credential fits …, and the host is not allowed otherwise` in the output of a command | Method or path differ from what you allowed | Correct the request, or store one for that path |
| `stewpot: the credentials … and … both fit this request` | Two with the same path | Give the session only one of them |
