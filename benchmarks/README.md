# Scram benchmarks

[Published v0.1.2 baseline](reports/BASELINE.md) · [Charts](reports/v0.1.2.svg)

The primary comparison is the same synthetic HTTP exchange over two paths. The direct client connects to a loopback simulator. The proxy client connects to Scram, which forwards to that simulator. All three are separate processes. No provider, API keys, production database or externally configurable traffic destination is involved.

## Run from a checkout

Use Linux x86_64, glibc, a recent stable Rust toolchain with Cargo and a linker for the **driver**, Python 3.11+ with SQLite JSON support, tar, curl and sha256sum. The released Scram binary needs no Rust. The first driver build may need registry access. The benchmark crate and lockfile are isolated. Normal product builds and tests never run these workloads.

From the repository root, reuse the verified archive if available. Otherwise download it explicitly.

```sh
dir=target/distribution/v0.1.2-native-51993107824
mkdir -p "$dir"
file=scram-0.1.2-linux-x86_64.tar.gz
test -f "$dir/$file" || curl -fSL "https://github.com/Vansh0Sharma/scram/releases/download/v0.1.2/$file" -o "$dir/$file"
echo "a66dea1ed8568e963cf8e19cb9a825fa407401fa3b62122563c5222aadc8f1ef  $dir/$file" | sha256sum -c -
python3 -B -m unittest discover benchmarks
./scripts/run-benchmarks.sh quick
```

The default runner checks the archive digest again **before** extraction and verifies the extracted executable. A missing or mismatched archive stops the run. To compare another trusted binary, specify `--binary /absolute/path/to/scram`. This bypasses the release pins and records its actual version and hash. Linux provides process metrics through procfs. Other Unix hosts can exercise the driver with a compatible binary but may lack those metrics.

### Reproduce the native measurement jobs

Use a new output directory for every run. The default is a timestamped directory under `target/`. Run profiles serially on an idle machine or use a separate runner per profile. Set the same seed and machine limits for comparisons.

```sh
ulimit -n 4096
model="$HOME/.cache/scram/all-MiniLM-L6-v2-c9745ed"
# Optional, explicit public download. Skip this and omit --model for offline tests without embeddings.
./scripts/prepare-semantic-model.sh "$model"
out=$(mktemp -d)
for job in latency streaming concurrency resources budgets storage detection diagnostics; do
  set --
  case "$job" in
    latency|resources|detection) set -- --model "$model" ;;
    storage) set -- --storage-max 100000 ;;
  esac
  ./scripts/run-benchmarks.sh "$job" --seed 1234 --samples 5000 --repetitions 2 \
    --interval 0.1 --out "$out/baseline-$job" "$@" || exit 1
done
python3 -B benchmarks/charts.py "$out" "$out/plots"
./scripts/run-benchmarks.sh soak --duration 5m --interval 0.1 --out "$out/short"
./scripts/run-benchmarks.sh soak --duration 30m --interval 0.1 --out "$out/long"
```

The chart generator expects the seven complete primary profiles from the pinned executable with semantic assets. Diagnostics and soak are supplemental. The output includes a compact machine-readable chart dataset. To regenerate a single report from intact observations, use `python3 -B benchmarks/report.py "$out/baseline-latency"`.

### Profiles and controls

| Profile | Work |
|---|---|
| quick | Both dialects, barrier, exact boundary, cache, recovery, gated streams, bad replies, short mixed run |
| latency | JSON at 1, 10, 50, 100, 500 and 1,024 KiB, delays 0/25/100/500 ms, prompt cap, warnings, optional embeddings |
| streaming | 50/250/1,000/4,000 content events, paced and burst, fragmented interleaved tools, usage and fault cases |
| concurrency | 1/5/10/25/50/100/250/500 ramp, mixed sessions, nodes, streams, dialects, refusals, fixed arrival rates |
| resources | Headless and PTY idle, three bursts with cooldown, large bodies, streams and optional MiniLM |
| budgets | Held admission waves, policy scopes, restart, fractional and cache prices, operator replay |
| storage | Durable production ingestion, restart, inspection and concurrent report readers across three layouts |
| detection | 32 labeled cases. Without prepared assets the eight semantic examples are explicitly excluded |
| diagnostics | Simulator socket A/B, shared monotonic clock event stamps and longer direct capacity trials |
| soak | 5m, 30m, 2h or 24h with periodic ledger checks, five-second cooldown and final full audit |
| full | All non-soak profiles. Default storage maximum 10,000. Soaks are always separate |

`--samples` (default 1,000) sets measured calls per primary JSON trial. `--repetitions` (2) repeats primary JSON and 50-delta comparisons at `--concurrency` (10). Secondary workloads have fixed sizes in [workloads.py](workloads.py). `--scenario` filters paired workload names and storage layouts by substring, e.g. `latency --scenario json-openai-50KiB`. Mandatory streaming correctness probes still run. `--max-concurrency` bounds the ramp, mixed, arrival and direct control workloads. `--rate` sets soak attempts per second (5). `--storage-max` accepts powers of ten from 100 through 1,000,000.

Use disposable local storage. Allow several GiB for the long profiles. Filesystem free space below 512 MiB or a main DB above `--disk-mb` (2,048 by default) stops new batches. The ramp checks descriptor headroom and Linux available memory, stops on failures, and stops escalating on a 10 s latency excursion or a throughput plateau. At C≥100 the plateau criterion is less than 10% improvement over two levels earlier across both subsequent levels. Avoid launching the million-call or 24h extensions on small machines. The driver retains full per-request telemetry and the analyzer needs memory proportional to the observation count.

## Measurement contract

* **Identity.** `environment.json` records the clock start, SHA-256, version, tool revision, CPU, kernel, memory, filesystem, visible cgroup limits and flags. The simulator serves synthetic JSON and SSE tapes from `fixtures.jsonl`. Identifiers are deterministic ordinal XOR seed. The same tape, IDs, loopback client settings and concurrency are reused for each path. The seed also selects which path runs first. No random samples are dropped.
* **Transport.** Two Tokio worker threads per driver process, HTTP/1.1, no redirects, retries or environment proxy, 40 s client timeout. Each path uses a new pooled client. Connection reuse during a trial includes warm-up. Scram controls its own upstream pool and deadlines. Simulator events are queued before TCP delivery. A requested write fragment can be coalesced by the transport.
* **Steady state.** Each paired trial has a fresh Scram process and SQLite database. The default is measured mode with an unlimited lifetime budget and five rotating nodes in one session. Each path warms 10–200 requests. The first indexed request in that batch is the cold observation. Neither it nor the remaining warm-up calls contribute to the steady-state distribution. Trial order alternates for repeated comparisons. Throughput divides measured successes by the sum of timed batch durations, excluding setup, inter-batch checks and report creation. Use the actual wall interval for soak rates.
* **Timing.** Rust Instant and Python monotonic clocks. Closed-loop latency spans send through body EOF. Arrival latency starts at the intended release time, even when every worker is busy. Queue delay measures lateness at the client, including timer resolution and worker availability. Arrival tests retain all scheduled requests. Peak client concurrency and streams come from overlapping send-to-EOF intervals. CPU sampling and SQLite inspection are outside the driver, and can still perturb the host.
* **SSE.** Compare the entire response byte sequence against the independent fixture. Cumulative event lengths give observation times only when this equality holds. Count nonempty text and tool starts/argument deltas, excluding role metadata, heartbeats, usage and finish events. Timestamps refer to complete event receipt. Read boundaries are neither token counts nor event counts. Inter-delta gaps pool adjacent content observations within each stream. The marker gap includes any finish and usage events, buffering and settlement. It cannot isolate the cost of the final database transaction. Diagnostics timestamp each simulator event immediately before enqueue using the shared host CLOCK_MONOTONIC epoch. They toggle TCP_NODELAY only on simulator sockets.
* **Statistics.** Times are microseconds unless labeled. Minimum, arithmetic mean, median, maximum and population standard deviation include all successes. Nearest-rank P90/P95/P99 require at least 100/200/1,000 observations respectively. Content intervals within a stream are correlated. Subtractions in `differences.csv` compare distribution percentiles, never individually paired overhead percentiles. Warm-up and measured calls are both audited. The error rate in passing runs is zero by construction. Unexpected failures abort and leave the offending batch in raw output.
* **Resources.** Each process has separate PID samples at `--interval` seconds (default 0.2) plus phase boundaries. RSS is sampled. VmHWM is process lifetime peak. CPU percent is CPU seconds per wall second ×100. Multiple cores can exceed 100%. Socket FDs include listeners and pooled connections. Short phases may have too few samples. Main file and WAL sizes reflect allocated bytes, not committed WAL frame counts. Restart times include process launch through listening. Report and inspect times include CLI launch with stdout discarded.
* **Storage.** Every call goes through the proxy. Layouts use one session, 100 calls per session, or ten per session. Unique tool IDs grow the ambiguity index. At each milestone a read of session s0 is timed, the process is restarted, and two more 100-call batches run without and with one overlapping report process. These calls count toward the next milestone. The reader can finish before much of the batch runs. A single timing is descriptive. There is no checkpoint forcing, transaction instrumentation or durability override.
* **Accounting.** The harness independently prices ten input and two output tokens at 150,000 and 500,000 picodollars per token. Cache fixtures have separate expected totals. It matches client call IDs to durable rows, node and session totals, admissions, completion status and upstream counts. In the barrier test the first reply waits for the entire wave. All other replies wait until a refusal is observed after that first settlement. Errors, idle deadlines and EOF deliberately create unresolved cases in separate databases. Strict HTTP admission is unsupported. The existing Rust replay tests exercise the provider settlement API directly.
* **Labels.** Each line of [cases.jsonl](cases.jsonl) supplies a unique id and session, category, provenance, progress, explanation and ordered node turns. Arguments are literal JSON strings. Retry results refer to zero-based origins. F/E/S/U/R denote failure, empty, success, unknown prose and historical replay. `expected_turn` is the documented rule label and `desired_turn` is the author’s utility label. Both use one-based first intervention, zero for no intervention and null for unscored. Missing models and skipped observations are excluded with counts. A separate FIFO fence session lets the real worker drain. These are synthetic, unreviewed examples. Keep the model revision and 0.70 threshold fixed.
* **Soak.** Three initial matching calls create a tripped session. Every twentieth scheduled attempt targets it. Other requests alternate dialect and delivery mode. Batches have at most 100 attempts with a fresh client per batch and a continuing proxy, upstream and DB. The final check rereads the ledger. Do not extrapolate short stability measurements to multi-day behavior.

## Outputs and CI

`raw.jsonl` retains batches, individual latencies, stream times and status. `checks.jsonl` contains cumulative audit snapshots, so do not sum repeated snapshots. Targeted probes write their own JSON or JSONL files. CSV views cover latency, concurrency, streaming, timing differences, warm-up and resources where available. `summary.json` uses schema 1. The run directory must be new. Keep local results under ignored `target/`.

[Benchmark CI](../.github/workflows/benchmark.yml) runs a bounded quick profile on relevant pull requests. Manual profiles are available once the workflow is on the default branch. Standard runners have read-only repository access. Artifacts expire after seven days. Correctness and report validation gate the job. Performance targets are advisory. No schedules, production modifications, model traffic or paid runners are required.

## Pair an optimization build with the published executable

[Optimization report](reports/OPTIMIZATION.md) · [Manual workflow](../.github/workflows/paired.yml)

Start in a **disposable clean Linux checkout**. The packaging script writes into the current version’s distribution directory. Never run it in a directory holding release evidence. Stage the pinned public archive as above. Prepare the optional model once before the model-dependent profiles. Each profile runs both binaries in sequence on one host alongside the loopback simulator. Use an empty output parent.

```bash
set -eu
python3 scripts/package-linux-x86_64.py
cargo build --locked --release --manifest-path benchmarks/Cargo.toml
mkdir bundle
tar xzf target/distribution/v0.1.2/scram-0.1.2-linux-x86_64.tar.gz -C bundle
export SCRAM_TEST_MODEL="$HOME/.cache/scram/all-MiniLM-L6-v2-c9745ed"
out=$(mktemp -d)
for job in latency streaming diagnostics concurrency resources capacity budgets detection storage transport soak; do
  scripts/paired-benchmarks.sh "$job" bundle/scram-0.1.2-linux-x86_64/scram "$out/pair-$job"
done
python3 -B benchmarks/paired.py "$out"
```

The last command also works on a directory containing the unpacked `pair-*` workflow artifacts, one directory per profile. It writes the JSON and SVG under `benchmarks/reports`. The order is original, candidate, candidate, original. Transport is a separate candidate-only control. Storage additionally runs both CLIs twice on each stationary 100k database and compares SHA-256 of both report formats. Controlled arrivals use 30 s per rate here. The original profiles retain their three-second default.

Only the extra diagnostic passes set `SCRAM_PROFILE=1`. This emits numeric call IDs and timings to stderr, synchronously, so redirect it to a fast private file and keep it off for representative timings. Durations are microseconds, depths are counts, and settlement and semantic milestones are Unix microseconds. T0 is the middleware start used as the origin of T1–T7 and T10–T11. T9 and T12 use the client start. T8 is unavailable. `SCRAM_BENCH_DOWNSTREAM_NAGLE` and `SCRAM_BENCH_UPSTREAM_NAGLE` disable TCP_NODELAY on the named side when set. Leave both unset for ordinary runs.

Capacity sends ten seconds of unique numbered short texts per rate across ten session/node pairs, then tests the original 300-request burst with 10 warm-ups in a fresh process. A separate three-call warning fences the FIFO after two seconds of grace. Fail if the fence never appears. The fence is charged and reconciled separately from the eligible population. The candidate records actual completed IDs through final settlement and after drain. The original binary exposes durable skips only, so post-fence completion is inferred for valid inputs. Per-stage timing summaries include fence work. Queue occupancy reconstructed from offer and dequeue timestamps is approximate. The candidate cache holds only the last successful input digest and unnormalized vector per retained node, and resets with that history. No additional text is retained.

## Reliability

Run `make reliability` for a smoke test, `make reliability PROFILE=30m` for
stability, or `make reliability PROFILE=120m` for extended validation. Prepare
the pinned model once as described in [SEMANTIC.md](../SEMANTIC.md). Set
`MODEL=/path/to/model` for an existing copy. Local runs never fetch weights.
Use a fresh `OUT` directory. The default is under `target/reliability/`.

Each profile runs the same disposable loopback checks. The duration selects
the mixed-load window (10 seconds for smoke), excluding setup and fault probes.
The driver offers 50 requests/s in steady batches with up to ten clients,
75 ms simulated upstream delay, and both dialects in JSON and SSE. Every
sixth batch starting with the first is a 120-request closed-loop burst with
two seconds of recovery. The pre-tripped session accounts for every twentieth
request. Each batch checks wire integrity, upstream dispatch count and ledger
totals. Separate checks cover overlapping admissions, fractional charges,
restart and replay, gated terminal races, idle timeouts, a dropped client and
SIGKILL with one durable settlement and one unresolved call. This simulates
process loss, not disk failure. Semantic probes reuse the 100/s unique inputs
and repeated-text burst with a FIFO fence. Queue-full skips are expected and
reported. Unexpected mismatches stop the run.

`summary.json` and the Actions summary report mixed-window attempts, refusals,
throughput including cooldown between batches, latency and scheduling lag in
microseconds. Probe refusals and expected fault outcomes are separate. Linux
resource arrays use start, peak and end samples for the sustained proxy.
Semantic queue estimates and observed SQLite queue peaks come from separate
instrumented pressure probes. Missing metrics on non-Linux systems remain
unavailable. Failure counts are fail-fast. A null discrepancy count means
reconciliation could not finish. Inspect JSONL evidence locally or download
the seven-day Actions artifact. No databases or model files are uploaded.

The [workflow](../.github/workflows/reliability.yml) runs the campaign on
opening the same-repository reliability PR against the optimization branch.
Once present on the default branch, use Actions → Candidate reliability →
Run workflow and choose smoke, 30m, 120m or campaign. Campaign runs 30m
first and starts 120m only after success. Both reuse one standard public
Linux runner, build and verified model. A failed run can be retried from
its Actions page without another push.
