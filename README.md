# Scram — A local circuit breaker for AI agents

Watch token use and spend across agents, catch repeated tool calls, and see why a request was blocked. Scram runs in your terminal and proxies streaming and ordinary model requests.

![Recording of the Scram terminal dashboard during the mock run](docs/mock-tui.gif)

Turn 4 settled and tripped the repeated-tool breaker, and the planner’s next request was blocked before dispatch. Press `q` to quit.

## Quick install for Linux x86_64

The prebuilt CLI uses glibc and was tested on Debian 12.15. The local demo needs no Rust, Python, containers, model downloads or API keys. In a fresh directory, use curl to download the archive and checksum. The following commands verify the archive before extraction, install for your user, then start the demo. The download URLs become available with the v0.1.2 release.

```sh
curl -fLO https://github.com/Vansh0Sharma/scram/releases/download/v0.1.2/scram-0.1.2-linux-x86_64.tar.gz &&
  curl -fLO https://github.com/Vansh0Sharma/scram/releases/download/v0.1.2/scram-0.1.2-linux-x86_64.tar.gz.sha256 &&
  sha256sum -c scram-0.1.2-linux-x86_64.tar.gz.sha256 &&
  tar -xzf scram-0.1.2-linux-x86_64.tar.gz &&
  install -Dm755 scram-0.1.2-linux-x86_64/scram "$HOME/.local/bin/scram" &&
  export PATH="$HOME/.local/bin:$PATH" &&
  scram --version &&
  scram --mock --tui
```

The PATH export applies to this terminal. Add `export PATH="$HOME/.local/bin:$PATH"` to your shell profile for future sessions. To try the extracted executable without installing it, stop after verification and extraction and run `./scram-0.1.2-linux-x86_64/scram --mock --tui`.

## Install from source on macOS and other platforms

Install Rust, Cargo and a system linker. From a checkout, skip to the Cargo command. For the [v0.1.2 source package](https://github.com/Vansh0Sharma/scram/releases/tag/v0.1.2), download the two source assets and run

```sh
shasum -a 256 -c scram-0.1.2.crate.sha256 && tar -xzf scram-0.1.2.crate && cd scram-0.1.2
```

In the directory containing `Cargo.toml`, run

```sh
cargo install --path . --root "$HOME/.local" --locked
export PATH="$HOME/.local/bin:$PATH"
scram --version
```

## Try without an API key

```sh
scram --mock --tui
```

## Inspect and export a session

Use the same session ID to save a run, inspect it and export both report formats.

```sh
work=$(mktemp -d)
cd "$work"
scram --mock --headless --db demo.db --session demo
scram report --db demo.db --session demo > report.md
cat report.md
scram inspect --db demo.db --session demo
scram report --db demo.db --session demo --format json > report.json
```

## Connect a local Ollama model

Start in a writable directory with Scram on PATH. This example uses a running Ollama on port 11434, an already-installed `qwen3:4b`, Python 3, and the OpenAI SDK. Check that the model appears in the list before continuing:

```sh
ollama list
```

Create the routes file and start the proxy. Scram forwards the real Ollama model name. The pricing profile applies **simulated USD** to that local usage. The second target satisfies the required Anthropic default and is unused in this example.

```sh
cat > routes.toml <<'TOML'
[defaults]
openai = "ollama"
anthropic = "unused"

[targets.ollama]
dialect = "openai"
base_url = "http://127.0.0.1:11434"

[targets.ollama.models."qwen3:4b"]
pricing_profile = "gpt-4.1-mini-2025-04-14"

[targets.unused]
dialect = "anthropic"
base_url = "http://127.0.0.1:1"
TOML
scram serve --routes routes.toml --db local.db --headless &
scram_pid=$!
```

Once Scram prints its listening address, send a single researcher request through port 8080. The API key here is a dummy value. Only the SDK installation requires a package download.

```sh
python3 -m venv sdk-env
sdk-env/bin/python -m pip install openai==2.8.1
sdk-env/bin/python - <<'PYTHON'
from openai import OpenAI

client = OpenAI(
    base_url="http://127.0.0.1:8080/v1",
    api_key="local-dummy",
    max_retries=0,
    default_headers={"X-Agent-Session": "local-demo", "X-Agent-Node": "researcher"},
)
reply = client.chat.completions.create(
    model="qwen3:4b",
    messages=[{"role": "user", "content": "Name one planet. /no_think"}],
    temperature=0,
    max_tokens=512,
)
print(reply.choices[0].message.content)
PYTHON
scram inspect --db local.db --session local-demo --call 1
kill "$scram_pid"
```

## Supported providers

The official Python SDKs were tested against local fixtures for OpenAI Chat Completions and Anthropic Messages, including streaming and tool calls. The Ollama walkthrough uses its OpenAI-compatible endpoint and was exercised with a local model during v0.1.1 testing. Live cloud providers and other compatible servers remain unverified.

The Linux archive includes `routes.toml` beside the executable. Its two loopback targets are examples. Set their base URLs to your own upstreams.

For a two-provider configuration see [example routes](examples/routes.toml). Set the OpenAI SDK base URL to `http://127.0.0.1:8080/v1` and the Anthropic SDK base URL to `http://127.0.0.1:8080`. Both clients use `X-Agent-Session` and `X-Agent-Node`. [SDK loopback check](SDK-QUICKSTART.md) · [Offline pricing](PRICING.md)

## Budgets and loop detection

In measured-stop mode, Scram checks settled usage before dispatch. An admitted HTTP call can cross its allowance, even on the first call, and settles in full. Once a lifetime session limit is reached, later requests across that session are blocked. A lifetime node limit blocks later requests from that node while eligible siblings can continue. Strict reservations currently work in the mock. Strict HTTP requests are rejected before dispatch because the proxy cannot guarantee a maximum billable cost. [Budget policies](BUDGETS.md)

By default the third matching tool name and JSON arguments within the last 32 tool calls for a session and node trip the session. The triggering call completes. Later requests from any node in that session are blocked.

- `--warn-tool-retries` flags small argument changes after repeated failed or empty results. [Retry evidence](TOOL_RETRIES.md)
- `--warn-context-growth` flags two consecutive prompt increases of at least 50% and 128 tokens each.
- `--max-prompt-tokens N` enforces a per-request cap. Prune the prompt and retry after a refusal.

Semantic warnings flag similar assistant plans. All three warnings are advisory. To enable them, explicitly prepare the model assets and pass their directory with `--semantic-model`. Ordinary startup and the mock require no model files or downloads. [Semantic model preparation](SEMANTIC.md)

## Privacy and local operation

The mock runs offline. Scram sends no telemetry. The proxy forwards requests to configured upstreams. SQLite stores session policies, accounting, breaker state, warning metadata and recent tool calls including argument values. Keep databases private. The dashboard and reports omit raw arguments. Embedding analysis runs locally with explicitly prepared assets.

## Update or uninstall

Quit Scram and repeat the install steps for the desired release in a fresh directory. To uninstall, run `rm "$HOME/.local/bin/scram"`. Your routes and SQLite files belong to your user and stay at the paths you chose. Relative database paths resolve from the working directory.

## Tested platforms

The initial v0.1.2 Linux archive was cross-compiled on macOS 26.7.3 (Apple Silicon). The executable ran in Debian 12.15 x86_64 with glibc 2.36 under QEMU 9.2.4 on an ARM64 Linux VM. This coverage includes the mock dashboard, SQLite report and both SDK loopback clients. The Linux distribution workflow separately builds and tests the PR head on a GitHub-hosted x86_64 runner using Debian 12 containers. See the release notes for the selected build and its verification results.

## Rebuild the Linux archive

From the repository root, use Python 3.11+ and the Rust toolchain. On native Debian 12 x86_64 run `python3 scripts/package-linux-x86_64.py`. To reproduce the Apple Silicon cross-build, put Zig 0.14.1 and cargo-zigbuild 0.25.1 on PATH, then run

```sh
rustup target add x86_64-unknown-linux-gnu
python3 scripts/package-linux-x86_64.py --zig
```

Add `--source` in a clean Git checkout to build and verify the source package as well. Both paths use the locked dependencies and write the archive and checksum to `target/distribution/v0.1.2/`.

To repeat the offline runtime check on an x86_64 Docker host, run the following from the checkout. Only the Linux archive and checksum are mounted. Python drives the terminal tests.

```sh
assets=$(mktemp -d)
cp target/distribution/v0.1.2/*.tar.gz* "$assets/"
chmod 755 "$assets"
docker run --rm -i --network none --user 65534:65534 \
  -v "$assets:/assets:ro" python:3.13-slim-bookworm \
  sh -ec 'python - /assets/*.tar.gz --samples 3' < scripts/verify-linux-release.py
```

## License

[MIT](LICENSE)
