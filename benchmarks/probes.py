"""Additional diagnostic passes, separate from ordinary paired timings."""

import os
import subprocess
import time
from collections import Counter, defaultdict

from fixtures import fixture
from lab import Lab, append, clock, request, sha
from report import distribution
from workloads import model_ready


def stages(path):
    data = defaultdict(dict)
    samples = defaultdict(list)
    for line in path.read_text().splitlines():
        if line.startswith("stage "):
            _, key, turn, value = line.split()
            samples[key].append(int(value))
            if int(turn):
                data[key][int(turn)] = int(value)
    return data, {key: distribution(values) for key, values in samples.items()}


def reports(lab, pattern, n):
    """No writer traffic during these exports. Alternate read order."""
    for fmt in ("markdown", "json"):
        times = defaultdict(list)
        digests = set()
        path = lab.dir / "export"
        for label in ("original", "candidate", "candidate", "original"):
            exe = lab.a.executables[label]
            command = [
                exe,
                "report",
                "--db",
                lab.db,
                "--session",
                "s0",
                "--format",
                fmt,
            ]
            with path.open("wb") as stream:
                t = clock()
                subprocess.run(command, stdout=stream, check=True, timeout=90)
                times[label].append((clock() - t) * 1000)
            digests.add(sha(path))
        assert len(digests) == 1
        with (lab.dir / "profile").open("w") as log:
            subprocess.run(
                [lab.a.executables["candidate"], *command[1:]],
                stdout=subprocess.DEVNULL,
                stderr=log,
                check=True,
                env=dict(os.environ, SCRAM_PROFILE="1"),
            )
        append(
            lab.a.out / "reports.jsonl",
            {
                "pattern": pattern,
                "n": n,
                "format": fmt,
                "ms": times,
                "sha256": digests.pop(),
                "profile": stages(lab.dir / "profile")[1],
            },
        )


def transport(a):
    for d in ("openai", "anthropic"):
        for sim, down, up in [(0, 0, 1), (1, 0, 1), (0, 1, 1), (1, 1, 0), (1, 1, 1)]:
            name = f"{d}-{sim}{down}{up}"
            a.options = {"SCRAM_PROFILE": "1"}
            if not down:
                a.options["SCRAM_BENCH_DOWNSTREAM_NAGLE"] = "1"
            if not up:
                a.options["SCRAM_BENCH_UPSTREAM_NAGLE"] = "1"
            with Lab(
                a, name, [dict(fixture(d, deltas=50), trace=True, nodelay=bool(sim))]
            ) as lab:
                rows = lab.batch("stages", 500, 10)
                lab.validate(rows)
                data, summary = stages(lab.dir / "profile")
                for key in ("T1", "T2", "T3", "T4", "T5", "T6", "T7", "T10", "T11"):
                    assert len(data[key]) == len(rows), key
                # Relative to client start versus middleware entry. Includes request transit.
                for key, values in {
                    "T9": [r["deltas_us"][0] for r in rows],
                    "T12": [r["marker_us"] for r in rows],
                    "outside": [
                        r["deltas_us"][0]
                        - max(data[k][r["call"]] for k in ("T6", "T7"))
                        for r in rows
                    ],
                    "marker_outside": [
                        r["marker_us"] - data["T11"][r["call"]] for r in rows
                    ],
                }.items():
                    summary[key] = distribution(values)
                append(a.out / "stages.jsonl", {"name": name, "profile": summary})
    for c in (10, 100):
        a.options = {"SCRAM_PROFILE": "1"}
        with Lab(a, f"json-{c}", [fixture()]) as lab:
            lab.validate(lab.batch("stages", 1000, c))
            append(
                a.out / "stages.jsonl",
                {"name": lab.name, "profile": stages(lab.dir / "profile")[1]},
            )


def capacity(a, rates=(1, 5, 10, 25, 50, 100, 0)):
    for rate in rates:
        n = rate * 10 if rate else 300
        text = (
            "Review the latest test results."
            if not rate
            else "Review test results ID0000000000000000."
        )
        a.options = {"SCRAM_PROFILE": "1"}
        with Lab(
            a, f"semantic-{rate}", [fixture(text=text)], ["--semantic-model", a.model]
        ) as lab:
            model_ready(lab)
            rows = lab.batch(
                "traffic",
                n,
                10,
                rate=rate,
                warm=0 if rate else 10,
                pattern="many" if rate else "shared",
            )
            # Allow even a saturated worker time to make space before a FIFO fence.
            time.sleep(2)
            tape = lab.fixtures[0]
            for _ in range(3):
                r = request(lab.port, tape["path"], tape["request"], "fence")
                assert r.status == 200 and r.read() == tape["events"][0].encode()
                rows.append(
                    {
                        "status": 200,
                        "session": "fence",
                        "node": "n0",
                        "call": int(r.headers["x-scram-call-id"]),
                    }
                )
            deadline = clock() + 30
            while not lab.sql("select 1 from semantic_warnings where session='fence'"):
                assert clock() < deadline
                time.sleep(0.02)
            lab.validate(rows)
            assert lab.count() == len(rows)
            rows = rows[:-3]
            reasons = lab.sql("select session,reason,count from semantic_skips")
            skips = sum(x[2] for x in reasons)
            by_session = Counter(r["session"] for r in rows)
            for s, _, count in reasons:
                by_session[s] -= count
            result = {
                "rate": rate,
                "eligible": len(rows),
                "skips": reasons,
                "completed": len(rows) - skips,
                "by_session": by_session,
                "client_rps": lab.last_rps,
            }
            if a.binary:
                data, summary = stages(lab.dir / "profile")
                done = data["analyzed"]
                times = [done[r["call"]] for r in rows if r["call"] in done]
                assert len(times) == len(rows) - skips
                ids = {r["call"] for r in rows}
                end = max(data["settled"][i] for i in ids)
                depth = peak = 0
                for _, change in sorted(
                    [(data["offer"][i], 1) for i in ids if i in done]
                    + [(data["dequeue"][i], -1) for i in ids if i in done]
                ):
                    depth += change
                    peak = max(peak, depth)
                result.update(
                    active=sum(t <= end for t in times),
                    peak=peak,
                    submitted=len(times),
                    drain_us=max(0, max(times) - end),
                    by_node=Counter(
                        r["session"] + "/" + r["node"]
                        for r in rows
                        if r["call"] in done
                    ),
                    hits=len(ids.intersection(data["hit"])),
                    warning_us=distribution(
                        t - data["settled"][i]
                        for i, t in data["visible"].items()
                        if i in ids
                    ),
                    profile=summary,
                )
            append(a.out / "capacity.jsonl", result)
