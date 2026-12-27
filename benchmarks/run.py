"""Orchestrate controlled fixture traffic. No external URLs are accepted."""

import argparse
import os
import platform
import resource
import signal
import subprocess
import time
from pathlib import Path

from correctness import budgets, edge_cases, pretrip
from evaluate import detection
from fixtures import fixture, mixed
from lab import ROOT, TOOL, Lab, append, binary, clock, sha, write
from report import summarize
from workloads import concurrency, diagnostics, latency, resources, storage, streaming


def soak(a, seconds):
    with Lab(
        a, "mixed-" + str(seconds), mixed() + [fixture(slot=4, tools=1, mode="json")]
    ) as lab:
        rows = pretrip(lab)
        total = seconds * a.rate
        start = clock()
        for offset in range(0, total, 100):
            due = start + offset / a.rate
            time.sleep(max(0, due - clock()))
            lag = clock() - due
            if lag > max(2, 100 / a.rate):
                raise RuntimeError("soak cannot sustain scheduled rate")
            batch = lab.batch(
                "steady",
                min(100, total - offset),
                a.concurrency,
                rate=a.rate,
                pattern="refusals",
            )
            rows.extend(
                {key: r[key] for key in ["call", "session", "node", "status"]}
                for r in batch
            )
            lab.validate(rows, incremental=True)
            append(
                a.out / "stability.jsonl",
                {
                    "at": clock() - start,
                    "batch_lag_s": lag,
                    "completed": sum(r["status"] == 200 for r in batch),
                    "refused": sum(r["status"] == 429 for r in batch),
                    "dispatches": lab.count(),
                },
            )
        time.sleep(max(0, start + seconds - clock()))
        elapsed = clock() - start
        lab.phase = "cooldown"
        time.sleep(min(seconds, 5))
        lab.sample()
        lab.validate(rows)
        settled = sum(r["status"] == 200 for r in rows)
        assert len(rows) == total + 3 and lab.count() == settled
        assert len(rows) - settled == (total + 19) // 20
        write(
            a.out / "stability.json",
            {
                "duration_s": seconds,
                "actual_s": elapsed,
                "seed_calls": 3,
                "scheduled": total,
                "settled": settled,
                "refusals": len(rows) - settled,
                "upstream": lab.count(),
            },
        )


def environment(a):
    info = {}
    for key in ("cpuinfo", "meminfo", "sys/kernel/osrelease", "self/cgroup"):
        path = Path("/proc") / key
        if path.exists():
            info[key] = path.read_text()[:1024]
    for key in ("cpu.max", "memory.max", "pids.max"):
        path = Path("/sys/fs/cgroup") / key
        if path.exists():
            info[key] = path.read_text().strip()
    if hasattr(platform, "freedesktop_os_release"):
        try:
            info["distribution"] = platform.freedesktop_os_release()["PRETTY_NAME"]
        except OSError:
            pass
    return {
        "schema": 1,
        "release_commit": None
        if a.binary
        else "162640c9e14e344b6a9ba2d3f30904654df8ff4f",
        "started_utc": time.strftime("%FT%TZ", time.gmtime()),
        "cpu_count": os.cpu_count(),
        "os": platform.platform(),
        "libc": platform.libc_ver(),
        "system": info,
        "filesystem": subprocess.check_output(
            ["df", "-T" if platform.system() == "Linux" else "-h", a.out], text=True
        ),
        "file_limit": resource.getrlimit(resource.RLIMIT_NOFILE),
        "version": subprocess.check_output([a.exe, "--version"], text=True).strip(),
        "sha256": sha(a.exe),
        "tool_sha256": sha(TOOL),
        "tooling_commit": subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True
        ).strip(),
        "options": {k: str(v) for k, v in vars(a).items()},
    }


def terminate(*_):
    raise SystemExit(1)


def main():
    if not __debug__:
        raise RuntimeError("Assertions required")
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "profile",
        choices=[
            "capacity",
            "transport",
            "quick",
            "soak",
            "latency",
            "streaming",
            "concurrency",
            "resources",
            "budgets",
            "storage",
            "detection",
            "diagnostics",
            "full",
        ],
    )
    parser.add_argument("--duration", choices=["5m", "30m", "2h", "24h"], default="5m")
    parser.add_argument(
        "--out",
        type=Path,
        default=ROOT / "target" / time.strftime("benchmark-%Y%m%d-%H%M%S"),
    )
    parser.add_argument("--binary")
    parser.add_argument("--seed", type=int, default=1234)
    parser.add_argument("--rate", type=int, default=5)
    parser.add_argument("--concurrency", type=int, default=10)
    parser.add_argument("--interval", type=float, default=0.2)
    parser.add_argument("--disk-mb", type=int, default=2048)
    parser.add_argument("--max-concurrency", type=int, default=500)
    parser.add_argument(
        "--scenario",
        default="",
        help="substring selector for paired traffic or storage",
    )
    parser.add_argument("--samples", type=int, default=1000)
    parser.add_argument("--repetitions", type=int, default=2)
    parser.add_argument(
        "--storage-max",
        type=int,
        choices=[100, 1000, 10000, 100000, 1000000],
        default=10000,
    )
    parser.add_argument("--model", help="already prepared MiniLM directory")
    parser.add_argument("--arrival-seconds", type=int, choices=[3, 30], default=3)
    parser.add_argument("--compare-reports", type=Path)
    a = parser.parse_args()
    if a.compare_reports:
        a.executables = {
            "original": binary(None),
            "candidate": a.compare_reports.resolve(),
        }
    assert (
        1 <= a.max_concurrency <= 500
        and 0 < a.samples <= 50000
        and 0 < a.repetitions <= 20
    )
    if a.model:
        a.model = str(Path(a.model).resolve())
    assert 0 < a.concurrency <= 500 and 0 < a.rate <= 1000 and a.interval >= 0.05
    if a.scenario and a.profile not in (
        "latency",
        "concurrency",
        "streaming",
        "storage",
        "diagnostics",
    ):
        parser.error(
            "--scenario filters latency, concurrency, streaming, storage or diagnostics"
        )
    if not 0 <= a.seed < 2**64 or a.disk_mb < 1:
        parser.error("use an unsigned 64-bit seed and positive disk cap")
    a.out = a.out.resolve()
    a.out.mkdir(parents=True)
    a.exe = binary(a.binary)
    write(a.out / "environment.json", environment(a))
    print(a.profile, a.out, sha(a.exe), flush=True)
    quick = a.profile == "quick"
    if a.model:
        for file, digest in [
            (
                "model.onnx",
                "6fd5d72fe4589f189f8ebc006442dbb529bb7ce38f8082112682524616046452",
            ),
            (
                "tokenizer.json",
                "be50c3628f2bf5bb5e3a7f17b1f74611b2561a3a27eeab05e5aa30f411572037",
            ),
        ]:
            assert sha(Path(a.model) / file) == digest
    if not a.model and a.profile in ("detection", "resources", "latency", "full"):
        append(a.out / "skips.jsonl", {"name": "semantic", "reason": "--model absent"})
    if a.profile in ("capacity", "transport"):
        from probes import capacity, transport

        if a.profile == "capacity":
            assert a.model
            capacity(a)
        else:
            transport(a)
    if a.profile == "soak":
        soak(a, {"5m": 300, "30m": 1800, "2h": 7200, "24h": 86400}[a.duration])
    if a.profile in ("quick", "full", "budgets"):
        budgets(a, quick)
    if a.profile in ("quick", "full", "streaming"):
        edge_cases(a, quick)
        streaming(a, quick)
    if a.profile in ("quick", "full", "latency"):
        latency(a, quick)
    for action in (concurrency, resources, storage, detection, diagnostics):
        if a.profile in ("full", action.__name__):
            action(a)
    if quick:
        detection(a)
        soak(a, 2)
    if a.scenario:
        from report import read

        if not any(
            a.scenario in entry["name"] for entry in read(a.out / "fixtures.jsonl")
        ):
            parser.error("no matching workload")
    summarize(a.out)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, terminate)
    main()
