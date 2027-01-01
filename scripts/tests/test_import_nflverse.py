import csv
import gzip
import hashlib
from pathlib import Path
import runpy
import tempfile
import unittest

module = runpy.run_path(str(Path(__file__).resolve().parents[1] / "import-nflverse.py"))
build = module["build"]
release_root = module["RELEASE"]
timestamp = module["timestamp_ms"]


class NflverseTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.release = {"html_url": release_root + "tag/pbp", "tag_name": "pbp", "draft": False,
                        "published_at": "2022-01-01T00:00:00Z", "assets": []}
        self.cutoff = timestamp("2025-01-01T00:00:00Z")
        self.train = self.season(2024)
        self.test = self.season(2025)

    def season(self, year, *, final=True, tie=False, timestamp_year=None, change=None):
        prefix = f"{year}-09-01T17:"
        common = dict(game_id=f"{year}_01_NYJ_BUF", season=year, season_type="REG", play_deleted=0,
                      qtr=1, home_team="BUF", away_team="NYJ", home_score=7 if tie else 0, away_score=7)
        # The away offense scores on this play. Its result and the final cannot be features.
        play = dict(common, play_id=2, time_of_day=prefix + "04:10.001Z", play_type="pass",
                    game_seconds_remaining=3550, posteam="NYJ", defteam="BUF",
                    posteam_score=0, defteam_score=0, score_differential=0, total_home_score=0,
                    total_away_score=6, down=1, ydstogo=10, yardline_100=12,
                    home_timeouts_remaining=3, away_timeouts_remaining=2, home_wp=0.4, wp=0.6)
        play.update(change or {})
        rows = [
            dict(common, play_type="kickoff", play_id=1, time_of_day=prefix + "03:03Z",
                 game_seconds_remaining=3600),
            play, dict(play, play_id=3, play_deleted=1), dict(play, play_id=4, qtr=5),
            dict(common, play_id=5, desc="END GAME" if final else "Halftime",
                 total_home_score=common["home_score"], total_away_score=common["away_score"]),
        ]
        path = self.root / f"play_by_play_{year}.csv.gz"
        with gzip.open(path, "wt", encoding="utf-8", newline="") as stream:
            writer = csv.DictWriter(stream, fieldnames=module["FIELDS"])
            writer.writeheader()
            writer.writerows(rows)
        published = f"{timestamp_year or year}-11-10T00:00:00Z"
        self.release["assets"].append({
            "name": path.name, "state": "uploaded", "size": path.stat().st_size, "id": year,
            "browser_download_url": release_root + "download/pbp/" + path.name,
            "created_at": published, "updated_at": published,
            "digest": "sha256:" + hashlib.sha256(path.read_bytes()).hexdigest(),
        })
        return path

    def test_before_play_context_and_reference_do_not_use_scoring_play_result(self):
        output = build([self.test, self.train], self.release, self.cutoff)
        self.assertEqual(len(output["rows"]), 2)
        row = output["rows"][0]
        self.assertEqual(row["game_id"], "2024_01_NYJ_BUF")
        self.assertEqual(row["observed_at_ms"], timestamp("2024-09-01T17:04:10.001Z"))
        self.assertFalse(row["play"]["home_has_possession"])
        self.assertFalse(row["home_won"])
        self.assertEqual(row["home_score_margin"], 0)
        self.assertEqual(row["nflfastr_home_probability"]["probability"], 0.4)
        self.assertNotIn("completed_at_ms", row)
        self.assertEqual(row["label_available_by_ms"], timestamp("2024-11-10T00:00:00Z"))

    def test_future_release_unknown_finals_and_ties_do_not_enter_training(self):
        late = self.season(2023, timestamp_year=2025)
        pending = self.season(2022, final=False)
        tied = self.season(2021, tie=True)
        output = build([late, pending, tied, self.train, self.test], self.release, self.cutoff)
        counts = output["historical_import"]["counts"]
        for reason in ("training_games_excluded_for_label_timing", "tied_games", "missing_final",
                       "training_games", "holdout_games"):
            self.assertEqual(counts[reason], 1)
        with self.assertRaisesRegex(ValueError, "training release"):
            build([late, self.test], self.release, self.cutoff)

    def test_requires_matching_digest_one_game_copy_and_time_zone(self):
        with self.assertRaisesRegex(ValueError, "duplicate"):
            build([self.train, self.train, self.test], self.release, self.cutoff)
        self.release["assets"][0]["digest"] = "wrong"
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            build([self.train, self.test], self.release, self.cutoff)
        with self.assertRaisesRegex(ValueError, "offset"):
            timestamp("2025-01-01T12:00:00")

    def test_missing_reference_does_not_drop_otherwise_usable_play(self):
        extra = self.season(2026, change={"home_wp": 0.9})
        result = build([self.train, extra], self.release, self.cutoff)
        self.assertIsNone(result["rows"][-1]["nflfastr_home_probability"])
        self.assertEqual(result["historical_import"]["counts"]["plays_without_reference"], 1)

    def test_paper_evaluation_replaces_historical_holdout_and_enforces_cutoff(self):
        paper = {"holdout_start_ms": self.cutoff, "capture_evidence": {"verified_run_ids": ["trial"]},
                 "rows": [{"game_id": "fixture", "kickoff_ms": self.cutoff + 1,
                           "decision_at_ms": self.cutoff + 2, "completed_at_ms": self.cutoff + 3}]}
        result = build([self.train, self.test], self.release, self.cutoff, paper)
        self.assertEqual([r["game_id"] for r in result["rows"]], ["2024_01_NYJ_BUF", "fixture"])
        with self.assertRaisesRegex(ValueError, "same cutoff"):
            build([self.train], self.release, self.cutoff + 1, paper)
        paper["rows"][0]["kickoff_ms"] = 0
        with self.assertRaisesRegex(ValueError, "entirely in the holdout"):
            build([self.train], self.release, self.cutoff, paper)
