# Scram optimization measurements

**Proceed to extended reliability tests with the candidate.** The native socket control met the 10 ms streaming goal on both routes. The durable writer remains the main constraint. The JSON median and C100 tail missed their targets. Repeated semantic text benefits from reuse but overload still loses evidence.

[Draft #3](https://github.com/Vansh0Sharma/scram/pull/3) on `performance/v0.1.3-optimizations` targets [benchmark PR #2](https://github.com/Vansh0Sharma/scram/pull/2) at `da860a2d9a46ba1cf591e09f6fb935096839388a`. Product commit `3f9b1e1`, measured revision `b633fd73386924eb202f34d98669aea1ee52c34a`. All checks on that revision passed — [native pairs](https://github.com/Vansh0Sharma/scram/actions/runs/52140474186), [distribution](https://github.com/Vansh0Sharma/scram/actions/runs/52140551132), [benchmark smoke](https://github.com/Vansh0Sharma/scram/actions/runs/52140551324). The subsequent report commit removes the one-time branch trigger. See the [PR checks](https://github.com/Vansh0Sharma/scram/pull/3/checks) for current head status.

[Reproduction commands](../README.md#pair-an-optimization-build-with-the-published-executable) · [Trial data and profiles](optimization.json) · [Original baseline](BASELINE.md)

![Independent paired bars for ten metrics including both provider medians, streaming, concurrency, memory and coverage. Exact figures follow.](optimization.svg)

## Experiment

Both binaries report 0.1.2. The reference is the published release at `162640c9e14e344b6a9ba2d3f30904654df8ff4f`. The candidate is an internal benchmark package built with rustc 1.100.1. Baseline and candidate tar SHA-256 respectively were `a66dea1ed8568e963cf8e19cb9a825fa407401fa3b62122563c5222aadc8f1ef` and `1d788009682105f8ac370317286b2447517b04e38f3a0b02176a5d031a8dc4c2`. Extracted executable hashes follow.

- Published — `2de09f194ba97d83bf92e2d858a7915e5914361249d5cd93fc0c05abe512d239`
- Candidate — `055f7d2d2cdec1bb2bf64ba3fd08b807e0bd32a602cc9e2b083230a943180ef5`

One native GitHub Ubuntu 24.04.5 x86_64 VM per profile, four vCPUs, Linux 7.0.0-1020-azure, glibc 2.39. EPYC 7763 for latency and capacity, Xeon Platinum 8573C for concurrency and diagnostics, Xeon 6975P-C for resources, EPYC 9V74 for storage and EPYC 9V45 for the rest. No emulation. Each job repeated on its own host in AB then BA order with separate disposable SQLite files, identical seed 1234, fixture generator, resource limits and WAL/FULL. Direct and proxied order also alternated within primary trials. No external inference traffic. Shared runner variation and differing disks preclude pooling across hosts. Use these paired reference numbers rather than subtracting the earlier baseline run.

## Paired means

Two independent passes per binary. Primary JSON and stream trials pool two inner repetitions per pass. Overhead subtracts direct from proxy percentiles within each pass. Other times are absolute proxy P95 unless labeled. Changes use unrounded numbers, positive means higher. The JSON contains [value, sample count] pairs per pass, per-host identity, queue and stage summaries and guard outcomes. Sampling counts for resource metrics refer to process observations. MiB peaks use VmHWM.

| Metric | Original | Candidate | Change | Relative | Goal | Result |
|---|---:|---:|---:|---:|---|---|
| OpenAI JSON added P50 ms | 7.397 | 5.863 | -1.534 | -20.7% | ≤5 | miss |
| OpenAI JSON added P95 ms | 9.501 | 7.767 | -1.734 | -18.3% | ≤15 | pass |
| OpenAI JSON added P99 ms | 11.663 | 10.048 | -1.615 | -13.9% | — | lower |
| OpenAI control added TTFT ms | 49.527 | 8.068 | -41.459 | -83.7% | ≤10, stretch ≤5 | pass, stretch miss |
| OpenAI control inter-delta ms | 0.005 | 0.048 | +0.043 | +850.0% | — | higher |
| OpenAI control last delta to marker ms | 0.013 | 8.384 | +8.371 | +64,388.5% | — | higher |
| OpenAI control request to marker ms | 50.546 | 23.481 | -27.065 | -53.5% | — | lower |
| OpenAI default TTFT added ms | 49.150 | 23.759 | -25.390 | -51.7% | — | lower |
| OpenAI default inter ms | 0.022 | 0.018 | -0.003 | -15.9% | — | lower |
| OpenAI default terminal gap ms | 30.896 | 31.705 | +0.809 | +2.6% | — | higher |
| OpenAI default marker ms | 124.020 | 90.234 | -33.786 | -27.2% | — | lower |
| Anthropic JSON added P50 ms | 7.171 | 6.001 | -1.171 | -16.3% | ≤5 | miss |
| Anthropic JSON added P95 ms | 9.637 | 8.358 | -1.279 | -13.3% | ≤15 | pass |
| Anthropic JSON added P99 ms | 11.503 | 11.127 | -0.377 | -3.3% | — | lower |
| Anthropic control added TTFT ms | 46.674 | 7.466 | -39.208 | -84.0% | ≤10, stretch ≤5 | pass, stretch miss |
| Anthropic control inter-delta ms | 0.005 | 0.037 | +0.033 | +650.0% | — | higher |
| Anthropic control last delta to marker ms | 40.209 | 6.985 | -33.225 | -82.6% | — | lower |
| Anthropic control request to marker ms | 47.504 | 25.702 | -21.802 | -45.9% | — | lower |
| Anthropic default TTFT added ms | 29.418 | 23.886 | -5.531 | -18.8% | — | lower |
| Anthropic default inter ms | 0.020 | 0.014 | -0.006 | -27.5% | — | lower |
| Anthropic default terminal gap ms | 22.919 | 32.275 | +9.355 | +40.8% | — | higher |
| Anthropic default marker ms | 100.409 | 92.546 | -7.863 | -7.8% | — | lower |
| C100 P95 ms | 75.111 | 64.389 | -10.722 | -14.3% | −30% | miss |
| C100 requests/s | 1,396.972 | 1,666.135 | +269.162 | +19.3% | ≥ baseline | pass |
| C100 peak threads | 107.000 | 6.000 | -101.000 | -94.4% | reduce | pass |
| C100 socket descriptors | 108.000 | 103.000 | -5.000 | -4.6% | — | lower |
| C100 process CPU s | 0.690 | 0.480 | -0.210 | -30.4% | — | lower |
| Mean startup ms | 14.599 | 14.813 | +0.214 | +1.5% | — | higher |
| Idle RSS MiB | 11.797 | 11.879 | +0.082 | +0.7% | — | higher |
| Normal JSON peak MiB | 16.764 | 16.777 | +0.014 | +0.1% | — | higher |
| Stream peak MiB | 15.484 | 15.381 | -0.104 | -0.7% | — | lower |
| Large input peak MiB | 84.637 | 60.693 | -23.943 | -28.3% | — | lower |
| Large output peak MiB | 52.178 | 51.574 | -0.604 | -1.2% | — | lower |
| Model load included MiB | 284.598 | 284.973 | +0.375 | +0.1% | — | higher |
| 100k Markdown ms | 414.532 | 408.412 | -6.120 | -1.5% | — | lower |
| 100k JSON ms | 564.976 | 596.324 | +31.348 | +5.5% | — | higher |
| Burst completed % | 23.548 | 50.968 | +27.419 | +116.4% | — | higher |
| 100/s analyzed per offered second | 87.550 | 88.150 | +0.600 | +0.7% | — | higher |
| 50/s completed % | 100.000 | 100.000 | +0.000 | +0.0% | ≥95% | pass |

Per binary and dialect, 20,000 measured JSON calls per path at C10, 2,000 streams per path per socket condition and 98,000 inter-delta gaps. The control enables simulator TCP_NODELAY. Default keeps the original simulator setting. Two C100 trials of 1,000 measured requests each. Startup uses eight launches. Each resource scenario uses two processes per build.

## Load and scheduling

Each 30 s window offered 3,000 / 15,000 / 30,000 / 75,000 requests respectively at up to C25, twice per build. Queue here means client scheduling lag. Service runs from actual dispatch through completion. Quantiles do not add.

| Offered/s | Total P95 ms, A → B | Queue P95 ms, A → B | Service P95 ms, A → B | Achieved/s, A → B |
|---:|---:|---:|---:|---:|
| 100 | 2.994 → 3.325 | 1.502 → 1.909 | 1.789 → 1.579 | 100.024 → 100.025 |
| 500 | 2.803 → 3.022 | 1.347 → 1.732 | 1.654 → 1.444 | 499.988 → 499.989 |
| 1000 | 3.455 → 2.441 | 1.535 → 0.970 | 2.379 → 1.647 | 999.879 → 999.944 |
| 2500 | 25,644.266 → 16,113.439 | 25,626.298 → 16,098.207 | 20.780 → 17.495 | 1,316.951 → 1,597.262 |

At 100 and 500/s service improved while scheduling lag grew enough to worsen total P95. Lower lag at 1,000/s persists even over longer windows. These observations do not isolate the timer or OS scheduler. At 2,500/s the generator accumulated seconds of backlog on both builds. Neither sustained that rate. The original throughput guard stopped all four ramps at C100. No C250 or C500 claims.

## Why the first delta waited

The existing Axum middleware starts the request clock. Hyper polls a bounded response stream while a separate task reads reqwest chunks, parses SSE and fences a possible terminal suffix. The first yielded frame can precede a parsed content event. No full-event buffer was added. The successful terminal path still awaits the SQLite transaction before releasing the suffix.

Changing only accepted socket behavior via Axum’s `ListenerExt::tap_io` removes the large delay after the first frame. Reqwest already defaulted to TCP_NODELAY. The following separate candidate-only diagnostic uses two 500-stream trials per row, C10, 50 deltas, HTTP/1.1. Values are means of trial P95s in ms. S, D and U are TCP_NODELAY on the simulator, accepted downstream and outbound client sockets respectively.

| Dialect | SDU | First upstream bytes T5 | Content T6 | First yield T7 | Client T9 | Outside proxy clock* | T11 | Client T12 |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| OpenAI | 001 | 43.24 | 43.38 | 43.35 | 43.77 | 2.97 | 46.47 | 83.14 |
| OpenAI | 101 | 5.55 | 5.60 | 5.58 | 45.65 | 41.61 | 10.31 | 46.70 |
| OpenAI | 011 | 43.13 | 43.25 | 43.21 | 43.54 | 0.50 | 46.15 | 46.24 |
| OpenAI | 110 | 6.05 | 6.13 | 6.09 | 6.31 | 0.53 | 11.81 | 12.13 |
| OpenAI | 111 | 5.90 | 5.94 | 5.91 | 6.06 | 0.44 | 12.60 | 12.77 |
| Anthropic | 001 | 43.11 | 43.27 | 43.17 | 43.70 | 20.68 | 45.46 | 82.92 |
| Anthropic | 101 | 5.11 | 5.17 | 5.14 | 43.53 | 41.23 | 9.36 | 44.76 |
| Anthropic | 011 | 42.48 | 42.55 | 42.51 | 42.84 | 0.36 | 45.00 | 45.22 |
| Anthropic | 110 | 5.71 | 5.78 | 5.73 | 5.91 | 0.35 | 11.29 | 11.41 |
| Anthropic | 111 | 5.90 | 5.95 | 5.91 | 6.06 | 0.36 | 22.01 | 22.10 |

\* Per-request client TTFT minus the later of T6 and T7. Includes inbound transit and scheduling. T0 is middleware entry, T1 admission start, T2 reply, T3 dispatch and T4 headers. For OpenAI 111 these were 0, 0.061, 5.639, 5.651 and 5.840 ms. T10 terminal detection was 6.413 ms. T11 includes settlement and wakeup. No observation of kernel write T8 or ACK packets. The effect of enabling D with S enabled is consistent with small separate header and body writes interacting with Nagle and delayed ACKs. Parsing, channel wakeups and body polling had already delivered the frame to Hyper. Switching U alone had little impact on first content. When S is off, much of the delay is before the proxy sees any body. An operator cannot fix a slow upstream by changing the downstream listener.

Inter-delta and last-delta-to-marker gaps can **increase** because early content no longer arrives in a single late burst. The total time to the marker fell in both transport controls. Unpaced synthetic bursts measure transport coalescing, not model generation speed.

## SQLite and scheduler

Previously every ordinary HTTP admission parked a blocking task for resume and admission, then another blocking task waited at settlement. The dedicated writer still owns one connection. A 256-job FIFO and oneshot replies now let ordinary HTTP tasks suspend. Synchronous callers share the FIFO and back off on saturation. Pending senders, HTTP tasks and connections remain separate from this bound. Exceptional interruption, retry, prompt and connection-failure paths can still use blocking tasks. The UI remains a separate reader.

Each HTTP admission now checks settings and creates a missing session inside its own BEGIN IMMEDIATE. Each settlement still has its own transaction. No cross-request state cache, migration or group commit. Replies follow commit. Detached request ownership and unconditional execution of submitted work protect against disconnected clients. Statement caching, borrowed session bytes and direct trip access eliminate repeated preparation, allocations and snapshot clones. An open call remains durable if a process dies before settlement.

Two instrumented 1,000-request trials per level showed these P95s in microseconds. Timing is inclusive, with microsecond quantization. Transaction spans include Rust work, and the admission span includes commit. A zero can mean sub-microsecond work.

| Stage | C10 | C100 |
|---|---:|---:|
| JSON parse | 2.5 | 3 |
| Capacity wait | 0 | 0 |
| Admission queue | 3,877 | 48,389 |
| Admission transaction | 436 | 438 |
| Session SELECT / decode | 1 / 11.5 | 1 / 11 |
| Policy | 1 | 1.5 |
| Dashboard event SQL | 30.5 | 30.5 |
| Response assembly including usage parse | 7 | 7 |
| Settlement queue | 3,868 | 59,169 |
| Settlement transaction | 418 | 427 |
| Snapshot | 0 | 0 |
| Jobs including reserved slot | 9 | 99 |

The single durable writer still dominates tail latency. No isolated fsync or task-switch timing. A combined commit would need defined handling for individual rollback, acknowledgement, crash recovery and worker-side effects.

Separate **macOS arm64** controls used the same candidate source, changed one behavior per build, then reversed order. Two 2,000-call OpenAI trials per level, seed 1234, one warm-up per concurrent client, no direct subtraction. These are local causal checks only.

| Variant | C10 median ms | C100 P95 ms | C100 requests/s |
|---|---:|---:|---:|
| Candidate | 2.442 | 28.468 | 4,137 |
| Replace async submission with spawn_blocking around synchronous run | 2.356 | 27.715 | 4,307 |
| Add redundant blocking resume before combined admission | 2.630 | 33.539 | 3,823 |
| Replace prepare_cached with prepare | 2.813 | 40.102 | 3,407 |

The cache and removal of redundant resume helped here. Blocking replies were slightly faster in this short control. The rationale for async replies is thread use. No attribution of the entire Linux latency change to any single edit.

## Semantic capacity

The worker still owns one pinned MiniLM model and one tokenizer. The existing 32-slot FIFO, 128-history cap, visibility and length rules, cosine scoring, streak and gap behavior are unchanged. A deterministic embedder can reuse the last unnormalized vector for the same SHA-256 digest within one unbroken node history. Each turn still goes through normalization and comparison. For MiniLM this costs up to about 388 KiB of vector and digest payload across histories. Nothing new goes into SQLite. A gap discards the cache along with streak evidence. Two small constant mask slices replace temporary vectors.

| Offered/s | Eligible per trial | Candidate complete at last settlement | After drain | Queue peak estimate | Drain ms | Mean settlement to warning ms |
|---|---:|---:|---:|---:|---:|---:|
| 1 | 10 | 9 / 9 | 10 / 10 | 1 | 13 / 13 | — |
| 5 | 50 | 49 / 49 | 50 / 50 | 1 | 13 / 13 | 13.5 / 13.4 |
| 10 | 100 | 99 / 99 | 100 / 100 | 1 | 13 / 13 | 13.3 / 14.1 |
| 25 | 250 | 249 / 249 | 250 / 250 | 1 | 13 / 14 | 12.7 / 13.5 |
| 50 | 500 | 499 / 499 | 500 / 500 | 1 | 13 / 13 | 12.4 / 12.8 |
| 100 | 1,000 | 861 / 836 | 894 / 869 | 32 | 361 / 374 | 335 / 355 |
| Original burst | 310 | 124 / 126 | 157 / 159 | 32 / 33 | 127 / 138 | 79 / 89 |

Ten-second unique short-text windows, ten session/node pairs. **50/s** was the highest tested rate clearing 95% coverage in both trials. At 100/s each pair contributed 100 turns and the candidate completed 84–96 per pair. Mean inference including pooling was 11.4–11.7 ms, tokenization ~60 µs and comparison ~3 µs. No hits on unique texts. CPU time including startup and drain was 11.84 → 11.86 seconds per 100/s process. After-drain completions per offered second include backlog. This is a short capacity probe, not a long-run guarantee.

Burst traffic used five nodes in one session. Each candidate trial reused 107 embeddings. Each node completed 27–41 of 62. Offer timestamps precede try_send and dequeue timestamps follow receive, explaining the apparent extra slot. All observed skips were queue-full. Submitted work was reconciled against completions and durable skips after a separate FIFO warning. The immutable binary only permits inference of post-drain completion for these valid fixtures. Its active coverage, queue depth and precise warning latency are unknown. In the separate uninstrumented latency profile the queue-full counters immediately after load were 239 / 239 originally and 177 / 170 on the candidate. These counters alone do not establish completion.

Inference dominates tokenizer and allocation costs. Batching would need a different batch-one graph and new parity checks. A pool would duplicate model state or require concurrency validation plus ordered warning persistence. Fair scheduling needs a bounded per-node design and overload tests before changing FIFO. These strategies remain unmeasured. Operational reporting retains durable skips and warnings. Detailed live counters are confined to opt-in profiling.

## Payloads and retention

The request already forwards the original Bytes. The unneeded parsed JSON tree is now dropped before admission when prompt measurement is off. Output collection preallocates at most the existing 4 MiB bound from content length. Full JSON parsing, optional prompt projection, bounded SSE copies and tool assembly remain. No new raw logging or unsafe buffer sharing.

At C20 each large-body or stream profile ran three 60-call bursts with 3 s recoveries. Mean end-of-recovery RSS across candidate trials was 24.38 / 24.23 / 26.27 MiB for 1 MiB input, 38.16 / 37.80 / 45.30 MiB for 1 MiB output and 14.76 / 15.16 / 15.38 MiB for 250-delta streams. Output recovery ended **3.73 MiB higher** than the original. VmHWM includes model load, unlike steady active RSS. Three cycles cannot separate allocator caching from application growth. A retained-allocation profile and longer repetitions are needed.

## Large reports

On four independently populated single-session snapshots each CLI ran twice per format in ABBA order. The same comparison covered the two other 100k layouts where the selected session is much smaller. All 24 snapshot/format comparisons matched byte-for-byte. Both CLIs held a read-only snapshot with no writer traffic during comparison. JSON still retains every call. Markdown now discards rows after aggregation except open calls, the trigger and one example per simulated profile. Both borrow SQLite bytes and move pricing metadata. Costs, unknown usage, warnings, 64-event retention and latest 128 timed settlements keep the same definitions. No schema change.

The single-session Markdown mean fell just 1.48%. With subprocess timeout polling clustering readings about 50 ms apart, a reliable time improvement is **unproven**. JSON rose 5.55%. Treat that as a regression to investigate. One profiled single-session candidate snapshot had 282 µs open, 10 µs query setup, an 89 ms maximum sampled SQLite step, 1 µs median decode, sub-microsecond median aggregation, 98 µs warning reconstruction, 22 µs Markdown formatting and 2 µs stdout write to a sink. JSON serialization alone took 123 ms and writing to a sink 7 µs. Every 100th row was sampled including the first. SQLite can do substantial work on first step. No isolated dashboard reconstruction timer. A session/status/id index need not provide global call order within a session. Investigate query plans and allocation profiles before adding an index or migration. Separate original workload CLI timings on different ingested files were 414.65 → 389.53 ms. Physical DB sizes vary with WAL checkpoints.

## Correctness and limits

- Locked Rust suite **92 passed**, one asset-dependent test ignored then passed separately with the pinned model. Format, strict locked Clippy and release build passed. Separate reruns included 15 stream tests, independent writers, restart, reservation interruption, replay, unknown usage, fractional pricing, scopes, advisory ordering, prompt caps, exact detection, UI recovery and non-TTY behavior. New tests cover dropped replies, isolated cache invalidation, Markdown equivalence and incremental frames through the real listener.
- Benchmark driver format, strict Clippy and build passed. The driver has no Rust unit tests. Eight Python checks including warm-up accounting, Ruff lint and format, and actionlint passed.
- All 11 jobs passed. The artifact audit replayed wire checks and compared dispatch totals with ledger checkpoints. **660** checkpoints covered **1,897,336** reconciled settlements, including warm-ups and control calls, with cumulative checkpoints counted once. The timed proxy subset had 1,891,256 attempts, 1,890,856 dispatched and 400 expected refusals. Separate malformed, interrupted and missing-usage probes have their own expected statuses. No unexpected status, duplicate charge, corrupted success or dispatch after a tested refusal was observed.
- In the C100 budget barrier all 100 admitted calls settled at 250,000,000 picodollars against 2,000,000 configured. Both later probes refused, zero dispatched. This is measured-stop overshoot. Strict HTTP remains unsupported. Restart checks included 20 one-token settlements totaling three microdollars. Both dialect marker races blocked the immediate follow-up. All four detector runs checked 12 exact, 12 retry and four labeled semantic expectations. Four more semantic cases had no expected-turn label. Synthetic desired-turn scores still include false positives and misses.
- [Packaged SDK job](https://github.com/Vansh0Sharma/scram/actions/runs/52140474186/job/161230329575) used OpenAI 2.8.1, Anthropic 0.75.0, httpx 0.28.1. Both parsed text and tools. The first delta arrived with the gate closed. The shared breaker produced three default attempts and one with retries disabled, zero upstream dispatches in both cases. No live providers tested.
- Four 300 s runs at five attempts/s each settled 1,428 including three seed calls, refused 75 and dispatched 1,428 per run. Mean candidate cooldown RSS was 15.37 MiB vs 14.93 originally. This smoke test cannot establish long-term stability.

## Priorities for extended testing

1. Exercise sustained overload, multiple writers, cancellation while waiting for capacity, shutdown with a full queue, disk full, busy timeout, crash and WAL recovery at every commit boundary. Verify strict reservations, exact spend and terminal ordering after restart. No power-loss guarantee was newly tested.
2. Stress slow and stalled readers with real network latency and upstream coalescing. Check marker tails, bounded queues and sibling fairness over hours.
3. Run longer MiniLM tests across text lengths, model load, mixed-rate nodes, skips, drain and worker failure. Coverage falls sharply in bursts. Preserve gaps and ordering.
4. Investigate the JSON export regression and memory retention under repeated large outputs, large histories and concurrent report readers. Measure allocator live bytes and RSS separately.

The candidate is suitable for this next test phase. Keep the version unchanged and defer release decisions.
