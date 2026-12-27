#!/usr/bin/env bash
# Run every fuzz target at once, on stable Rust. Linux only; on a Mac use
#   scripts/linux-test.sh scripts/fuzz.sh [seconds] [target...]
# A crash leaves its input in fuzz/artifacts/<target>/ (or $FUZZ_OUT).
set -euo pipefail
cd "$(dirname "$0")/.."
secs="${1:-30}"; shift || true
targets=("$@"); [ $# -gt 0 ] || targets=(shell protocol sse proxy mcp paths frontmatter media)
host="$(rustc -vV | sed -n 's/^host: //p')"
out="${FUZZ_OUT:-$PWD/fuzz}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/fuzz/target}/fuzz"
# What cargo-fuzz passes, without the sanitizers that need nightly. Naming the target
# keeps the flags off build scripts.
export RUSTFLAGS="--cfg fuzzing -Cpasses=sancov-module -Cllvm-args=-sanitizer-coverage-level=4 \
 -Cllvm-args=-sanitizer-coverage-inline-8bit-counters -Cllvm-args=-sanitizer-coverage-pc-table \
 -Cllvm-args=-sanitizer-coverage-trace-compares"
cargo build --release --locked --manifest-path fuzz/Cargo.toml --target "$host"
pids=()
for t in "${targets[@]}"; do
  mkdir -p "$out/corpus/$t" "$out/artifacts/$t"
  "$CARGO_TARGET_DIR/$host/release/$t" -max_total_time="$secs" -timeout=5 -rss_limit_mb=1024 -max_len=2048 -print_final_stats=1 \
    -artifact_prefix="$out/artifacts/$t/" "$out/corpus/$t" "fuzz/seeds/$t" > "$out/artifacts/$t.log" 2>&1 &
  pids+=($!)
done
fail=0
for i in "${!targets[@]}"; do
  t="${targets[$i]}"
  if wait "${pids[$i]}"; then
    echo "ok   $t: $(sed -n 's/^stat::number_of_executed_units: *//p' "$out/artifacts/$t.log") inputs"
  else
    fail=1
    echo "FAIL $t"
    grep -vE '^#[0-9]|^INFO|^stat::' "$out/artifacts/$t.log" | tail -25
  fi
done
exit $fail
