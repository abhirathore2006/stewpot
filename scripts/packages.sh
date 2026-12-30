#!/bin/bash
# Builds the npm, PyPI and crates.io packages of the SDKs as they would be published, and uses them from outside the
# repository. Uploads nothing: `npm pack`, `uv build` and `cargo package` cannot, and no account is asked for.
#   scripts/packages.sh <folder for the packages>
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$1"
out=$(cd "$1" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# A clean copy of what git knows, with the changes that are not committed yet. The marks that prevent publishing are taken
# out of the copy only: with them cargo does not let the packages find each other.
mkdir "$tmp/src" "$tmp/npm" "$tmp/py" "$tmp/rs"
(cd "$root" && git ls-files -z | tar --null -T - -cf -) | tar -xf - -C "$tmp/src"
sed -i.bak '/^publish = false$/d' "$tmp/src/Cargo.toml"
sed -i.bak '/^publish.workspace = true$/d' "$tmp"/src/crates/*/Cargo.toml
find "$tmp/src" -name '*.bak' -delete

echo "== npm"
(cd "$tmp/src/sdk/typescript" && npm ci --silent && npm run --silent build && npm pack --silent --pack-destination "$out")
cd "$tmp/npm"
npm init -y >/dev/null
npm install --silent --ignore-scripts "$out"/stewpot-sdk-*.tgz
node --input-type=module -e 'import { Stewpot } from "@stewpot/sdk"; import * as t from "@stewpot/sdk/testing"; if (typeof Stewpot.spawn !== "function" || !Object.keys(t).length) process.exit(1)'
test -s node_modules/@stewpot/sdk/README.md && test -s node_modules/@stewpot/sdk/LICENSE

echo "== PyPI"
uv build --quiet --out-dir "$tmp/py/dist" "$tmp/src/sdk/python"
uvx --quiet twine@7.0.0 check --strict "$tmp"/py/dist/*.whl "$tmp"/py/dist/*.tar.gz
uv venv --quiet "$tmp/py/venv"
uv pip install --quiet --python "$tmp/py/venv/bin/python" "$tmp"/py/dist/*.whl
cd "$tmp/py"
venv/bin/python -I -c 'import stewpot, pathlib; assert callable(stewpot.Stewpot.spawn); assert (pathlib.Path(stewpot.__file__).parent / "py.typed").exists()'
cp dist/*.whl dist/*.tar.gz "$out"

echo "== crates.io"
cd "$tmp/src"
# The Rust SDK and what it stands on. Each is built from its own package, not from the repository.
CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$tmp/rs} cargo package --quiet --locked --allow-dirty -p stewpot-media -p stewpot-policy -p stewpot-protocol -p stewpot-core -p stewpot
cp "${CARGO_TARGET_DIR:-$tmp/rs}"/package/stewpot*.crate "$out"
ls -l "$out"
