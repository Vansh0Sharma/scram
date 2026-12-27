# Scram development

Scram is a local Rust circuit breaker and reverse proxy. Start with README.md.
Use the smallest check that exercises your change. Avoid full performance runs
for routine edits. Keep generated evidence and prepared models out of Git.

## Code map

- src/main.rs wires CLI, server, dashboard and offline commands. src/mock.rs
  runs deterministic scripted calls through the same engine.
- src/state.rs applies admission and settlement. ledger.rs, policy.rs and
  pricing.rs handle exact money, token limits, windows and pricing snapshots.
- src/database.rs owns SQLite on a dedicated worker. report.rs exports a
  consistent read-only snapshot. dashboard.rs aggregates samples for tui.rs.
- src/proxy/ handles routing, normalized usage and SSE parsing. stream.rs
  forwards bytes and gates terminal markers. turn.rs assembles bounded evidence.
- detector.rs handles exact loops. retry.rs, prompt.rs and semantic.rs handle
  tool retries, input measurement and optional local semantic analysis.
- tests/http.rs and tests/http_support/ use loopback fixtures. tests/persistence.rs
  covers restart, concurrent writers and reports.

## Contracts

- Admission precedes dispatch. Never dispatch refused requests. Measured-stop
  uses settled spend and charges in-flight calls in full, exactly once.
- Preserve session/node isolation, rolling expiry, unknown usage, fractional
  picodollars and admission-time pricing. Never count cached tokens twice.
- Keep WAL and synchronous FULL. Acknowledge only committed changes. Preserve
  unresolved reservations across crashes. Strict HTTP remains unsupported.
- Forward ordinary SSE bytes incrementally. Settle before releasing the provider
  terminal marker. Bound queues and buffers. Detached accounting must survive
  client cancellation. UI and semantic processing must not block forwarding.
- Keep warnings advisory and evidence scoped. Preserve privacy and offline
  defaults. Never log prompts, credentials, raw tool data or embedding vectors.

## Checks from the checkout root

- Target first, e.g. `cargo test --locked --test http streaming::` or
  `cargo test --locked --test persistence`. For harness edits use
  `python3 -B -m unittest discover benchmarks` and `ruff check benchmarks`.
- `make fast` checks formatting, strict Clippy and Python harness tests.
  `make test` runs locked Rust tests. `make smoke` runs both headless mocks.
- `make bench` runs the quick loopback suite against the current release-mode
  build. See benchmarks/README.md and benchmarks/reports/ for reference runs.
- `make reliability` uses the prepared model from SEMANTIC.md. Override
  `MODEL=/path/to/model`. Extended runs use `PROFILE=30m` or `PROFILE=120m`.
  See .github/workflows/reliability.yml for automated gating and artifacts.
- `make release-check REF=remote-branch` dispatches the existing full Linux
  verification via authenticated GitHub CLI. Only run when requested. This
  includes historical compatibility, packaging, offline and SDK checks.

## Further references and release boundaries

Read BUDGETS.md, PRICING.md, SEMANTIC.md, TOOL_RETRIES.md and SDK-QUICKSTART.md
as needed. Use .github/workflows/benchmark.yml for baseline verification and
paired.yml for deliberate comparisons. Preserve existing release assets and
benchmark evidence. Keep private trial materials local. Require explicit owner
approval for pushing, merging, version bumps, tags, releases or publication.
