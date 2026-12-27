"""Bounded loopback reliability checks on one local candidate."""

import argparse
import json
import os
import signal
import time
import traceback
from pathlib import Path
from types import SimpleNamespace

from correctness import budgets, edge_cases, pretrip, probe
from fixtures import fixture, mixed
from lab import Lab, append, clock, request, write
from probes import capacity
from report import distribution, read
from run import environment, terminate

DURATIONS = {"smoke": 10, "30m": 1800, "120m": 7200}


def faults(a, status):
    # Kill only the child proxy, with a durable charge and a gated open admission.
    for kill in (False, True):
        name = "sigkill" if kill else "disconnect"
        f = fixture(deltas=3, gate=True, slot=1)
        with Lab(a, name, [fixture(), f]) as lab:
            rows = lab.batch("seed", 1, 1, pattern="single")
            lab.validate(rows)
            response = probe(lab, index=1)
            prefix = "".join(f["events"][: f["content"][0] + 1]).encode()
            assert response.status == 200 and response.read(len(prefix)) == prefix
            assert response.headers["x-scram-call-id"] == "2"
            assert lab.count() == 2
            if kill:
                lab.proxy.kill()
                assert lab.proxy.wait(timeout=5) == -signal.SIGKILL
                response.close()
                lab.start()
                assert lab.sql("pragma integrity_check") == [("ok",)]
                assert lab.sql(
                    "select id,status,actual_cost from calls order by id"
                ) == [(1, "settled", "2"), (2, "open", None)]
                state = json.loads(
                    lab.sql("select state from sessions where id='s0'")[0][0]
                )
                assert (
                    state["open"] == 1
                    and state["ledger"]["spent"] == 2
                    and state["ledger"]["submicro_picos"] == 500000
                )
                assert lab.count() == 2
                # Reuse the simulator while the previous unknown remains unresolved.
                request(lab.up, "/release", "").read()
                retry = probe(lab)
                assert (
                    retry.status == 200
                    and retry.read() == lab.fixtures[0]["events"][0].encode()
                )
                lab.start()
                assert lab.sql("select id,status from calls order by id") == [
                    (1, "settled"),
                    (2, "open"),
                    (3, "settled"),
                ]
                state = json.loads(
                    lab.sql("select state from sessions where id='s0'")[0][0]
                )
                assert (
                    state["open"] == 1
                    and state["ledger"]["spent"] == 5
                    and not state["ledger"].get("submicro_picos")
                )
                assert lab.count() == 3
                status[name] = (
                    "integrity ok, two charges and one unresolved after two restarts"
                )
            else:
                response.close()
                request(lab.up, "/release", "").read()
                deadline = clock() + 5
                while lab.sql("select status from calls where id=2") != [("settled",)]:
                    assert clock() < deadline, "disconnect settlement missing"
                    time.sleep(0.02)
                rows.append({"session": "s0", "node": "n0", "call": 2, "status": 200})
                lab.validate(rows)
                assert lab.count() == 2
                status[name] = "detached stream settled once"


def sustained(a, result):
    tapes = mixed() + [fixture(slot=4, tools=1, mode="json")]
    for f in tapes[:4]:
        f["delay"] = 75

    with Lab(a, "sustained", tapes) as lab:
        prior = pretrip(lab)
        lab.validate(prior, incremental=True)
        start = clock()
        end = start + DURATIONS[a.profile]
        cycle = 0
        while clock() < end:
            # A saturating, finite C10 burst and cooldown once per minute.
            burst = cycle % 6 == 0
            phase = "burst" if burst else "steady"
            seconds = min(10, max(1, int(end - clock())))
            batch = lab.batch(
                phase,
                120 if burst else seconds * 50,
                10,
                rate=0 if burst else 50,
                pattern="refusals",
            )
            prior.extend(
                {k: r[k] for k in ("session", "node", "call", "status")} for r in batch
            )
            lab.validate(prior, incremental=True)
            assert lab.count() == lab.settled
            append(
                a.out / "cycles.jsonl",
                {
                    "cycle": cycle,
                    "phase": phase,
                    "elapsed_s": clock() - start,
                    "settled": lab.settled,
                    "requests": len(batch),
                    "refused": sum(r["status"] == 429 for r in batch),
                },
            )
            if burst:
                lab.phase = "recovery"
                time.sleep(2)
                lab.sample()
                assert lab.sql("select count(*) from calls where status='open'") == [
                    (0,)
                ]
            cycle += 1
        lab.phase = "cooldown"
        time.sleep(1)
        lab.sample()
        result["load_s"] = clock() - start - 1
        assert cycle >= 2 and lab.sample_error is None
        result["recovery"]["bursts"] = sum(
            1 for x in read(a.out / "cycles.jsonl") if x["phase"] == "burst"
        )


def summary(a, result):
    latency = []
    queue = []
    refusals = 0
    for b in read(a.out / "raw.jsonl"):
        if b["name"] == "sustained":
            for r in b["rows"]:
                latency.append(r["latency_us"])
                queue.append(r["queue_us"])
                refusals += r["status"] == 429
    result.update(
        requests=len(latency),
        expected_refusals=refusals,
        probe_refusals=sum(1 for _ in read(a.out / "refusals.jsonl")),
        latency_us=distribution(latency),
        client_queue_us=distribution(queue),
        throughput_rps=len(latency) / result["load_s"]
        if result.get("load_s")
        else None,
    )
    rows = [
        r
        for r in read(a.out / "resources.jsonl")
        if r["name"] == "sustained" and r["role"] == "scram"
    ]
    result["resource_order"] = ["start", "peak", "end"]
    result["resources"] = {}
    if rows:
        for k in ("rss_kib", "threads", "fds", "wal_bytes"):
            if k in rows[0]:
                result["resources"][k] = [
                    rows[0][k],
                    max(x[k] for x in rows),
                    rows[-1][k],
                ]
    result["ledger_checks"] = sum(1 for _ in read(a.out / "checks.jsonl"))
    result["edge_outcomes"] = {
        r["name"]: r["status"] for r in read(a.out / "edges.jsonl")
    }
    result["semantic"] = {}
    for row in read(a.out / "capacity.jsonl"):
        result["semantic"]["unique" if row["rate"] else "repeated"] = {
            "eligible": row["eligible"],
            "completed": row["completed"],
            "coverage": row["completed"] / row["eligible"],
            "skipped": row["eligible"] - row["completed"],
            "cache_hits": row["hits"],
            "queue_peak_estimate": row["peak"],
            "db_depth_peak": row["profile"]["db_depth"]["max"],
        }
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("profile", choices=DURATIONS)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    a = SimpleNamespace(
        profile=args.profile,
        binary=str(args.binary),
        exe=args.binary.resolve(),
        out=args.out.resolve(),
        model=str(args.model.resolve()),
        seed=1234,
        interval=0.5,
        disk_mb=2048,
        reliability=True,
    )
    a.out.mkdir(parents=True)
    start = clock()
    result = {
        "profile": a.profile,
        "status": "failed",
        "unexpected_failures": 0,
        "recovery": {},
        "reasons": [],
    }
    phase = "setup"
    try:
        if not __debug__:
            raise RuntimeError("Assertions required")
        for asset in ("tokenizer.json", "model.onnx"):
            if not (Path(a.model) / asset).is_file():
                raise FileNotFoundError(
                    f"{asset} missing. Prepare MiniLM as documented in SEMANTIC.md"
                )
        write(a.out / "environment.json", environment(a))
        phase = "concurrent breakers and replay"
        budgets(a, True)
        phase = "disconnect and crash"
        faults(a, result["recovery"])
        phase = "marker race and timeouts"
        edge_cases(a, False)
        phase = "mixed traffic"
        sustained(a, result)
        phase = "semantic pressure"
        capacity(a, rates=(100, 0))
        summary(a, result)
        assert result["semantic"]["unique"]["cache_hits"] == 0
        assert result["semantic"]["repeated"]["cache_hits"] > 0
        assert result["expected_refusals"] == (result["requests"] + 19) // 20
        assert result["probe_refusals"] == 15
        if Path("/proc/self").exists():
            assert len(result["resources"]) == 4
        result.update(status="passed", accounting_discrepancies=0)
    except (Exception, SystemExit) as exc:
        result.update(unexpected_failures=1, accounting_discrepancies=None)
        result["reasons"].append(f"{phase} — {type(exc).__name__} {str(exc)[:300]}")
        if isinstance(exc, AssertionError) and any(
            frame.name == "validate"
            for frame in traceback.extract_tb(exc.__traceback__)
        ):
            result["accounting_discrepancies"] = 1
        summary(a, result)
        raise
    finally:
        result["duration_s"] = clock() - start
        write(a.out / "summary.json", result)
        text = f"## Reliability {a.profile} — {result['status']}\n\n```json\n{json.dumps(result, indent=2)}\n```\n"
        print(text)
        if "GITHUB_STEP_SUMMARY" in os.environ:
            with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as stream:
                stream.write(text)
    return int(result["status"] != "passed")


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, terminate)
    raise SystemExit(main())
