#!/usr/bin/env bash
# Run the workspace tests in a Linux container (Bubblewrap sandbox included).
# Usage: scripts/linux-test.sh [command...]   (default: cargo test --workspace)
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
docker build -q -t stewpot-linux-dev -f "$root/docker/linux-dev.Dockerfile" "$root/docker" >/dev/null
# bwrap creates user, mount and network namespaces and mounts a fresh /proc; Docker's
# default seccomp, AppArmor and masked /proc paths forbid that. No extra capabilities needed.
cmd=("$@")
[ ${#cmd[@]} -eq 0 ] && cmd=(cargo test --workspace)
exec docker run --rm -i \
  --security-opt seccomp=unconfined --security-opt apparmor=unconfined --security-opt systempaths=unconfined \
  -e STEWPOT_REQUIRE_BWRAP=1 \
  -v "$root":/src -v stewpot-linux-target:/home/dev/target -v stewpot-linux-cargo:/home/dev/cargo-home \
  stewpot-linux-dev "${cmd[@]}"
