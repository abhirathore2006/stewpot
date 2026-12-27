# Working on Stewpot

Rust workspace in `crates/`, the web app in `crates/stewpot-server/web`, SDKs in `sdk/`, the desktop app in `desktop/` (a workspace
of its own). `README.md` says what Stewpot does, `docs/requirements.md` what it has to do, `docs/capabilities.md` what is built.

- Code is not formatted with rustfmt. Do not reformat; write like the lines around. Lines may be long.
- Comments say why, in plain words, and are short. Every rule has a test that fails without it.
- Build and test only what you change: `cargo clippy -p <crate> --all-targets -- -D warnings`, `cargo test -p <crate>`. One cargo
  at a time.
- The policy crate decides and does nothing else. Whatever starts a program or connects somewhere goes through the sandbox and
  `stewpot-net`.
- After a change to `stewpot-protocol`: `cargo xtask schema` and `cargo xtask sdk`.
- After a change to `docs/`: `python3 site/build.py --check`. Each requirement is in `docs/capabilities.md` once, with its test.
- Text from models, projects and servers is not trusted: limit it, and show it as text.
- Nothing personal, no local paths and no keys in code, tests, docs or commit messages. The repository is public.
