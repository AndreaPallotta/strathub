import json
import os
import runpy
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch


mod = runpy.run_path(str(Path(__file__).resolve().parents[1] / "supervise-paper.py"))


class SupervisorTests(unittest.TestCase):
    def test_publish_heartbeats_preserve_timeline_state_without_new_rows(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            run_id = "paper-" + "1" * 32
            revision = "a" * 40
            bundle = root / "capture.ndjson.gz.bundle"
            bundle.mkdir()
            manifest = {
                "run_id": run_id, "started_at_ms": 1000, "duration_ms": 172_800_000,
                "git_revision": revision, "max_quote_age_ms": 5000,
                "markets": {"type": "sports", "pairs": [],
                            "rolling": {"sports": ["ncaa_hockey"]}},
            }
            (bundle / "manifest.json").write_text(json.dumps(manifest))
            received = time.time_ns() // 1_000_000
            rows = [
                {"type": "markets_updated", "pairs": [
                    {"kalshi_market_id": "only-kalshi", "sport": "ncaa_hockey"}
                ], "received_at_ms": received},
                {"type": "market", "received_at_ms": received,
                 "event": {"kind": "order_book_snapshot", "venue": "kalshi",
                           "timestamp_ms": received}},
                {"type": "activity", "received_at_ms": received, "sample": {
                    "status": "disabled", "strategies": {
                        "mean_reversion_mm": {"status": "disabled"}}}},
            ]
            (bundle / "timeline.jsonl").write_text("".join(json.dumps(row) + "\n" for row in rows))
            args = SimpleNamespace(
                run_dir=root, port=18766, service_mode=True, min_free_bytes=1,
                duration_minutes=2880, max_restarts=3, dashboard_dir=None,
                require_complete_coverage=True,
            )
            runner = mod["_Supervisor"](args)
            runner.trial_verified = True
            runner.trial = {
                "lifecycle": "running", "revision": revision, "binary_sha256": "b" * 64,
                "run_id": run_id, "started_at_ms": 1000,
                "deadline_at_ms": 172_801_000, "resume_attempts": 0,
            }
            runner.binary_revision = revision
            runner.binary_digest = "b" * 64
            runner.publish("running", child_pid=321)
            first = json.loads((root / "status.json").read_text())
            time.sleep(0.02)
            runner.publish("running", child_pid=321)
            second = json.loads((root / "status.json").read_text())
            self.assertEqual(first["market_data"]["subscribed_games"], 1)
            self.assertEqual(second["market_data"]["subscribed_games"], 1)
            self.assertEqual(first["market_data"]["last_book_at_ms"], received)
            self.assertEqual(second["market_data"]["last_book_at_ms"], received)
            self.assertGreater(second["market_data"]["book_silence_ms"],
                               first["market_data"]["book_silence_ms"])
            self.assertFalse(second["strategies"]["mean_reversion_mm"]["enabled"])
            self.assertEqual(second["feeds"]["kalshi"]["last_event_at_ms"], received)

    def test_status_feeds_follow_active_venues_freshness_gaps_and_idle_rotation(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "timeline.jsonl"
            path.with_name("manifest.json").write_text(json.dumps({
                "run_id": "paper-" + "0" * 32, "started_at_ms": 1,
                "duration_ms": 100_000, "max_quote_age_ms": 5000,
                "markets": {"type": "sports", "pairs": [
                    {"kalshi_market_id": "kalshi-only", "sport": "ncaa_hockey"}
                ], "rolling": {"sports": ["ncaa_hockey"]}},
            }))
            timeline = mod["_Timeline"](path)

            def append(row):
                with path.open("a") as stream:
                    stream.write(json.dumps(row) + "\n")
                timeline.refresh()

            append({"type": "market", "received_at_ms": 10_000,
                    "event": {"kind": "order_book_snapshot", "venue": "kalshi",
                              "timestamp_ms": 0}})
            rows = timeline.feed_rows(10_000)
            self.assertEqual(rows["kalshi"]["status"], "stale")
            self.assertNotIn("polymarket", rows)
            self.assertIsNone(timeline.last_book_at_ms)

            append({"type": "gap", "source": "espn_ncaa_hockey:2027-01-01",
                    "received_at_ms": 10_100})
            append({"type": "gap", "source": "discovery_ncaahockey",
                    "received_at_ms": 10_200})
            rows = timeline.feed_rows(10_200)
            self.assertEqual(rows["scoreboard"]["status"], "gap")
            self.assertEqual(timeline.gaps["discovery_ncaahockey"], 1)

            append({"type": "markets_updated", "pairs": [], "received_at_ms": 10_300})
            self.assertNotIn("kalshi", timeline.feed_rows(10_300))
            self.assertIn("scoreboard", timeline.feed_rows(10_300))
            append({"type": "markets_updated", "pairs": [
                {"kalshi_market_id": "kalshi-new", "polymarket_market_id": "poly-new"}
            ], "received_at_ms": 10_400})
            self.assertEqual(timeline.feed_rows(10_400)["kalshi"]["status"], "unknown")
            append({"type": "gap", "source": "polymarket_connect", "received_at_ms": 10_500})
            self.assertEqual(timeline.feed_rows(10_500)["polymarket"]["status"], "gap")
            append({"type": "market", "received_at_ms": 10_600,
                    "event": {"kind": "order_book_snapshot", "venue": "polymarket",
                              "timestamp_ms": 10_600}})
            self.assertEqual(timeline.feed_rows(10_600)["polymarket"]["status"], "fresh")

    def test_active_venue_without_first_event_becomes_stale_after_timeout(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "timeline.jsonl"
            path.with_name("manifest.json").write_text(json.dumps({
                "run_id": "paper-" + "0" * 32, "started_at_ms": 1000,
                "duration_ms": 200_000, "max_quote_age_ms": 5000,
                "markets": {"type": "sports", "pairs": [{
                    "kalshi_market_id": "kalshi-active",
                    "polymarket_market_id": "poly-active",
                }], "rolling": {"sports": ["ncaa_hockey"]}},
            }))
            timeline = mod["_Timeline"](path)
            with path.open("w") as stream:
                stream.write(json.dumps({
                    "type": "market", "received_at_ms": 126_001,
                    "event": {"kind": "order_book_snapshot", "venue": "kalshi",
                              "timestamp_ms": 126_001},
                }) + "\n")
            timeline.refresh()
            rows = timeline.feed_rows(126_001)
            self.assertEqual(rows["kalshi"]["status"], "fresh")
            self.assertEqual(rows["polymarket"]["status"], "stale")
            self.assertIsNone(rows["polymarket"]["last_event_at_ms"])
            self.assertEqual(rows["polymarket"]["silence_ms"], 125_001)

            with path.open("a") as stream:
                stream.write(json.dumps({
                    "type": "markets_updated", "received_at_ms": 126_002,
                    "pairs": [{"kalshi_market_id": "kalshi-active"}],
                }) + "\n")
            timeline.refresh()
            self.assertNotIn("polymarket", timeline.feed_rows(126_002))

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
                "run_id": "paper-" + "0" * 32, "started_at_ms": 0, "duration_ms": 60_000,
                "max_quote_age_ms": 1000,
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
            self.assertEqual(timeline.run_id, "paper-" + "0" * 32)

    def test_recording_and_replay_alone_are_not_feed_evidence(self):
        with tempfile.TemporaryDirectory() as temp:
            args = SimpleNamespace(run_dir=Path(temp), port=18766, binary="strathub",
                                   require_complete_coverage=True, rehearse_restart=True,
                                   duration_minutes=2880, service_mode=False, min_free_bytes=0,
                                   dashboard_dir=None, max_restarts=3)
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


class ServiceLifecycleTests(unittest.TestCase):
    revision = "b" * 40

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.release = self.root / "release"
        self.release.mkdir()
        (self.release / "REVISION").write_text(self.revision + "\n", encoding="ascii")
        self.binary = self.release / "strathub"
        self.binary.write_text(self.fake_cli(), encoding="utf-8")
        self.binary.chmod(0o755)
        self.run_dir = self.root / "trial"

    @staticmethod
    def fake_cli():
        return r'''#!/usr/bin/env python3
import json, os, signal, sys, time
from pathlib import Path
args=sys.argv[1:]
release=Path(__file__).parent
if args == ["--version"]:
    print("strathub 3.0.0-test")
    raise SystemExit(0)
mode=args[0]
if mode == "shadow":
    capture=Path(args[args.index("--record-to")+1])
    bundle=Path(str(capture)+".bundle")
    bundle.mkdir()
    (bundle/"writer.lock").touch()
    capture.touch()
    duration=int(args[args.index("--duration-minutes")+1])*60_000
    run_id="paper-"+"1"*32
    manifest={"schema_version":2,"run_id":run_id,"engine_version":"3.0.0-test",
              "git_revision":(release/"REVISION").read_text().strip(),
              "started_at_ms":int(time.time()*1000),"duration_ms":duration,
              "max_quote_age_ms":5000,"markets":{"type":"sports","pairs":[],
              "rolling":{"sports":["nfl"]}},"sportsbook_prior":False}
    (bundle/"manifest.json").write_text(json.dumps(manifest))
elif mode == "resume-shadow":
    bundle=Path(args[1])
    manifest=json.loads((bundle/"manifest.json").read_text())
    run_id=manifest["run_id"]
    duration=manifest["duration_ms"]
    with (bundle/"timeline.jsonl").open("a") as stream:
        stream.write(json.dumps({"type":"restart","received_at_ms":int(time.time()*1000)})+"\n")
else:
    bundle=Path(args[-1])
    manifest=json.loads((bundle/"manifest.json").read_text())
    run_id=manifest["run_id"]
    if mode == "audit-run":
        if (bundle.parent/"slow-audit").exists():
            time.sleep(2.6)
        status="input_outages" if (bundle.parent/"coverage-fail").exists() else "covered"
        print(json.dumps({"run_id":run_id,"recording_coverage":{"status":status},
                          "market_data_coverage":{"status":status},"restart_count":1,
                          "completed_48h_with_restart":True}))
    elif mode == "replay-run":
        print(json.dumps({"run_id":run_id,"verified":True}))
    raise SystemExit(0)
timeline=bundle/"timeline.jsonl"
timeline.touch(exist_ok=True)
if mode == "shadow":
    with timeline.open("a") as stream:
        stream.write(json.dumps({"type":"feed_health","received_at_ms":int(time.time()*1000)})+"\n")
if (release/"always-crash").exists():
    raise SystemExit(17)
if mode == "shadow" and (release/"crash-once").exists() and not (release/"crashed").exists():
    (release/"crashed").touch()
    raise SystemExit(17)
print(("Starting" if mode == "shadow" else "Resuming")+
      " local paper shadow run "+run_id+" on test.", flush=True)
def append(kind):
    with timeline.open("a") as stream:
        stream.write(json.dumps({"type":kind,"received_at_ms":int(time.time()*1000)})+"\n")
        stream.flush(); os.fsync(stream.fileno())
def checkpoint(_signum, _frame):
    append("feed_health")
    raise SystemExit(0)
def finish(_signum, _frame):
    append("feed_health")
    (bundle/"summary.json").write_text(json.dumps({"status":"interrupted"}))
    raise SystemExit(0)
signal.signal(signal.SIGUSR1, checkpoint)
signal.signal(signal.SIGINT, finish)
(bundle.parent/"fake-child-ready").touch()
print("Paper service checkpoint ready.", flush=True)
while True:
    time.sleep(0.05)
'''

    def command(self, duration=10, max_restarts=3):
        script = Path(__file__).resolve().parents[1] / "supervise-paper.py"
        return [sys.executable, str(script), "--binary", str(self.binary),
                "--run-dir", str(self.run_dir), "--duration-minutes", str(duration),
                "--port", "18766", "--max-restarts", str(max_restarts),
                "--min-free-bytes", "1", "--service-mode", "--require-complete-coverage"]

    def start(self, duration=10, max_restarts=3):
        return subprocess.Popen(self.command(duration, max_restarts),
                                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                stderr=subprocess.PIPE, text=True)

    def status(self):
        path = self.run_dir / "status.json"
        return json.loads(path.read_text(encoding="utf-8")) if path.exists() else {}

    def wait_for(self, condition, process=None, timeout=5):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            value = condition()
            if value:
                return value
            if process is not None and process.poll() is not None:
                error = process.stderr.read() if process.stderr else ""
                self.fail(f"service exited early with {process.returncode}: {error}")
            time.sleep(0.02)
        self.fail("timed out waiting for service state")

    @staticmethod
    def finish(process, timeout=5):
        code = process.wait(timeout=timeout)
        if process.stderr:
            process.stderr.close()
        return code

    def test_shutdown_checkpoints_and_operator_end_resumes_same_run(self):
        first = self.start()
        running = self.wait_for(lambda: self.status().get("service", {}).get("child_health") == "running",
                                first)
        first.send_signal(signal.SIGTERM)
        self.assertEqual(self.finish(first), 0)
        state = json.loads((self.run_dir / "trial-state.json").read_text())
        deadline = state["deadline_at_ms"]
        run_id = state["run_id"]
        self.assertEqual(self.status()["phase"], "interrupted")
        self.assertFalse((self.run_dir / "capture.ndjson.gz.bundle/summary.json").exists())

        resumed = self.start()
        self.wait_for(lambda: (self.status().get("service", {}).get("resume_attempts") == 1
                               and self.status().get("service", {}).get("child_health") == "running"),
                      resumed)
        resumed.send_signal(signal.SIGUSR1)
        self.assertEqual(self.finish(resumed, timeout=8), 0)
        state = json.loads((self.run_dir / "trial-state.json").read_text())
        status = self.status()
        self.assertEqual(state["run_id"], run_id)
        self.assertEqual(state["deadline_at_ms"], deadline)
        self.assertEqual(state["resume_attempts"], 1)
        self.assertEqual(state["lifecycle"], "operator_stopped")
        self.assertEqual(status["phase"], "finished")
        self.assertTrue(status["audit"]["passed"])
        terminal = self.start()
        self.assertEqual(self.finish(terminal, timeout=3), 0)
        self.assertEqual(state["launch_count"], 2)

    def test_child_crash_retries_are_durable_and_bounded(self):
        (self.release / "always-crash").touch()
        service = self.start(max_restarts=2)
        self.assertEqual(self.finish(service), 1)
        state = json.loads((self.run_dir / "trial-state.json").read_text())
        self.assertEqual(state["resume_attempts"], 2)
        self.assertEqual(state["launch_count"], 3)
        self.assertEqual(state["lifecycle"], "failed")
        terminal = self.start(max_restarts=2)
        self.assertEqual(self.finish(terminal, timeout=3), 0)
        self.assertEqual(json.loads((self.run_dir / "trial-state.json").read_text())["launch_count"], 3)

    def test_operator_end_during_restart_backoff_finalizes_same_run(self):
        (self.release / "crash-once").touch()
        service = self.start()
        self.wait_for(lambda: self.status().get("phase") == "restarting", service)
        service.send_signal(signal.SIGUSR1)
        self.assertEqual(self.finish(service), 0)
        state = json.loads((self.run_dir / "trial-state.json").read_text())
        self.assertEqual(state["lifecycle"], "operator_stopped")
        self.assertEqual(state["resume_attempts"], 1)
        self.assertTrue((self.run_dir / "capture.ndjson.gz.bundle/summary.json").is_file())

    def test_supervisor_crash_keeps_writer_lock_until_child_is_stopped(self):
        service = self.start()
        child_pid = self.wait_for(lambda: self.status().get("child_pid"), service)
        self.wait_for(lambda: (self.run_dir / "fake-child-ready").exists(), service)
        service.kill()
        self.assertEqual(service.wait(timeout=3), -signal.SIGKILL)
        if service.stderr:
            service.stderr.close()
        time.sleep(0.1)
        os.kill(child_pid, 0)
        duplicate = subprocess.run(self.command(), stdin=subprocess.DEVNULL,
                                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                                   text=True, timeout=3)
        try:
            self.assertEqual(duplicate.returncode, 1)
            self.assertIn("owns this run directory", duplicate.stderr)
        finally:
            pass
        os.killpg(child_pid, signal.SIGTERM)
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            try:
                os.kill(child_pid, 0)
            except ProcessLookupError:
                break
            time.sleep(0.02)
        resumed = self.start()
        self.wait_for(lambda: (self.status().get("service", {}).get("child_health") == "running"
                               and self.status().get("service", {}).get("resume_attempts") == 1),
                      resumed)
        resumed.send_signal(signal.SIGTERM)
        self.assertEqual(self.finish(resumed), 0)

    def test_coverage_failure_is_terminal_and_preserves_reports(self):
        self.run_dir.mkdir(parents=True)
        (self.run_dir / "coverage-fail").touch()
        service = self.start()
        self.wait_for(lambda: self.status().get("service", {}).get("child_health") == "running", service)
        service.send_signal(signal.SIGUSR1)
        self.assertEqual(self.finish(service), 1)
        status_path = self.run_dir / "status.json"
        saved_status = status_path.read_bytes()
        state = json.loads((self.run_dir / "trial-state.json").read_text())
        self.assertEqual(state["lifecycle"], "failed")
        self.assertEqual(state["terminal_reason"], "coverage_failed")
        self.assertEqual(self.status()["phase"], "coverage_failed")
        terminal = self.start()
        self.assertEqual(self.finish(terminal), 0)
        self.assertEqual(status_path.read_bytes(), saved_status)

    def test_validation_heartbeat_advances_while_audit_runs(self):
        service = self.start()
        self.wait_for(lambda: self.status().get("service", {}).get("child_health") == "running", service)
        (self.run_dir / "slow-audit").touch()
        service.send_signal(signal.SIGUSR1)
        def current_heartbeat():
            status = self.status()
            return status if status.get("validation_heartbeat_at_ms") else False

        first = self.wait_for(current_heartbeat, service)
        first_tick = first["validation_heartbeat_at_ms"]
        def advanced_heartbeat():
            status = current_heartbeat()
            return status if status and status["validation_heartbeat_at_ms"] > first_tick else False

        second = self.wait_for(advanced_heartbeat, service)
        self.assertEqual(second["service"]["child_health"], "validating")
        self.assertEqual(self.finish(service, timeout=8), 0)

    def test_wrong_settings_do_not_rewrite_valid_trial_identity(self):
        service = self.start()
        self.wait_for(lambda: self.status().get("service", {}).get("child_health") == "running", service)
        service.send_signal(signal.SIGTERM)
        self.assertEqual(self.finish(service), 0)
        state_path = self.run_dir / "trial-state.json"
        before = state_path.read_bytes()
        rejected = subprocess.run(self.command(duration=11), stdin=subprocess.DEVNULL,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                                  text=True, timeout=3)
        self.assertEqual(rejected.returncode, 1)
        self.assertEqual(state_path.read_bytes(), before)
        self.assertEqual(self.status()["service"]["lifecycle"], "identity_rejected")
        original_binary = self.binary.read_bytes()
        self.binary.write_bytes(original_binary + b"# staged replacement\n")
        self.binary.chmod(0o755)
        rejected_binary = subprocess.run(self.command(), stdin=subprocess.DEVNULL,
                                         stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                                         text=True, timeout=3)
        self.assertEqual(rejected_binary.returncode, 1)
        self.assertEqual(state_path.read_bytes(), before)
        self.binary.write_bytes(original_binary)
        (self.release / "REVISION").write_text("c" * 40 + "\n", encoding="ascii")
        rejected_revision = subprocess.run(self.command(), stdin=subprocess.DEVNULL,
                                           stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                                           text=True, timeout=3)
        self.assertEqual(rejected_revision.returncode, 1)
        self.assertEqual(state_path.read_bytes(), before)

    def test_low_storage_preflight_creates_no_recording_or_durable_trial(self):
        command = self.command()
        command[command.index("1", command.index("--min-free-bytes"))] = str(1 << 62)
        service = subprocess.run(command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                 stderr=subprocess.PIPE, text=True, timeout=3)
        self.assertEqual(service.returncode, 1)
        self.assertFalse((self.run_dir / "capture.ndjson.gz.bundle").exists())
        self.assertFalse((self.run_dir / "trial-state.json").exists())
        self.assertEqual(self.status()["service"]["storage"]["status"], "insufficient")

    def test_damaged_timeline_is_preserved_and_terminal(self):
        service = self.start()
        self.wait_for(lambda: self.status().get("service", {}).get("child_health") == "running", service)
        service.send_signal(signal.SIGTERM)
        self.assertEqual(self.finish(service), 0)
        timeline = self.run_dir / "capture.ndjson.gz.bundle/timeline.jsonl"
        with timeline.open("ab") as stream:
            stream.write(b"{partial")
        damaged_bytes = timeline.read_bytes()
        damaged = self.start()
        self.assertEqual(self.finish(damaged), 1)
        self.assertEqual(timeline.read_bytes(), damaged_bytes)
        self.assertTrue((self.run_dir / "capture.ndjson.gz.bundle/manifest.json").is_file())
        self.assertEqual(json.loads((self.run_dir / "trial-state.json").read_text())["lifecycle"],
                         "damaged")
        self.assertEqual(self.status()["service"]["lifecycle"], "damaged")

    def test_status_feed_and_strategy_rows_expose_no_quote_fields(self):
        service = self.start()
        self.wait_for(lambda: ("scoreboard" in self.status().get("feeds", {})
                               and "mean_reversion_mm" in self.status().get("strategies", {})),
                      service)
        status = self.status()
        self.assertIn("scoreboard", status["feeds"])
        self.assertIn("mean_reversion_mm", status["strategies"])
        self.assertNotIn("price", json.dumps(status["feeds"]))
        service.send_signal(signal.SIGTERM)
        self.assertEqual(self.finish(service), 0)
