#!/usr/bin/env python3
"""Refuse non-alpha publishing when the reviewed release evidence is missing."""

import argparse
import json
import re
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import urlsplit


TAG = re.compile(r"v(?P<version>[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?)")
ALPHA = re.compile(r"v[0-9]+\.[0-9]+\.[0-9]+-alpha(?:\.?[0-9]+)?")
MARKET_TICKER = re.compile(r"[A-Z0-9-]{1,80}")
PLATFORMS = {"linux-x64", "windows-x64", "macos-arm64", "macos-x64"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def reviewed(record, label, repository):
    require(isinstance(record, dict) and record.get("status") == "pass",
            f"{label} must have a reviewed passing result")
    link = urlsplit(record.get("review_url", ""))
    prefix = f"/{repository}/"
    require(link.scheme == "https" and link.netloc == "github.com"
            and link.path.startswith(prefix)
            and re.match(r"(?:pull|issues|actions/runs)/[0-9]+(?:/|$)", link.path[len(prefix):]),
            f"{label} must link its evidence in the project repository")


def markets(values, label):
    require(isinstance(values, list) and values
            and all(isinstance(value, str) and MARKET_TICKER.fullmatch(value) for value in values),
            f"{label} requires an explicit list of Kalshi market tickers")
    require(len(set(values)) == len(values), f"{label} contains duplicate market tickers")
    return set(values)


def timestamp(value, label):
    require(isinstance(value, str), f"{label} requires an ISO timestamp")
    parsed = datetime.fromisoformat(value)
    require(parsed.utcoffset() is not None, f"{label} must be timezone-aware")
    return parsed


def approved_window(canary):
    require(canary.get("operator_approved") is True, "Canary requires prior operator approval")
    require(isinstance(canary.get("account_alias"), str) and canary["account_alias"].strip(),
            "Canary requires a redacted account alias")
    allowed = markets(canary.get("allowed_markets"), "Canary allowlist")
    for limit in ("max_order_contracts", "max_exposure_cents", "stop_loss_cents"):
        require(type(canary.get(limit)) is int and canary[limit] > 0,
                f"Canary requires a positive {limit}")
    approved = timestamp(canary.get("approved_at"), "Canary approval")
    starts = timestamp(canary.get("window_started_at"), "Canary start")
    ends = timestamp(canary.get("window_ended_at"), "Canary end")
    require(approved < starts < ends, "Canary approval must precede the ordered session window")
    require(isinstance(canary.get("rollback"), str) and canary["rollback"].strip(),
            "Canary requires a documented rollback")
    return allowed, approved, starts, ends


def check_canary(canary):
    allowed, _, starts, ends = approved_window(canary)
    require(canary.get("reconciled") is True, "Canary requires reconciled results")
    routed = markets(canary.get("routed_markets"), "Canary order evidence")
    require(routed.issubset(allowed), "Canary orders exceeded the approved market allowlist")
    for limit, observed in (
        ("max_order_contracts", "largest_order_contracts"),
        ("max_exposure_cents", "peak_exposure_cents"),
        ("stop_loss_cents", "peak_loss_cents"),
    ):
        require(type(canary.get(observed)) is int and 0 <= canary[observed] <= canary[limit],
                f"Canary {observed} must be recorded within {limit}")
    require(canary["largest_order_contracts"] > 0, "Canary must have a recorded submitted order")
    first = timestamp(canary.get("first_order_at"), "First canary order")
    last = timestamp(canary.get("last_order_at"), "Last canary order")
    require(starts <= first <= last <= ends, "Canary orders exceeded the approved time window")


def check_prerequisites(evidence, root, repository):
    for name in ("holdout", "demo_strategy", "demo_lifecycle", "production_preflight",
                 "production_rehearsal", "packaging"):
        reviewed(evidence.get(name), name, repository)
    report_path = (root / evidence["holdout"]["report_path"]).resolve()
    require(report_path.is_relative_to(root.resolve()), "Holdout report must be inside the checkout")
    scorecard = json.loads(report_path.read_text(encoding="utf-8"))
    scorecard = scorecard.get("scorecard", scorecard)
    require(scorecard.get("status") == "pass" and scorecard.get("verified_bundle_run_ids"),
            "Holdout scorecard must pass with verified replay evidence")
    require(set(evidence["packaging"].get("platforms", [])) == PLATFORMS,
            "Packaging evidence must cover all release targets")


def check_plan(path, root, repository, now):
    evidence = json.loads(path.read_text(encoding="utf-8"))
    require(evidence.get("schema_version") == 1, "Invalid canary plan schema")
    check_prerequisites(evidence, root, repository)
    canary = evidence.get("canary")
    reviewed(canary, "canary approval", repository)
    _, approved, _, ends = approved_window(canary)
    require(approved <= now < ends, "Canary approval is future-dated or the window has ended")


def check(tag, root, repository):
    if ALPHA.fullmatch(tag):
        return
    match = TAG.fullmatch(tag)
    require(match is not None, "Tag must identify a version")
    version = json.loads((root / "src-tauri/tauri.conf.json").read_text(encoding="utf-8"))["version"]
    require(match["version"] == version, "Release tag and desktop version disagree")
    record_path = root / "docs" / "release-evidence" / f"{tag}.json"
    if not record_path.is_file():
        raise ValueError(f"Non-alpha release evidence is missing at {record_path.relative_to(root)}")
    evidence = json.loads(record_path.read_text(encoding="utf-8"))
    require(evidence.get("schema_version") == 1 and evidence.get("tag") == tag,
            "Release evidence does not identify this tag and schema")
    check_prerequisites(evidence, root, repository)
    reviewed(evidence.get("kill_switch"), "kill_switch", repository)
    reviewed(evidence.get("canary"), "canary", repository)
    check_canary(evidence["canary"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--tag")
    mode.add_argument("--canary-plan", type=Path, help="Validate reviewed evidence and a planned window")
    parser.add_argument("--repository", required=True)
    args = parser.parse_args()
    try:
        if args.canary_plan:
            check_plan(args.canary_plan, Path.cwd(), args.repository, datetime.now(timezone.utc))
            print("Canary approval record and prerequisite evidence validated.")
        else:
            check(args.tag, Path.cwd(), args.repository)
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
        parser.exit(1, f"Release gate: {error}\n")


if __name__ == "__main__":
    main()
