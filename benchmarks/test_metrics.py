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
        self.assertEqual(peak([dict(start_us=i, service_us=2) for i in range(4)]), 2)

    def test_no_skip_credit(self):
        rows = [
            dict(want=3, observed=None),
            dict(want=0, observed=3),
            dict(want=3, observed=4),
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
