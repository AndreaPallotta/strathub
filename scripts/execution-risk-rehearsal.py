#!/usr/bin/env python3
"""Run the paper/demo execution fixtures and produce a reviewed-evidence candidate."""

import argparse
import json
import os
import subprocess
from datetime import datetime, timezone
from pathlib import Path

CHECKS = (
    ("exposure_daily_risk_quote_age_and_rate", "strathub-cli",
     "demo_smoke::routing::risk::tests::enforce_exposure_daily_budget_and_freshness"),
    ("passive_order_depth_and_price", "strathub-cli",
     "demo_smoke::routing::risk::tests::passive_entry_requires_the_live_bid_and_safe_book_depth"),
    ("matching_passive_signal_and_live_order", "strathub-cli",
     "demo_smoke::routing::recovery_report::tests::strategy_order_requires_the_same_fresh_passive_signal"),
    ("partial_fills_and_ambiguous_acknowledgement", "strathub-cli",
     "demo_smoke::routing::risk::tests::reconcile_partial_fills_and_unacknowledged_orders"),
    ("position_reduction_and_external_change", "strathub-cli",
     "demo_smoke::routing::risk::tests::bounded_demo_reduction_reconciles_partial_exit_fees_cash_and_residual"),
    ("interrupted_acknowledgement", "strathub-cli",
     "demo_smoke::routing::tests::restart_test_only_interrupts_after_an_unfilled_acknowledgement"),
    ("restart_with_saved_terminal_result", "strathub-cli",
     "demo_smoke::routing::tests::journal_can_resume_after_result_is_persisted"),
    ("offline_journal_recovery", "strathub-cli",
     "demo_smoke::routing::recovery_report::tests::replay_matches_restarts_partial_fills_reductions_and_settlement"),
    ("offline_rejected_or_lost_order", "strathub-cli",
     "demo_smoke::routing::recovery_report::tests::expired_absence_requires_matching_fault_and_never_confuses_rate_limits_with_rejection"),
    ("offline_journal_integrity", "strathub-cli",
     "demo_smoke::routing::recovery_report::tests::offline_review_fails_closed_on_bad_receipts_locked_or_modified_journals"),
    ("persisted_halt_and_reservations", "strathub-cli",
     "demo_smoke::safety::tests::halt_persists_and_preserves_the_daily_reservation"),
    ("venue_rejection_cancel_and_ioc_wire_contract", "strathub-feeds",
     "kalshi_demo::tests::demo_requests_sign_without_query_or_exposing_secrets"),
    ("cross_venue_event_exposure", "strathub-engine",
     "runtime::routing_gate_tests::event_risk_includes_other_venues_and_survives_subscription_changes"),
    ("demo_binary_settlement_and_risk_rollover", "strathub-cli",
     "demo_smoke::routing::settlement::tests::accepts_only_the_journaled_position_and_exact_binary_payout"),
    ("production_read_only_bid_rehearsal", "strathub-feeds",
     "kalshi_demo::production::tests::production_preflight_sends_only_scoped_get_requests"),
    ("separate_signing_keys_and_ids", "strathub-feeds",
     "kalshi_demo::production::tests::reject_demo_id_or_signer_reuse_before_production_reads"),
    ("read_only_scope_and_primary_account", "strathub-feeds",
     "kalshi_demo::production::tests::rejects_write_scope_duplicate_identity_and_other_subaccounts"),
    ("synthetic_restart_feed_rotation_and_settlement", "strathub-cli",
     "shadow_bundle::unattended_tests::audits_48_recorded_hours_across_restart_rotation_and_settlement"),
)


def source_state():
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    dirty = bool(subprocess.check_output(["git", "status", "--porcelain"], text=True).strip())
    return revision, dirty


def run_package(package, tests, revision):
    # Use one libtest invocation per target. A matching total from a different
    # test binary cannot substitute for a named test result.
    target = ["--bin", "strathub"] if package == "strathub-cli" else ["--lib"]
    env = {k: v for k, v in os.environ.items()
           if not k.upper().startswith(("KALSHI_", "POLYMARKET_", "ODDS_API_"))}
    env["STRATHUB_GIT_REVISION"] = revision
    result = subprocess.run(
        ["cargo", "test", "--locked", "-p", package, *target, "--", "--exact",
         "--format", "pretty", "--color", "never", "--test-threads", "1", *tests],
        text=True, capture_output=True, check=False, env=env,
    )
    lines = result.stdout.splitlines()
    passed = {test for test in tests if lines.count(f"test {test} ... ok") == 1}
    summary = f"test result: ok. {len(tests)} passed; 0 failed; 0 ignored;"
    if result.returncode != 0 or sum(line.startswith(summary) for line in lines) != 1:
        print(f"{package} failed or did not run exactly the expected fixtures")
        # A panic or process error can happen after individual successes.
        return set()
    return passed


def rehearse():
    revision, dirty = source_state()
    unchanged = True
    results = {}
    for package in dict.fromkeys(pkg for _, pkg, _ in CHECKS):
        tests = [test for _, pkg, test in CHECKS if pkg == package]
        results[package] = run_package(package, tests, revision)
        head, changed = source_state()
        dirty |= changed
        unchanged &= head == revision
    checks = [dict(check=name, test=test, package=pkg, passed=test in results[pkg])
              for name, pkg, test in CHECKS]
    if dirty or not unchanged:
        print("The rehearsal requires one clean revision throughout the run.")
    passed = not dirty and unchanged and all(check["passed"] for check in checks)
    return {
        "schema_version": 2,
        "build_revision": revision,
        "working_tree_dirty": dirty,
        "revision_unchanged": unchanged,
        "completed_at": datetime.now(timezone.utc).isoformat(),
        "environment": "offline_fixtures",
        "production_armed": False,
        "live_demo_rehearsal_verified": False,
        "status": "pass" if passed else "fail",
        "checks": checks,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", required=True, type=Path)
    args = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    if Path.cwd() != root:
        parser.error("run the rehearsal from the repository root")
    if args.report.exists():
        parser.error("choose a new report path")
    # Keep an in-repository output from changing the source state during testing.
    report = rehearse()
    with args.report.open("x", encoding="utf-8", newline="\n") as output:
        json.dump(report, output, indent=2)
        output.write("\n")
    print(f"Execution fixture report: {args.report}")
    if report["status"] != "pass":
        raise SystemExit(1)


if __name__ == "__main__":
    main()
