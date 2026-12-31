#!/usr/bin/env bash
# Stable Linux smoke run. Keep the original seeds immutable.
set -euo pipefail
cd "$(dirname "$0")/../fuzz"
host=$(rustc -vV | sed -n 's/^host: //p')
export RUSTFLAGS="-Cpasses=sancov-module -Cllvm-args=-sanitizer-coverage-level=3 -Cllvm-args=-sanitizer-coverage-inline-8bit-counters -Cllvm-args=-sanitizer-coverage-pc-table -Cllvm-args=-sanitizer-coverage-trace-compares"
# Explicit target keeps the coverage flags away from host build scripts.
for name in subtitle media; do
    mkdir -p "corpus/$name" "artifacts/$name"
    cargo run --locked --target "$host" --bin "$name" -- \
        -seed=42 -runs="${FUZZ_RUNS:-1000}" -timeout=5 -max_len=65536 \
        -artifact_prefix="artifacts/$name/" "corpus/$name" "seeds/$name"
done
