import json
import runpy
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch


mod = runpy.run_path(str(Path(__file__).resolve().parents[1] / "supervise-paper.py"))


class SupervisorTests(unittest.TestCase):
    def test_idle_slate_and_running_heartbeat_during_outage(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "timeline.jsonl"
            timeline = mod["_Timeline"](path)
            self.assertIsNone(timeline.feed_status(100_000)["book_silence_ms"])
            def append(**row):
                with path.open("a") as stream:
                    stream.write(json.dumps(row) + "\n")
                timeline.refresh()
            append(type="markets_updated", pairs=[{}], received_at_ms=100)
            append(type="market", event={"kind": "order_book_snapshot", "timestamp_ms": 550},
                   received_at_ms=600)
            append(type="feed_health", received_at_ms=126_000)
            for source in (100, 131_000):
                append(type="market", event={"kind": "order_book_snapshot", "timestamp_ms": source},
                       received_at_ms=128_000)
            append(type="markets_updated", pairs=[{}, {}], received_at_ms=130_000)
            self.assertTrue(timeline.feed_status(130_000)["book_outage"])
            self.assertEqual(timeline.feed_status(130_000)["last_book_at_ms"], 600)
            append(type="market", event={"kind": "order_book_snapshot", "timestamp_ms": 131_000},
                   received_at_ms=131_000)
            self.assertFalse(timeline.feed_status(131_010)["book_outage"])
            append(type="markets_updated", pairs=[], received_at_ms=132_000)
            self.assertIsNone(timeline.feed_status(300_000)["book_silence_ms"])

    def test_idle_coverage_requires_a_successful_scan_time_not_a_recent_heartbeat(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "timeline.jsonl"
            path.with_name("manifest.json").write_text(json.dumps({
                "run_id": "example", "started_at_ms": 0, "max_quote_age_ms": 1000,
                "markets": {"pairs": [], "rolling": {"sports": ["nfl", "nba"]}},
            }))
            timeline = mod["_Timeline"](path)
            def scan(stamp, received, failed):
                with path.open("a") as stream:
                    stream.write(json.dumps({"type": "activity", "received_at_ms": received, "sample": {
                        "status": "no_eligible_games", "discovery_checked_at_ms": stamp,
                        "unavailable_leagues": failed,
                    }}) + "\n")
                timeline.refresh()
            scan(100, 101, [])
            scan(100, 126_000, [])
            self.assertTrue(timeline.feed_status(126_000)["idle_discovery_outage"])
            scan(127_000, 127_000, ["nfl", "nba"])
            self.assertTrue(timeline.feed_status(127_000)["input_outage"])
            scan(128_000, 128_001, ["nba"])
            self.assertFalse(timeline.feed_status(128_010)["input_outage"])
            self.assertEqual(timeline.run_id, "example")

    def test_recording_and_replay_alone_are_not_feed_evidence(self):
        with tempfile.TemporaryDirectory() as temp:
            args = SimpleNamespace(run_dir=Path(temp), port=18766, binary="strathub",
                                   require_complete_coverage=True, rehearse_restart=True,
                                   duration_minutes=2880)
            for data, complete, phase in (
                ("covered", True, "finished"),
                ("input_outages", True, "coverage_failed"),
                (None, True, "coverage_failed"),
                ("covered", False, "restart_failed"),
            ):
                with self.subTest(data=data, phase=phase):
                    runner = mod["_Supervisor"](args)
                    runner.timeline.run_id = "example"
                    audit = {"run_id": "example", "recording_coverage": {"status": "covered"},
                             "market_data_coverage": {"status": data},
                             "restart_count": 1, "completed_48h_with_restart": complete}
                    reports = [SimpleNamespace(returncode=0, stdout=json.dumps(report))
                               for report in (audit, {"run_id": "example", "verified": True})]
                    with patch("subprocess.run", side_effect=reports):
                        self.assertEqual(runner.validate(None), int(phase != "finished"))
                    self.assertEqual(runner.state["phase"], phase)
            reports = [SimpleNamespace(returncode=0, stdout=json.dumps(report))
                       for report in (audit, {"run_id": "different", "verified": True})]
            with patch("subprocess.run", side_effect=reports):
                self.assertEqual(runner.validate(None), 1)
            self.assertFalse(runner.state["replay"]["passed"])
