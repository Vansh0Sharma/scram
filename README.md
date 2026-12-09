# Scram

Scram shows which agent calls completed, which turn tripped a breaker, and why the next request was blocked. It runs locally and supports streaming OpenAI Chat Completions and Anthropic Messages.

## 1. Download Scram

On an Apple Silicon Mac, get `scram-0.1.1-macos-arm64.tar.gz` and its matching `.sha256` from the [GitHub releases](https://github.com/Vansh0Sharma/scram/releases) when v0.1.1 is published. While the binary is in preparation, you can [install from source](#install-from-source). In the directory containing both downloads, verify the archive and install the executable:

```sh
shasum -a 256 -c scram-0.1.1-macos-arm64.tar.gz.sha256 &&
  tar -xzf scram-0.1.1-macos-arm64.tar.gz
mkdir -p "$HOME/.local/bin"
cp -p scram-0.1.1-macos-arm64/scram "$HOME/.local/bin/scram"
export PATH="$HOME/.local/bin:$PATH"
scram --version
```

The binary needs no Rust toolchain. It has an ad-hoc signature and has not been notarized. On macOS 26.7.3, Chrome marked an archive downloaded over loopback as quarantined. After the steps above, macOS killed the executable at `--version` and Gatekeeper rejected it. If you encounter this, use the [source install](#install-from-source).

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

## Install from source

In the checkout or the directory extracted from the source package, use Rust, Cargo and a system linker:

```sh
cargo install --path . --root "$HOME/.local" --locked
export PATH="$HOME/.local/bin:$PATH"
scram --mock --tui
```

## Proxy and policy details

For a two-provider configuration see [example routes](examples/routes.toml). Set the OpenAI SDK base URL to `http://127.0.0.1:8080/v1` and the Anthropic SDK base URL to `http://127.0.0.1:8080`. Both clients use `X-Agent-Session` and `X-Agent-Node`. [SDK loopback check](SDK-QUICKSTART.md) · [Offline pricing](PRICING.md)

In measured-stop mode, Scram checks settled usage before dispatch. An admitted HTTP call can cross its allowance, even on the first call, and settles in full. Once a lifetime session limit is reached, later requests across that session are blocked. A lifetime node limit blocks later requests from that node while eligible siblings can continue. Strict reservations currently work in the mock. Strict HTTP requests are rejected before dispatch because the proxy cannot guarantee a maximum billable cost. [Budget policies](BUDGETS.md)

Semantic warnings are optional. To enable them, explicitly prepare the model assets and pass their directory with `--semantic-model`. Ordinary startup and the mock require no model files or downloads. [Semantic model preparation](SEMANTIC.md)

## Tested platforms

The v0.1.1 binary was exercised on macOS 26.7.3 on Apple Silicon. The earlier v0.1.0 source-package rehearsal also exercised Debian 12.15 x86_64 under QEMU.
