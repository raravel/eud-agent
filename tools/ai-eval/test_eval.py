import unittest
from collections import Counter
from pathlib import Path
from tempfile import TemporaryDirectory

from cases import GROUPS, cases
from report import save, summary


class EvaluationTests(unittest.TestCase):
    def test_catalog(self):
        rows = cases()
        self.assertEqual(30, len({c["id"] for c in rows}))
        self.assertEqual(30, len({c["prompt"] for c in rows}))
        self.assertEqual(Counter(c["id"].split("-")[0] for c in rows), {g: 6 for g in GROUPS})
        for row in rows:
            if row["dat"]:
                self.assertNotEqual(row["dat"]["before"], row["dat"]["after"])
            else:
                self.assertNotEqual(row["initial"], row["solution"])
                self.assertIn(".expect(", row["script"])
                if row["id"].startswith("sync-"):
                    self.assertIn("@players 2", row["script"])
                    for player in [1, 2]:
                        self.assertIn(f"t.expect(t.player({player}).deaths", row["script"])
        self.assertEqual(rows[0]["dat"]["after"], 80 * 256)

    def test_no_credit_for_missing_evidence(self):
        rows = [{"live": {"status": status, "elapsedMs": 10}}
                for status in ["passed", "failed", "timeout", "error", "unsupported", "not_run"]]
        self.assertEqual(summary(rows, "live"), dict(attempted=5, passed=1, failed=1,
            ungraded=3, notRun=1, passRate=0.5, elapsedMs=50))

    def test_html_escapes_and_keeps_scores_separate(self):
        with TemporaryDirectory() as tmp:
            report = {"model": "<script>", "date": "test", "suite": "v1",
                      "cases": [{"id": c["id"], "group": "<test>", "prompt": c["prompt"],
                                 "reference": {"status": "passed", "elapsedMs": 1},
                                 "live": {"status": "not_run"}} for c in cases()]}
            save(Path(tmp), "results", report)
            html = (Path(tmp) / "results.html").read_text(encoding="utf-8")
            self.assertNotIn("<script>", html)
            self.assertIn("&lt;test&gt;", html)
            self.assertEqual(30, report["reference"]["passed"])
            self.assertIsNone(report["live"]["passRate"])


if __name__ == "__main__":
    unittest.main()
