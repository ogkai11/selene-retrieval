"""Run with python3 -m unittest discover -s eval/coverage."""

import json
import tempfile
import unittest
from pathlib import Path

from compare_surveys import compare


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
