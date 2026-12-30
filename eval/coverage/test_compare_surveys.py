"""Run with python3 -m unittest discover -s eval/coverage."""

import json
import tempfile
import unittest
from pathlib import Path

from compare_surveys import compare, trace


class PairedRuns(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.old, self.new = (Path(scratch.name) / s for s in ("old", "new"))
        for run in (self.old, self.new):
            run.mkdir()
            (run / "question.txt").write_bytes(b"Which files?")
        self.save(self.old, "### a\n[1] :1-3 (essential) x\n### b\n[2] :2-3 y", 90)
        self.save(self.new, "### a\n[1] :3-7 y", 30)

    def save(self, run, text, tokens):
        data = dict(text=text, input_tokens=tokens, output_tokens=5,
                    coverage="checked", not_read=["b:1-5"])
        (run / "structured.json").write_text(json.dumps(data), encoding="utf-8")

    def test_shared_edge_counts_and_different_file_does_not(self):
        result = compare(self.old, self.new)
        self.assertEqual(result["input_ratio"], 3)
        self.assertEqual(result["all_locations"]["no_overlap"], [("b", 2, 3, "y")])
        self.assertEqual(result["marked_essential_by_readers"]["overlapping"], 1)
        self.assertEqual(result["candidate"]["not_read"], ["b:1-5"])

    def test_rejects_different_questions(self):
        (self.new / "question.txt").write_bytes(b"Which files?\n")
        with self.assertRaises(ValueError):
            compare(self.old, self.new)

    def test_reference_support_is_stricter_than_cross_run_overlap(self):
        (self.old / "prompt.md").write_text("Read `a:1-3` and `b:2-3`.")
        (self.new / "prompt.md").write_text("Read `a:1-3` and `a:3-7`.")
        result = compare(self.old, self.new)
        self.assertEqual(result["control_prompt_locations"]["overlapping"], 1)
        self.assertEqual(result["control_prompt_locations"]["no_overlap"], [("b", 2, 3)])
        self.assertEqual(result["control"]["unverified_references"], [])
        self.assertEqual(result["candidate"]["unverified_references"], [("a", 1, 3)])

    def test_rejects_incomplete_or_unusable_evidence(self):
        for bad in ("", "[1] :1-3 x", "### a\n[2] :1-3 x", "### a\n[1] :3-1 x"):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                self.save(self.new, bad, 7)
                compare(self.old, self.new)

    def targets(self, *rows):
        path = self.new / "targets.jsonl"
        path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
        return path

    def test_unknown_trace_and_prompt_do_not_mean_missing(self):
        targets = self.targets(dict(path="a", line_start=4, line_end=6))
        row, = trace(self.new, targets)["targets"]
        self.assertEqual(row["facts"], "full")
        for stage in ("selected", "read", "verified_inline"):
            self.assertEqual(row[stage], "unknown")

    def test_no_evidence_after_a_completed_read(self):
        targets = self.targets(dict(path="a", line_start=4, line_end=6))
        self.save(self.new, "No evidence was found in the available passages.", 7)
        (self.new / "looked_at.json").write_text(json.dumps([dict(part="a", read=True)]))
        row, = trace(self.new, targets)["targets"]
        self.assertEqual(row["read"], "full")
        self.assertEqual(row["facts"], "none")

    def test_adjacent_fragments_count_once_and_a_failed_one_leaves_a_hole(self):
        targets = self.targets(dict(path="a", line_start=1, line_end=8),
                               dict(path="b", line_start=3, line_end=5),
                               dict(path="c", line_start=1, line_end=1))
        parts = [{"part": "a:6-8", "read": True}, {"part": "a:3-5", "read": True},
                 {"part": "a:1-2", "read": False}, {"part": "b", "read": True}]
        (self.new / "looked_at.json").write_text(json.dumps(parts))
        (self.new / "prompt.md").write_text("See `a:1-8` and `a:3-7`.")
        result = trace(self.new, targets)
        self.assertEqual(result["counts"]["selected"], {"full": 2, "none": 1})
        self.assertEqual(result["counts"]["read"], {"partial": 1, "full": 1, "none": 1})
        self.assertEqual(result["targets"][0]["verified_inline"], "partial")
        self.assertEqual(result["targets"][1]["facts"], "none")
        self.assertEqual(result["targets"][2]["read"], "none")

    def test_unread_gap_between_overlapping_fragments(self):
        targets = self.targets(dict(path="a", line_start=3, line_end=10))
        parts = [{"part": "a:3-6", "read": True}, {"part": "a:5-8", "read": True},
                 {"part": "a:10-12", "read": True}]
        (self.new / "looked_at.json").write_text(json.dumps(parts))
        self.assertEqual(trace(self.new, targets)["targets"][0]["selected"], "partial")
        parts[2]["read"] = "false"
        (self.new / "looked_at.json").write_text(json.dumps(parts))
        with self.assertRaises(ValueError):
            trace(self.new, targets)

    def test_benchmark_tasks_cannot_share_reads_or_claims(self):
        place = dict(path="a", line_start=3, line_end=7, grade="essential")
        targets = self.targets(dict(place, task="x"), dict(place, task="y"))
        rows = [dict(id="x", looked_at=[dict(part="a", read=True)], items=[place], prompt="No refs"),
                dict(id="y", looked_at=[], items=[], prompt="See `a:3-7`")]
        saved = self.new / "results.jsonl"
        saved.write_text("\n".join(json.dumps(row) for row in rows))
        result = trace(saved, targets)
        self.assertEqual(result["counts"]["facts"], {"full": 1, "none": 1})
        self.assertEqual(result["counts"]["verified_inline"], {"none": 2})
        self.assertEqual(trace(saved, targets, "x")["counts"]["read"], {"full": 1})
        with self.assertRaises(ValueError):
            trace(self.new, targets)
        with self.assertRaises(ValueError):
            trace(saved, self.targets(place))
        with self.assertRaises(ValueError):
            trace(saved, targets, "unavailable")
