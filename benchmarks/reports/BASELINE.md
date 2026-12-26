# Scram v0.1.2 performance baseline

At ten concurrent clients the proxy added about **7.3–7.6 ms at the median** for 1 KiB JSON requests. That misses the 5 ms goal. The primary P95 and P99 comparisons passed, but a separate ramp saw much longer tails. A simulator socket control exposed roughly **42 ms of additional P95 time to first content**. Investigate streaming delivery and queueing before changing accounting.

[Reproduction and definitions](../README.md) · [Paired measurements](distributions.csv) · [Chart data](v0.1.2.json)

![Eight measured panels comparing latency, throughput, streaming, memory, overshoot, SQLite size, synthetic utility and scheduling delay. The tables below give key values.](v0.1.2.svg)

## Evidence

[Linux release](https://github.com/Vansh0Sharma/scram/releases/tag/v0.1.2) at `162640c9e14e344b6a9ba2d3f30904654df8ff4f`.

| Input | SHA-256 |
|---|---|
| Linux archive | `a66dea1ed8568e963cf8e19cb9a825fa407401fa3b62122563c5222aadc8f1ef` |
| Extracted executable | `2de09f194ba97d83bf92e2d858a7915e5914361249d5cd93fc0c05abe512d239` |

[Matrix](https://github.com/Vansh0Sharma/scram/actions/runs/52002706873) used harness `e8bfa00`, [transport diagnostic](https://github.com/Vansh0Sharma/scram/actions/runs/52003200105) used `5d797ab`, and [fixed-rate stability](https://github.com/Vansh0Sharma/scram/actions/runs/52002899416) used `26ee1e4`. Use those revisions to reconstruct the original data collectors. Later harness changes add stricter validation and CLI recovery probes. Temporary branch triggers ran these jobs before the workflow was available on main.

Native GitHub Ubuntu 24.04.5 x86_64 VMs, Linux 7.0.0-1020-azure, glibc 2.39, ext4, four vCPUs and roughly 15–16 GiB RAM. CPU models varied by job. The JSON job used EPYC 7763, streaming 9V45, ramp and resource jobs 9V74, storage Xeon 6975P-C and diagnostics Xeon Platinum 8573C. No emulation. All traffic was local synthetic HTTP/1.1 with retries off. Results characterize these runs. Variability across shared machines limits comparisons between jobs.

## JSON and streaming

Two alternating trials per primary comparison with fresh SQLite databases, seed 1234, five nodes sharing a session, an unlimited budget and no optional detectors. The means, tails, first-byte times, raw deltas and sample counts are in the job artifacts. Times below are milliseconds.

| JSON · 10,000 successes per path | Direct P50 / P95 / P99 | Proxy P50 / P95 / P99 | Difference of percentiles | Proxy calls/s |
|---|---|---|---|---:|
| OpenAI | 0.363 / 0.598 / 0.819 | 7.937 / 10.902 / 13.266 | 7.574 / 10.304 / 12.447 | 1,208 |
| Anthropic | 0.386 / 0.600 / 0.702 | 7.671 / 10.496 / 12.999 | 7.285 / 9.896 / 12.297 | 1,244 |

The prompt cap and combined retry/context options produced proxy medians of 7.682 and 7.973 ms on 1,000 OpenAI requests each. MiniLM produced 9.953 ms across 300 timed calls. **234 queue-full skips** were already recorded after 310 total attempts including warm-up. This is admission and settlement throughput with advisory load shedding. It cannot establish embedding throughput.

| 50-delta bursts · 1,000 streams per path | Direct / proxy TTFT P95 | Difference | Direct / proxy total P95 | Direct / proxy inter-delta P95 |
|---|---:|---:|---:|---:|
| OpenAI | 41.797 / 43.385 | +1.588 | 41.949 / 82.993 | 0.006 / 0.018 |
| Anthropic | 40.876 / 43.893 | +3.017 | 41.209 / 82.949 | 0.009 / 0.017 |

Each inter-delta distribution has 49,000 intervals. For 30 paced streams per path, proxy median gaps were 9.178 and 9.227 ms with an 8 ms requested sleep. Even the default direct burst path often took about 41 ms. At C1 the difference in median OpenAI TTFT was **−39.596 ms**. Treat that reversal as a transport effect to investigate.

The separate diagnostic switched TCP_NODELAY on the simulator only. For 1,000 samples per path per setting at C10, direct OpenAI TTFT P95 fell from 41.189 to 0.438 ms, while proxy P95 moved from 57.021 to 42.981 ms. Anthropic with the option enabled measured 0.482 vs 43.875 ms. Simulator marker enqueue to client observation P95 with the option enabled measured 0.694 vs 41.906 ms for OpenAI and 0.678 vs 41.961 ms for Anthropic. These include transport, queuing and parsing. There is no isolated final-commit timer.

## Capacity and resources

The JSON ramp used 1,000 measured calls at each level. Actual peak client concurrency reached every requested level through 100. Throughput was already 1,329/s at C25 and 1,330/s at C100, where P95 reached 104.731 ms. The guard stopped before C250 and C500. A longer 15,000-request direct-only control measured about 36–42k/s between C5 and C100. This is headroom in the combined client and simulator. Their independent ceilings remain unknown.

| Scheduled/s · 3 seconds | Completed/s | Client delay P95 ms | Arrival to completion P95 ms |
|---:|---:|---:|---:|
| 100 | 100.3 | 1.901 | 15.655 |
| 500 | 500.0 | 118.095 | 168.087 |
| 1,000 | 999.8 | 40.525 | 65.516 |
| 2,500 | 1,336.9 | 2,486.859 | 2,502.479 |

At 2,500/s the 25 available client slots backed up. The non-monotonic tails below that rate warrant longer repetitions. In the main JSON trials the proxy consumed roughly one CPU core, leaving other cores available. Internal SQLite wait, transaction duration and scheduler costs remain unmeasured.

| Proxy workload | Median idle MiB | Third burst CPU % | Third burst sampled peak MiB | Final cooldown median MiB |
|---|---:|---:|---:|---:|
| Headless JSON | 11.74 | 55.6 | 16.90 | 16.90 |
| 1 MiB output text | 11.87 | 116.8 | 51.37 | 47.79 |
| 1 MiB input | 11.70 | 167.7 | 84.91 | 36.50 |
| Streaming | 11.86 | 19.9 | 15.78 | 15.78 |
| MiniLM | 134.47 | 59.2 | 138.07 | 138.07 |

Idle dashboard median was 12.70 MiB. Sampling used 100 ms plus phase boundaries. Three bursts at C20 used 500 standard or 60 other calls each. The short input and output CPU windows have only three samples each. Cooldowns lasted three seconds. Retained pages, threads, sockets and caches are insufficient evidence of a leak.

## Accounting and storage

The simulator held all but one response until a follow-up was refused. Each call costs 2.5 simulated microdollars against a two-microdollar lifetime cap. Two probes per wave were refused, including one while the remaining calls were open. Neither reached upstream.

| Admitted | In flight at crossing | Settled µUSD | Excess µUSD | Excess % |
|---:|---:|---:|---:|---:|
| 10 | 9 | 25 | 23 | 1,150 |
| 25 | 24 | 62.5 | 60.5 | 3,025 |
| 50 | 49 | 125 | 123 | 6,150 |
| 100 | 99 | 250 | 248 | 12,400 |

This is measured-stop behavior. Previously admitted requests settle in full. No successful post-crossing admission was observed in the probes. No controlled charge was lost or duplicated. Both dialects delivered content through the closed gate and exposed the completed trip at the terminal marker. Successful wire comparisons found no missing, duplicate or reordered bytes. Both missing-usage streams settled with five estimated output tokens. The six deliberate error, stall and EOF cases stayed open for resolution in disposable databases.

| Calls | Main DB bytes, one session | WAL bytes | Report ms | Inspect ms | Restart ms |
|---:|---:|---:|---:|---:|---:|
| 100 | 131,072 | 4,128,272 | 3.43 | 3.38 | 4.92 |
| 1,000 | 864,256 | 4,152,992 | 7.48 | 3.41 | 5.70 |
| 10,000 | 7,884,800 | 4,177,712 | 64.03 | 3.47 | 4.95 |
| 100,000 | 78,241,792 | 4,799,832 | 314.49 | 3.68 | 4.81 |

At 100,000 calls the other layouts used 93,102,080 bytes for 100 calls/session or 120,369,152 for ten. Their reports read only one small session and took 3.71 and 3.60 ms. All three retained 100,000 ambiguity keys. A concurrent report coincided with an increase from 4.139 to 5.726 ms median in the large session's two adjacent 100-call batches. One comparison cannot establish causality.

## Detection and stability

Rule agreement covered 12 exact, 12 retry and four semantic sequences with zero trigger-turn error. Four semantic scenarios had utility labels only. All 32 ran, with no skipped evaluation cases. These synthetic, unreviewed labels are engineering checks.

| Utility labels | TP / FP / TN / FN | Precision | Recall | F1 |
|---|---|---:|---:|---:|
| Exact | 4 / 2 / 5 / 1 | 0.667 | 0.800 | 0.727 |
| Retry | 3 / 1 / 7 / 1 | 0.750 | 0.750 | 0.750 |
| Semantic | 3 / 0 / 4 / 1 | 1.000 | 0.750 | 0.857 |

The corrected five-minute sample scheduled 1,500 attempts at five per second, with 1,425 successes and 75 intended refusals. Including three setup calls there were 1,428 dispatches and durable settlements. Maximum sampled RSS was 15,600 KiB, peak FDs 12 and cooldown FDs 11. See the linked stability run for the longer sample. Discard the initial `cb8ce63` soak for rate comparisons because its remaining-duration calculation started each request in a separate client process.

## Priorities for the next milestone

1. Instrument admission, worker queue wait, SQL commit and response delivery. Compare the ramp and fixed-arrival profiles under the same durability policy. The limiting component is unresolved.
2. Trace downstream flushes and TCP behavior with both simulator socket settings. Repeat gated delivery and marker races before accepting changes.
3. Measure semantic queue occupancy, inference time, drop rate and drain time together. Preserve explicit evidence gaps.
4. Profile large-session report reads, serialization and large-body allocations independently. Keep the controlled failure and recovery cases as regression gates.
