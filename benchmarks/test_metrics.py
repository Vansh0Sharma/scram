import unittest

from evaluate import classify
from fixtures import fixture
from report import distribution, peak


class Analysis(unittest.TestCase):
    def test_percentiles(self):
        self.assertNotIn("p95", distribution(range(199)))
        self.assertNotIn("p99", distribution(range(999)))
        self.assertEqual(distribution(range(1, 1001))["p99"], 990)
        self.assertEqual(distribution([-1, 2])["p50"], 0.5)

    def test_intervals(self):
        self.assertEqual(peak([{"start_us": i, "service_us": 2} for i in range(4)]), 2)

    def test_no_skip_credit(self):
        rows = [
            {"want": 3, "observed": None},
            {"want": 0, "observed": 3},
            {"want": 3, "observed": 4},
        ]
        result = classify(rows, "want")
        self.assertEqual(
            (result["n"], result["fp"], result["delay_turns"]), (2, 1, [1])
        )

    def test_exact_request_size(self):
        for d in ["anthropic", "openai"]:
            tape = fixture(d, size=2**20, deltas=50)
            self.assertEqual(len(tape["request"].encode()), 2**20)
            self.assertEqual(len(tape["content"]), 50)


class Validation(unittest.TestCase):
    def setUp(self):
        self.row = {
            "i": 0,
            "call": 1,
            "status": 200,
            "integrity": True,
            "bytes": 150,
            "headers_us": 1,
            "body_us": 2,
            "service_us": 6,
            "queue_us": 0,
            "latency_us": 6,
            "stream": True,
            "deltas_us": [3, 4],
            "marker_us": 5,
        }
        self.observations = {
            "name": "test",
            "phase": "steady",
            "job": {"n": 1, "offset": 0, "pattern": "single"},
            "elapsed_us": 7,
            "dispatches": 1,
            "direct": False,
            "rows": [self.row],
        }

    def test_invalid_success(self):
        from validate import batch

        batch(self.observations)
        for patch in [
            {"call": None},
            {"integrity": False},
            {"deltas_us": [4, 3]},
            {"marker_us": 3},
            {"status": 500},
        ]:
            with self.subTest(patch=patch), self.assertRaises(AssertionError):
                batch(dict(self.observations, rows=[{**self.row, **patch}]))

    def test_unexpected_dispatch(self):
        from validate import batch

        self.observations["job"]["pattern"] = "refusals"
        self.row.update(status=429, call=None)
        with self.assertRaises(AssertionError):
            batch(self.observations)
        batch(dict(self.observations, dispatches=0))

    def test_duplicate_call(self):
        from validate import batch

        self.observations["job"]["n"] = 2
        with self.assertRaises(AssertionError):
            batch(
                dict(
                    self.observations,
                    rows=[self.row, dict(self.row, i=1)],
                    dispatches=2,
                )
            )

    def test_paired_audit_rejects_missing_warmup_charge(self):
        from pathlib import Path
        from tempfile import TemporaryDirectory

        from lab import append
        from paired import audit

        self.observations.update(
            name="json-example",
            warmup=[self.row],
            rows=[dict(self.row, i=1, call=2)],
            dispatches=2,
        )
        self.observations["job"]["warm"] = 1
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            append(root / "raw.jsonl", self.observations)
            summary = {"results": [{"n": 1}]}
            append(root / "checks.jsonl", {"name": "json-example", "settled": 1})
            with self.assertRaises(AssertionError):
                audit(root, summary)
            (root / "checks.jsonl").write_text("")
            append(root / "checks.jsonl", {"name": "json-example", "settled": 2})
            self.assertEqual(audit(root, summary), 2)
