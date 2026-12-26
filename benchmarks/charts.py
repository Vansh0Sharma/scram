"""Render the seven-profile native baseline using only measured values."""

import argparse
import csv
import json
from html import escape
from pathlib import Path

from lab import ELF, write


def collect(root):
    def load(profile, file):
        return json.loads((root / ("baseline-" + profile) / file).read_text())

    result = {}
    cpus = {}
    for profile in (
        "latency",
        "streaming",
        "concurrency",
        "resources",
        "detection",
        "storage",
        "budgets",
    ):
        data = load(profile, "summary.json")
        env = data["environment"]
        assert env["sha256"] == ELF and env["schema"] == 1
        cpus[profile] = (
            env["system"]["cpuinfo"]
            .split("model name")[1]
            .split(":")[1]
            .splitlines()[0]
            .strip()
        )
        result[profile] = data
    with (root / "baseline-concurrency" / "resources.csv").open() as f:
        rss = {
            r["name"]: int(r["max_rss_kib"]) / 1024
            for r in csv.DictReader(f)
            if r["role"] == "scram" and r["phase"].endswith("proxy")
        }

    def proxy(kind, prefix):
        return [
            r
            for r in result[kind]["results"]
            if r["path"] == "proxy" and r["name"].startswith(prefix)
        ]

    ramp = proxy("concurrency", "ramp-")
    scores = load("detection", "detection.json")["scores"]
    return {
        "schema": 1,
        "executable": ELF,
        "cpus": cpus,
        "ramp": [
            dict(
                c=r["concurrency"],
                n=r["n"],
                rps=r["successful_rps"],
                rss_mib=rss[r["name"]],
                **{p: r["latency_us"][p] / 1000 for p in ("p50", "p95", "p99")},
            )
            for r in ramp
        ],
        "arrival": [
            {"rate": r["rate"], "n": r["n"], "p95_ms": r["queue_us"]["p95"] / 1000}
            for r in proxy("concurrency", "arrival-")
        ],
        "ttft": [
            {
                "c": r["concurrency"],
                "n": r["n"],
                "median_ms": r["ttft_us"]["p50"] / 1000,
            }
            for r in proxy("streaming", "sse-openai-c")
        ],
        "storage": result["storage"]["storage"],
        "budgets": load("budgets", "accounting.json"),
        "scores": scores,
    }


def export(root, out):
    """Keep paired distributions when temporary runner artifacts expire."""
    with (out / "distributions.csv").open("w", newline="") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow(
            [
                "profile",
                "workload",
                "path",
                "concurrency",
                "n_success",
                "n_refused",
                "success_rps",
                "latency_p50_us",
                "latency_p95_us",
                "latency_p99_us",
                "ttft_p50_us",
                "ttft_p95_us",
                "intervals",
                "interval_p50_us",
                "interval_p95_us",
                "last_to_marker_p95_us",
            ]
        )
        for profile in ("latency", "streaming", "concurrency", "resources", "storage"):
            data = json.loads(
                (root / ("baseline-" + profile) / "summary.json").read_text()
            )
            for row in data["results"]:
                w.writerow(
                    [
                        profile,
                        row["name"],
                        row["path"],
                        row["concurrency"],
                        row["success"],
                        row["refused"],
                        round(row["successful_rps"], 2),
                        row["latency_us"]["p50"],
                        row["latency_us"].get("p95"),
                        row["latency_us"].get("p99"),
                        row["ttft_us"].get("p50"),
                        row["ttft_us"].get("p95"),
                        row["inter_us"]["n"],
                        row["inter_us"].get("p50"),
                        row["inter_us"].get("p95"),
                        row["terminal_gap_us"].get("p95"),
                    ]
                )


def render(data):
    svg = [
        '<svg xmlns="http://www.w3.org/2000/svg" width="1160" height="1180" viewBox="0 0 1160 1180">',
        '<rect width="100%" height="100%" fill="#f3f6f8"/>',
        '<g font-family="system-ui,sans-serif" fill="#182b3e">',
    ]

    def label(x, y, text, size=14, bold=False, color="#182b3e", anchor="start"):
        svg.append(
            f'<text x="{x}" y="{y}" fill="{color}" font-size="{size}" font-weight="{600 if bold else 400}" text-anchor="{anchor}">{escape(str(text))}</text>'
        )

    label(28, 39, "Scram 0.1.2   /   Native Linux baseline", 26, True)
    label(
        28,
        67,
        "Ubuntu 24.04 · x86_64 · 4 vCPU GitHub runners · loopback · client concurrency C · each bar starts at zero",
    )
    colors = ["#046b82", "#ab501a", "#67469c"]

    def panel(i, title, subtitle, rows):
        x = 24 + 562 * (i % 2)
        y = 90 + 268 * (i // 2)
        svg.append(
            f'<rect x="{x}" y="{y}" rx="12" width="548" height="254" fill="white"/>'
        )
        label(x + 16, y + 28, title, 18, True)
        label(x + 16, y + 51, subtitle, 13)
        maximum = max(max(vals) for k, vals in rows)
        for j, (key, values) in enumerate(rows):
            top = y + 64 + j * 180 / len(rows)
            h = 180 / len(rows)
            label(x + 14, top + h / 2 + 5, key, 13)
            for m, v in enumerate(values):
                bar = (h - 6) / len(values)
                svg.append(
                    f'<rect x="{x + 94}" y="{top + m * bar + 3:.1f}" width="{235 * v / maximum:.2f}" height="{bar * 0.83:.1f}" fill="{colors[m]}"/>'
                )
                label(
                    x + 527 + 66 * (m - len(values) + 1),
                    top + h / 2 + 5,
                    f"{v:.2f}",
                    13,
                    True,
                    colors[m],
                    "end",
                )

    ramp = data["ramp"]

    def series(*keys):
        return [(f"C {r['c']}", [r[k] for k in keys]) for r in ramp]

    panel(
        0,
        "JSON latency · ms",
        "OpenAI 1 KiB · 1,000 calls per level · P50 / P95 / P99",
        series("p50", "p95", "p99"),
    )
    panel(
        1,
        "Successful requests per second",
        "OpenAI 1 KiB · shared session · five nodes",
        series("rps"),
    )
    panel(
        2,
        "First content delta · median ms",
        "OpenAI burst · 50 deltas · 120 calls per level except 1,000 at C10",
        [(f"C {r['c']}", [r["median_ms"]]) for r in data["ttft"]],
    )
    panel(
        3,
        "Proxy resident memory · MiB",
        "Maximum sampled RSS in each JSON load phase",
        series("rss_mib"),
    )
    panel(
        4,
        "Spend over budget · simulated µUSD",
        "2 µUSD lifetime limit · calls still open at first crossing",
        [
            (f"{r['inflight']} open", [r["overshoot_picos"] / 1e6])
            for r in data["budgets"]
        ],
    )
    db = data["storage"]
    panel(
        5,
        "SQLite main file · MiB",
        "Settled calls · one session / 100 per session / 10 per session",
        [
            (f"{n:,}", [r["db_bytes"] / 2**20 for r in db if r["n"] == n])
            for n in sorted({r["n"] for r in db})
        ],
    )
    panel(
        6,
        "Detector F1 · synthetic utility labels",
        "Unreviewed sequences · separate from rule conformance",
        [
            (k, [v["desired_turn"]["f1"]])
            for k, v in data["scores"].items()
            if v["desired_turn"]["f1"] is not None
        ],
    )
    panel(
        7,
        "Client scheduling delay · P95 ms",
        "Requests scheduled per second · 25 workers · 3 s each",
        [(f"{r['rate']}/s", [r["p95_ms"]]) for r in data["arrival"]],
    )
    svg.append("</g></svg>")
    return "\n".join(svg) + "\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("matrix", type=Path)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    args.out.mkdir(exist_ok=True, parents=True)
    data = collect(args.matrix)
    export(args.matrix, args.out)
    write(args.out / "v0.1.2.json", data)
    (args.out / "v0.1.2.svg").write_text(render(data))
