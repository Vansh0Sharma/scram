#!/usr/bin/env bash
# Run from the checkout after packaging. Use the published v0.1.1 source revision.
set -euo pipefail
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
git archive 6968c42110e40d019f74e53d954ed5e7ed6237e6 | tar -x -C "$work"
tar -xzf target/distribution/v*/*.tar.gz -C "$work"
export CARGO_TARGET_DIR="$PWD/target"
cd "$work"
binary=$(realpath scram-*-linux-x86_64/scram)
file "$binary"
ldd "$binary"
readelf --version-info "$binary" | grep -Eo 'GLIBC_[0-9.]+' | sort -Vu | tail -1

# Create the open reservation via the old library because the mock settles immediately.
cat > examples/reserve.rs <<'RS'
use scram::{database::Database, ledger::Quote, state::{Mode, Settings}};
fn main() {
    let db = Database::open(std::path::Path::new("demo.db")).unwrap();
    db.resume("held", Settings {
        budget: 100_000, mode: Mode::Strict, limits: Default::default(),
        repeats: 3.try_into().unwrap(),
    }).unwrap();
    db.admit("held", "r", Quote {
        input: 10, max_output: 30, input_rate: 1000, output_rate: 2000,
    }).unwrap().unwrap();
}
RS
cargo build --locked --bin scram --example reserve
old="$CARGO_TARGET_DIR/debug/scram"
"$old" --version | grep -Fx 'scram 0.1.1'
"$old" --mock --headless --db demo.db --session demo
"$CARGO_TARGET_DIR/debug/examples/reserve"
for session in demo held; do
    args=(--db demo.db --session "$session")
    "$old" report "${args[@]}" --format json > previous.json
    "$binary" report "${args[@]}" --format json > current.json
    diff -u previous.json current.json
    "$binary" inspect "${args[@]}"
done
if "$binary" --mock --db demo.db --session held 2>conflict; then
    exit 1
fi
grep 'settings conflict' conflict
"$binary" --mock --db demo.db --session held --budget 0.10 --strict-reserve
"$binary" inspect --db demo.db --session held > resumed
grep -F 'settled=$0.015000 outstanding=$0.070000' resumed
grep -Fx 'unresolved=1' resumed
