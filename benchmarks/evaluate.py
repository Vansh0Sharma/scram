"""Measure first intervention and score rule labels separately from utility."""

import json
import time
from pathlib import Path

from fixtures import encode, fixture
from lab import Lab, clock, request, write
from workloads import model_ready


def classify(cases, key):
    eligible = [x for x in cases if x[key] is not None and x["observed"] is not None]
    tp, fp, tn, fn = [
        sum((bool(x[key]), bool(x["observed"])) == v for x in eligible)
        for v in [(True, True), (False, True), (False, False), (True, False)]
    ]

    def ratio(a, b):
        return a / b if b else None

    return {
        "n": len(eligible),
        "excluded": len(cases) - len(eligible),
        "tp": tp,
        "fp": fp,
        "tn": tn,
        "fn": fn,
        "precision": ratio(tp, tp + fp),
        "recall": ratio(tp, tp + fn),
        "f1": ratio(2 * tp, 2 * tp + fp + fn),
        "delay_turns": [
            x["observed"] - x[key] for x in eligible if x["observed"] and x[key]
        ],
    }


def tapes(case):
    fixtures = []
    for i, turn in enumerate(case["turns"]):
        tool = "arguments" in turn
        tape = fixture(
            slot=i,
            mode="json",
            tools=int(tool),
            tool_id=f"id{i}",
            args=turn.get("arguments", "{}"),
            text=turn.get("text"),
        )
        if "origin" in turn:
            data = json.loads(tape["request"])
            origin = turn["origin"]
            answer = json.loads(fixtures[origin]["events"][0])["choices"][0]["message"]
            result = {
                "F": '{"ok":false}',
                "S": '{"ok":true}',
                "R": '{"ok":false}',
                "E": '{"results":[]}',
                "U": "error threshold is low",
            }
            data["messages"].extend(
                [
                    answer,
                    {
                        "role": "tool",
                        "tool_call_id": f"id{origin}",
                        "content": result[turn["result"]],
                    },
                ]
            )
            tape["request"] = encode(data)
        fixtures.append(tape)
    return fixtures


def measure(a, cases, semantic):
    flags = ["--semantic-model", a.model] if semantic else ["--warn-tool-retries"]
    fixtures = []
    for case in cases:
        for f in tapes(case):
            data = json.loads(f["request"])
            msg = data["messages"][0]
            msg["content"] = f"{len(fixtures):04}" + msg["content"][4:]
            f["request"] = encode(data)
            fixtures.append(f)
    # Fence a FIFO worker using a separate session with known identical texts.
    if semantic:
        fixtures.append(fixture(slot=len(fixtures), text="Fence semantic worker."))
    with Lab(a, "semantic-eval" if semantic else "tools-eval", fixtures, flags) as lab:
        if semantic:
            model_ready(lab)
        rows = []
        for case in cases:
            s = case["session"]
            ids = []
            case["observed"] = 0
            for i, turn in enumerate(case["turns"], 1):
                f = fixtures[len(rows)]
                r = request(lab.port, f["path"], f["request"], s, turn["node"])
                assert r.status == 200 and r.read() == f["events"][0].encode(), case[
                    "id"
                ]
                ids.append(int(r.headers["x-scram-call-id"]))
                rows.append(
                    {"status": 200, "session": s, "node": turn["node"], "call": ids[-1]}
                )
                if semantic:
                    time.sleep(0.08)
                else:
                    state = json.loads(
                        lab.sql("select state from sessions where id=?", s)[0][0]
                    )
                    warnings = lab.sql(
                        "select metadata from retry_warnings where session=?", s
                    )
                    assert len(warnings) <= 1
                    if state["trip"] or warnings:
                        case["observed"] = case["observed"] or i
                    if case["category"] == "retry":
                        assert not state["trip"]
            case["calls"] = ids
        if semantic:
            fence = fixtures[-1]
            for _ in range(3):
                r = request(lab.port, fence["path"], fence["request"], "fence")
                assert r.status == 200 and r.read() == fence["events"][0].encode()
                rows.append(
                    {
                        "status": 200,
                        "session": "fence",
                        "node": "n0",
                        "call": int(r.headers["x-scram-call-id"]),
                    }
                )
            deadline = clock() + 45
            while not lab.sql("select 1 from semantic_warnings where session='fence'"):
                assert clock() < deadline
                time.sleep(0.05)
            for case in cases:
                s = case["session"]
                warnings = lab.sql(
                    "select turn from semantic_warnings where session=? order by turn",
                    s,
                )
                skipped = lab.sql(
                    "select reason,count from semantic_skips where session=?", s
                )
                case["skipped"] = skipped
                if skipped:
                    case["observed"] = None
                elif warnings:
                    case["observed"] = case["calls"].index(warnings[0][0]) + 1
        lab.validate(rows)
        assert lab.count() == len(rows)


def detection(a):
    cases = [
        json.loads(line)
        for line in Path(__file__).with_name("cases.jsonl").read_text().splitlines()
    ]
    assert len({c["id"] for c in cases}) == len(cases)
    groups = {
        kind: [c for c in cases if c["category"] == kind]
        for kind in ["exact", "retry", "semantic"]
    }
    measure(a, groups["exact"] + groups["retry"], False)
    if a.model:
        measure(a, groups["semantic"], True)
    else:
        for case in groups["semantic"]:
            case.update(observed=None, skipped="model unavailable")
    scores = {
        k: {
            dimension: classify(items, dimension)
            for dimension in ["expected_turn", "desired_turn"]
        }
        for k, items in groups.items()
    }
    write(a.out / "detection.json", {"cases": cases, "scores": scores})
    for c in cases:
        if c["expected_turn"] is not None and c["observed"] is not None:
            assert c["expected_turn"] == c["observed"], c
