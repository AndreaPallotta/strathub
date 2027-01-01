"""Offline consistency checks for the reviewed artifacts in a canary plan."""

import hashlib
import json
import math
import re
import runpy
import statistics
from pathlib import Path


FIXTURES = runpy.run_path(str(Path(__file__).with_name("execution-risk-rehearsal.py")))["CHECKS"]
DEMO_CHECKS = {
    "positive_entry": "entry_fills", "bounded_reduction": "bounded_reductions",
    "partial_fill": "partial_fills", "forced_restart": "matched_restart_receipts",
    "halt_reconciliation": "recovered_while_halted",
    "transport_interruption": "recovered_transport_failures",
    "venue_rejection": "recovered_order_rejections", "settlement": "settlements",
}
TRIAL_MS = 48 * 60 * 60 * 1000


def require(condition, message):
    if not condition:
        raise ValueError(message)


def decode(data):
    def unique(pairs):
        result = {}
        for key, value in pairs:
            require(key not in result, "Duplicate JSON field in evidence")
            result[key] = value
        return result

    def invalid(_):
        raise ValueError("Non-finite number in evidence")

    def finite(text):
        value = float(text)
        require(math.isfinite(value), "Non-finite number in evidence")
        return value

    record = json.loads(data, object_pairs_hook=unique, parse_constant=invalid, parse_float=finite)
    require(isinstance(record, dict), "Expected a JSON evidence object")
    return record


def artifact(root, section, key="report"):
    name = section.get(f"{key}_path")
    require(isinstance(name, str) and name and not Path(name).is_absolute(),
            f"Expected a relative {key} path")
    path = (root / name).resolve()
    require(path.is_relative_to(root.resolve()) and path.is_file(),
            f"Missing {key} inside the checkout")
    raw = path.read_bytes()
    require(hashlib.sha256(raw).hexdigest() == section.get(f"{key}_sha256"),
            f"{key} differs from the reviewed SHA-256 digest")
    return decode(raw)


def integer(value, minimum=0):
    return type(value) is int and value >= minimum


def number(value):
    return type(value) in (float, int) and math.isfinite(value)


def close(actual, expected):
    return number(actual) and math.isclose(actual, expected, abs_tol=1e-9)


def check_candidate(candidate):
    require(isinstance(candidate, dict) and candidate.get("venue") == "kalshi"
            and candidate.get("strategy_id") == "mean_reversion_mm"
            and candidate.get("execution_profile") == "post_only_yes_one_contract_v1"
            and re.fullmatch("[0-9a-f]{40}", candidate.get("model_version", "")),
            "Candidate must identify the supported passive Kalshi strategy and its exact build")


def check_paper(audit, replay, approved_ms):
    account, summary = audit["reconstructed_account"], replay["summary"]
    require(audit.get("completed_48h_with_restart") is True
            and audit.get("session_status") == summary.get("status") == "completed"
            and audit.get("final_summary_present") is True and replay.get("verified") is True
            and summary.get("dashboard_controls_changed") is False
            and account.get("processing_error_recorded") is False
            and audit.get("post_deadline_market_events") == 0
            and integer(audit.get("restart_count"), 1)
            and integer(audit.get("duration_ms"), TRIAL_MS)
            and integer(audit.get("elapsed_ms"), audit["duration_ms"])
            and integer(audit.get("started_at_ms"), 1)
            and audit["started_at_ms"] + audit["elapsed_ms"] == summary["finished_at_ms"] <= approved_ms,
            "Expected a completed 48-hour paper trial before approval, with restart and replay")
    recording, inputs = audit["recording_coverage"], audit["market_data_coverage"]
    require(recording["status"] == inputs["status"] == "covered"
            and recording["gap_count"] == inputs["idle_discovery"]["outages"] ==
            inputs["subscribed_books"]["outages"] == 0,
            "Paper coverage contains a recording or market data outage")
    require(audit["run_id"] and audit["run_id"] == replay["run_id"] == account["run_id"]
            and audit["git_revision"] == replay["git_revision"]
            and re.fullmatch("[0-9a-f]{40}", audit["git_revision"])
            and audit["started_at_ms"] == replay["started_at_ms"]
            and integer(account["verified_through_entry"], 1)
            and account["verified_through_entry"] == summary["timeline_entries"]
            and all(integer(account[key]) and account[key] == summary[key] for key in ("market_events", "fills"))
            and all(close(account[key], summary[key]) for key in
                    ("total_pnl_usd", "realized_pnl_usd", "unrealized_pnl_usd", "fees_usd")),
            "Paper replay and audit must agree on the same build, recording and account")


def check_holdout(report, candidate, approved_ms):
    protocol, source, card = report["protocol"], report["source"], report["scorecard"]
    require(source.get("candidate") == candidate and protocol == card["protocol"]
            and protocol["strategy_id"] == candidate["strategy_id"]
            and source["replay_revision"] == protocol["model_version"] == candidate["model_version"]
            and source["frozen_model_reconstructed"] is True
            and source["frozen_capture_configuration"]["git_revision"] == candidate["model_version"],
            "Holdout strategy, build or execution rules differ from the candidate")
    require(isinstance(protocol.get("baseline_id"), str) and protocol["baseline_id"].strip(),
            "Holdout requires a named baseline")
    require(card["status"] == "pass" and all(card[gate]["status"] == "pass"
            for gate in ("routing", "calibration", "economics")),
            "Every holdout gate must pass")
    games, runs = report["games"], card["verified_bundle_run_ids"]
    require(isinstance(games, list) and integer(protocol["min_games"], 2)
            and len(games) == card["held_out_games"] >= max(30, protocol["min_games"])
            and len(games) == card["routing"]["verified_games"] == card["calibration"]["games"]
            == card["economics"]["games"]
            and card["routing"]["failed_games"] == card["routing"]["unverified_games"] == 0,
            "Insufficient completed, verified holdout games")
    require(isinstance(runs, list) and runs and all(isinstance(r, str) and r.strip() for r in runs)
            and len(set(runs)) == len(runs) and integer(protocol["frozen_at_ms"], 1)
            and integer(protocol["holdout_start_ms"], protocol["frozen_at_ms"] + 1),
            "Missing frozen protocol or verified holdout runs")
    evidence = source["game_evidence"]
    require(len(evidence) == len(games) == len({g["game_id"] for g in games}),
            "Holdout game evidence must be unique and complete")
    # A valid capture may contain no eligible games. Keep it in the replay set.
    for game in games:
        row = evidence[game["game_id"]]
        require(all(isinstance(game.get(key), str) and game[key].strip()
                    for key in ("game_id", "proposition", "evidence"))
                and game["routing"] == "verified" and row["replay_verified"] is True
                and row["bundle_run_id"] == game["bundle_run_id"] and game["bundle_run_id"] in runs
                and row["routing_blockers"] == [] and row["residual_exposure"] is False
                and row["unmapped_strategy_positions"] is False,
                "Holdout routing has unmatched or unresolved game evidence")
        require(all(integer(game[k], 1) for k in ("kickoff_at_ms", "model_input_at_ms",
                "baseline_input_at_ms", "decision_at_ms", "completed_at_ms"))
                and game["kickoff_at_ms"] >= protocol["holdout_start_ms"]
                and max(protocol["holdout_start_ms"], game["model_input_at_ms"], game["baseline_input_at_ms"])
                <= game["decision_at_ms"] < game["completed_at_ms"] <= approved_ms
                and type(game["outcome"]) is bool
                and all(number(game[k]) and 0 <= game[k] <= 1 for k in
                        ("model_probability", "baseline_probability"))
                and all(number(game[k]) for k in ("model_net_pnl_usd", "baseline_net_pnl_usd")),
                "Missing or inconsistent holdout times, outcomes or economics")
    check_metrics(protocol, games, card)


def check_metrics(protocol, games, card):
    calibration, economics = card["calibration"], card["economics"]
    for side in ("model", "baseline"):
        brier = statistics.fmean((g[f"{side}_probability"] - g["outcome"]) ** 2 for g in games)
        pnl = sum(g[f"{side}_net_pnl_usd"] for g in games)
        require(close(calibration[f"{side}_brier"], brier)
                and close(economics[f"{side}_net_pnl_usd"], pnl),
                "Holdout metrics differ from the observed games")
    differences = [g["model_net_pnl_usd"] - g["baseline_net_pnl_usd"] for g in games]
    mean = statistics.fmean(differences)
    margin = 1.96 * statistics.stdev(differences) / math.sqrt(len(games))
    low, high = economics["paired_mean_approx_95_interval_usd"]
    by_time = {}
    for game in games:
        at = game["completed_at_ms"]
        by_time[at] = by_time.get(at, 0) + game["model_net_pnl_usd"]
    equity = peak = drawdown = 0
    for at in sorted(by_time):
        equity += by_time[at]
        peak = max(peak, equity)
        drawdown = max(drawdown, peak - equity)
    require(0 <= calibration["model_brier"] <= calibration["baseline_brier"]
            and number(protocol["max_brier_score"])
            and calibration["model_brier"] <= protocol["max_brier_score"] <= 1
            and number(protocol["max_settled_drawdown_usd"])
            and close(economics["settled_drawdown_usd"], drawdown)
            and drawdown <= protocol["max_settled_drawdown_usd"] and equity > 0
            and close(economics["mean_paired_difference_usd"], mean)
            and close(low, mean - margin) and close(high, mean + margin) and mean - margin > 0,
            "Holdout calibration, drawdown or paired economic threshold failed")


def check_demo(report, candidate):
    require(report.get("environment") == "kalshi_demo" and report.get("source") == "offline_route_journal"
            and report.get("status") == "complete" and report.get("live_demo_rehearsal_verified") is True
            and report.get("production_armed") is False and report.get("active_intent") is False
            and report.get("last_checkpoint_flat") is True,
            "The live demo recovery matrix must be complete with a flat checkpoint")
    counts = report["counts"]
    require(integer(counts["verified_transitions"], 1)
            and all(report["checks"].get(key) is True and integer(counts.get(count), 1)
                    for key, count in DEMO_CHECKS.items()),
            "The demo recovery matrix lacks observed transitions")
    route = report["strategy_route"]
    require(route.get("candidate") == candidate and route.get("replay_verified") is True
            and route.get("replayed_original_build") is True and route.get("venue_order_matched") is True
            and route.get("terminal_status") in ("executed", "canceled")
            and integer(route.get("bid_cents"), 1) and route["bid_cents"] <= 99
            and integer(route.get("filled_hundredths")) and route["filled_hundredths"] <= 100
            and (route["terminal_status"] != "executed" or route["filled_hundredths"] == 100),
            "Demo strategy must replay on the same build and match an accepted terminal route")


def check_fixtures(report, candidate):
    require(report.get("schema_version") == 2 and report.get("revision_unchanged") is True
            and report["environment"] == "offline_fixtures" and report["status"] == "pass"
            and report["working_tree_dirty"] is False and report["production_armed"] is False
            and report["live_demo_rehearsal_verified"] is False
            and report["build_revision"] == candidate["model_version"]
            and len(report["checks"]) == len(FIXTURES)
            and {(row["check"], row["package"], row["test"]) for row in report["checks"]
                 if row.get("passed") is True} == set(FIXTURES),
            "Missing execution rehearsal checks for the clean candidate build")


def check_production(report, candidate, canary, approved_ms):
    require(report.get("environment") == "kalshi_production" and report.get("scope") == "read"
            and report.get("status") == "rehearsed" and report.get("candidate") == candidate
            and report.get("production_armed") is False and report.get("order_submitted") is False
            and report.get("winner_rules_unchanged") is True and integer(report.get("samples"), 2),
            "A read-only, strategy-generated production rehearsal is required")
    bid = report["rehearsal"]
    state = bid["preflight"]
    binding = state.get("read_credential_fingerprint")
    require(state.get("demo_signer_distinct") is True and isinstance(binding, str)
            and re.fullmatch("[0-9a-f]{64}", binding),
            "Production rehearsal needs a distinct, identifiable read credential")
    require(state.get("environment") == "kalshi_production" and state.get("scope") == "read"
            and integer(state.get("subaccount")) and state["subaccount"] == 0
            and state.get("account_balance_read") is True and state.get("primary_account_flat") is True
            and state.get("market_status") in ("open", "active") and state.get("market_trading_active") is True
            and state.get("production_armed") is False and bid.get("order_submitted") is False,
            "Production preflight must verify a flat, read-only primary account and active market")
    quote, decision, book, end = (report["signal_quote_at_ms"], report["decision_at_ms"],
                                  bid["book_requested_at_ms"], report["checked_at_ms"])
    require(all(integer(t, 1) for t in (quote, decision, book, end))
            and quote <= decision <= book <= end <= approved_ms and decision - quote <= 5000
            and end - book <= 5000 and end - quote <= 15000,
            "Production rehearsal quotes are stale or out of order")
    require(all(integer(bid[key], 1) for key in ("contracts", "bid_cents", "modeled_cost_cents", "max_cost_cents"))
            and bid["contracts"] == canary["max_order_contracts"] == 1
            and bid["bid_cents"] <= 99 and integer(bid["modeled_fee_cents"], 1)
            and bid["bid_cents"] + bid["modeled_fee_cents"] == bid["modeled_cost_cents"]
            <= bid["max_cost_cents"] <= min(canary["max_exposure_cents"], canary["stop_loss_cents"]),
            "Production rehearsal exceeds the approved contract or loss limits")
    return state["market_ticker"], binding
