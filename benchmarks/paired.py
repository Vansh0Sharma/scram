"""Reduce paired workflow artifact directories to auditable trial values."""

import json
import sys
from collections import defaultdict
from pathlib import Path
from statistics import mean
from xml.sax.saxutils import escape

import validate
from lab import ELF, write
from report import read

BUILDS = ["original", "candidate"]
PROFILES = [
    "latency",
    "streaming",
    "diagnostics",
    "concurrency",
    "resources",
    "storage",
    "capacity",
    "budgets",
    "detection",
    "soak",
    "transport",
]


def extract(folder):
    summary = json.loads((folder / "summary.json").read_text())
    results = {r["name"]: r for r in summary["results"] if r["path"] == "proxy"}
    diff = {r["name"]: r for r in summary["comparisons"]}
    metrics = {}

    def add(label, value, n=1):
        metrics[label] = [value, n]

    for name, r in results.items():
        if name in ("json-openai", "json-anthropic"):
            for p in (50, 95, 99):
                add(f"{name} P{p} ms", diff[name][f"latency_us_p{p}"] / 1000, r["n"])
        if name.endswith("-c10") or name.startswith("trace-"):
            add(name + " TTFT added ms", diff[name]["ttft_us_p95"] / 1000, r["n"])
            for key in ("ttft", "inter", "terminal_gap", "marker"):
                d = r[key + "_us"]
                add(name + " " + key + " ms", d["p95"] / 1000, d["n"])
        if name.startswith(("ramp-", "arrival-")):
            for k in ("latency", "queue", "service"):
                add(name + " " + k + " ms", r[k + "_us"]["p95"] / 1000, r["n"])
            add(name + " rps", r["successful_rps"], r["n"])
    resources = defaultdict(list)
    for row in read(folder / "resources.jsonl"):
        if row["role"] == "scram":
            resources[row["name"]].append(row)
    for name, rows in resources.items():
        if name == "ramp-100" or name.startswith(("resource-", "semantic-", "mixed-")):
            for k in ("threads", "sockets", "cpu_s", "peak_kib"):
                add(
                    name + " " + ("peak_mib" if k == "peak_kib" else k),
                    max(r[k] for r in rows) / (1024 if k == "peak_kib" else 1),
                    len(rows),
                )
            for phase in ("idle", "recovery-0", "recovery-1", "recovery-2", "cooldown"):
                samples = [r["rss_kib"] for r in rows if r["phase"] == phase]
                if samples:
                    add(name + " " + phase, samples[-1] / 1024, len(samples))
    for row in read(folder / "capacity.jsonl"):
        prefix = f"capacity-{row['rate']}"
        add(
            prefix + " coverage",
            100 * row["completed"] / row["eligible"],
            row["eligible"],
        )
        if row["rate"]:
            add(prefix + " completed/s", row["completed"] / 10, row["eligible"])
    for row in read(folder / "reports.jsonl"):
        for label, values in row["ms"].items():
            add(f"{row['pattern']} {row['format']} {label}", mean(values), len(values))
    for row in summary["storage"]:
        if row["n"] == 100000:
            for k in ("report_ms", "restart_ms", "db_bytes", "inspect_ms"):
                add(row["name"] + " " + k, row[k])
    startup = [
        x["startup_ms"]
        for x in read(folder / "extras.jsonl")
        if x["name"] in ("json-openai", "json-anthropic")
    ]
    if startup:
        add("startup ms", mean(startup), len(startup))
    details = {
        k: list(read(folder / (k + ".jsonl")))
        for k in ("stages", "capacity", "reports", "stability", "edges", "recovery")
        if (folder / (k + ".jsonl")).exists()
    }
    for k in ("accounting", "detection"):
        if (folder / (k + ".json")).exists():
            data = json.loads((folder / (k + ".json")).read_text())
            details[k] = data["scores"] if k == "detection" else data
    return summary, metrics, details


def audit(folder, summary):
    """Check even the warm-ups against captured independent ledger checkpoints."""
    expected = defaultdict(int)
    timed = 0
    for batch in read(folder / "raw.jsonl"):
        validate.batch(batch, live=True)
        timed += len(batch["rows"])
        if not batch["direct"]:
            expected[batch["name"]] += batch["dispatches"]
    assert timed == sum(row["n"] for row in summary["results"])
    actual = defaultdict(int)
    for check in read(folder / "checks.jsonl"):
        key = check["name"]
        # Repeated compare trials reset their databases. Bursts, restarts
        # and storage checkpoints within one Lab are cumulative.
        if key.startswith(("json-", "sse-", "trace-")):
            actual[key] += check["settled"]
        else:
            actual[key] = check["settled"]
    for key, n in expected.items():
        extra = 3 if key.startswith(("semantic-", "mixed-", "mix-refusals")) else 0
        assert actual[key] == n + extra, (folder, key, actual[key], n, extra)
    return sum(actual.values())


def paired(root):
    trials = defaultdict(lambda: defaultdict(list))
    evidence = {}
    digests = set()
    for profile in PROFILES:
        job = {}
        evidence[profile] = job
        for i in (1, 2):
            for build in BUILDS:
                if profile == "transport" and build == "original":
                    continue
                key = f"{i}-{build}"
                folder = root / ("pair-" + profile) / key
                s, m, extra = extract(folder)
                env = s["environment"]
                if build == "original":
                    assert env["sha256"] == ELF
                else:
                    digests.add(env["sha256"])
                cpu = next(
                    x.split(":", 1)[1].strip()
                    for x in env["system"]["cpuinfo"].splitlines()
                    if x.startswith("model name")
                )
                host = [
                    cpu,
                    env["cpu_count"],
                    env["os"],
                    env["tool_sha256"],
                    env["tooling_commit"],
                ]
                assert job.setdefault("host", host) == host
                assert all(not r["unexpected_error_rate"] for r in s["results"])
                job[key] = {
                    "timed_refusals": sum(
                        r["refused"] for r in s["results"] if r["path"] == "proxy"
                    ),
                    "timed_dispatches": sum(
                        r["timed_dispatches"]
                        for r in s["results"]
                        if r["path"] == "proxy"
                    ),
                    "checks": s["checks"],
                    "reconciled": audit(folder, s),
                    "skips": s["skips"],
                    "timed_proxy": sum(
                        r["n"] for r in s["results"] if r["path"] == "proxy"
                    ),
                    **extra,
                }
                for metric, pair in m.items():
                    label = build
                    if metric.endswith((" original", " candidate")):
                        metric, label = metric.rsplit(" ", 1)
                    trials[metric][label].append(pair)
    assert len(digests) == 1 and ELF not in digests
    unmatched = {}
    metrics = {}
    for key, groups in trials.items():
        if any(
            len(groups[k]) != len(groups[BUILDS[0]]) or len(groups[k]) < 2
            for k in BUILDS
        ):
            unmatched[key] = groups
            continue
        a, b = [mean(v for v, _ in groups[k]) for k in BUILDS]
        metrics[key] = {
            "original": a,
            "candidate": b,
            "delta": b - a,
            "percent": 100 * (b - a) / abs(a) if a else None,
            "trials": groups,
        }
    return {
        "baseline": ELF,
        "candidate": digests.pop(),
        "metrics": metrics,
        "unpaired": unmatched,
        "jobs": evidence,
    }


def chart(data):
    keys = [
        "json-openai P50 ms",
        "json-anthropic P50 ms",
        "trace-openai-nodelay-1 TTFT added ms",
        "trace-anthropic-nodelay-1 TTFT added ms",
        "ramp-100 latency ms",
        "ramp-100 rps",
        "ramp-100 threads",
        "single markdown",
        "resource-large-input peak_mib",
        "capacity-0 coverage",
    ]
    labels = [
        "OpenAI added median · ms",
        "Anthropic added median · ms",
        "OpenAI added TTFT P95 · ms",
        "Anthropic added TTFT P95 · ms",
        "C100 P95 · ms",
        "C100 requests/s",
        "C100 threads",
        "100k Markdown · ms",
        "Large input peak · MiB",
        "Semantic burst · % completed",
    ]
    svg = [
        '<svg xmlns="http://www.w3.org/2000/svg" width="880" height="630" viewBox="0 0 880 630"><rect width="880" height="630" fill="#101820"/><g font-family="sans-serif" font-size="16" fill="#eff2f6"><text x="22" y="32" font-size="20">Scram · native Linux pairs</text><text x="22" y="60">Independent scale per row</text>'
    ]
    for j, color in enumerate(["#89b6e5", "#ff9754"]):
        svg.append(
            f'<text x="{350 + j * 225}" y="60" fill="{color}">{["Published v0.1.2", "Candidate"][j]}</text>'
        )
    for i, (key, label) in enumerate(zip(keys, labels, strict=True)):
        y = 90 + 54 * i
        row = data["metrics"][key]
        svg.append(f'<text x="22" y="{y + 16}">{escape(label)}</text>')
        for j, color in enumerate(["#89b6e5", "#ff9754"]):
            x = row[BUILDS[j]]
            w = 400 * x / max(row[k] for k in BUILDS)
            svg.append(
                f'<rect x="330" y="{y + 21 * j - 9}" width="{w:.2f}" height="12" fill="{color}"/><text x="845" y="{y + 21 * j + 3}" text-anchor="end">{x:.2f}</text>'
            )
    return "".join(svg) + "</g></svg>\n"


if __name__ == "__main__":
    data = paired(Path(sys.argv[1]))
    dest = Path(__file__).parent / "reports"
    write(dest / "optimization.json", data)
    (dest / "optimization.svg").write_text(chart(data))
