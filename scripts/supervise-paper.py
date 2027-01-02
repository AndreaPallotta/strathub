#!/usr/bin/env python3
"""Supervise one resumable StratHub paper session on a Linux runner."""

import argparse
from collections import Counter
from datetime import datetime, timezone
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import stat
import subprocess
import sys
import threading
import time

INPUT_OUTAGE_MS = 125_000
REVISION = re.compile(r"[0-9a-f]{40}")
RUN_ID = re.compile(r"paper-[0-9a-f]{32}")


def _save_json(path, value):
    pending = path.with_suffix(".json.tmp")
    with pending.open("w", encoding="utf-8") as stream:
        stream.write(json.dumps(value, indent=2) + "\n")
        stream.flush()
        os.fsync(stream.fileno())
    pending.chmod(0o600)
    pending.replace(path)
    directory = os.open(path.parent, os.O_RDONLY | getattr(os, "O_DIRECTORY", 0))
    try:
        os.fsync(directory)
    finally:
        os.close(directory)


def _read_json(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode):
        raise ValueError(f"Expected a regular file: {path}")
    return json.loads(path.read_text(encoding="utf-8"))


def _file_digest(path):
    value = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            value.update(block)
    return value.hexdigest()


def _manifest(path):
    value = _read_json(path)
    run_id = value.get("run_id")
    started_at = value.get("started_at_ms")
    duration = value.get("duration_ms")
    revision = value.get("git_revision")
    if (not isinstance(run_id, str) or not RUN_ID.fullmatch(run_id)
            or not isinstance(started_at, int) or not isinstance(duration, int) or duration <= 0
            or (revision is not None and (not isinstance(revision, str) or not REVISION.fullmatch(revision)))):
        raise ValueError("Paper bundle manifest has invalid identity or timing")
    return value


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
        self.feeds = {}
        self.strategies = {}

    def _configure_manifest(self, manifest):
        markets = manifest.get("markets", {})
        self.feeds = {}
        expected_at_ms = manifest.get("started_at_ms")
        self._set_market_feeds(markets.get("pairs", []), expected_at_ms)
        if markets.get("type") == "manual":
            self._set_market_feeds([{
                "kalshi_market_id": markets.get("kalshi"),
                "polymarket_market_id": markets.get("polymarket"),
            }], expected_at_ms)
        rolling = markets.get("rolling")
        if rolling or (markets.get("type") in {"nfl", "sports"} and markets.get("pairs")):
            self.feeds.setdefault("scoreboard", {"expected_at_ms": expected_at_ms})
        if manifest.get("sportsbook_prior"):
            self.feeds.setdefault("sportsbook", {"expected_at_ms": expected_at_ms})
        if markets.get("type") == "sports":
            fair_value = markets.get("fair_value") is True
            defaults = {
                "mean_reversion_mm": markets.get("mean_reversion", not fair_value) is True,
                "nfl_fair_value": fair_value,
                "nfl_in_game": markets.get("in_game") is True,
            }
            for name, enabled in defaults.items():
                self.strategies[name] = {"name": name, "enabled": enabled,
                                         "status": "configured" if enabled else "disabled"}

    def _set_market_feeds(self, pairs, expected_at_ms=None):
        persistent = {name: last for name, last in self.feeds.items()
                      if name in {"scoreboard", "sportsbook"}}
        active = set()
        for pair in pairs or []:
            if not isinstance(pair, dict):
                continue
            if pair.get("kalshi_market_id"):
                active.add("kalshi")
            if pair.get("polymarket_market_id") or isinstance(pair.get("polymarket"), dict):
                active.add("polymarket")
        self.feeds = {
            name: self.feeds.get(name, {"expected_at_ms": expected_at_ms})
            for name in sorted(active)
        }
        self.feeds.update(persistent)

    def _feed_event(self, name, at_ms, status="fresh"):
        if name not in self.feeds:
            return
        expected_at_ms = self.feeds[name].get("expected_at_ms", at_ms)
        self.feeds[name] = {"expected_at_ms": expected_at_ms,
                            "last_event_at_ms": at_ms, "status": status}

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
            manifest = _manifest(path)
            self.run_id = manifest["run_id"]
            self.max_quote_age_ms = manifest["max_quote_age_ms"]
            markets = manifest["markets"]
            self._configure_manifest(manifest)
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
                    source = row.get("source", "")
                    self.gaps[source] += 1
                    if source.startswith(("discovery_", "espn_", "ncaa_")):
                        self._feed_event("scoreboard", self.last_at_ms, "gap")
                    elif source.startswith("kalshi"):
                        self._feed_event("kalshi", self.last_at_ms, "gap")
                    elif source.startswith("polymarket"):
                        self._feed_event("polymarket", self.last_at_ms, "gap")
                    elif source.startswith("the_odds_api:"):
                        self._feed_event("sportsbook", self.last_at_ms, "gap")
                elif row["type"] == "markets_updated":
                    self._subscriptions(len(row["pairs"]), self.last_at_ms)
                    self._set_market_feeds(row["pairs"], self.last_at_ms)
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
                    if scan is not None:
                        self._feed_event("scoreboard", scan)
                    for name, strategy in sample.get("strategies", {}).items():
                        status = strategy.get("status", "unknown")
                        self.strategies[name] = {
                            "name": name,
                            "enabled": status != "disabled",
                            "status": status,
                        }
                elif row["type"] == "market" and row["event"]["kind"] == "order_book_snapshot":
                    venue = row["event"].get("venue")
                    source = row["event"].get("timestamp_ms")
                    fresh = (isinstance(source, int)
                             and 0 <= self.last_at_ms - source <= self.max_quote_age_ms)
                    if venue in ("kalshi", "polymarket"):
                        self._feed_event(venue, self.last_at_ms,
                                         "fresh" if fresh else "stale")
                    if fresh:
                        self.last_book_at_ms = max(self.last_book_at_ms or 0, self.last_at_ms)
                elif row["type"] == "sportsbook":
                    self._feed_event("sportsbook", self.last_at_ms)
                elif row["type"] in {"college_discovery", "game_states"}:
                    self._feed_event("scoreboard", self.last_at_ms)

    def feed_rows(self, now_ms):
        rows = {}
        for name, last in self.feeds.items():
            event_at_ms = last.get("last_event_at_ms")
            silence = max(0, now_ms - (event_at_ms if event_at_ms is not None
                                       else last["expected_at_ms"]))
            stale = (last.get("status") in {"gap", "stale"}
                     or silence > INPUT_OUTAGE_MS)
            status = last.get("status") if last.get("status") in {"gap", "stale"} else (
                "stale" if stale else "fresh" if event_at_ms is not None else "unknown")
            rows[name] = {"status": status, "last_event_at_ms": event_at_ms,
                          "silence_ms": silence, "stale": stale}
        return rows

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
        self.stop_reason = None
        self.trial_path = args.run_dir / "trial-state.json"
        self.trial = None
        self.binary_revision = None
        self.binary_digest = None
        self.launch_count = 0
        self.terminal_lifecycle = None
        self.trial_verified = False
        self.operator_finalize_attempted = False
        self.log_lock = threading.Lock()
        self.storage = {"free_bytes": None, "required_bytes": args.min_free_bytes,
                        "status": "unknown"}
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

    def stop(self, signal_number, _frame):
        self.stopping = True
        if self.args.service_mode:
            self.stop_reason = "operator_stopped" if signal_number == signal.SIGUSR1 else "interrupted"
        else:
            self.stop_reason = "operator_stopped"

    def service_settings(self):
        return {
            "mode": "all-paper",
            "duration_minutes": getattr(self.args, "duration_minutes", 2880),
            "port": getattr(self.args, "port", 18766),
            "dashboard_dir": (str(self.args.dashboard_dir)
                              if getattr(self.args, "dashboard_dir", None) else None),
            "require_complete_coverage": getattr(self.args, "require_complete_coverage", False),
            "max_restarts": getattr(self.args, "max_restarts", 3),
            "min_free_bytes": getattr(self.args, "min_free_bytes", 0),
        }

    def _save_trial(self):
        if self.trial is not None:
            _save_json(self.trial_path, self.trial)

    def _set_lifecycle(self, lifecycle):
        if self.trial is not None:
            self.trial["lifecycle"] = lifecycle
            self.trial["updated_at_ms"] = time.time_ns() // 1_000_000
            self._save_trial()

    def _load_service_trial(self):
        if self.args.rehearse_restart:
            raise ValueError("service mode cannot use the rehearsal restart checkpoint")
        binary = self.args.binary
        if binary.is_symlink() or not binary.is_file():
            raise ValueError("service binary must be a regular, pinned release file")
        revision_path = binary.parent / "REVISION"
        if revision_path.is_symlink() or not revision_path.is_file():
            raise ValueError("service release is missing its regular REVISION marker")
        revision = revision_path.read_text(encoding="ascii").strip()
        if not REVISION.fullmatch(revision):
            raise ValueError("service release REVISION must be a full lowercase commit SHA")
        digest = _file_digest(binary)
        settings = self.service_settings()
        free = shutil.disk_usage(self.args.run_dir).free
        self.storage = {"free_bytes": free, "required_bytes": self.args.min_free_bytes,
                        "status": "sufficient" if free >= self.args.min_free_bytes else "insufficient"}
        if free < self.args.min_free_bytes:
            raise ValueError("trial storage preflight is below --min-free-bytes")

        if self.trial_path.exists() or self.trial_path.is_symlink():
            if self.trial_path.with_suffix(".json.tmp").exists():
                raise ValueError("incomplete durable trial identity; preserve it for inspection")
            if self.trial_path.is_symlink():
                raise ValueError("trial state must be a regular file")
            self.trial = _read_json(self.trial_path)
            if not isinstance(self.trial, dict):
                raise ValueError("durable trial identity is not an object")
            if (self.trial.get("schema_version") != 1
                    or self.trial.get("mode") != "all-paper"
                    or self.trial.get("revision") != revision
                    or self.trial.get("binary_path") != str(binary)
                    or self.trial.get("binary_sha256") != digest
                    or self.trial.get("settings") != settings
                    or self.trial.get("max_resume_attempts") != self.args.max_restarts
                    or not isinstance(self.trial.get("launch_count"), int)
                    or isinstance(self.trial.get("launch_count"), bool)
                    or not 0 <= self.trial["launch_count"] <= self.args.max_restarts + 1
                    or not isinstance(self.trial.get("resume_attempts"), int)
                    or isinstance(self.trial.get("resume_attempts"), bool)
                    or not 0 <= self.trial["resume_attempts"] <= self.args.max_restarts):
                raise ValueError("pinned release or settings differ from durable trial identity")
            run_id = self.trial.get("run_id")
            started_at = self.trial.get("started_at_ms")
            deadline_at = self.trial.get("deadline_at_ms")
            if run_id is None:
                if started_at is not None or deadline_at is not None:
                    raise ValueError("durable trial timing exists without a run ID")
            elif (not isinstance(run_id, str) or not RUN_ID.fullmatch(run_id)
                  or not isinstance(started_at, int) or isinstance(started_at, bool)
                  or not isinstance(deadline_at, int) or isinstance(deadline_at, bool)
                  or deadline_at != started_at + self.args.duration_minutes * 60_000):
                raise ValueError("durable trial run ID or original deadline is invalid")
            if self.trial.get("lifecycle") not in {
                    "starting", "running", "resuming", "restarting", "interrupted", "operator_stopped",
                    "finished", "failed", "damaged"}:
                raise ValueError("durable trial lifecycle is invalid")
            self.binary_revision = revision
            self.binary_digest = digest
            self.launch_count = self.trial["launch_count"]
            if self.trial.get("lifecycle") in {"operator_stopped", "finished", "failed", "damaged"}:
                self.terminal_lifecycle = self.trial["lifecycle"]
        else:
            if self.trial_path.with_suffix(".json.tmp").exists():
                raise ValueError("incomplete durable trial identity; preserve it for inspection")
            if self.bundle.exists() or self.capture.exists():
                raise ValueError("existing recording has no durable service identity; preserve it")
            self.binary_revision = revision
            self.binary_digest = digest
            self.trial = {
                "schema_version": 1,
                "mode": "all-paper",
                "lifecycle": "starting",
                "revision": revision,
                "binary_path": str(binary),
                "binary_sha256": digest,
                "settings": settings,
                "run_id": None,
                "started_at_ms": None,
                "deadline_at_ms": None,
                "resume_attempts": 0,
                "max_resume_attempts": self.args.max_restarts,
                "launch_count": 0,
                "created_at_ms": time.time_ns() // 1_000_000,
            }
            self._save_trial()
        self.trial_verified = True
        if self.bundle.exists():
            self._sync_manifest()
        elif self.launch_count:
            raise ValueError("pinned trial bundle is missing; preserve its state and data")
        self._validate_service_bundle_if_present()

    def _sync_manifest(self):
        path = self.bundle / "manifest.json"
        if not path.exists() or not (self.bundle / "timeline.jsonl").exists():
            return None
        if path.is_symlink() or not path.is_file():
            raise ValueError("paper bundle manifest is not a regular file")
        manifest = _manifest(path)
        if manifest.get("git_revision") != self.binary_revision:
            raise ValueError("bundle revision differs from the pinned service release")
        if manifest.get("duration_ms") != self.args.duration_minutes * 60_000:
            raise ValueError("bundle duration differs from the pinned trial settings")
        deadline = manifest["started_at_ms"] + manifest["duration_ms"]
        if self.trial.get("run_id") not in (None, manifest["run_id"]):
            raise ValueError("bundle run ID differs from durable trial identity")
        if self.trial.get("started_at_ms") not in (None, manifest["started_at_ms"]):
            raise ValueError("bundle start time differs from durable trial identity")
        if self.trial.get("deadline_at_ms") not in (None, deadline):
            raise ValueError("bundle deadline differs from durable trial identity")
        changed = (self.trial.get("run_id") is None
                   or self.trial.get("started_at_ms") is None
                   or self.trial.get("deadline_at_ms") is None)
        self.trial.update(run_id=manifest["run_id"], started_at_ms=manifest["started_at_ms"],
                          deadline_at_ms=deadline)
        if changed:
            self._save_trial()
        return manifest

    def _validate_service_bundle_if_present(self):
        if not self.bundle.exists():
            return
        if self.bundle.is_symlink() or not self.bundle.is_dir():
            raise ValueError("paper bundle is not a regular directory")
        manifest_path = self.bundle / "manifest.json"
        timeline_path = self.bundle / "timeline.jsonl"
        if not manifest_path.is_file() or manifest_path.is_symlink():
            raise ValueError("paper bundle manifest is missing or unsafe")
        if not timeline_path.is_file() or timeline_path.is_symlink():
            raise ValueError("paper bundle timeline is missing or unsafe")
        timeline_size = timeline_path.stat().st_size
        if timeline_size:
            with timeline_path.open("rb") as stream:
                stream.seek(-1, os.SEEK_END)
                if stream.read(1) != b"\n":
                    raise ValueError("paper timeline ends with an incomplete entry")
        if (self.bundle / "summary.json.tmp").exists():
            raise ValueError("paper finalization was interrupted; preserve the bundle")
        summary_path = self.bundle / "summary.json"
        if summary_path.is_symlink() or (summary_path.exists() and not summary_path.is_file()):
            raise ValueError("paper summary is not a regular file")
        if (self.trial.get("lifecycle") in {"finished", "operator_stopped"}
                or self.trial.get("terminal_reason") == "coverage_failed") and not summary_path.is_file():
            raise ValueError("durable terminal state has no finalized summary")
        manifest = self._sync_manifest()
        if manifest is None:
            raise ValueError("paper bundle has no identity manifest")
        return manifest

    def publish(self, phase, **updates):
        if phase == "validating" and not updates.get("validation_task"):
            updates["validation_task"] = "validation"
        elif phase != "validating":
            updates["validation_task"] = None
        if (self.args.service_mode and self.trial_verified and self.bundle.exists()
                and (self.bundle / "timeline.jsonl").exists()):
            self._sync_manifest()
        if (self.args.service_mode and self.trial_verified and phase == "running"
                and self.trial.get("lifecycle") in {"starting", "resuming", "interrupted"}):
            self._set_lifecycle("running")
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
            validation_heartbeat_at_ms=now if phase == "validating" else None,
            run_id=self.timeline.run_id,
            last_timeline_at_ms=self.timeline.last_at_ms,
            market_data=inputs,
            feeds=self.timeline.feed_rows(observed),
            strategies=self.timeline.strategies,
            feed_gaps=dict(self.timeline.gaps), timeline_bytes=self.timeline.offset,
            disk_bytes={"total": disk.total, "used": disk.used, "free": disk.free},
            **updates,
        )
        if self.args.service_mode:
            verified_for_status = self.trial_verified or phase == "validating"
            service = {
                "lifecycle": (self.trial.get("lifecycle") if self.trial and verified_for_status
                              else "identity_rejected" if self.trial else phase),
                "revision": self.binary_revision,
                "binary_sha256": self.binary_digest,
                "run_id": self.trial.get("run_id") if self.trial else self.timeline.run_id,
                "started_at_ms": self.trial.get("started_at_ms") if self.trial else None,
                "deadline_at_ms": self.trial.get("deadline_at_ms") if self.trial else None,
                "resume_attempts": self.trial.get("resume_attempts", 0) if self.trial else 0,
                "max_resume_attempts": self.args.max_restarts,
                "settings": self.service_settings(),
                "child_health": ("running" if self.state.get("child_pid")
                                 else "validating" if self.state.get("validation_task")
                                 else "not_running"),
                "storage": {**self.storage, "free_bytes": disk.free},
            }
            self.state["service"] = service
        _save_json(self.args.run_dir / "status.json", self.state)

    def launch(self, lock, log):
        if self.args.service_mode:
            manifest = self._validate_service_bundle_if_present() if self.bundle.exists() else None
            if manifest and self.trial["deadline_at_ms"] <= time.time_ns() // 1_000_000:
                raise ValueError("original trial deadline passed while unfinished; preserve the bundle")
            if self.bundle.exists():
                if self.trial["launch_count"] > 0:
                    if self.trial["resume_attempts"] >= self.args.max_restarts:
                        raise ValueError("durable resume attempt limit reached")
                    self.trial["resume_attempts"] += 1
                else:
                    raise ValueError("unexpected bundle before the first supervised launch")
            elif self.trial["launch_count"] > 0:
                raise ValueError("previously launched trial bundle disappeared")
            self.trial["launch_count"] += 1
            self.launch_count = self.trial["launch_count"]
            self._set_lifecycle("resuming" if manifest else "starting")
        view = ["--headless", "--port", str(self.args.port)]
        if self.args.service_mode:
            view.append("--service-supervised")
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
        log.seek(0, os.SEEK_END)
        log_offset = log.tell()
        child = subprocess.Popen(
            [self.args.binary, *command, *view], stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE if self.args.service_mode else log,
            stderr=subprocess.STDOUT if self.args.service_mode else log,
            start_new_session=True, pass_fds=(lock.fileno(),),
            env=(
                {"PATH": "/usr/bin:/bin", "HOME": str(self.args.run_dir), "LANG": "C.UTF-8"}
                if self.args.service_mode else None
            ),
        )
        child._strathub_log_offset = log_offset
        if self.args.service_mode:
            child._strathub_ready = threading.Event()

            def forward_output():
                for line in iter(child.stdout.readline, b""):
                    if b"Paper service checkpoint ready." in line:
                        child._strathub_ready.set()
                    with self.log_lock:
                        try:
                            sys.stdout.buffer.write(line)
                            sys.stdout.buffer.flush()
                        except (AttributeError, OSError):
                            pass
                child.stdout.close()

            threading.Thread(target=forward_output, daemon=True).start()
        return child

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
                if self.args.service_mode:
                    ready_until = time.monotonic() + 45
                    while child.poll() is None and time.monotonic() < ready_until:
                        if child._strathub_ready.wait(timeout=0.1):
                            time.sleep(0.25)
                            break
                if self.args.service_mode and self.stop_reason != "operator_stopped":
                    child.send_signal(signal.SIGUSR1)
                else:
                    child.send_signal(signal.SIGINT)
                try:
                    child.wait(timeout=60)
                except subprocess.TimeoutExpired:
                    try:
                        os.killpg(child.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    child.wait()
        return child.returncode

    def validate(self, log):
        self.publish("validating")
        valid = True
        for name in ("audit", "replay"):
            command = [self.args.binary, f"{name}-run", self.bundle]
            if self.args.service_mode:
                self.publish("validating", validation_task=name, child_pid=None)
                process = subprocess.Popen(
                    command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                    stderr=None, text=True,
                )
                while True:
                    try:
                        stdout, _ = process.communicate(timeout=2)
                        break
                    except subprocess.TimeoutExpired:
                        self.publish("validating", validation_task=name, child_pid=None)
                result = subprocess.CompletedProcess(command, process.returncode, stdout, "")
            else:
                result = subprocess.run(
                    command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                    stderr=log, check=False, text=True,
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
            self.publish("validating", validation_task=None)
            valid &= passed
        if valid and self.args.require_complete_coverage:
            for field in ("recording_coverage", "market_data_coverage"):
                coverage = self.state.get(field)
                if not isinstance(coverage, dict) or coverage.get("status") != "covered":
                    if self.args.service_mode:
                        self._set_lifecycle("failed")
                        self.trial["terminal_reason"] = "coverage_failed"
                        self._save_trial()
                    self.publish("coverage_failed", error=f"Capture replayed but missed {field}")
                    return 1
        if valid and self.args.rehearse_restart:
            if (not self.state.get("restart_count")
                    or (self.args.duration_minutes >= 2880
                        and self.state.get("completed_48h_with_restart") is not True)):
                self.publish("restart_failed", error="The audit did not verify the requested restart trial")
                return 1
        phase = "finished" if valid else "failed"
        if self.args.service_mode:
            self._set_lifecycle("operator_stopped" if self.stop_reason == "operator_stopped"
                                else phase)
        self.publish(phase)
        return 0 if valid else 1

    def run(self, lock, log):
        if self.args.service_mode and not self.trial_verified:
            self._load_service_trial()
            if self.terminal_lifecycle:
                return 0
        if self.args.service_mode and self.terminal_lifecycle:
            return 0
        complete = self.bundle / "summary.json"
        while not complete.is_file() and (
                not self.stopping or (self.args.service_mode
                                      and self.stop_reason == "operator_stopped"
                                      and not self.operator_finalize_attempted)):
            if self.args.service_mode and self.stop_reason == "operator_stopped":
                if not self.bundle.exists() and not self.trial["launch_count"]:
                    self._set_lifecycle("operator_stopped")
                    self.publish("operator_stopped", child_pid=None)
                    return 0
                self.operator_finalize_attempted = True
            child = self.launch(lock, log)
            result = self.watch_child(child)
            self.publish("exited", child_pid=None, last_exit_code=result)
            if self.args.service_mode and self.trial:
                self._sync_manifest()
            if complete.is_file() or self.stopping:
                break
            attempted = self.state["restart_attempts"]
            if self.args.service_mode:
                attempted = self.trial["resume_attempts"]
                if attempted >= self.args.max_restarts:
                    self._set_lifecycle("failed")
                    self.publish("failed", error="durable resume attempt limit reached")
                    return 1
            elif attempted >= self.args.max_restarts:
                self.publish("failed", error="Paper process exceeded its restart limit")
                return 1
            if not (self.bundle / "manifest.json").is_file():
                if self.args.service_mode:
                    self._set_lifecycle("damaged")
                self.publish("failed", error="Paper process exited without a finalized or resumable session")
                return 1
            if not self.args.service_mode:
                self.publish("restarting", restart_attempts=attempted + 1)
                time.sleep(min(2 ** attempted, 10))
            elif not self.stopping:
                self._set_lifecycle("restarting")
                self.publish("restarting", restart_attempts=attempted + 1)
                delay_until = time.monotonic() + min(2 ** attempted, 10)
                while not self.stopping and time.monotonic() < delay_until:
                    time.sleep(min(0.1, delay_until - time.monotonic()))
        if self.args.service_mode and self.stop_reason == "interrupted":
            self._set_lifecycle("interrupted")
            self.publish("interrupted", child_pid=None)
            return 0
        if complete.is_file():
            return self.validate(log)
        if self.args.service_mode and self.stop_reason == "operator_stopped":
            self._set_lifecycle("damaged")
            self.publish("damaged", child_pid=None,
                         error="operator stop did not finalize the paper bundle")
            return 1
        if self.args.service_mode:
            self._set_lifecycle("interrupted")
            self.publish("interrupted", child_pid=None)
            return 0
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
    parser.add_argument("--min-free-bytes", type=int, default=0,
                        help="Fail before capture creation when the run filesystem has less free space")
    parser.add_argument("--service-mode", action="store_true",
                        help="Persist a pinned trial identity and checkpoint on service shutdown")
    parser.add_argument("--require-complete-coverage", action="store_true",
                        help="Fail validation when the finalized capture contains recording gaps")
    args = parser.parse_args()
    if (args.duration_minutes < 1 or not 1 <= args.port <= 65535
            or not 0 <= args.max_restarts <= 10 or args.min_free_bytes < 0):
        parser.error("duration must be positive, port 1–65535, max restarts 0–10, and storage nonnegative")
    if args.service_mode and args.binary.is_symlink():
        parser.error("service mode requires a direct binary path, not a symlink")
    if args.service_mode and args.run_dir.is_symlink():
        parser.error("service mode requires a direct trial directory, not a symlink")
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
        if args.service_mode:
            signal.signal(signal.SIGUSR1, supervisor.stop)
        log_path = Path(os.devnull) if args.service_mode else args.run_dir / "shadow.log"
        log_mode = "w" if args.service_mode else "a"
        with log_path.open(log_mode) as log:
            try:
                if args.service_mode:
                    supervisor._load_service_trial()
                if not supervisor.terminal_lifecycle:
                    supervisor.publish("starting")
                return supervisor.run(lock, log)
            except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
                # A corrupt capture or unavailable disk may also prevent status publication.
                print(f"Paper supervisor failed: {error}", file=sys.stderr)
                try:
                    if args.service_mode and supervisor.trial_verified:
                        lifecycle = "failed" if "preflight" in str(error) else "damaged"
                        supervisor._set_lifecycle(lifecycle)
                    supervisor.publish("failed", child_pid=None, error=str(error))
                except (OSError, ValueError, KeyError, TypeError, AttributeError):
                    supervisor.state.update(phase="failed", child_pid=None, error=str(error))
                    try:
                        _save_json(args.run_dir / "status.json", supervisor.state)
                    except OSError as status_error:
                        print(f"Could not write paper status: {status_error}", file=sys.stderr)
                return 1


if __name__ == "__main__":
    sys.exit(main())
