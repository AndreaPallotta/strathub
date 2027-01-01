#!/usr/bin/env python3
"""Refuse non-alpha publishing when the reviewed release evidence is missing."""

import argparse
import json
import re
import subprocess
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import urlsplit

from release_evidence import (
    artifact, check_candidate, check_demo, check_fixtures, check_holdout,
    check_paper, check_production, decode, integer, require,
)


TAG = re.compile(r"v(?P<version>[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?)")
ALPHA = re.compile(r"v[0-9]+\.[0-9]+\.[0-9]+-alpha(?:\.?[0-9]+)?")
MARKET_TICKER = re.compile(r"[A-Z0-9-]{1,80}")
PLATFORMS = {"linux-x64", "windows-x64", "macos-arm64", "macos-x64"}


def reviewed(record, label, repository):
    require(isinstance(record, dict) and record.get("status") == "pass",
            f"{label} must have a reviewed passing result")
    link = urlsplit(record.get("review_url", ""))
    prefix = f"/{repository}/"
    require(link.scheme == "https" and link.netloc == "github.com"
            and link.path.startswith(prefix)
            and re.fullmatch(r"(?:pull/\d+|issues/\d+|actions/runs/\d+(?:/job/\d+)?)/?",
                             link.path[len(prefix):]),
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


def check_canary(canary, plan, halt, now):
    allowed, _, starts, ends = approved_window(plan)
    require(ends <= now, "The approved canary window has not ended")
    for record in (canary, halt):
        require(record.get("account_alias") == plan["account_alias"]
                and record.get("candidate") == plan["candidate"],
                "Canary and halt must identify the approved account and strategy")
    for key in (canary.keys() & plan.keys()) - {"review_url", "status"}:
        require(canary[key] == plan[key], f"Canary changed the approved {key}")
    require(canary.get("reconciled") is True, "Canary requires reconciled results")
    routed = markets(canary.get("routed_markets"), "Canary order evidence")
    require(routed.issubset(allowed), "Canary orders exceeded the approved market allowlist")
    for limit, observed in (
        ("max_order_contracts", "largest_order_contracts"),
        ("max_exposure_cents", "peak_exposure_cents"),
        ("stop_loss_cents", "peak_loss_cents"),
    ):
        require(type(canary.get(observed)) is int and 0 <= canary[observed] <= plan[limit],
                f"Canary {observed} must be recorded within {limit}")
    require(canary["largest_order_contracts"] > 0, "Canary must have a recorded submitted order")
    first = timestamp(canary.get("first_order_at"), "First canary order")
    last = timestamp(canary.get("last_order_at"), "Last canary order")
    require(starts <= first <= last <= ends, "Canary orders exceeded the approved time window")

    halted = timestamp(halt["halted_at"], "Canary halt")
    require(last <= halted <= now and halt.get("reconciled") is True
            and halt.get("halted") is True and integer(halt.get("resting_orders"))
            and integer(halt.get("exposure_cents"))
            and halt["resting_orders"] == halt["exposure_cents"] == 0,
            "Kill switch must be recorded after the last order with no remaining exposure")


def check_prerequisites(evidence, root, repository):
    require(evidence.get("schema_version") == 2, "Invalid canary plan schema")
    require(TAG.fullmatch(evidence.get("tag", "")) and not ALPHA.fullmatch(evidence["tag"]),
            "Canary approval must identify the planned non-alpha tag")
    for name in ("paper_trial", "holdout", "demo_strategy", "demo_lifecycle", "production_preflight",
                 "production_rehearsal", "packaging", "canary"):
        reviewed(evidence.get(name), name, repository)
    canary = evidence["canary"]
    candidate = canary["candidate"]
    check_candidate(candidate)
    allowed, approved, _, ends = approved_window(canary)
    approved_ms = int(approved.timestamp() * 1000)
    paper = evidence["paper_trial"]
    check_paper(artifact(root, paper, "audit"), artifact(root, paper, "replay"), approved_ms)
    check_holdout(artifact(root, evidence["holdout"]), candidate, approved_ms)
    check_demo(artifact(root, evidence["demo_lifecycle"]), candidate)
    require(evidence["demo_strategy"].get("candidate") == candidate,
            "Demo strategy review differs from the candidate")
    fixtures = artifact(root, evidence["production_rehearsal"])
    check_fixtures(fixtures, candidate)
    require(timestamp(fixtures["completed_at"], "Fixture completion") <= approved,
            "Execution fixtures must precede operator approval")
    production = evidence["production_preflight"]
    require(production.get("account_alias") == canary["account_alias"],
            "Production preflight must identify the reviewed account")
    reports = production["reports"]
    require(isinstance(reports, list) and len(reports) == len(allowed),
            "Every approved market needs its own production rehearsal")
    rehearsals = [check_production(artifact(root, ref), candidate, canary, approved_ms)
                  for ref in reports]
    require({market for market, _ in rehearsals} == allowed,
            "Production rehearsals must cover the approved market allowlist")
    require(len({binding for _, binding in rehearsals}) == 1,
            "Production rehearsals must use the same primary read credential")
    packaging = evidence["packaging"]
    platforms = packaging.get("platforms")
    require(packaging.get("build_revision") == candidate["model_version"]
            and isinstance(platforms, list) and len(platforms) == len(PLATFORMS)
            and set(platforms) == PLATFORMS, "Packaging must cover all targets on the candidate build")
    return approved, ends


def check_build(root, plan):
    revision = plan["canary"]["candidate"]["model_version"]
    sources = ["crates", "Cargo.toml", "Cargo.lock", "src-tauri", "ui", "scripts",
               "package.json", "package-lock.json", ".github/workflows/release.yml"]
    def git(*args):
        return subprocess.run(["git", *args], cwd=root, capture_output=True, check=False)
    untracked = git("ls-files", "--others", "--exclude-standard", "--", *sources)
    require(git("merge-base", "--is-ancestor", revision, "HEAD").returncode == 0
            and git("diff", "--quiet", revision, "HEAD", "--", *sources).returncode == 0
            and git("diff", "--cached", "--quiet", "HEAD", "--", *sources).returncode == 0
            and git("diff", "--quiet", "HEAD", "--", *sources).returncode == 0
            and untracked.returncode == 0 and not untracked.stdout,
            "The candidate build is missing from history or its release sources changed")


def check_plan(path, root, repository, now):
    evidence = decode(path.read_bytes())
    approved, ends = check_prerequisites(evidence, root, repository)
    require(approved <= now < ends, "Canary approval is future-dated or the window has ended")
    check_build(root, evidence)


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
    require(record_path.resolve().is_relative_to(root.resolve()), "Release record must be inside the checkout")
    evidence = decode(record_path.read_bytes())
    require(evidence.get("schema_version") == 2 and evidence.get("tag") == tag,
            "Release evidence does not identify this tag and schema")
    plan = artifact(root, evidence, "approved_plan")
    require(plan.get("tag") == tag, "The approved plan must cover this tag")
    check_prerequisites(plan, root, repository)
    check_build(root, plan)
    reviewed(evidence.get("kill_switch"), "kill_switch", repository)
    reviewed(evidence.get("canary"), "canary", repository)
    check_canary(evidence["canary"], plan["canary"], evidence["kill_switch"], datetime.now(timezone.utc))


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
    except (OSError, ValueError, KeyError, TypeError, AttributeError, OverflowError) as error:
        parser.exit(1, f"Release gate: {error}\n")


if __name__ == "__main__":
    main()
