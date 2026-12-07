# Scram budget limits

Run `cargo run -- --mock --node-dollar-limit 0.06` to see the researcher reach its allowance and the planner continue in the same session. Mock and serve accept the same policy flags.

| Scope | Dollars | Total tokens |
| --- | --- | --- |
| Session lifetime | `--budget` (default 1.00) | `--session-token-limit` |
| Each node in the session | `--node-dollar-limit` | `--node-token-limit` |
| Session over the last 60 seconds | `--minute-dollar-limit` | `--minute-token-limit` |

Omitted optional caps are unlimited. Use `--budget unlimited` for a token-only policy. Dollar amounts support six decimal places. Total tokens sum normalized input and output. OpenAI prompt tokens already include cached input. Anthropic input includes ordinary input, cache writes and cache reads once each. The proxy retains its usage-source labels for estimates and provider reports. Both count toward limits.

Measured admission checks settled usage. At the threshold, the next call in that scope is blocked. Previously admitted calls can settle in full. Strict mock admission checks the prompt plus maximum output against every cap as one reservation. Equality fits. An interrupted strict call keeps its reservation until settlement or operator resolution, including across restart with SQLite. Strict HTTP admission remains unsupported.

The rolling window uses settlement time in Unix milliseconds. A settlement at time T counts until, but excluding, T + 60,000 ms. Open reservations have no expiry. On a rolling refusal, HTTP Retry-After rounds the predictable wait up to whole seconds, assuming no intervening calls. When time alone cannot free enough capacity, the header is omitted.

A manual resolution supplies dollars but leaves tokens unknown, including for a zero-dollar resolution. Any token limit covering that call blocks admission while the unknown usage is in scope. Inspection shows the unknown count. A rolling unknown expires normally. A lifetime unknown persists for the affected node or session. Existing sessions retain their original settings when reopened. Use a new session ID to change policy.

Use `scram inspect --db PATH --session ID` to see current limits and the last refused request. The last refusal is historical. Node and rolling refusals do not latch the session breaker. In the dashboard the current window refreshes at expiry without a new request.

## Per-request prompt size

```sh
cargo run -- serve --routes examples/routes.toml --db scram.db --max-prompt-tokens 1024 --warn-context-growth
```

Both serve options default to off and can be used independently. They apply to streaming and ordinary JSON requests. A measured count equal to the cap fits. Above the cap the proxy returns HTTP 413. With a cap, an input Scram cannot measure returns HTTP 422 with a reason. Both refusals are recorded before admission. They create no call, reservation, charge, or breaker trip. A smaller retry goes through normal admission. Strict HTTP reservation retains its existing unsupported response.

With either option enabled, Scram measures the compact JSON representation of the input fields. This includes message roles, system and developer instructions, history, inline tool calls and results, tool schemas, tool choice and structured output schemas. Transport settings and ordinary sampling controls are excluded. The representation includes JSON framing. OpenAI models mapped to `cl100k_base` or `o200k_base` by the bundled tiktoken-rs vocabulary use local text tokenization. Anthropic models and other names use an explicitly labeled estimate of one token per four UTF-8 bytes, rounded up. Neither measurement reproduces provider billing or private chat templates. Both work offline.

Images, audio, document/file references, opaque message blocks, hosted tools and unrecognized request options can have input costs that this projection cannot assess. With warnings alone they may still proceed. Inspection shows the limitation and provider-reported usage can still settle the call. If input usage is missing on a measurable request, settlement uses the preflight count as a local estimate. Otherwise existing unresolved-usage rules apply. With both options off, the existing request-body estimate and accounting behavior apply.

`scram inspect --db scram.db --session ID --call N` shows `preflight` alongside settled `input_tokens` and `usage_source` for measured calls. Normalized provider input, including cached input counted once, takes precedence over preflight. Session inspection lists durable `prompt_refusal` and `context_growth` entries. Both also appear in the bounded dashboard feed. Prompt analysis stores only counts, call IDs and measurement metadata.

A growth warning requires **two consecutive increases**, each at least 128 tokens and at least 50% above the previous count. The comparison uses preflight counts of successfully completed turns in SQLite settlement-commit order, separately per session and node. Both measurements must have the same upstream, dialect, requested model and measurement method. A smaller rise resets the streak; an unavailable or disabled measurement or a change of basis starts a new history. Failed, interrupted and refused requests do not advance it. One warning is emitted per sustained run. Reopening SQLite preserves the previous observation, and replaying a settlement cannot duplicate the event.
