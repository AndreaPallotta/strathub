import json
import contextlib
from datetime import datetime, timezone
import io
import runpy
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch


SCRIPT = Path(__file__).resolve().parents[1] / "paper-health.py"
health = runpy.run_path(str(SCRIPT))
supervisor = runpy.run_path(str(SCRIPT.parents[0] / "supervise-paper.py"))
NOW = 1_800_000_000_000


def stamp(ms):
    return datetime.fromtimestamp(ms / 1000, timezone.utc).isoformat()


def healthy_status(**overrides):
    status = {
        "phase": "running", "heartbeat_at": stamp(NOW - 1_000),
        "run_id": "paper-" + "1" * 32, "child_pid": 123, "timeline_bytes": 500,
        "last_timeline_at_ms": NOW - 5_000,
        "market_data": {"subscribed_games": 0, "idle_discovery_silence_ms": 10_000,
                         "idle_discovery_outage": False, "input_outage": False},
        "feeds": {"kalshi": {"status": "fresh", "last_event_at_ms": NOW - 5_000,
                               "silence_ms": 5_000, "stale": False}},
        "strategies": [{"name": "mean_reversion_mm", "enabled": False, "status": "disabled"}],
        "restart_attempts": 2, "disk_bytes": {"total": 100_000, "used": 50_000, "free": 50_000},
    }
    status.update(overrides)
    return status


class PaperHealthTests(unittest.TestCase):
    def test_healthy_quiet_period_reports_state_without_outage(self):
        status = healthy_status(service={"lifecycle": "running", "revision": "a" * 40,
                                         "binary_sha256": "b" * 64,
                                         "deadline_at_ms": NOW + 10_000,
                                         "child_health": "running", "resume_attempts": 2})
        report = health["evaluate"](status, NOW, process_alive=True,
                                     min_free_bytes=1, min_free_percent=1)
        self.assertTrue(report["healthy"])
        self.assertEqual(report["alerts"], [])
        self.assertEqual(report["last_successful_discovery_age_ms"], 10_000)
        self.assertEqual(report["disabled_strategies"], ["mean_reversion_mm"])
        self.assertEqual(report["pinned_revision"], "a" * 40)
        self.assertEqual(report["pinned_digest"], "b" * 64)
        self.assertEqual(report["original_deadline_at_ms"], NOW + 10_000)
        self.assertEqual(report["resume_attempts"], 2)

    def test_missing_and_stale_status_are_distinct(self):
        missing = health["evaluate"](None, NOW)
        self.assertEqual(missing["alerts"], ["status_missing"])
        stale = health["evaluate"](healthy_status(heartbeat_at=stamp(NOW - 60_000)), NOW,
                                    process_alive=True)
        self.assertIn("supervisor_heartbeat_stale", stale["alerts"])

    def test_dead_child_and_stalled_capture_are_reported(self):
        status = healthy_status(last_timeline_at_ms=NOW - 300_000)
        report = health["evaluate"](status, NOW, process_alive=False)
        self.assertIn("child_process_dead", report["alerts"])
        self.assertIn("capture_stalled", report["alerts"])

    def test_disconnected_feed_and_low_disk_are_reported(self):
        status = healthy_status(
            feeds={"polymarket": {"status": "disconnected", "last_event_at_ms": NOW - 200_000}},
            disk_bytes={"total": 100_000, "used": 99_000, "free": 1_000},
        )
        report = health["evaluate"](status, NOW, process_alive=True,
                                     min_free_bytes=2_000, min_free_percent=10)
        self.assertIn("feed_outage", report["alerts"])
        self.assertIn("disk_pressure", report["alerts"])
        self.assertEqual(report["stale_feeds"], ["polymarket"])

    def test_failed_final_validation_and_unreachable_host_are_reported(self):
        failed = health["evaluate"](healthy_status(phase="failed"), NOW)
        self.assertIn("final_validation_failed", failed["alerts"])
        interrupted = health["evaluate"](healthy_status(service={"lifecycle": "interrupted"}), NOW)
        self.assertIn("capture_interrupted", interrupted["alerts"])
        missing_host = health["evaluate"](None, NOW, source_error="host_heartbeat_missing")
        self.assertEqual(missing_host["alerts"], ["host_heartbeat_missing"])

    def test_idle_discovery_outage_is_not_hidden_by_a_recent_supervisor_heartbeat(self):
        status = healthy_status(market_data={"subscribed_games": 0,
            "idle_discovery_silence_ms": 200_000, "idle_discovery_outage": True})
        report = health["evaluate"](status, NOW, process_alive=True)
        self.assertIn("feed_outage", report["alerts"])

    def test_alerts_deduplicate_recover_and_track_timeline_growth(self):
        with tempfile.TemporaryDirectory() as temp:
            state = Path(temp) / "state.json"
            sent = []
            def deliver(_url, kind, code):
                sent.append((kind, code))
            with patch.dict(health["_transitions"].__globals__, {"_deliver": deliver}):
                first = health["_transitions"]({"disk_pressure"}, state, "https://private.invalid/hook", "run", 100)
                second = health["_transitions"]({"disk_pressure"}, state, "https://private.invalid/hook", "run", 125)
                recovered = health["_transitions"](set(), state, "https://private.invalid/hook", "run", 140)
            self.assertEqual(first["raised"], ["disk_pressure"])
            self.assertEqual(second["raised"], [])
            self.assertEqual(second["timeline_growth_bytes"], 25)
            self.assertEqual(recovered["recovered"], ["disk_pressure"])
            self.assertEqual(sent, [("alert", "disk_pressure"), ("recovery", "disk_pressure")])

    def test_webhook_payload_contains_only_redacted_alert_fields(self):
        seen = []

        class Response:
            status = 200
            def __enter__(self):
                return self
            def __exit__(self, *_args):
                return False

        def opener(request, timeout):
            seen.append((json.loads(request.data), request.full_url, timeout))
            return Response()

        health["_deliver"]("https://private.invalid/hook-secret", "alert", "disk_pressure", opener)
        payload, url, timeout = seen[0]
        self.assertEqual(payload["code"], "disk_pressure")
        self.assertNotIn("hook-secret", json.dumps(payload))
        self.assertNotIn("market_id", json.dumps(payload))
        self.assertEqual(url, "https://private.invalid/hook-secret")
        self.assertEqual(timeout, 10)

    def test_failed_delivery_remains_pending_for_retry(self):
        with tempfile.TemporaryDirectory() as temp:
            state = Path(temp) / "state.json"
            def fail(_url, _kind, _code):
                raise OSError("hidden endpoint details")
            with patch.dict(health["_transitions"].__globals__, {"_deliver": fail}):
                first = health["_transitions"]({"feed_outage"}, state, "https://private.invalid/hook", "run", 10)
                second = health["_transitions"]({"feed_outage"}, state, "https://private.invalid/hook", "run", 20)
            self.assertEqual(first["delivery_failed"], ["feed_outage"])
            self.assertEqual(second["delivery_failed"], ["feed_outage"])
            self.assertEqual(second["raised"], ["feed_outage"])

    def test_supervisor_service_contract_and_validation_phase_do_not_alert_on_old_feeds(self):
        service = {
            "lifecycle": "running", "revision": "a" * 40,
            "binary_sha256": "b" * 64, "deadline_at_ms": NOW + 10_000,
            "child_health": "running", "resume_attempts": 1,
        }
        report = health["evaluate"](healthy_status(service=service), NOW,
                                     min_free_bytes=1, min_free_percent=0)
        self.assertEqual(report["pinned_revision"], "a" * 40)
        self.assertEqual(report["pinned_digest"], "b" * 64)
        self.assertEqual(report["original_deadline_at_ms"], NOW + 10_000)
        self.assertEqual(report["resume_attempts"], 1)

        validating = healthy_status(
            phase="validating", heartbeat_at=stamp(NOW - 1_000),
            validation_heartbeat_at_ms=NOW - 1_000,
            last_timeline_at_ms=NOW - 600_000,
            feeds={"kalshi": {"status": "stale", "last_event_at_ms": NOW - 600_000,
                               "stale": True}},
            service={**service, "child_health": "not_running"},
        )
        report = health["evaluate"](validating, NOW, min_free_bytes=1, min_free_percent=0)
        self.assertEqual(report["phase"], "validating")
        self.assertEqual(report["alerts"], [])

    def test_actual_supervisor_publish_status_is_consumed_during_validation(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            runner = object.__new__(supervisor["_Supervisor"])
            runner.args = type("Args", (), {
                "service_mode": True, "run_dir": root, "max_restarts": 3})()
            runner.bundle = root / "capture.bundle"
            runner.trial_verified = False
            runner.trial = {
                "lifecycle": "running", "revision": "c" * 40,
                "binary_sha256": "d" * 64, "run_id": "paper-" + "e" * 32,
                "deadline_at_ms": NOW + 30_000, "resume_attempts": 1,
            }
            runner.binary_revision = "c" * 40
            runner.binary_digest = "d" * 64
            runner.storage = {"status": "ok"}
            runner.timeline = type("Timeline", (), {
                "run_id": "paper-" + "e" * 32, "last_at_ms": NOW - 600_000,
                "offset": 100, "strategies": {}, "gaps": {},
                "refresh": lambda self: None,
                "feed_status": lambda self, _observed: {
                    "subscribed_games": 1, "book_outage": True,
                    "input_outage": True, "book_silence_ms": 600_000},
                "feed_rows": lambda self, _observed: {
                    "kalshi": {"status": "stale", "last_event_at_ms": NOW - 600_000}},
            })()
            runner.state = {"child_pid": None}
            now = int(datetime.now(timezone.utc).timestamp() * 1000)
            runner.timeline.last_at_ms = now - 600_000
            runner.timeline.run_id = "paper-" + "e" * 32
            runner.publish("validating", validation_task="audit")
            actual_status = json.loads((root / "status.json").read_text())
            report = health["evaluate"](actual_status, now, min_free_bytes=1,
                                         min_free_percent=0)
            self.assertEqual(report["phase"], "validating")
            self.assertEqual(report["pinned_revision"], "c" * 40)
            self.assertEqual(report["pinned_digest"], "d" * 64)
            self.assertEqual(report["alerts"], [])

    def test_interrupted_and_failed_service_exits_are_alerted(self):
        interrupted = health["evaluate"](
            healthy_status(phase="interrupted", service={"lifecycle": "interrupted"}), NOW)
        failed = health["evaluate"](
            healthy_status(phase="failed", service={"lifecycle": "failed"}), NOW)
        self.assertIn("capture_interrupted", interrupted["alerts"])
        self.assertIn("final_validation_failed", failed["alerts"])

    def test_stalled_validation_is_detected_from_validation_heartbeat(self):
        status = healthy_status(
            phase="validating", heartbeat_at=stamp(NOW - 1_000),
            validation_heartbeat_at_ms=NOW - 60_000,
            service={"lifecycle": "running", "child_health": "validating"},
        )
        report = health["evaluate"](status, NOW)
        self.assertIn("validation_stalled", report["alerts"])

    def test_unknown_venue_row_is_ignored_but_real_stale_feed_alerts(self):
        status = healthy_status(
            market_data={"subscribed_games": 1, "book_outage": False,
                         "input_outage": False},
            feeds={
                "kalshi": {"status": "unknown", "last_event_at_ms": None,
                           "silence_ms": None, "stale": None},
                "polymarket": {"status": "stale", "last_event_at_ms": NOW - 600_000,
                               "silence_ms": 600_000, "stale": True},
                "unsupported_secret_venue": {"status": "stale", "stale": True},
            },
        )
        report = health["evaluate"](status, NOW, min_free_bytes=1, min_free_percent=0)
        self.assertEqual(report["stale_feeds"], ["polymarket"])
        self.assertFalse(report["feeds"]["kalshi"]["stale"])
        self.assertIn("feed_outage", report["alerts"])
        self.assertNotIn("unsupported_secret_venue", json.dumps(report))

    def test_malformed_status_values_cannot_leak_strings_or_crash_numeric_checks(self):
        status = healthy_status(
            phase="secret-webhook-token", run_id="private-token-value",
            service={"lifecycle": {"token": "do-not-print"}, "revision": "private-key"},
            feeds={"kalshi": {"status": "private-webhook-url", "silence_ms": -1}},
            strategies=[{"name": "private-api-key", "enabled": "yes",
                         "status": "private-webhook-url"}],
            disk_bytes={"free": 10**500, "total": 1},
        )
        report = health["evaluate"](status, NOW)
        rendered = json.dumps(report)
        self.assertIn("status_invalid", report["alerts"])
        self.assertEqual(report["phase"], "unknown")
        for secret in ("secret-webhook-token", "private-token-value", "private-key",
                       "private-api-key", "private-webhook-url", "do-not-print"):
            self.assertNotIn(secret, rendered)
        missing = health["evaluate"](None, NOW, source_error="private-source-token")
        self.assertEqual(missing["alerts"], ["status_invalid"])
        self.assertNotIn("private-source-token", json.dumps(missing))

    def test_unavailable_status_does_not_recover_unrelated_active_alerts(self):
        with tempfile.TemporaryDirectory() as temp:
            state = Path(temp) / "state.json"
            health["_transitions"]({"disk_pressure"}, state, None, "run", 10)
            transition = health["_transitions"](
                {"host_heartbeat_missing"}, state, None, "run", None,
                source_available=False)
            self.assertEqual(transition["recovered"], [])
            self.assertEqual(transition["raised"], ["host_heartbeat_missing"])


    def test_remote_ssh_timeout_is_a_missing_host_heartbeat(self):
        with patch("subprocess.run", side_effect=health["subprocess"].TimeoutExpired("ssh", 1)):
            status, error = health["_read_remote"]("paper@example", "/run/status.json", 1)
        self.assertIsNone(status)
        self.assertEqual(error, "host_heartbeat_missing")

    def test_remote_ssh_rejects_option_like_hosts_and_uses_option_terminator(self):
        status, error = health["_read_remote"]("-oProxyCommand=bad", "/run/status.json", 1)
        self.assertIsNone(status)
        self.assertEqual(error, "status_invalid")
        with patch("subprocess.run", return_value=type("Result", (), {
                "returncode": 0, "stdout": "{}"})()) as run:
            health["_read_remote"]("paper@example", "/run/status.json", 1)
        self.assertEqual(run.call_args.args[0][3], "--")

    def test_webhook_state_discards_unknown_codes_before_delivery(self):
        with tempfile.TemporaryDirectory() as temp:
            state = Path(temp) / "state.json"
            state.write_text(json.dumps({"active_alerts": ["private-webhook-token"]}))
            loaded = health["_read_state"](state)
        self.assertEqual(loaded["active_alerts"], set())

    def test_state_file_cannot_replace_status_file(self):
        with tempfile.TemporaryDirectory() as temp:
            status = Path(temp) / "status.json"
            status.write_text(json.dumps(healthy_status()))
            with contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as exited:
                    health["main"](["--status", str(status), "--state-file", str(status)])
            self.assertEqual(exited.exception.code, 2)
            self.assertEqual(json.loads(status.read_text())["phase"], "running")


if __name__ == "__main__":
    unittest.main()
