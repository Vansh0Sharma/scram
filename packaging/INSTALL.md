# Scram for Apple Silicon

Open Terminal in the directory containing the downloaded archive and checksum.

```sh
shasum -a 256 -c scram-0.1.1-macos-arm64.tar.gz.sha256
tar -xzf scram-0.1.1-macos-arm64.tar.gz
mkdir -p "$HOME/.local/bin"
cp -p scram-0.1.1-macos-arm64/scram "$HOME/.local/bin/scram"
export PATH="$HOME/.local/bin:$PATH"
scram --version
scram --mock --tui
```

Continue only if the checksum prints `OK`. Press `q` to leave the demo. Add the PATH line to your shell profile to use Scram in future terminals.

This build has an ad-hoc signature and has not been notarized. macOS may block a downloaded copy. If it does, you can build from source using the repository README. The mock runs without credentials, a model download, or a Rust installation.
