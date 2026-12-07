# Offline model pricing

Scram bundles a dated price list in [examples/prices.toml](examples/prices.toml). No command fetches prices. The entries cover standard, global, synchronous text-token billing in USD per million tokens. The snapshot was checked on 2026-12-07.

| Exact model ID | Input | Output | Cache read | 5-minute write | 1-hour write |
|---|---:|---:|---:|---:|---:|
| gpt-4.1-mini-2025-04-14 | 0.40 | 1.60 | 0.10 | — | — |
| claude-haiku-4-5-20251001 | 1.00 | 5.00 | 0.10 | 1.25 | 2.00 |

The catalog records a source URL and snapshot date for each entry. The OpenAI model page identifies the snapshot and text-token rates. Anthropic publishes the base input, output, cache-hit and both cache-write prices in its model pricing table. [OpenAI model pricing](https://developers.openai.com/api/docs/models/gpt-4.1-mini) · [Anthropic pricing](https://platform.claude.com/docs/en/about-claude/pricing)

## Route configuration

An exact model entry on the selected target takes precedence. It can provide a complete operator schedule or select a catalog profile of the same dialect. Without an entry, Scram looks up the exact requested ID and dialect in the bundled catalog. No prefix or alias expansion occurs. An unknown price produces HTTP 400 with `unpriced_model` before dispatch. Explicit zero is a valid rate.

Add one of these tables to a routes file with a target named `chat`.

```toml
# Synthetic fixture schedule. Decimal strings are USD per million tokens.
[targets.chat.models.synthetic]
input_usd_per_million = "0.15"
output_usd_per_million = "0"
cache_read_usd_per_million = "0.05"

# The upstream receives model="local-test".
[targets.chat.models.local-test]
pricing_profile = "gpt-4.1-mini-2025-04-14"
```

Decimal overrides require input and output. Cache prices are optional and missing prices stay unknown. Anthropic overrides can also specify `cache_write_5m_usd_per_million` and `cache_write_1h_usd_per_million`. An override replaces the model’s entire schedule. The original integer form (`input = 10`, `output = 20`) still means microdollars per token and applies its flat input rate to all cache categories. The example routes and mock use synthetic rates.

## Precision and replay

Rates accept up to six decimal places in USD per million tokens. Conversion produces an integer number of picodollars per token. A picodollar is one millionth of a microdollar. Token counts and rates are multiplied as integers. Per-call and aggregate spend retain the fractional part through settlement and SQLite reopen. Each scope accumulates its own exact usage, including expirations in the rolling window.

Legacy integer microdollar fields expose the whole part (floor). Session and node report totals pair it with `submicro_picos`. New priced calls include the full `cost_picodollars`. Sum exact call costs before converting to whole microdollars. Human-readable amounts display additional decimal places when needed. Budget flags retain their microdollar granularity. Measured admission compares accumulated spend to that integral threshold, so it blocks at equality even when many fractional settlements produced the total. Strict HTTP remains unsupported before dispatch.

Rate source, requested model, applied profile, component prices, and catalog date are captured with the admission. Settlement uses the saved schedule. A duplicate settlement leaves the ledger unchanged. Historical rows without pricing metadata continue to use the original quote and recorded cost. They cannot establish the original model ID. Inspect an individual call with `scram inspect --db scram.db --session default --call 1`, or export schedules and component counts with `scram report --db scram.db --session default --format json`.

## Billing components and limitations

OpenAI prompt totals include cache reads. Scram subtracts cached tokens before applying the ordinary input price. Anthropic reports ordinary input separately from reads and writes. Scram preserves the normalized total for token budgets and applies distinct prices to the disjoint categories. A duration breakdown is needed when write rates differ. Streaming uses the cumulative usage at completion. Missing text totals still use Scram’s labeled usage estimates. Missing optional cache counters are treated as no reported cache use.

The catalog excludes batch and priority tiers, audio pricing, regional premiums, server-tool fees and separately billed extra services. A reported unsupported component, inconsistent cache counts, or missing applicable rate leaves the charge unresolved and inspectable. The response can still complete. The session’s settled spend excludes this call until an operator supplies its cost. Provider fees absent from usage cannot be reconstructed. A simulated price measures the selected profile’s token cost and makes no claim about a local machine’s operating cost.
