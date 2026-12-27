import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace

from lab import append
from reliability import summary


class ReliabilitySummary(unittest.TestCase):
    def test_phase_scope_resource_order_and_semantic_skips(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            for phase in ("sustained", "seed"):
                append(
                    out / "raw.jsonl",
                    {
                        "name": phase,
                        "rows": [{"status": 429, "latency_us": 7, "queue_us": 2}],
                    },
                )
            for rss in (10, 30, 20):
                append(
                    out / "resources.jsonl",
                    {"name": "sustained", "role": "scram", "rss_kib": rss},
                )
            append(
                out / "capacity.jsonl",
                {
                    "rate": 100,
                    "eligible": 10,
                    "completed": 7,
                    "hits": 0,
                    "peak": 3,
                    "profile": {"db_depth": {"max": 4}},
                },
            )
            result = summary(SimpleNamespace(out=out), {"load_s": 2})
            self.assertEqual(result["expected_refusals"], 1)
            self.assertEqual(result["throughput_rps"], 0.5)
            self.assertEqual(result["resources"]["rss_kib"], [10, 30, 20])
            self.assertEqual(result["semantic"]["unique"]["coverage"], 0.7)
            self.assertEqual(result["semantic"]["unique"]["skipped"], 3)
