#!/bin/sh
# Explicit online preparation. Scram itself opens local files only.
set -eu
dest=${1:?usage: prepare-semantic-model.sh MODEL_DIRECTORY}
mkdir -p "$dest"
tmp=$(mktemp -d "$dest/.prepare.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
revision=c9745ed1d9f207416be6d2e6f8de32d1f16199bf
base=https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2/resolve/$revision
curl --fail --location --silent --show-error "$base/tokenizer.json" -o "$tmp/tokenizer.json"
curl --fail --location --silent --show-error "$base/onnx/model.onnx" -o "$tmp/model.onnx"
(
    cd "$tmp"
    cat > SHA256SUMS <<'SUMS'
be50c3628f2bf5bb5e3a7f17b1f74611b2561a3a27eeab05e5aa30f411572037  tokenizer.json
6fd5d72fe4589f189f8ebc006442dbb529bb7ce38f8082112682524616046452  model.onnx
SUMS
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum -c SHA256SUMS
    else
        shasum -a 256 -c SHA256SUMS
    fi
)
mv "$tmp/tokenizer.json" "$tmp/model.onnx" "$dest/"
