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
            append(type="market", event={"kind": "order_book_snapshot"}, received_at_ms=600)
            append(type="feed_health", received_at_ms=126_000)
            append(type="markets_updated", pairs=[{}, {}], received_at_ms=130_000)
            self.assertTrue(timeline.feed_status(130_000)["book_outage"])
            append(type="market", event={"kind": "order_book_snapshot"}, received_at_ms=131_000)
            self.assertFalse(timeline.feed_status(131_010)["book_outage"])
            append(type="markets_updated", pairs=[], received_at_ms=132_000)
            self.assertIsNone(timeline.feed_status(300_000)["book_silence_ms"])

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
                    audit = {"recording_coverage": {"status": "covered"},
                             "market_data_coverage": {"status": data},
                             "restart_count": 1, "completed_48h_with_restart": complete}
                    reports = [SimpleNamespace(returncode=0, stdout=json.dumps(report))
                               for report in (audit, {"verified": True})]
                    with patch("subprocess.run", side_effect=reports):
                        self.assertEqual(runner.validate(None), int(phase != "finished"))
                    self.assertEqual(runner.state["phase"], phase)
