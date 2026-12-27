"""Black-box probes. Failures are assertions, never latency thresholds."""

import http.client
import json
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor

from fixtures import fixture
from lab import Lab, append, clock, request, write


def probe(lab, node="n0", session="s0", index=0):
    f = lab.fixtures[index]
    return request(lab.port, f["path"], f["request"], session, node)


def refused(lab, node="n0", count=None):
    if count is None:
        count = lab.count()
    r = probe(lab, node)
    data = json.loads(r.read())["error"]
    assert r.status == 429 and data["code"] == "agent_circuit_breaker_tripped"
    assert count == lab.count()
    if getattr(lab.a, "reliability", False):
        append(
            lab.a.out / "refusals.jsonl", {"scenario": lab.name, "code": data["code"]}
        )
    return data


def budgets(a, quick):
    results = []
    for n in [10] if quick else [10, 25, 50, 100]:
        with Lab(a, f"barrier-{n}", [fixture(barrier=n)], budget="0.000002") as lab:
            with ThreadPoolExecutor(max_workers=1) as pool:
                future = pool.submit(lab.batch, "wave", n, n)
                deadline = clock() + 14
                while not lab.sql("select 1 from calls where status='settled'"):
                    assert clock() < deadline and not future.done()
                    time.sleep(0.005)
                inflight = lab.sql("select count(*) from calls where status='open'")[0][
                    0
                ]
                assert inflight == n - 1
                # batch() counts all upstream traffic including the probe.
                refused(lab)
                request(lab.up, "/release", "").read()
                rows = future.result()
            refused(lab)
            lab.validate(rows)
            assert lab.count() == n
            results.append(
                {
                    "concurrency": n,
                    "configured_picos": 2000000,
                    "accepted": n,
                    "refused": 2,
                    "inflight": inflight,
                    "final_picos": n * 2500000,
                    "overshoot_picos": n * 2500000 - 2000000,
                    "overshoot_percent": (n * 125 - 100),
                    "post_crossing_admissions": 0,
                    "post_refusal_dispatches": 0,
                }
            )
    for scope, flags in [
        ("node", ["--node-token-limit", "12"]),
        ("session", ["--session-token-limit", "12"]),
        ("rolling_minute", ["--minute-token-limit", "12"]),
    ]:
        with Lab(a, scope, [fixture()], flags) as lab:
            rows = lab.batch("threshold", 1, 1, pattern="single")
            error = refused(lab)
            assert error["scope"] == scope
            if scope == "node":
                rows += lab.batch("sibling", 1, 1)
            else:
                refused(lab, "other")
            lab.start()
            refused(lab)
            lab.validate(rows)
    for dialect, cost, inputs in [("openai", 2200000, 10), ("anthropic", 3650000, 17)]:
        with Lab(a, "cache-" + dialect, [fixture(dialect, mode="cache")]) as lab:
            rows = lab.batch("before", 10, 2)
            lab.validate(rows, cost, inputs)
            lab.start()
            rows += lab.batch("after", 10, 2)
            lab.validate(rows, cost, inputs)
    write(a.out / "accounting.json", results)
    replay(a)
    fractional(a)
    with Lab(a, "node-dollar", [fixture()], ["--node-dollar-limit", "0.000005"]) as lab:
        rows = lab.batch("exact", 2, 1, pattern="single")
        assert refused(lab)["scope"] == "node"
        rows += lab.batch("sibling", 1, 1)
        lab.validate(rows)


def replay(a):
    # Operator resolution is the public binary replay path. Provider replay
    # is covered separately by tests/persistence.rs at the Rust API boundary.
    with Lab(
        a, "unknown", [fixture(mode="error")], ["--session-token-limit", "100"]
    ) as lab:
        response = probe(lab)
        assert response.status == 503
        response.read()
        assert lab.sql("select id,status from calls") == [(1, "open")]
        resolve = [
            a.exe,
            "resolve",
            "--db",
            lab.db,
            "--session",
            "s0",
            "--call",
            "1",
            "--actual-cost",
            "0.000007",
        ]
        assert "replay=false" in subprocess.check_output(resolve, text=True)
        lab.start()
        assert "replay=true" in subprocess.check_output(resolve, text=True)
        error = refused(lab)
        assert error["unknown_calls"] == 1 and error["spent_microdollars"] == 7
        assert lab.sql("select status,actual_cost from calls") == [("resolved", "7")]
        append(a.out / "recovery.jsonl", error)


def fractional(a):
    tape = fixture()
    data = json.loads(tape["events"][0])
    data["usage"] = {"prompt_tokens": 1, "completion_tokens": 0, "total_tokens": 1}
    tape["events"][0] = json.dumps(data)
    with Lab(a, "fractional", [tape], budget="0.000003") as lab:
        rows = lab.batch("before", 10, 1)
        lab.validate(rows, 150000, 1, 0)
        lab.start()
        rows += lab.batch("after", 10, 1)
        lab.validate(rows, 150000, 1, 0)
        assert refused(lab)["spent_microdollars"] == 3
        inspect = subprocess.check_output(
            [a.exe, "inspect", "--db", lab.db, "--session", "s0"], text=True
        )
        assert "settled=$0.000003" in inspect
        append(
            a.out / "recovery.jsonl",
            {"name": "fractional", "count": len(rows), "picos": 3000000},
        )


def race(a, dialect):
    f = fixture(dialect, deltas=2, tools=1, fragment=7, gate=True)
    with Lab(a, "marker-" + dialect, [f]) as lab:
        rows = []
        for turn in range(1, 4):
            r = probe(lab)
            first = "".join(f["events"][: f["content"][0] + 1]).encode()
            assert r.read(len(first)) == first
            assert lab.sql("select status from calls order by id desc limit 1") == [
                ("open",)
            ]
            request(lab.up, "/release", "").read()
            marker = "".join(f["events"]).encode().rstrip()
            assert first + r.read(len(marker) - len(first)) == marker
            if turn == 3:
                assert refused(lab, "planner", count=turn)["reason"]["ToolLoop"][
                    "turns"
                ] == [
                    1,
                    2,
                    3,
                ]
            assert lab.sql("select count(*) from calls where status='settled'") == [
                (turn,)
            ]
            assert r.read() == b"\n\n"
            rows.append(
                {
                    "status": 200,
                    "call": int(r.headers["x-scram-call-id"]),
                    "session": "s0",
                    "node": "n0",
                }
            )
        lab.validate(rows)
        assert lab.count() == 3


def edge_cases(a, quick):
    for dialect in ("openai", "anthropic"):
        race(a, dialect)
        for mode in ["missing", "error", "eof"] + ([] if quick else ["stall"]):
            f = fixture(
                dialect,
                mode=mode,
                deltas=0 if mode == "error" else 5,
                first=11500 if mode == "stall" else 0,
            )
            with Lab(a, mode + "-" + dialect, [f]) as lab:
                response = probe(lab)
                try:
                    raw = response.read()
                except http.client.IncompleteRead as e:
                    raw = e.partial
                if mode == "missing":
                    assert raw == "".join(f["events"]).encode()
                elif mode == "error":
                    assert response.status == 503
                else:
                    assert b"[DONE]" not in raw and b"message_stop" not in raw
                if mode == "stall":
                    assert lab.sql(
                        "select json_extract(admission,'$.http.unresolved_reason') from calls"
                    ) == [("upstream SSE idle timeout",)]
                record = lab.sql(
                    "select status,json_extract(admission,'$.http.source'),output_tokens from calls"
                )
                append(
                    a.out / "edges.jsonl",
                    {"name": lab.name, "status": response.status, "record": record},
                )
                assert len(record) == lab.count() == 1
                if mode == "missing":
                    assert (
                        record[0][0] == "settled"
                        and "estimat" in record[0][1]
                        and record[0][2] == 5
                    ), record
                else:
                    assert record[0][0] == "open", record


def pretrip(lab):
    rows = []
    f = lab.fixtures[4]
    for _ in range(3):
        response = request(lab.port, f["path"], f["request"], "blocked")
        assert response.status == 200 and response.read() == f["events"][0].encode()
        rows.append(
            {
                "status": 200,
                "session": "blocked",
                "node": "n0",
                "call": int(response.headers["x-scram-call-id"]),
            }
        )
    return rows
