"""Derive distributions again from raw observations, including archived runs."""

import csv
import itertools
import json
import math
from collections import defaultdict
from pathlib import Path
from statistics import mean, median, pstdev

import validate
from lab import write


def read(path):
    if path.exists():
        with path.open() as f:
            for line in f:
                yield json.loads(line)


def table(path, rows):
    with path.open("w") as f:
        writer = csv.DictWriter(
            f, fieldnames=list(dict.fromkeys(k for row in rows for k in row))
        )
        writer.writeheader()
        writer.writerows(rows)


def distribution(data):
    values = sorted(data)
    n = len(values)
    if not n:
        return {"n": 0}
    result = {
        "n": n,
        "min": values[0],
        "mean": mean(values),
        "p50": median(values),
        "max": values[-1],
        "sd": pstdev(values),
    }
    for percentile, minimum in [(90, 100), (95, 200), (99, 1000)]:
        if n >= minimum:
            result[f"p{percentile}"] = values[math.ceil(n * percentile / 100) - 1]
    return result


def peak(rows):
    edges = []
    for r in rows:
        t = r["start_us"]
        edges.extend([(t, 1), (t + max(1, r["service_us"]), -1)])
    active = highest = 0
    for _, delta in sorted(edges):
        active += delta
        highest = max(active, highest)
    return highest


def metrics(rows):
    marks = [r["deltas_us"] for r in rows if r["deltas_us"]]
    result = {
        key: distribution(r[key] for r in rows if r[key] is not None)
        for key in [
            "latency_us",
            "service_us",
            "queue_us",
            "headers_us",
            "body_us",
            "marker_us",
            "request_bytes",
            "bytes",
        ]
    }
    result.update(
        ttft_us=distribution(d[0] for d in marks),
        last_us=distribution(d[-1] for d in marks),
        inter_us=distribution(b - a for d in marks for a, b in itertools.pairwise(d)),
        first_gap_us=distribution(
            r["first_gap_us"] for r in rows if "first_gap_us" in r
        ),
        marker_gap_us=distribution(
            r["marker_gap_us"] for r in rows if "marker_gap_us" in r
        ),
        terminal_gap_us=distribution(
            r["marker_us"] - r["deltas_us"][-1] for r in rows if r["deltas_us"]
        ),
    )
    return result


def resource_stats(samples):
    groups = defaultdict(list)
    for r in samples:
        groups[r["name"], r["phase"], r["role"], r["pid"]].append(r)
    result = []
    for (name, phase, role, pid), rows in groups.items():
        rows.sort(key=lambda x: x["time_s"])
        elapsed = rows[-1]["time_s"] - rows[0]["time_s"]
        cpu = rows[-1]["cpu_s"] - rows[0]["cpu_s"]
        result.append(
            dict(
                name=name,
                phase=phase,
                role=role,
                pid=pid,
                n=len(rows),
                elapsed_s=elapsed,
                cpu_s=cpu if elapsed else None,
                cpu_percent=100 * cpu / elapsed if elapsed else None,
                median_kib=median(r["rss_kib"] for r in rows),
                **{
                    "max_" + k: max(r[k] for r in rows)
                    for k in [
                        "rss_kib",
                        "peak_kib",
                        "threads",
                        "fds",
                        "sockets",
                        "db_bytes",
                        "wal_bytes",
                    ]
                },
            )
        )
    return result


def summarize(out):
    env = json.loads((out / "environment.json").read_text())
    groups = defaultdict(list)
    cold = []
    warm = []
    for b in read(out / "raw.jsonl"):
        key = b["name"], "direct" if b["direct"] else "proxy"
        if not b["phase"].startswith("trial") and b["phase"] != "steady":
            key = (b["name"] + "/" + b["phase"], key[1])
        validate.batch(b)
        if b.get("warmup"):
            pre = sorted(b["warmup"], key=lambda r: r["i"])
            cold.append(
                {
                    "name": key[0],
                    "path": key[1],
                    "first_request_us": pre[0]["latency_us"],
                }
            )
            warm.append(
                dict(
                    name=key[0],
                    path=key[1],
                    **distribution(r["latency_us"] for r in pre[1:]),
                )
            )
        groups[key].append(b)
    summary = []
    for (name, path), batches in groups.items():
        rows = [r for b in batches for r in b["rows"]]
        successes = [r for r in rows if r["status"] == 200]
        job = batches[0]["job"]
        elapsed = sum(b["elapsed_us"] for b in batches)
        assert successes and elapsed > 0
        summary.append(
            dict(
                name=name,
                path=path,
                concurrency=job["concurrency"],
                rate=job["rate"],
                batches=len(batches),
                n=len(rows),
                success=len(successes),
                refused=len(rows) - len(successes),
                unexpected_error_rate=sum(r["status"] not in (200, 429) for r in rows)
                / len(rows),
                active_load_us=elapsed,
                timed_dispatches=len(successes),
                client_cpu_including_warmup_s=sum(b["client_cpu_s"] for b in batches)
                if all("client_cpu_s" in b for b in batches)
                else None,
                upstream_including_warmup=sum(b["dispatches"] for b in batches),
                successful_rps=len(successes) * 1e6 / elapsed,
                peak_active=max(peak(b["rows"]) for b in batches),
                peak_streams=max(
                    peak(r for r in b["rows"] if r["stream"]) for b in batches
                ),
                **metrics(successes),
            )
        )
    comparisons = []
    for row in summary:
        if row["path"] == "direct" and not row["name"].startswith("control-"):
            proxy = next(
                r for r in summary if r["name"] == row["name"] and r["path"] == "proxy"
            )
            assert row["n"] == proxy["n"]
            comparisons.append(
                dict(
                    name=row["name"],
                    **{
                        k + "_" + p: proxy[k][p] - row[k][p]
                        for k in ["latency_us", "ttft_us", "terminal_gap_us"]
                        for p in ["p50", "p95", "p99"]
                        if p in proxy[k] and p in row[k]
                    },
                )
            )
    flat = []
    for row in summary:
        flat.append(
            {
                name: value
                for k, v in row.items()
                for name, value in (
                    [(k + "_" + metric, x) for metric, x in v.items()]
                    if isinstance(v, dict)
                    else [(k, v)]
                )
            }
        )
    for name, rows in [
        ("latency", flat),
        ("streaming", [r for r in flat if r["ttft_us_n"]]),
        (
            "concurrency",
            [r for r in flat if r["name"].startswith(("ramp", "arrival", "mix"))],
        ),
        ("resources", resource_stats(read(out / "resources.jsonl"))),
        ("cold", cold),
        ("warm", warm),
        ("differences", comparisons),
    ]:
        if rows:
            table(out / (name + ".csv"), rows)
    checks = list(read(out / "checks.jsonl"))
    assert checks or (
        summary and all(r["name"].startswith("control-") for r in summary)
    )
    write(
        out / "summary.json",
        {
            "schema": 1,
            "environment": env,
            "results": summary,
            "comparisons": comparisons,
            "checks": len(checks),
            "skips": list(read(out / "skips.jsonl")),
            "storage": list(read(out / "storage.jsonl")),
        },
    )
    with (out / "summary.md").open("w") as f:
        print(
            f"# {env['version']} · {env['os']}\n\nExecutable SHA-256 `{env['sha256']}`\n",
            file=f,
        )
        print(
            "Successful requests only. Timings in ms. A dash indicates insufficient data.\n",
            file=f,
        )
        print(
            "| Workload | Path | C | Success | 429 | Success/s | P50 | P95 | P99 | TTFT P95 |\n|---|---|---:|---:|---:|---:|---:|---:|---:|---:|",
            file=f,
        )
        for r in flat:
            cells = [
                r["name"],
                r["path"],
                r["concurrency"],
                r["success"],
                r["refused"],
                round(r["successful_rps"], 1),
            ]
            cells += [
                round(r[k] / 1000, 3) if k in r else "—"
                for k in (
                    "latency_us_p50",
                    "latency_us_p95",
                    "latency_us_p99",
                    "ttft_us_p95",
                )
            ]
            print("| " + " | ".join(map(str, cells)) + " |", file=f)
        if comparisons:
            print("\n## Differences of percentiles (proxy minus direct, ms)\n", file=f)
            print(
                "| Workload | P50 | P95 | P99 | TTFT P95 |\n|---|---:|---:|---:|---:|",
                file=f,
            )
            for row in comparisons:
                keys = [
                    "latency_us_p50",
                    "latency_us_p95",
                    "latency_us_p99",
                    "ttft_us_p95",
                ]
                values = [f"{row[k] / 1000:.4f}" if k in row else "—" for k in keys]
                print("| " + row["name"] + " | " + " | ".join(values) + " |", file=f)
        print(f"\nLedger reconciliations passed: {len(checks)}", file=f)
        for file in ["detection", "accounting", "stability"]:
            path = out / (file + ".json")
            if path.exists():
                value = json.loads(path.read_text())
                if file == "detection":
                    value = value["scores"]
                print(
                    f"\n## {file.title()}\n\n```json\n{json.dumps(value, indent=2)}\n```",
                    file=f,
                )
    assert json.loads((out / "summary.json").read_text())["results"] == summary


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Assertions required")
    import sys

    summarize(Path(sys.argv[1]))
