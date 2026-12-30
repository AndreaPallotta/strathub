#!/usr/bin/env python3
"""Supervise one resumable StratHub paper session on a Linux runner."""

import argparse
from collections import Counter
from datetime import datetime, timezone
import fcntl
import json
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import time

INPUT_OUTAGE_MS = 125_000


def _save_json(path, value):
    pending = path.with_suffix(".json.tmp")
    pending.write_text(json.dumps(value, indent=2) + "\n")
    pending.replace(path)


class _Timeline:
    def __init__(self, path):
        self.path = path
        self.offset = 0
        self.gaps = Counter()
        self.last_at_ms = None
        self.last_book_at_ms = None
        self.last_discovery_at_ms = None
        self.subscribed_since_ms = None
        self.idle_since_ms = None
        self.subscribed_games = 0
        self.run_id = None
        self.max_quote_age_ms = 5_000
        self.league_count = 0
        self.activity = None

    def _subscriptions(self, count, now):
        if count and not self.subscribed_games:
            self.subscribed_since_ms = now
            self.idle_since_ms = None
        elif not count and self.idle_since_ms is None and self.league_count:
            self.idle_since_ms = now
        self.subscribed_games = count

    def _load_manifest(self):
        path = self.path.with_name("manifest.json")
        if path.is_file():
            manifest = json.loads(path.read_text(encoding="utf-8"))
            self.run_id = manifest["run_id"]
            self.max_quote_age_ms = manifest["max_quote_age_ms"]
            markets = manifest["markets"]
            self.league_count = len((markets.get("rolling") or {}).get("sports", []))
            self._subscriptions(len(markets.get("pairs", [])), manifest["started_at_ms"])

    def refresh(self):
        try:
            stream = self.path.open("rb")
        except FileNotFoundError:
            return
        with stream:
            if not self.offset:
                self._load_manifest()
            stream.seek(self.offset)
            while line := stream.readline():
                if not line.endswith(b"\n"):
                    break
                self.offset = stream.tell()
                row = json.loads(line)
                self.last_at_ms = row["received_at_ms"]
                if row["type"] == "gap":
                    self.gaps[row["source"]] += 1
                elif row["type"] == "markets_updated":
                    self._subscriptions(len(row["pairs"]), self.last_at_ms)
                elif row["type"] == "activity":
                    sample = row["sample"]
                    self.activity = sample["status"]
                    scan = sample.get("discovery_checked_at_ms")
                    if scan is None and self.activity == "no_eligible_games":
                        scan = self.last_at_ms  # Earlier recordings did not stamp scans.
                    if (self.idle_since_ms is not None and scan is not None
                            and self.idle_since_ms <= scan <= self.last_at_ms
                            and len(sample.get("unavailable_leagues", [])) < self.league_count):
                        self.last_discovery_at_ms = max(self.last_discovery_at_ms or 0, scan)
                elif row["type"] == "market" and row["event"]["kind"] == "order_book_snapshot":
                    source = row["event"].get("timestamp_ms")
                    if source is not None and 0 <= self.last_at_ms - source <= self.max_quote_age_ms:
                        self.last_book_at_ms = max(self.last_book_at_ms or 0, self.last_at_ms)

    def feed_status(self, now_ms):
        silence = None
        discovery_silence = None
        if self.subscribed_games:
            since = max(self.last_book_at_ms or 0, self.subscribed_since_ms)
            silence = max(0, now_ms - since)
        elif self.idle_since_ms is not None:
            since = max(self.last_discovery_at_ms or 0, self.idle_since_ms)
            discovery_silence = max(0, now_ms - since)
        book_outage = silence is not None and silence > INPUT_OUTAGE_MS
        discovery_outage = discovery_silence is not None and discovery_silence > INPUT_OUTAGE_MS
        return {
            "subscribed_games": self.subscribed_games,
            "latest_activity": self.activity,
            "last_book_at_ms": self.last_book_at_ms,
            "book_silence_ms": silence,
            "book_outage": book_outage,
            "last_idle_discovery_at_ms": self.last_discovery_at_ms,
            "idle_discovery_silence_ms": discovery_silence,
            "idle_discovery_outage": discovery_outage,
            "input_outage": book_outage or discovery_outage,
        }


class _Supervisor:
    def __init__(self, args):
        self.args = args
        self.capture = args.run_dir / "capture.ndjson.gz"
        self.bundle = self.capture.with_name(self.capture.name + ".bundle")
        self.timeline = _Timeline(self.bundle / "timeline.jsonl")
        self.stopping = False
        self.state = {
            "schema_version": 1,
            "mode": "paper",
            "bundle": str(self.bundle),
            "dashboard": f"http://127.0.0.1:{args.port}",
            "child_pid": None,
            "last_exit_code": None,
            "restart_attempts": 0,
            "audit": None,
            "replay": None,
        }

    def stop(self, _signal_number, _frame):
        self.stopping = True

    def publish(self, phase, **updates):
        self.timeline.refresh()
        disk = shutil.disk_usage(self.args.run_dir)
        now = time.time_ns() // 1_000_000
        # Do not count validation time as a loss of market data after the child exits.
        observed = now if phase == "running" else self.timeline.last_at_ms or now
        inputs = self.timeline.feed_status(observed)
        if inputs["input_outage"]:
            self.state.setdefault("first_input_outage_observed_at_ms", observed)
        self.state.update(
            phase=phase, heartbeat_at=datetime.now(timezone.utc).isoformat(),
            run_id=self.timeline.run_id,
            last_timeline_at_ms=self.timeline.last_at_ms,
            market_data=inputs,
            feed_gaps=dict(self.timeline.gaps), timeline_bytes=self.timeline.offset,
            disk_bytes={"total": disk.total, "used": disk.used, "free": disk.free},
            **updates,
        )
        _save_json(self.args.run_dir / "status.json", self.state)

    def launch(self, lock, log):
        view = ["--headless", "--port", str(self.args.port)]
        if self.args.dashboard_dir:
            view += ["--dashboard-dir", str(self.args.dashboard_dir)]
        if (self.bundle / "manifest.json").is_file():
            command = ["resume-shadow", str(self.bundle)]
        elif self.bundle.exists() or self.capture.exists():
            raise ValueError("An existing capture lacks a manifest. Preserve it and use a new run directory.")
        else:
            command = [
                "shadow", "--mode", "all-paper", "--duration-minutes",
                str(self.args.duration_minutes), "--record-to", str(self.capture),
            ]
            if self.args.rehearse_restart:
                command.append("--rehearse-restart")
        return subprocess.Popen(
            [self.args.binary, *command, *view], stdin=subprocess.DEVNULL,
            stdout=log, stderr=log, start_new_session=True, pass_fds=(lock.fileno(),),
        )

    def watch_child(self, child):
        try:
            while child.poll() is None and not self.stopping:
                self.publish("running", child_pid=child.pid)
                try:
                    child.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    pass
        finally:
            if child.poll() is None:
                child.send_signal(signal.SIGINT)
                try:
                    child.wait(timeout=60)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()
        return child.returncode

    def validate(self, log):
        self.publish("validating")
        valid = True
        for name in ("audit", "replay"):
            result = subprocess.run(
                [self.args.binary, f"{name}-run", self.bundle], stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE, stderr=log, check=False, text=True,
            )
            try:
                report = json.loads(result.stdout) if result.returncode == 0 else None
            except ValueError:
                report = None
            path = self.args.run_dir / f"{name}.json"
            passed = (isinstance(report, dict) and bool(self.timeline.run_id)
                      and report.get("run_id") == self.timeline.run_id
                      and (name != "replay" or report.get("verified") is True))
            if isinstance(report, dict):
                _save_json(path, report)
                if name == "audit":
                    self.state["recording_coverage"] = report.get("recording_coverage")
                    self.state["market_data_coverage"] = report.get("market_data_coverage")
                    self.state["restart_count"] = report.get("restart_count")
                    self.state["completed_48h_with_restart"] = report.get("completed_48h_with_restart")
            self.state[name] = {
                "exit_code": result.returncode,
                "passed": passed,
                "report": str(path) if isinstance(report, dict) else None,
            }
            self.publish("validating")
            valid &= passed
        if valid and self.args.require_complete_coverage:
            for field in ("recording_coverage", "market_data_coverage"):
                coverage = self.state.get(field)
                if not isinstance(coverage, dict) or coverage.get("status") != "covered":
                    self.publish("coverage_failed", error=f"Capture replayed but missed {field}")
                    return 1
        if valid and self.args.rehearse_restart:
            if (not self.state.get("restart_count")
                    or (self.args.duration_minutes >= 2880
                        and self.state.get("completed_48h_with_restart") is not True)):
                self.publish("restart_failed", error="The audit did not verify the requested restart trial")
                return 1
        self.publish("finished" if valid else "failed")
        return 0 if valid else 1

    def run(self, lock, log):
        complete = self.bundle / "summary.json"
        while not complete.is_file() and not self.stopping:
            child = self.launch(lock, log)
            result = self.watch_child(child)
            self.publish("exited", child_pid=None, last_exit_code=result)
            if complete.is_file() or self.stopping:
                break
            attempted = self.state["restart_attempts"]
            if attempted >= self.args.max_restarts or not (self.bundle / "manifest.json").is_file():
                self.publish("failed", error="Paper process exited without a finalized or resumable session")
                return 1
            self.publish("restarting", restart_attempts=attempted + 1)
            time.sleep(min(2 ** attempted, 10))
        if complete.is_file():
            return self.validate(log)
        self.publish("stopped", child_pid=None)
        return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True, help="Built StratHub CLI")
    parser.add_argument("--run-dir", type=Path, required=True, help="Dedicated local recording directory")
    parser.add_argument("--duration-minutes", type=int, default=2880)
    parser.add_argument("--port", type=int, default=18766)
    parser.add_argument("--dashboard-dir", type=Path, help="Serve this prebuilt dashboard during capture")
    parser.add_argument("--rehearse-restart", action="store_true",
                        help="Checkpoint once after 30 seconds and require a verified resume")
    parser.add_argument("--max-restarts", type=int, default=3)
    parser.add_argument("--require-complete-coverage", action="store_true",
                        help="Fail validation when the finalized capture contains recording gaps")
    args = parser.parse_args()
    if args.duration_minutes < 1 or not 1 <= args.port <= 65535 or not 0 <= args.max_restarts <= 10:
        parser.error("duration must be positive, port 1–65535, and max restarts 0–10")
    args.binary = args.binary.resolve()
    if args.dashboard_dir:
        args.dashboard_dir = args.dashboard_dir.resolve()
        if not (args.dashboard_dir / "index.html").is_file():
            parser.error("--dashboard-dir must contain index.html")
    if args.rehearse_restart and not args.max_restarts:
        parser.error("--rehearse-restart requires at least one restart")
    args.run_dir = args.run_dir.resolve()
    args.run_dir.mkdir(parents=True, exist_ok=True)
    with (args.run_dir / "supervisor.lock").open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print("A paper supervisor or its child owns this run directory.", file=sys.stderr)
            return 1
        supervisor = _Supervisor(args)
        signal.signal(signal.SIGTERM, supervisor.stop)
        signal.signal(signal.SIGINT, supervisor.stop)
        with (args.run_dir / "shadow.log").open("a") as log:
            try:
                supervisor.publish("starting")
                return supervisor.run(lock, log)
            except (OSError, ValueError, KeyError, TypeError) as error:
                # A corrupt capture or unavailable disk may also prevent status publication.
                print(f"Paper supervisor failed: {error}", file=sys.stderr)
                try:
                    supervisor.publish("failed", child_pid=None, error=str(error))
                except (OSError, ValueError, KeyError, TypeError):
                    supervisor.state.update(phase="failed", child_pid=None, error=str(error))
                    try:
                        _save_json(args.run_dir / "status.json", supervisor.state)
                    except OSError as status_error:
                        print(f"Could not write paper status: {status_error}", file=sys.stderr)
                return 1


if __name__ == "__main__":
    sys.exit(main())
