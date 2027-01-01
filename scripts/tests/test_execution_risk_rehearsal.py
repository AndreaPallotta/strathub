"""Fixture accounting and source identity for offline execution rehearsals."""

import os
from pathlib import Path
import runpy
import subprocess
import unittest
from unittest.mock import patch


REHEARSAL = runpy.run_path(str(Path(__file__).resolve().parents[1] / "execution-risk-rehearsal.py"))
REVISION = "1" * 40
GOOD = "test first ... ok\ntest second ... ok\ntest result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out;\n"


class ExecutionRiskTests(unittest.TestCase):
    def run_group(self, stdout, code=0):
        with patch.dict(os.environ, {"KALSHI_DEMO_KEY_ID": "fixture", "ODDS_API_KEY": "fixture",
                                      "POLYMARKET_API_KEY": "fixture", "STRATHUB_GIT_REVISION": "other"}), \
             patch("subprocess.run", return_value=subprocess.CompletedProcess([], code, stdout=stdout)) as cargo:
            result = REHEARSAL["run_package"]("strathub-cli", ["first", "second"], REVISION)
            self.assertIn("--exact", cargo.call_args.args[0])
            env = cargo.call_args.kwargs["env"]
            self.assertEqual(env["STRATHUB_GIT_REVISION"], REVISION)
            self.assertTrue(set(env).isdisjoint({"KALSHI_DEMO_KEY_ID", "ODDS_API_KEY", "POLYMARKET_API_KEY"}))
            return result

    def test_named_tests_must_pass_once_in_the_selected_target(self):
        self.assertEqual(self.run_group(GOOD), {"first", "second"})
        self.assertEqual(self.run_group(GOOD.replace("test second", "test another")), {"first"})
        self.assertEqual(self.run_group("test first ... ok\n" + GOOD), {"second"})
        with patch("builtins.print"):
            self.assertFalse(self.run_group(GOOD, 1))
            self.assertFalse(self.run_group(GOOD + GOOD))
            self.assertFalse(self.run_group(GOOD.replace("2 passed", "1 passed")))

    def test_changes_seen_between_packages_cannot_be_undone_by_a_clean_final_check(self):
        run = REHEARSAL["rehearse"]
        clean = (REVISION, False)
        for intermediate in [clean, (REVISION, True), ("2" * 40, False)]:
            groups = set(pkg for _, pkg, _ in REHEARSAL["CHECKS"])
            states = iter([clean, intermediate] + [clean] * (len(groups) - 1))
            with self.subTest(intermediate), patch("builtins.print"), patch.dict(run.__globals__, {
                "source_state": lambda: next(states),
                "run_package": lambda package, tests, revision: set(tests),
            }):
                report = run()
                self.assertEqual(report["status"], "pass" if intermediate == clean else "fail")
                self.assertEqual(report["revision_unchanged"], intermediate[0] == REVISION)
                self.assertEqual(report["working_tree_dirty"], intermediate[1])
                self.assertEqual(len(report["checks"]), len(REHEARSAL["CHECKS"]))
                self.assertFalse(report["production_armed"])
