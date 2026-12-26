# Scram

Scram shows which agent calls completed, which turn tripped a breaker, and why the next request was blocked. It runs locally and supports streaming OpenAI Chat Completions and Anthropic Messages.

## 1. Install Scram

### Linux x86_64

Download `scram-0.1.2-linux-x86_64.tar.gz` and its matching `.sha256` from the [v0.1.2 release](https://github.com/Vansh0Sharma/scram/releases/tag/v0.1.2). Open a terminal in the directory containing both files. This installs Scram for your user and starts the demo.

```sh
sha256sum -c scram-0.1.2-linux-x86_64.tar.gz.sha256 &&
  tar -xzf scram-0.1.2-linux-x86_64.tar.gz &&
  install -Dm755 scram-0.1.2-linux-x86_64/scram "$HOME/.local/bin/scram" &&
  export PATH="$HOME/.local/bin:$PATH" &&
  scram --version &&
  scram --mock --tui
```

Add `export PATH="$HOME/.local/bin:$PATH"` to your shell profile for future terminals.

### Build from source on other platforms

Install Rust, Cargo and a system linker. In the repository checkout or extracted source directory containing `Cargo.toml`, run

```sh
cargo install --path . --root "$HOME/.local" --locked
export PATH="$HOME/.local/bin:$PATH"
scram --version
```

## 2. Watch the credential-free demo

```sh
scram --mock --tui
```

![Recording of the Scram terminal dashboard during the mock run](docs/mock-tui.gif)

Turn 4 settled and tripped the repeated-tool breaker, and the planner’s next request was blocked before dispatch. Press `q` to quit.

To save a run and read its report, use the same session ID in both commands:

```sh
work=$(mktemp -d)
cd "$work"
scram --mock --headless --db demo.db --session demo
scram report --db demo.db --session demo > report.md
cat report.md
```

## 3. Connect a local Ollama model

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

## Proxy and policy details

For a two-provider configuration see [example routes](examples/routes.toml). Set the OpenAI SDK base URL to `http://127.0.0.1:8080/v1` and the Anthropic SDK base URL to `http://127.0.0.1:8080`. Both clients use `X-Agent-Session` and `X-Agent-Node`. [SDK loopback check](SDK-QUICKSTART.md) · [Offline pricing](PRICING.md)

In measured-stop mode, Scram checks settled usage before dispatch. An admitted HTTP call can cross its allowance, even on the first call, and settles in full. Once a lifetime session limit is reached, later requests across that session are blocked. A lifetime node limit blocks later requests from that node while eligible siblings can continue. Strict reservations currently work in the mock. Strict HTTP requests are rejected before dispatch because the proxy cannot guarantee a maximum billable cost. [Budget policies](BUDGETS.md)

Semantic warnings are optional. To enable them, explicitly prepare the model assets and pass their directory with `--semantic-model`. Ordinary startup and the mock require no model files or downloads. [Semantic model preparation](SEMANTIC.md)

## Tested platforms

The v0.1.2 Linux archive was cross-compiled on macOS 26.7.3 (Apple Silicon). The executable ran in Debian 12.15 x86_64 with glibc 2.36 under QEMU 9.2.4 on an ARM64 Linux VM. This coverage includes the mock dashboard, SQLite report and both SDK loopback clients. Native x86_64 hardware remains untested.

## Rebuild the Linux archive

From the repository root, use Python 3.11+ and the Rust toolchain. On native Debian 12 x86_64 run `python3 scripts/package-linux-x86_64.py`. To reproduce the Apple Silicon cross-build, put Zig 0.14.1 and cargo-zigbuild 0.25.1 on PATH, then run

```sh
rustup target add x86_64-unknown-linux-gnu
python3 scripts/package-linux-x86_64.py --zig
```

Both paths use the locked dependencies and write the archive and checksum to `target/distribution/`.
