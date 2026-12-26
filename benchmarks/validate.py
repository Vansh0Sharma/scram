"""Fail closed on invalid, incomplete or misclassified load observations."""


def batch(data, live=False):
    job = data["job"]
    rows = data["rows"]
    warmup = data.get("warmup", [])
    start = job["offset"]
    assert len(warmup) == job.get("warm", 0)
    assert len(rows) == job["n"] and data["elapsed_us"] > 0
    dispatched = 0
    calls = set()
    for part in (warmup, rows):
        assert sorted(r["i"] for r in part) == list(range(start, start + len(part)))
        start += len(part)
        for r in part:
            blocked = (
                not data["direct"] and job["pattern"] == "refusals" and r["i"] % 20 == 0
            )
            assert r["status"] == (429 if blocked else 200), (
                data["name"],
                data["phase"],
                str(r)[:320],
            )
            assert (
                0
                <= r["headers_us"]
                <= r["body_us"]
                <= r["service_us"]
                <= r["latency_us"]
            )
            assert abs(r["service_us"] + r["queue_us"] - r["latency_us"]) <= 1
            if blocked:
                # Archived observations predate body classification.
                if live or "valid_refusal" in r:
                    assert r["valid_refusal"] and r["call"] is None
                continue
            dispatched += 1
            assert r["integrity"] and r["bytes"] > 0
            if not data["direct"]:
                assert r["call"] and r["call"] not in calls
                calls.add(r["call"])
            if r["stream"]:
                assert r["deltas_us"]
                timestamps = [
                    r["body_us"],
                    *r["deltas_us"],
                    r["marker_us"],
                    r["service_us"],
                ]
                assert timestamps == sorted(timestamps)
    assert dispatched == data["dispatches"], (
        data["name"],
        dispatched,
        data["dispatches"],
    )
