#!/usr/bin/env python3
"""Run the paper/demo execution fixtures and produce a reviewed-evidence candidate."""

import argparse
import json
import re
import subprocess
from datetime import datetime, timezone
from pathlib import Path

CHECKS = (
    ("exposure_daily_risk_quote_age_and_rate", "strathub-cli",
     "demo_smoke::routing::risk::tests::enforce_exposure_daily_budget_and_freshness"),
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


def run_check(name, package, test):
    result = subprocess.run(
        ["cargo", "test", "--locked", "-p", package, test, "--", "--exact"],
        text=True, capture_output=True, check=False,
    )
    passed = result.returncode == 0 and bool(re.search(r"test result: ok\. 1 passed;", result.stdout))
    if not passed:
        print(f"{name} failed or did not run exactly one fixture")
    return {"check": name, "test": test, "package": package, "passed": passed}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", required=True, type=Path)
    args = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    if Path.cwd() != root:
        parser.error("run the rehearsal from the repository root")
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    dirty = bool(subprocess.check_output(["git", "status", "--porcelain"], text=True).strip())
    with args.report.open("x", encoding="utf-8") as output:
        checks = [run_check(*check) for check in CHECKS]
        passed = all(check["passed"] for check in checks)
        report = {
            "schema_version": 1,
            "build_revision": revision,
            "working_tree_dirty": dirty,
            "completed_at": datetime.now(timezone.utc).isoformat(),
            "environment": "offline_fixtures",
            "production_armed": False,
            "live_demo_rehearsal_verified": False,
            "status": "pass" if passed else "fail",
            "checks": checks,
        }
        json.dump(report, output, indent=2)
        output.write("\n")
    print(f"Execution fixture report: {args.report}")
    if not passed:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
