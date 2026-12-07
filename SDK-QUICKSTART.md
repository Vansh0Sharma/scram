# Use Scram with the OpenAI and Anthropic Python SDKs

From the repository root, run the opt-in check below. It builds the Rust release binary, starts two fake upstreams and Scram on ephemeral loopback ports, and uses dummy credentials. Python is only the test client and fixture server. The run leaves the SQLite database and generated routes in `$sdk_demo` for inspection.

```sh
cargo build --release --locked
python3 -m venv /tmp/scram-sdk-check-venv
/tmp/scram-sdk-check-venv/bin/python -m pip install --disable-pip-version-check openai==2.8.1 anthropic==0.75.0 httpx==0.28.1
sdk_demo=$(mktemp -d)
/tmp/scram-sdk-check-venv/bin/python scripts/check-sdks.py --binary target/release/scram --work-dir "$sdk_demo"
target/release/scram report --db "$sdk_demo/sdk.sqlite" --session sdk-breaker
```

## Point the clients at Scram

Use the origin printed by `scram serve` as `base`, for example `http://127.0.0.1:8080`. OpenAI needs the `/v1` suffix on its base URL. Anthropic adds `/v1/messages` itself. The target names below match [the example routes](examples/routes.toml).

```python
from anthropic import Anthropic
from openai import OpenAI

base = "http://127.0.0.1:8080"
researcher = OpenAI(
    api_key="dummy", base_url=base + "/v1",
    default_headers={"X-Agent-Session": "sdk-breaker", "X-Agent-Node": "researcher",
                     "X-Scram-Upstream": "chat"},
)
planner = Anthropic(
    api_key="dummy", base_url=base,
    default_headers={"X-Agent-Session": "sdk-breaker", "X-Agent-Node": "planner",
                     "X-Scram-Upstream": "messages"},
)
```

The [runnable check](scripts/check-sdks.py) calls `researcher.chat.completions.create(...)`, iterates Chat Completions chunks with `stream=True`, and uses `planner.messages.create(...)` and `planner.messages.stream(...)`. It verifies both the text and structured tool arguments. For one HTTP attempt per application call, set `max_retries=0` on the SDK client. The check uses `planner.with_options(max_retries=0)` on the same session.

## Expected result

On Python 3.13.5 with the pinned SDKs, the OpenAI iterator yielded `Searching.` while the upstream completion gate was closed. Researcher turns 1, 2, and 3 each settled for 140 microdollars. Immediately after the third stream finished, the Anthropic planner raised `anthropic.RateLimitError` with HTTP 429 and Scram code `agent_circuit_breaker_tripped`.

| Blocked Anthropic caller | Application calls | HTTP attempts reaching Scram | Requests reaching either upstream |
|---|---:|---:|---:|
| Default retries | 1 | 3 | 0 |
| `max_retries=0` | 1 | 1 | 0 |

The client counted HTTP responses from Scram, both upstream servers counted requests independently, and the report recorded four planner refusals. Session spend was **$0.000420**, with zero outstanding and zero unresolved. Ordinary and streamed Anthropic success cases ran in a separate open session. These results cover the pinned clients and local fixtures. Live provider authentication, availability, billing, and retry policies were outside this check.
