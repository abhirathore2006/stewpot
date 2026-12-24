<p align="center"><img src="assets/stewpot-mark.svg" width="96" alt="Stewpot mark"></p>

# stewpot

**One pot for every agent.** An agent harness and SDK. Tools, skills and permissions go in;
safe, steady work comes out.

Stewpot is an embeddable, SDK-first runtime for coding and general-purpose AI agents, written
in Rust, with SDKs for JavaScript/TypeScript, Python and Rust. Work in progress.

## Status

| Milestone | State |
| --- | --- |
| M0 foundations: protocol schema, policy crate, auth, flags, CI, threat model | In progress |
| M1 core loop | Not started |

## Layout

| Path | What it is |
| --- | --- |
| `crates/stewpot-policy` | Pure policy engine: deny list, modes, decision pipeline, approval token |
| `crates/stewpot-protocol` | The client protocol: every method, event and type, and the JSON Schema |
| `schema/stewpot.schema.json` | Generated schema; the SDKs are generated from it (`cargo xtask schema`) |

## Build

```
cargo test --workspace
cargo xtask schema --check
```

## Licence

Not yet chosen; see `LICENSE-PENDING.md`.
