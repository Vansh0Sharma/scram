#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
target=aarch64-apple-darwin
cargo build --release --locked --target-dir target --target "$target"
binary="target/$target/release/scram"
version=$("$binary" --version)
name="scram-${version#scram }-macos-arm64"
out="$PWD/target/distribution"
mkdir -p "$out"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/$name"
install -m 755 "$binary" "$stage/$name/scram"
install -m 644 LICENSE packaging/INSTALL.md "$stage/$name/"
COPYFILE_DISABLE=1 tar -C "$stage" -czf "$out/$name.tar.gz" "$name"
cd "$out"
shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256"
shasum -a 256 -c "$name.tar.gz.sha256"
