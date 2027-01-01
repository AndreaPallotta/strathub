"""Synthetic fixtures for the offline gate. All evidence lives in a temporary directory."""

import hashlib
import json
import os
import runpy
import subprocess
import sys
import tempfile
import unittest
from copy import deepcopy
from datetime import datetime, timezone
from pathlib import Path
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1]
with patch.object(sys, "path", [str(SCRIPTS), *sys.path]):
    gate = runpy.run_path(str(SCRIPTS / "release-readiness.py"))
    import release_evidence as evidence


REPO = "test/fixture"
TAG = "v9.1.0"
REV = "a" * 40
NOW = datetime(2024, 5, 1, 12, 5, tzinfo=timezone.utc)
APPROVAL = "2024-05-01T12:00:00Z"
CANDIDATE = dict(strategy_id="mean_reversion_mm", model_version=REV,
                 venue="kalshi", execution_profile="post_only_yes_one_contract_v1")
PASS = dict(status="pass", review_url=f"https://github.com/{REPO}/issues/1")
MARKET = "KXNFLGAME-TEST"
SCOPE = dict(candidate=CANDIDATE, account_alias="test")


def paper_reports():
    duration = evidence.TRIAL_MS
    identity = dict(run_id="paper-test", git_revision=REV, started_at_ms=1)
    accounting = dict(market_events=42, fills=2, total_pnl_usd=0.5,
                      realized_pnl_usd=0.5, unrealized_pnl_usd=0, fees_usd=0.05)
    audit = dict(**identity, completed_48h_with_restart=True, session_status="completed",
                 final_summary_present=True, post_deadline_market_events=0, restart_count=1,
                 duration_ms=duration, elapsed_ms=duration,
                 market_data_coverage=dict(status="covered", idle_discovery=dict(outages=0),
                                           subscribed_books=dict(outages=0)),
                 recording_coverage=dict(status="covered", gap_count=0),
                 reconstructed_account=dict(**accounting, run_id="paper-test",
                                            verified_through_entry=100, processing_error_recorded=False))
    replay = dict(**identity, verified=True, summary=dict(**accounting, status="completed",
                  dashboard_controls_changed=False, finished_at_ms=duration + 1, timeline_entries=100))
    return audit, replay


def holdout():
    protocol = dict(model_version=REV, strategy_id=CANDIDATE["strategy_id"], min_games=30, baseline_id="fixture",
                    frozen_at_ms=1, holdout_start_ms=2, max_brier_score=0.2,
                    max_settled_drawdown_usd=1.0)
    games = [dict(game_id=str(i), kickoff_at_ms=100 + i, decision_at_ms=100 + i,
                  model_input_at_ms=90, baseline_input_at_ms=1, completed_at_ms=200 + i,
                  outcome=True, model_probability=0.75, baseline_probability=0.5,
                  model_net_pnl_usd=0.25, baseline_net_pnl_usd=0.0,
                  proposition="Example wins", evidence=f"fixture-row-{i}",
                  bundle_run_id="fixture-run", routing="verified") for i in range(30)]
    records = {g["game_id"]: dict(replay_verified=True, bundle_run_id="fixture-run",
               routing_blockers=[], residual_exposure=False, unmapped_strategy_positions=False)
               for g in games}
    return dict(protocol=protocol, games=games,
                source=dict(candidate=CANDIDATE.copy(), replay_revision=REV,
                            frozen_model_reconstructed=True, frozen_capture_configuration=dict(git_revision=REV),
                            game_evidence=records),
                scorecard=dict(status="pass", protocol=protocol, held_out_games=30,
                               verified_bundle_run_ids=["fixture-run"],
                               routing=dict(status="pass", verified_games=30, failed_games=0, unverified_games=0),
                               calibration=dict(status="pass", games=30, model_brier=0.0625, baseline_brier=0.25),
                               economics=dict(status="pass", games=30, model_net_pnl_usd=7.5,
                                              baseline_net_pnl_usd=0.0, mean_paired_difference_usd=0.25,
                                              settled_drawdown_usd=0.0, paired_mean_approx_95_interval_usd=[0.25, 0.25])))


def demo():
    return dict(environment="kalshi_demo", source="offline_route_journal", status="complete",
                live_demo_rehearsal_verified=True, production_armed=False,
                active_intent=False, last_checkpoint_flat=True,
                checks=dict.fromkeys(evidence.DEMO_CHECKS, True),
                counts=dict(verified_transitions=10, **dict.fromkeys(evidence.DEMO_CHECKS.values(), 1)),
                strategy_route=dict(candidate=CANDIDATE.copy(), replay_verified=True,
                                    replayed_original_build=True, venue_order_matched=True,
                                    terminal_status="canceled", bid_cents=20, filled_hundredths=0))


def production():
    state = dict(environment="kalshi_production", scope="read", subaccount=0, account_balance_read=True,
                 primary_account_flat=True, market_status="active", market_trading_active=True,
                 read_credential_fingerprint="1" * 64, demo_signer_distinct=True,
                 production_armed=False, market_ticker=MARKET)
    return dict(environment="kalshi_production", scope="read", production_armed=False,
                candidate=CANDIDATE.copy(), samples=2, order_submitted=False, status="rehearsed",
                winner_rules_unchanged=True, signal_quote_at_ms=5000, decision_at_ms=5100, checked_at_ms=5500,
                rehearsal=dict(preflight=state, bid_cents=20, modeled_fee_cents=1, max_cost_cents=25,
                               modeled_cost_cents=21, contracts=1, book_requested_at_ms=5300, order_submitted=False))


def fixtures():
    return dict(schema_version=2, revision_unchanged=True,
                environment="offline_fixtures", status="pass", production_armed=False,
                live_demo_rehearsal_verified=False, working_tree_dirty=False, build_revision=REV,
                completed_at="2024-05-01T11:59:59Z",
                checks=[dict(check=name, package=pkg, test=test, passed=True)
                        for name, pkg, test in evidence.FIXTURES])


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.repo = self.root / "docs" / "release-evidence"
        self.repo.mkdir(parents=True)
        (self.root / "src-tauri").mkdir()
        (self.root / "src-tauri" / "tauri.conf.json").write_text(json.dumps({"version": TAG[1:]}))
        audit, replay = paper_reports()
        self.plan = dict(
            schema_version=2, tag=TAG,
            paper_trial=dict(**PASS, **self.save("audit", audit, "audit"), **self.save("replay", replay, "replay")),
            holdout=dict(**PASS, **self.save("holdout", holdout())),
            demo_lifecycle=dict(**PASS, **self.save("demo", demo())),
            demo_strategy=dict(**PASS, candidate=CANDIDATE),
            production_preflight=dict(**PASS, account_alias="test", reports=[self.save("production", production())]),
            production_rehearsal=dict(**PASS, **self.save("fixtures", fixtures())),
            packaging=dict(**PASS, platforms=sorted(gate["PLATFORMS"]), build_revision=REV),
            canary=dict(**PASS, **SCOPE, operator_approved=True, approved_at=APPROVAL, allowed_markets=[MARKET],
                        max_order_contracts=1, max_exposure_cents=30, stop_loss_cents=30,
                        window_started_at="2024-05-01T12:10:00Z", window_ended_at="2024-05-01T12:15:00Z",
                        rollback="Halt and reconcile"))
        self.release = dict(
            schema_version=2, tag=TAG, **self.save("plan", self.plan, "approved_plan"),
            canary=dict(**PASS, **SCOPE, reconciled=True, routed_markets=[MARKET],
                        largest_order_contracts=1, peak_exposure_cents=21, peak_loss_cents=0,
                        first_order_at="2024-05-01T12:11:00Z", last_order_at="2024-05-01T12:12:00Z"),
            kill_switch=dict(**PASS, **SCOPE, halted_at="2024-05-01T12:13:00Z", halted=True,
                             reconciled=True, resting_orders=0, exposure_cents=0))

    def save(self, name, obj, key="report"):
        path = self.repo / f"{name}.json"
        data = json.dumps(obj).encode("utf-8")
        path.write_bytes(data)
        return {f"{key}_path": str(path.relative_to(self.root)), f"{key}_sha256": hashlib.sha256(data).hexdigest()}

    def test_plan_and_tag_with_all_sections_and_alpha_bypass(self):
        gate["check"]("v9.0.0-alpha.2", self.root, REPO)
        self.save(TAG, self.release)
        with patch("subprocess.run") as git:
            git.return_value.returncode = 0
            git.return_value.stdout = b""
            gate["check_plan"](self.repo / "plan.json", self.root, REPO, NOW)
            gate["check"](TAG, self.root, REPO)
            self.assertEqual(git.call_count, 10)
            git.return_value.returncode = 1
            with self.assertRaisesRegex(ValueError, "candidate build"):
                gate["check"](TAG, self.root, REPO)

    def test_check_build_rejects_release_source_changes_in_real_git_repo(self):
        git_env = {key: value for key, value in os.environ.items()
                   if key not in {"GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"}}

        def git(*args):
            return subprocess.run(["git", *args], cwd=self.root, capture_output=True,
                                  check=True, text=True, env=git_env)

        git("init", "-q")
        git("config", "user.name", "Release gate test")
        git("config", "user.email", "release-gate@example.invalid")
        git("config", "core.hooksPath", "/dev/null")
        git("config", "commit.gpgsign", "false")
        for name in ("crates/core.rs", "scripts/check.py", "ui/app.js", "Cargo.toml",
                     "Cargo.lock", "src-tauri/app.json", "package.json", "package-lock.json",
                     ".github/workflows/release.yml", ".gitignore"):
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            content = "ui/target/\n" if name == ".gitignore" else "reviewed\n"
            path.write_text(content, encoding="utf-8")
        git("add", ".")
        git("commit", "-qm", "reviewed candidate")
        revision = git("rev-parse", "HEAD").stdout.strip()
        plan = {"canary": {"candidate": {"model_version": revision}}}
        gate["check_build"](self.root, plan)

        untracked = self.root / "scripts" / "new-release-check.py"
        untracked.write_text("unreviewed\n", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "candidate build"):
            gate["check_build"](self.root, plan)
        untracked.unlink()

        tracked = self.root / "scripts" / "check.py"
        tracked.write_text("staged source edit\n", encoding="utf-8")
        git("add", str(tracked.relative_to(self.root)))
        with self.assertRaisesRegex(ValueError, "candidate build"):
            gate["check_build"](self.root, plan)
        git("restore", "--staged", "--worktree", "scripts/check.py")

        tracked.write_text("unstaged source edit\n", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "candidate build"):
            gate["check_build"](self.root, plan)
        git("restore", "--worktree", "scripts/check.py")

        tracked.write_text("staged source edit\n", encoding="utf-8")
        git("add", "scripts/check.py")
        tracked.write_text("reviewed\n", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "candidate build"):
            gate["check_build"](self.root, plan)
        git("restore", "--staged", "scripts/check.py")

        evidence_file = self.root / "docs" / "release-evidence" / "review.json"
        evidence_file.parent.mkdir(parents=True, exist_ok=True)
        evidence_file.write_text("evidence-only\n", encoding="utf-8")
        git("add", "docs/release-evidence/review.json")
        (self.root / "ui" / "target" / "generated.rs").parent.mkdir()
        (self.root / "ui" / "target" / "generated.rs").write_text("ignored output\n", encoding="utf-8")
        gate["check_build"](self.root, plan)

        tracked.write_text("committed source edit\n", encoding="utf-8")
        git("add", "scripts/check.py")
        git("commit", "-qm", "unreviewed source change")
        tracked.write_text("reviewed\n", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "candidate build"):
            gate["check_build"](self.root, plan)

    def test_reject_changed_or_invalid_inputs_even_with_review_links(self):
        for label, section, key, value in (
                ("missing platform", "packaging", "platforms", ["linux-x64"]),
                ("approval after start", "canary", "approved_at", "2024-05-01T12:11:00Z"),
                ("wrong account", "production_preflight", "account_alias", "different"),
                ("no preflight", "production_preflight", "reports", []),
                ("wrong market", "canary", "allowed_markets", ["OTHER"]),
                ("relabelled strategy", "demo_strategy", "candidate", dict(CANDIDATE, strategy_id="nfl_in_game")),
                ("different repo", "demo_lifecycle", "review_url", "https://github.com/x/y/issues/1"),
                ("no operator", "canary", "operator_approved", False),
                ("invalid stop", "canary", "stop_loss_cents", True),
                ("cost exceeds stop", "canary", "stop_loss_cents", 20),
                ("stale file", "holdout", "report_sha256", "0" * 64),
                ("path escape", "holdout", "report_path", "../outside.json")):
            plan = deepcopy(self.plan)
            plan[section][key] = value
            with self.subTest(label), self.assertRaises(ValueError):
                gate["check_prerequisites"](plan, self.root, REPO)

    def test_holdout_checks_rows_and_recomputes_outcomes(self):
        for path, value in (
                (("source", "candidate", "strategy_id"), "nfl_in_game"),
                (("source", "candidate", "venue"), "kalshi_and_polymarket"),
                (("source", "candidate", "execution_profile"), "another-policy"),
                (("source", "replay_revision"), "b" * 40),
                (("source", "game_evidence", "3", "residual_exposure"), True),
                (("scorecard", "verified_bundle_run_ids"), ["unrelated"]),
                (("games", 3, "completed_at_ms"), None),
                (("games", 3, "outcome"), False),
                (("games", 3, "model_net_pnl_usd"), -15.0),
                (("games", 3, "routing"), "failed"),
                (("scorecard", "economics", "paired_mean_approx_95_interval_usd"), [0, 0.5])):
            report = holdout()
            target = report
            for key in path[:-1]:
                target = target[key]
            target[path[-1]] = value
            with self.subTest(path), self.assertRaises(ValueError):
                evidence.check_holdout(report, CANDIDATE, 10_000)

    def test_disallow_unfinished_paper_trial_and_mixed_replay(self):
        audit, replay = paper_reports()
        for key, value in (("completed_48h_with_restart", False), ("restart_count", 0),
                           ("duration_ms", 60_000), ("run_id", "different"),
                           ("market_data_coverage", dict(status="input_outages"))):
            with self.subTest(key), self.assertRaises(ValueError):
                evidence.check_paper(dict(audit, **{key: value}), replay, 10**12)
        replay["summary"]["fees_usd"] = 2.1
        with self.assertRaises(ValueError):
            evidence.check_paper(audit, replay, 10**12)

    def test_require_distinct_demo_fixture_and_read_only_proofs(self):
        bad = demo()
        bad["checks"]["partial_fill"] = False
        other_build = demo()
        other_build["strategy_route"]["replayed_original_build"] = False
        for report in (bad, other_build, fixtures(), dict(demo(), active_intent=True)):
            with self.assertRaises(ValueError):
                evidence.check_demo(report, CANDIDATE)
        for change in (dict(revision_unchanged=False), dict(schema_version=1), dict(working_tree_dirty=True)):
            with self.subTest(change), self.assertRaises(ValueError):
                evidence.check_fixtures(dict(fixtures(), **change), CANDIDATE)
        matrix = fixtures()
        matrix["checks"].pop()
        with self.assertRaises(ValueError):
            evidence.check_fixtures(matrix, CANDIDATE)
        for change in (dict(order_submitted=True), dict(status="no_signal"),
                       dict(checked_at_ms=30000), dict(scope="write")):
            with self.subTest(change), self.assertRaises(ValueError):
                evidence.check_production(dict(production(), **change), CANDIDATE, self.plan["canary"], 10**9)

    def test_preflight_needs_one_distinct_read_identity_across_all_markets(self):
        report = production()
        state = report["rehearsal"]["preflight"]
        for field, value in (("read_credential_fingerprint", None), ("read_credential_fingerprint", "a"),
                             ("demo_signer_distinct", False)):
            altered = deepcopy(report)
            altered["rehearsal"]["preflight"][field] = value
            with self.subTest(field=field, value=value), self.assertRaisesRegex(ValueError, "credential"):
                evidence.check_production(altered, CANDIDATE, self.plan["canary"], 10**9)
        state["market_ticker"] = "KXNFLGAME-OTHER"
        self.plan["canary"]["allowed_markets"].append(state["market_ticker"])
        reports = self.plan["production_preflight"]["reports"]
        reports.append(self.save("second", report))
        gate["check_prerequisites"](self.plan, self.root, REPO)
        state["read_credential_fingerprint"] = "2" * 64
        reports[-1] = self.save("second", report)
        with self.assertRaisesRegex(ValueError, "same primary read credential"):
            gate["check_prerequisites"](self.plan, self.root, REPO)

    def test_release_must_use_original_plan_and_reconciled_kill_switch(self):
        for section, field, value in (
                ("canary", "stop_loss_cents", 31), ("canary", "peak_exposure_cents", 31),
                ("canary", "peak_loss_cents", 31), ("canary", "largest_order_contracts", 2),
                ("canary", "account_alias", "different"), ("canary", "routed_markets", ["OTHER"]),
                ("canary", "first_order_at", "2024-05-01T12:09:00Z"),
                ("kill_switch", "exposure_cents", 1), ("kill_switch", "resting_orders", 1),
                ("kill_switch", "halted_at", "2024-05-01T12:11:00Z")):
            record = deepcopy(self.release)
            record[section][field] = value
            self.save(TAG, record)
            with self.subTest(field), patch("subprocess.run") as git, self.assertRaises(ValueError):
                git.return_value.returncode = 0
                gate["check"](TAG, self.root, REPO)
        self.save(TAG, self.release)
        self.save("plan", dict(self.plan, tag="v10.0.0"))
        with self.assertRaisesRegex(ValueError, "digest"):
            gate["check"](TAG, self.root, REPO)

    def test_duplicate_keys_and_nonfinite_evidence_are_rejected(self):
        for data in (b'{"a": true, "a": false}', b'{"a": NaN}', b'{"a": 1e1000}'):
            with self.assertRaises(ValueError):
                evidence.decode(data)
