# Scram

Scram is a local circuit breaker for multi-agent LLM workflows. Its loopback proxy supports OpenAI Chat Completions (`/v1/chat/completions`) and Anthropic Messages (`/v1/messages`), including streaming. Sessions share a budget and an exact tool-loop breaker across providers.

## Install and run the mock

Start in the checkout or in the directory extracted from the Scram source package. Use Rust, Cargo, and a system linker to build into a temporary installation prefix. Run the demo in a terminal. It needs no credentials or model download.

```sh
src="$PWD"
prefix=$(mktemp -d)
cargo install --path "$src" --root "$prefix" --locked
export PATH="$prefix/bin:$PATH"
scram --mock --tui
```

Watch the researcher repeat its search, then press `q` to quit.

For a script, start in a fresh directory and persist the session. The report shows turn 4 settling, the planner’s next request being blocked, and $0.105000 in simulated settled spend.

```sh
work=$(mktemp -d)
cd "$work"
scram --mock --headless --db demo.db --session demo
scram report --db demo.db --session demo > report.md
cat report.md
```

## Run the proxy

Copy the packaged example and set its two `base_url` values to your upstream endpoints. As supplied, the file targets loopback servers on ports 9001 and 9002 with synthetic rates for model `fixture`.

```sh
cp "$src/examples/routes.toml" routes.toml
scram serve --routes routes.toml --db proxy.db --headless
```

Point the OpenAI SDK’s base URL at `http://127.0.0.1:8080/v1` and the Anthropic SDK’s at `http://127.0.0.1:8080`. Set `X-Agent-Session` and `X-Agent-Node` on each client. The installed proxy reads the routes file and embeds the offline pricing catalog. [Pricing and overrides](PRICING.md)

For an end-to-end check using fake upstreams and dummy credentials, install the pinned test clients and run the packaged harness from any directory. The script reads the example routes relative to its own source location and generates a fresh config and database.

```sh
python3 -m venv sdk-env
sdk-env/bin/python -m pip install openai==2.8.1 anthropic==0.75.0 httpx==0.28.1
sdk-env/bin/python "$src/scripts/check-sdks.py" --binary "$prefix/bin/scram" --work-dir sdk-demo
```

The harness uses Python. The installed Rust executable runs independently. [SDK wiring and retry behavior](SDK-QUICKSTART.md)

In measured-stop mode, Scram checks settled usage before dispatch. An admitted HTTP call can cross its allowance, even on the first call, and settles in full. Once a lifetime session limit is reached, later requests across that session are blocked. A lifetime node limit blocks later requests from that node while eligible siblings can continue. Strict reservations currently work in the mock. Strict HTTP requests are rejected before dispatch because the proxy cannot guarantee a maximum billable cost. [Budget policies](BUDGETS.md)

Semantic warnings are optional. To enable them, explicitly prepare the model assets and pass their directory with `--semantic-model`. Ordinary startup and the mock require no model files or downloads. [Semantic model preparation](SEMANTIC.md)

## Tested platforms

The source-package rehearsal exercised the installed executable on macOS Apple Silicon and in Debian 12.15 x86_64 under QEMU.
