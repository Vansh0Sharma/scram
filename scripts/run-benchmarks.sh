#!/bin/sh
set -eu
root=$(CDPATH='' cd "$(dirname "$0")/.." && pwd)
cargo build --target-dir "$root/benchmarks/target" --release --locked --manifest-path "$root/benchmarks/Cargo.toml"
exec python3 -B "$root/benchmarks/run.py" "$@"
