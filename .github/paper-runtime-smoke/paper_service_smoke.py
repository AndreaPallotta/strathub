#!/usr/bin/env python3
"""Exercise real service checkpoint/resume/finalization against an empty fixture bundle."""

import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time


RELEASE = Path(os.environ.get("STRATHUB_PAPER_RELEASE", "/opt/paper"))
REVISION = (RELEASE / "REVISION").read_text(encoding="ascii").strip()
BINARY = RELEASE / "strathub"
SUPERVISOR = RELEASE / "supervise-paper.py"
DASHBOARD = RELEASE / "ui" / "dist"
DURATION = 1
PORT = 18766
SETTINGS = {
    "mode": "all-paper",
    "duration_minutes": DURATION,
    "port": PORT,
    "dashboard_dir": str(DASHBOARD),
    "require_complete_coverage": False,
    "max_restarts": 3,
    "min_free_bytes": 1,
}


def wait_for(run_dir, predicate, process, timeout=15):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        path = run_dir / "status.json"
        status = json.loads(path.read_text()) if path.exists() else {}
        if predicate(status):
            return status
        if process.poll() is not None:
            raise RuntimeError(f"service exited unexpectedly with {process.returncode}")
        time.sleep(0.05)
    raise TimeoutError("paper service smoke timed out")


def start(run_dir):
    return subprocess.Popen([
        sys.executable, str(SUPERVISOR), "--binary", str(BINARY),
        "--run-dir", str(run_dir), "--duration-minutes", str(DURATION),
        "--port", str(PORT), "--dashboard-dir", str(DASHBOARD),
        "--max-restarts", "3", "--min-free-bytes", "1", "--service-mode",
    ], stdin=subprocess.DEVNULL, env={"PATH": "/usr/bin:/bin", "HOME": str(run_dir),
                                      "LANG": "C.UTF-8"})


def main():
    version = subprocess.run([str(BINARY), "--version"], check=True,
                             capture_output=True, text=True).stdout.strip().splitlines()[0]
    engine_version = version.removeprefix("strathub ")
    with tempfile.TemporaryDirectory(prefix="paper-service-smoke-") as temporary:
        run_dir = Path(temporary) / "trial"
        bundle = run_dir / "capture.ndjson.gz.bundle"
        bundle.mkdir(parents=True, mode=0o700)
        (bundle / "writer.lock").touch()
        started = time.time_ns() // 1_000_000
        run_id = "paper-" + os.urandom(16).hex()
        manifest = {
            "schema_version": 2,
            "run_id": run_id,
            "engine_version": engine_version,
            "git_revision": REVISION,
            "started_at_ms": started,
            "duration_ms": DURATION * 60_000,
            "initial_cash_usd": 1000.0,
            "max_exposure_usd": 200.0,
            "max_drawdown_pct": 0.25,
            "risk_limits": None,
            "delay_ms": 0,
            "shared_execution_depth": True,
            "max_quote_age_ms": 5000,
            "slippage_bps": 0.0,
            "kalshi_poll_interval_ms": 1000,
            "polymarket_depth_sample_ms": None,
            "markets": {
                "type": "sports", "pairs": [], "fair_value": False,
                "paper_fills": False, "mean_reversion": False,
            },
            "sportsbook_prior": False,
        }
        (bundle / "manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
        (bundle / "timeline.jsonl").write_bytes(b"")
        binary_digest = hashlib.sha256(BINARY.read_bytes()).hexdigest()
        (run_dir / "trial-state.json").write_text(json.dumps({
            "schema_version": 1,
            "mode": "all-paper",
            "lifecycle": "interrupted",
            "revision": REVISION,
            "binary_path": str(BINARY),
            "binary_sha256": binary_digest,
            "settings": SETTINGS,
            "run_id": run_id,
            "started_at_ms": started,
            "deadline_at_ms": started + DURATION * 60_000,
            "resume_attempts": 0,
            "max_resume_attempts": 3,
            "launch_count": 1,
            "created_at_ms": started,
        }), encoding="utf-8")

        first = start(run_dir)
        original = wait_for(run_dir,
                            lambda status: status.get("service", {}).get("child_health") == "running",
                            first)
        first.send_signal(signal.SIGTERM)
        if first.wait(timeout=15) != 0:
            raise RuntimeError("service interruption did not checkpoint cleanly")
        state = json.loads((run_dir / "trial-state.json").read_text())
        if state["run_id"] != run_id or state["deadline_at_ms"] != started + DURATION * 60_000:
            raise RuntimeError("checkpoint changed the original run identity or deadline")
        if (bundle / "summary.json").exists():
            raise RuntimeError("checkpoint finalized the synthetic bundle")
        if original["service"]["revision"] != REVISION:
            raise RuntimeError("status lost the pinned revision")

        second = start(run_dir)
        wait_for(run_dir, lambda status: (
            status.get("service", {}).get("child_health") == "running"
            and status.get("service", {}).get("resume_attempts") == 2
            and status.get("run_id") == run_id), second)
        second.send_signal(signal.SIGUSR1)
        if second.wait(timeout=20) != 0:
            raise RuntimeError("operator finish or offline audit/replay failed")
        status = json.loads((run_dir / "status.json").read_text())
        replay_path = Path(status["replay"]["report"])
        replay = json.loads(replay_path.read_text())
        final_state = json.loads((run_dir / "trial-state.json").read_text())
        if (final_state["run_id"] != run_id or final_state["deadline_at_ms"] != started + DURATION * 60_000
                or final_state["lifecycle"] != "operator_stopped"
                or status["service"]["lifecycle"] != "operator_stopped"
                or status["replay"]["passed"] is not True
                or replay.get("run_id") != run_id or replay.get("verified") is not True):
            raise RuntimeError("final replay does not match the original pinned trial")
        print("service checkpoint/resume/finalize smoke passed")


if __name__ == "__main__":
    main()
