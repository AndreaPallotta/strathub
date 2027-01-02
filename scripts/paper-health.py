#!/usr/bin/env python3
"""Check a supervised paper run and emit redacted health transitions."""

import argparse
import fcntl
from datetime import datetime, timezone
import json
import math
import os
from pathlib import Path, PurePosixPath
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlparse
from urllib.request import Request, urlopen

SCHEMA_VERSION = 1
ACTIVE_PHASES = {"starting", "running", "restarting", "validating", "exited"}
FAILED_PHASES = {"failed", "coverage_failed", "restart_failed", "identity_rejected"}
INTERRUPTED_PHASES = {"interrupted", "damaged"}
TERMINAL_LIFECYCLES = FAILED_PHASES | INTERRUPTED_PHASES | {"finished", "operator_stopped"}
VALID_PHASES = ACTIVE_PHASES | FAILED_PHASES | INTERRUPTED_PHASES | {
    "exited", "finished", "operator_stopped", "stopped", "resuming",
}
VALID_LIFECYCLES = VALID_PHASES
VALID_FEEDS = {"kalshi", "polymarket", "scoreboard", "sportsbook"}
VALID_FEED_STATES = {"unknown", "fresh", "stale", "gap"}
VALID_STRATEGIES = {
    "cross_venue_arb", "mean_reversion_mm", "nfl_fair_value", "nfl_in_game",
}
VALID_STRATEGY_STATES = {
    "unknown", "configured", "disabled", "enabled", "running", "stopped",
    "error", "observe_only", "routing_hold",
}
RUN_ID = re.compile(r"paper-[0-9a-f]{32}\Z")
REVISION = re.compile(r"[0-9a-f]{40}\Z")
DIGEST = re.compile(r"[0-9a-f]{64}\Z")
ALERT_TITLES = {
    "status_missing": "Paper supervisor status is missing",
    "status_invalid": "Paper supervisor status is unreadable",
    "host_heartbeat_missing": "Paper host heartbeat is unavailable",
    "supervisor_heartbeat_stale": "Paper supervisor heartbeat is stale",
    "child_process_dead": "Paper child process is not running",
    "capture_stalled": "Paper capture timeline stopped advancing",
    "validation_stalled": "Paper final audit or replay stopped advancing",
    "feed_outage": "Paper market input is stale or disconnected",
    "disk_pressure": "Paper recording disk space is low",
    "final_validation_failed": "Paper final validation failed",
    "capture_interrupted": "Paper capture was interrupted",
}


def _integer(value):
    return type(value) is int and value >= 0


def _number(value):
    return type(value) in (int, float) and math.isfinite(value)


def _nonnegative_number(value):
    return _number(value) and value >= 0


def _age(now_ms, timestamp):
    if not _integer(timestamp):
        return None
    return now_ms - timestamp


def _iso_age(now_ms, value):
    if not isinstance(value, str):
        return None
    try:
        parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
        if parsed.tzinfo is None:
            return None
        return now_ms - int(parsed.timestamp() * 1000)
    except (ValueError, OverflowError):
        return None


def _feed_summary(feeds, now_ms, stale_after_ms):
    summary = {}
    stale = []
    if not isinstance(feeds, dict):
        return summary, stale
    for raw_name, raw in feeds.items():
        if raw_name not in VALID_FEEDS or not isinstance(raw, dict):
            continue
        name = raw_name
        raw_silence = raw.get("silence_ms")
        silence = raw_silence if _nonnegative_number(raw_silence) else None
        event_at = raw.get("last_event_at_ms")
        age = _age(now_ms, event_at)
        raw_stale = raw.get("stale")
        is_stale = raw_stale is True or (raw_stale is not None and type(raw_stale) is not bool)
        if raw_silence is not None and silence is None:
            is_stale = True
        if _number(age) and age < -stale_after_ms:
            is_stale = True
        if silence is not None:
            is_stale = is_stale or silence > stale_after_ms
        elif age is not None:
            is_stale = is_stale or age > stale_after_ms
        raw_state = raw.get("status")
        valid_state = isinstance(raw_state, str) and raw_state in VALID_FEED_STATES
        state = raw_state if valid_state else "unknown"
        if raw_state is not None and not valid_state:
            is_stale = True
        if state in {"stale", "gap"}:
            is_stale = True
        if state == "fresh" and silence is None and age is None:
            is_stale = True
        summary[name] = {
            "status": state,
            "last_event_age_ms": age,
            "silence_ms": silence,
            "stale": is_stale,
        }
        if is_stale:
            stale.append(name)
    return summary, sorted(set(stale))


def evaluate(status, now_ms=None, *, process_alive=None, source_error=None,
             heartbeat_timeout_ms=15_000, feed_stale_ms=125_000,
             timeline_stale_ms=125_000, min_free_bytes=2 * 1024**3,
             min_free_percent=5.0):
    """Return a redacted, machine-readable view of a supervisor status object."""
    now_ms = int(time.time() * 1000) if now_ms is None else now_ms
    alerts = set()
    safe_source_error = source_error if isinstance(source_error, str) and source_error in ALERT_TITLES else None
    if source_error:
        alerts.add(safe_source_error or "status_invalid")
    if status is not None and not isinstance(status, dict):
        status = None
        alerts.add("status_invalid")
    if status is None:
        if not source_error:
            alerts.add("status_missing")
        return {
            "schema_version": SCHEMA_VERSION,
            "checked_at_ms": now_ms,
            "healthy": False,
            "source_available": False,
            "run_id": None,
            "phase": "unknown",
            "pinned_revision": None,
            "pinned_digest": None,
            "heartbeat_age_ms": None,
            "validation_heartbeat_age_ms": None,
            "last_timeline_at_ms": None,
            "timeline_age_ms": None,
            "timeline_bytes": None,
            "timeline_growth_bytes": None,
            "last_successful_discovery_age_ms": None,
            "idle_discovery_healthy": None,
            "feeds": {},
            "feed_telemetry_available": False,
            "disabled_strategies": [],
            "resume_attempts": None,
            "disk_free_bytes": None,
            "disk_free_percent": None,
            "alerts": sorted(alerts),
        }

    service_raw = status.get("service")
    market_raw = status.get("market_data")
    if service_raw is not None and not isinstance(service_raw, dict):
        alerts.add("status_invalid")
    if market_raw is not None and not isinstance(market_raw, dict):
        alerts.add("status_invalid")
    service = service_raw if isinstance(service_raw, dict) else {}
    market = market_raw if isinstance(market_raw, dict) else {}
    raw_phase = status.get("phase")
    lifecycle = service.get("lifecycle")
    valid_raw_phase = isinstance(raw_phase, str) and raw_phase in VALID_PHASES
    valid_lifecycle = isinstance(lifecycle, str) and lifecycle in VALID_LIFECYCLES
    phase_invalid = raw_phase is not None and not valid_raw_phase
    lifecycle_invalid = lifecycle is not None and not valid_lifecycle
    if phase_invalid or lifecycle_invalid:
        alerts.add("status_invalid")
    phase = raw_phase if valid_raw_phase else (
        lifecycle if valid_lifecycle else "unknown")
    if valid_lifecycle and lifecycle in TERMINAL_LIFECYCLES:
        phase = lifecycle
    if valid_lifecycle and lifecycle == "identity_rejected":
        alerts.add("final_validation_failed")
    active = phase in ACTIVE_PHASES
    heartbeat_age = _iso_age(now_ms, status.get("heartbeat_at"))
    if active and (heartbeat_age is None or heartbeat_age < -heartbeat_timeout_ms
                   or heartbeat_age > heartbeat_timeout_ms):
        alerts.add("validation_stalled" if phase == "validating" else "supervisor_heartbeat_stale")
    if phase == "validating":
        validation_heartbeat = status.get("validation_heartbeat_at_ms")
        validation_age = _age(now_ms, validation_heartbeat)
        if validation_heartbeat is not None and not _integer(validation_heartbeat):
            alerts.update({"status_invalid", "validation_stalled"})
        elif validation_heartbeat is None:
            validation_age = heartbeat_age
            if validation_age is None or validation_age < -heartbeat_timeout_ms or validation_age > heartbeat_timeout_ms:
                alerts.add("validation_stalled")
        elif validation_age is not None and (
                validation_age < -heartbeat_timeout_ms or validation_age > heartbeat_timeout_ms):
            alerts.add("validation_stalled")
    else:
        validation_age = None

    heartbeat_at = status.get("heartbeat_at")
    last_timeline = status.get("last_timeline_at_ms")
    timeline_age = _age(now_ms, last_timeline)
    previous_bytes = status.get("timeline_bytes")
    if last_timeline is not None and not _integer(last_timeline):
        alerts.add("status_invalid")
    if timeline_age is not None and timeline_age < -heartbeat_timeout_ms:
        alerts.add("status_invalid")
    if previous_bytes is not None and not _integer(previous_bytes):
        alerts.add("status_invalid")
    feed_data = status.get("feeds")
    if feed_data is not None and not isinstance(feed_data, dict):
        alerts.add("status_invalid")
    feeds, stale_feeds = _feed_summary(feed_data, now_ms, feed_stale_ms)
    capture_running = phase == "running"
    if capture_running and stale_feeds:
        alerts.add("feed_outage")

    subscribed = market.get("subscribed_games")
    discovery_age = None
    discovery_healthy = None
    if type(subscribed) is int and subscribed == 0:
        discovery_age = market.get("idle_discovery_silence_ms")
        if not _number(discovery_age):
            discovery_age = _age(now_ms, market.get("last_idle_discovery_at_ms"))
        if capture_running and (market.get("idle_discovery_outage") is True or (
                _number(discovery_age) and discovery_age > feed_stale_ms)):
            discovery_healthy = False
            alerts.add("feed_outage")
        elif _number(discovery_age):
            discovery_healthy = True
    elif _integer(subscribed) and subscribed > 0:
        silence = market.get("book_silence_ms")
        if capture_running and (market.get("book_outage") is True or (
                _number(silence) and silence > feed_stale_ms)):
            alerts.add("feed_outage")
    if capture_running and market.get("input_outage") is True:
        alerts.add("feed_outage")

    # A quiet fixture is healthy while its per-feed or idle-discovery evidence
    # is fresh. Only flag a stopped writer when inputs independently look live.
    input_fresh = bool(feeds) and not stale_feeds
    if subscribed == 0 and _number(discovery_age) and discovery_age <= feed_stale_ms:
        input_fresh = True
    if capture_running and timeline_age is not None and timeline_age > timeline_stale_ms and input_fresh:
        alerts.add("capture_stalled")

    pid = status.get("child_pid")
    service_child_alive = service.get("child_alive")
    service_child_health = service.get("child_health")
    if service_child_health is not None and (
            not isinstance(service_child_health, str)
            or service_child_health not in {"running", "validating", "not_running"}):
        alerts.add("status_invalid")
    if capture_running and (service_child_alive is False or
                   (isinstance(service_child_health, str) and
                    service_child_health in {"not_running", "failed", "exited"}) or
                   (process_alive is False and _integer(pid) and pid > 0)):
        alerts.add("child_process_dead")
    if phase in INTERRUPTED_PHASES:
        alerts.add("capture_interrupted")
    if phase in FAILED_PHASES or phase == "damaged" or any(
            isinstance(status.get(name), dict) and status[name].get("passed") is False
            for name in ("audit", "replay")):
        alerts.add("final_validation_failed")

    disk_value = status.get("disk_bytes")
    if disk_value is not None and not isinstance(disk_value, dict):
        alerts.add("status_invalid")
    disk = disk_value if isinstance(disk_value, dict) else {}
    free = disk.get("free")
    total = disk.get("total")
    if ((free is not None and not _integer(free)) or (total is not None and not _integer(total))
            or (_integer(free) and _integer(total) and (total == 0 or free > total))):
        alerts.add("status_invalid")
    valid_disk = _integer(free) and _integer(total) and total > 0 and free <= total
    free_pct = 100.0 * (free / total) if valid_disk else None
    if _integer(free) and (free < min_free_bytes or
                           (free_pct is not None and free_pct < min_free_percent)):
        alerts.add("disk_pressure")

    strategies = status.get("strategies")
    if isinstance(strategies, dict):
        strategy_rows = [{"name": name if name in VALID_STRATEGIES else "custom",
                          "enabled": row.get("enabled") if type(row.get("enabled")) is bool else None,
                          "status": row.get("status") if isinstance(row.get("status"), str)
                          and row.get("status") in VALID_STRATEGY_STATES else "unknown"}
                         for name, row in strategies.items() if isinstance(name, str) and isinstance(row, dict)]
    elif isinstance(strategies, list):
        strategy_rows = [{"name": row["name"] if row["name"] in VALID_STRATEGIES else "custom",
                          "enabled": row.get("enabled") if type(row.get("enabled")) is bool else None,
                          "status": row.get("status") if isinstance(row.get("status"), str)
                          and row.get("status") in VALID_STRATEGY_STATES else "unknown"}
                         for row in strategies if isinstance(row, dict) and isinstance(row.get("name"), str)]
    else:
        if strategies is not None:
            alerts.add("status_invalid")
        strategy_rows = []
    disabled = sorted(row["name"] for row in strategy_rows if row["enabled"] is False)
    resume_attempts = service.get("resume_attempts", status.get("restart_attempts"))
    if not _integer(resume_attempts):
        resume_attempts = None
    revision_value = service.get("pinned_revision", service.get("revision", status.get("git_revision")))
    digest_value = service.get("binary_digest", service.get("pinned_digest", service.get("binary_sha256")))
    run_id = status.get("run_id") or service.get("run_id")
    revision = revision_value if isinstance(revision_value, str) and REVISION.fullmatch(revision_value) else None
    digest = digest_value if isinstance(digest_value, str) and DIGEST.fullmatch(digest_value) else None
    run_id = run_id if isinstance(run_id, str) and RUN_ID.fullmatch(run_id) else None
    if any(value is not None and safe is None for value, safe in (
            (revision_value, revision),
            (digest_value, digest),
            (status.get("run_id") or service.get("run_id"), run_id))):
        alerts.add("status_invalid")
    deadline_value = service.get("original_deadline_at_ms", service.get("deadline_at_ms"))
    if deadline_value is not None and not _integer(deadline_value):
        alerts.add("status_invalid")
    return {
        "schema_version": SCHEMA_VERSION,
        "checked_at_ms": now_ms,
        "healthy": not alerts,
        "source_available": True,
        "run_id": run_id,
        "phase": phase,
        "pinned_revision": revision if isinstance(revision, str) else None,
        "pinned_digest": digest if isinstance(digest, str) else None,
        "original_deadline_at_ms": deadline_value if _integer(deadline_value) else None,
        "heartbeat_age_ms": heartbeat_age,
        "validation_heartbeat_age_ms": validation_age,
        "last_timeline_at_ms": last_timeline if _integer(last_timeline) else None,
        "timeline_age_ms": timeline_age,
        "timeline_bytes": previous_bytes if _integer(previous_bytes) else None,
        "timeline_growth_bytes": None,
        "last_successful_discovery_age_ms": discovery_age if _number(discovery_age) else None,
        "idle_discovery_healthy": discovery_healthy,
        "feeds": feeds,
        "feed_telemetry_available": bool(feeds),
        "stale_feeds": stale_feeds,
        "strategies": strategy_rows,
        "disabled_strategies": disabled,
        "resume_attempts": resume_attempts,
        "disk_free_bytes": free if _integer(free) else None,
        "disk_free_percent": free_pct,
        "alerts": sorted(alerts),
    }


def _read_local(path):
    try:
        return json.loads(path.read_text(encoding="utf-8")), None
    except FileNotFoundError:
        return None, "status_missing"
    except (OSError, UnicodeError, json.JSONDecodeError):
        return None, "status_invalid"


def _read_remote(host, remote_path, timeout):
    path = PurePosixPath(remote_path)
    host_ok = isinstance(host, str) and bool(host) and all(
        ch.isalnum() or ch in "_.@:-" for ch in host)
    if not path.is_absolute() or ".." in path.parts or not host_ok or host.startswith("-"):
        return None, "status_invalid"
    command = "cat -- " + shlex.quote(str(path))
    try:
        result = subprocess.run(
            ["ssh", "-oBatchMode=yes", "-oConnectTimeout=5", "--", host, command],
            check=False, capture_output=True, text=True, timeout=timeout,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None, "host_heartbeat_missing"
    if result.returncode:
        return None, "host_heartbeat_missing"
    try:
        return json.loads(result.stdout), None
    except json.JSONDecodeError:
        return None, "status_invalid"


def _read_state(path):
    try:
        state = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(state, dict) and isinstance(state.get("active_alerts"), list):
            state["active_alerts"] = {
                code for code in state["active_alerts"]
                if isinstance(code, str) and code in ALERT_TITLES
            }
            return state
    except (OSError, UnicodeError, json.JSONDecodeError):
        pass
    return {"active_alerts": set()}


def _atomic_json(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, pending = tempfile.mkstemp(prefix="." + path.name + ".", suffix=".tmp", dir=path.parent)
    try:
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as stream:
            json.dump(data, stream, indent=2, sort_keys=True)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(pending, path)
    finally:
        try:
            os.unlink(pending)
        except FileNotFoundError:
            pass


def _deliver(url, kind, code, opener=urlopen):
    if code not in ALERT_TITLES or kind not in {"alert", "recovery"}:
        raise ValueError("invalid paper health transition")
    parsed = urlparse(url)
    if parsed.scheme not in {"https", "http"} or not parsed.netloc:
        raise ValueError("invalid webhook URL")
    title = ALERT_TITLES.get(code, "Paper health condition cleared")
    prefix = "RECOVERY" if kind == "recovery" else "ALERT"
    payload = {
        "source": "strathub-paper-health",
        "kind": kind,
        "code": code,
        "text": f"{prefix}: {title} ({code})",
    }
    request = Request(url, data=json.dumps(payload).encode(),
                      headers={"Content-Type": "application/json"}, method="POST")
    with opener(request, timeout=10) as response:
        status = getattr(response, "status", 200)
        if status < 200 or status >= 300:
            raise OSError("webhook rejected alert")


def _transitions(current, state_path, webhook_url, run_id=None, timeline_bytes=None,
                 source_available=True):
    if not state_path:
        return _transitions_unlocked(current, None, webhook_url, run_id, timeline_bytes,
                                     source_available)
    state_path.parent.mkdir(parents=True, exist_ok=True)
    lock_path = state_path.with_name(state_path.name + ".lock")
    with lock_path.open("a", encoding="utf-8") as lock:
        fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
        return _transitions_unlocked(current, state_path, webhook_url, run_id, timeline_bytes,
                                     source_available)


def _transitions_unlocked(current, state_path, webhook_url, run_id=None, timeline_bytes=None,
                          source_available=True):
    old_state = _read_state(state_path) if state_path else {"active_alerts": set()}
    previous = old_state["active_alerts"]
    if not source_available:
        current = current | previous
    raised = sorted(current - previous)
    recovered = sorted(previous - current)
    active = set(previous)
    prior_bytes = old_state.get("timeline_bytes")
    growth = timeline_bytes - prior_bytes if _integer(timeline_bytes) and _integer(prior_bytes) else None
    if old_state.get("run_id") != run_id:
        growth = None
    failed = []
    for kind, codes in (("alert", raised), ("recovery", recovered)):
        for code in codes:
            if webhook_url:
                try:
                    _deliver(webhook_url, kind, code)
                except Exception:
                    failed.append(code)
                    continue
            if kind == "alert":
                active.add(code)
            else:
                active.discard(code)
            if state_path:
                _atomic_json(state_path, {"schema_version": SCHEMA_VERSION,
                                          "active_alerts": sorted(active), "run_id": run_id,
                                          "timeline_bytes": timeline_bytes})
    if state_path:
        _atomic_json(state_path, {"schema_version": SCHEMA_VERSION,
                                  "active_alerts": sorted(active), "run_id": run_id,
                                  "timeline_bytes": timeline_bytes})
    return {"raised": raised, "recovered": recovered,
            "delivery_configured": bool(webhook_url), "delivery_failed": sorted(failed),
            "timeline_growth_bytes": growth}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--status", type=Path, help="Local supervisor status.json")
    source.add_argument("--ssh-target", help="Read a remote status file over SSH from a separate monitor host")
    parser.add_argument("--remote-status", help="Absolute remote status.json path (requires --ssh-target)")
    parser.add_argument("--ssh-timeout", type=float, default=10.0)
    parser.add_argument("--state-file", type=Path, default=Path("paper-health-state.json"))
    parser.add_argument("--output", type=Path, help="Write machine status here instead of stdout")
    parser.add_argument("--webhook-env", default="PAPER_HEALTH_WEBHOOK_URL",
                        help="Environment variable containing a private JSON webhook URL")
    parser.add_argument("--heartbeat-timeout-seconds", type=float, default=15)
    parser.add_argument("--feed-stale-seconds", type=float, default=125)
    parser.add_argument("--timeline-stale-seconds", type=float, default=125)
    parser.add_argument("--min-free-bytes", type=int, default=2 * 1024**3)
    parser.add_argument("--min-free-percent", type=float, default=5.0)
    args = parser.parse_args(argv)
    if args.ssh_target and not args.remote_status:
        parser.error("--ssh-target requires --remote-status")
    if args.remote_status and not args.ssh_target:
        parser.error("--remote-status requires --ssh-target")
    timeouts = (args.heartbeat_timeout_seconds, args.feed_stale_seconds,
                args.timeline_stale_seconds, args.ssh_timeout)
    if any(not math.isfinite(value) or value <= 0 for value in timeouts):
        parser.error("timeouts must be positive")
    if args.min_free_bytes < 0 or not 0 <= args.min_free_percent <= 100:
        parser.error("disk thresholds must be nonnegative and at most 100 percent")
    if args.status and args.output and args.status.resolve() == args.output.resolve():
        parser.error("--output cannot replace the supervisor status file")
    if args.status and args.state_file.resolve() == args.status.resolve():
        parser.error("--state-file cannot replace the supervisor status file")
    if args.output and args.output.resolve() == args.state_file.resolve():
        parser.error("--output and --state-file must be different files")

    process_alive = None
    if args.status:
        status, source_error = _read_local(args.status)
        if status is not None and isinstance(status, dict):
            pid = status.get("child_pid")
            service = status.get("service") if isinstance(status.get("service"), dict) else {}
            if (status.get("phase") == "running" or service.get("lifecycle") == "running") \
                    and _integer(pid) and pid > 0:
                try:
                    os.kill(pid, 0)
                    process_alive = True
                except ProcessLookupError:
                    process_alive = False
                except PermissionError:
                    process_alive = True
        try:
            usage = shutil.disk_usage(args.status.parent)
            disk = {"total": usage.total, "used": usage.used, "free": usage.free}
        except OSError:
            disk = {}
    else:
        status, source_error = _read_remote(args.ssh_target, args.remote_status, args.ssh_timeout)
        disk = None

    result = evaluate(
        status, process_alive=process_alive, source_error=source_error,
        heartbeat_timeout_ms=int(args.heartbeat_timeout_seconds * 1000),
        feed_stale_ms=int(args.feed_stale_seconds * 1000),
        timeline_stale_ms=int(args.timeline_stale_seconds * 1000),
        min_free_bytes=args.min_free_bytes, min_free_percent=args.min_free_percent,
    )
    if disk and result["disk_free_bytes"] is None:
        result["disk_free_bytes"] = disk.get("free")
        result["disk_free_percent"] = 100 * disk["free"] / disk["total"] if disk["total"] else None
        if disk["free"] < args.min_free_bytes or result["disk_free_percent"] < args.min_free_percent:
            result["alerts"] = sorted(set(result["alerts"]) | {"disk_pressure"})
            result["healthy"] = False

    webhook_url = os.environ.get(args.webhook_env)
    transition = _transitions(set(result["alerts"]), args.state_file, webhook_url,
                              result["run_id"], result["timeline_bytes"],
                              result["source_available"])
    result["timeline_growth_bytes"] = transition["timeline_growth_bytes"]
    result["transitions"] = transition
    if args.output:
        _atomic_json(args.output, result)
    else:
        json.dump(result, sys.stdout, indent=2, sort_keys=True)
        sys.stdout.write("\n")
    return 2 if transition["delivery_failed"] else (0 if result["healthy"] else 1)


if __name__ == "__main__":
    raise SystemExit(main())
