# Contributing

Contributing means changing Stewpot itself. To add tools, hooks or panels without changing it, [write a plugin](write-plugins.md).
Report a vulnerability as [SECURITY.md](../SECURITY.md) describes, not in an issue.

**Applies to:** a copy of the [repository](https://github.com/abhirathore2006/stewpot), on macOS or Linux.

## Set up

1. Install Rust 1.89 or newer, Node.js, Python 3 and [Gitleaks](https://github.com/gitleaks/gitleaks). For the site, also install [mdBook](https://rust-lang.github.io/mdBook/).
2. Read `AGENTS.md` at the top of the repository. It has the rules for the code.
3. Turn on the check before each commit, once per copy.

   ```sh
   git config core.hooksPath .githooks
   ```

   It stops secrets, files that hold keys, files over 1 MiB and conflicts that are not resolved. CI scans the whole history again.

## Check a change

Run what fits your change:

| Change | Command |
| --- | --- |
| Rust code | `cargo test -p CRATE` and `cargo clippy -p CRATE --all-targets -- -D warnings` |
| The protocol | `cargo xtask schema` and `cargo xtask sdk`, which write the generated files |
| The TypeScript SDK | `npm ci && npm test` in `sdk/typescript` |
| The Python SDK | `python3 -m unittest discover -s sdk/python/tests` |
| `docs/`, settings, commands or methods | `python3 site/build.py --check` |

The last command ends with

```text
63 pages name only what exists
```

It fails when a page names a command, option, setting, feature, variable or method that does not exist, when a default differs from the source, or when a file of `docs/` has no place in `PAGES` or `REPOSITORY_ONLY` of `site/build.py`.

`python3 site/build.py --serve` builds the site and shows it on `http://127.0.0.1:3000`.

## Layout

| Path | What it is |
| --- | --- |
| `crates/stewpot-policy` | Pure policy engine: deny list, modes, decision pipeline, approval token |
| `crates/stewpot-protocol` | The client protocol: methods, events, types, flags and the JSON Schema |
| `crates/stewpot-core` | The engine: event log, agent loop, sessions, tools, config, hooks, checkpoints |
| `crates/stewpot-sandbox` | Seatbelt and Bubblewrap backends, host-filtering proxy, which also adds stored credentials |
| `crates/stewpot-providers` | Anthropic, OpenAI-compatible, ChatGPT plan and scripted fake model providers |
| `crates/stewpot-mcp` | MCP client (stdio, Streamable HTTP, sign-in) and shared-instance broker |
| `crates/stewpot-wasm` | Runs WebAssembly programs of plugins and hooks, with nothing they were not given |
| `crates/stewpot-net` | Guard for requests to addresses that others can choose |
| `crates/stewpot-auth` | Signed scoped tokens, header checks, rate limits |
| `crates/stewpot-media` | Types and hidden data of pictures, and the text of PDFs, from content that nobody trusts |
| `crates/stewpot-storage` | State in Postgres, large things in S3-compatible services |
| `crates/stewpot-server` | stdio and WebSocket (TLS) transports |
| `crates/stewpot-adapters` | ACP (stdio), A2A 1.0 and 0.3, AG-UI (HTTP) and MCP adapters over the public engine API, and the client sides of ACP and A2A |
| `crates/stewpot-cli` | The `stewpot` binary |
| `crates/stewpot` | Rust SDK |
| `desktop` | The desktop app, built apart from the rest |
| `sdk/typescript`, `sdk/python` | TypeScript and Python SDKs |
| `sdk/conformance` | What the three SDKs are all tested with |
| `docs` | The documentation. `site/build.py` makes the site of it |
| `docker` | The image and the Compose files |

## Changing the protocol

- Does the new method have the narrowest scope that works? Does it check session visibility?
- Can it loosen policy, answer approvals or reveal secrets? If so, which scope gates it?
- Are new event fields free of secrets and redacted to the client's scope?
- Is new inbound content labelled with the right provenance, and does it mark the session as having read untrusted content?
- Is the authz matrix test updated, and does `cargo xtask schema --check` pass?

## Documents about the development

| Document | What it has |
| --- | --- |
| [Requirements](requirements.md) | What Stewpot has to do |
| [Capabilities](capabilities.md) | Each requirement with its state and the test that shows it |
| [Decisions](adr/README.md) | Why things are as they are |
| [Evidence for standards](standards-evidence.md) | Which tests show how far each standard is followed |
| [Verification of the documentation](verification.md) | How the statements of these pages were checked |
| [Publishing](publishing.md) | How a release is made |

## A storage backend

A backend implements `Store` in `crates/stewpot-core/src/store`, and passes `conformance::check` there. Something that only
keeps bytes implements `Objects`, and `SplitStore` puts it beside a store. `crates/stewpot-storage` has Postgres and S3.
Its `tests/real.rs` runs against real servers in CI, also while they are killed and over bad lines. On your own computer
these tests skip themselves, unless you set the variables listed at the top of that file.
