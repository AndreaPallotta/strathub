use crate::{
    run_audit,
    scorecard::{self, Evaluation},
    shadow_bundle::{read_manifest, read_summary, Entry, Event},
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs::File, io::BufReader, path::Path};
use strathub_core::{Position, Venue};
use strathub_feeds::FeedEvent;

pub(crate) mod events;

type ReviewResult<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy, Serialize)]
struct CaptureLink {
    entry: u64,
    received_at_ms: i64,
}

#[derive(Default, Serialize)]
struct StrategyReview {
    order_attempts: u64,
    outcomes: BTreeMap<&'static str, u64>,
    fills: u64,
    recorded_fill_fees_usd: f64,
    ledger_fees_usd: f64,
    realized_pnl_usd: f64,
    unrealized_pnl_usd: f64,
    open_cost_basis_usd: f64,
    open_contracts: f64,
    first_attempt: Option<CaptureLink>,
    first_blocked_attempt: Option<CaptureLink>,
    last_fill: Option<CaptureLink>,
}

#[derive(Serialize)]
struct SettlementFeedReview {
    observations: u64,
    first: CaptureLink,
    last: CaptureLink,
}

#[derive(Default)]
struct Review {
    strategies: BTreeMap<String, StrategyReview>,
    settlement_feed: BTreeMap<Venue, SettlementFeedReview>,
}

impl Review {
    fn observe(&mut self, entry: &Entry) {
        let Event::Market {
            event,
            execution_reports,
            fills,
            ..
        } = &entry.event
        else {
            return;
        };
        let link = CaptureLink {
            entry: entry.id,
            received_at_ms: entry.received_at_ms,
        };
        for report in execution_reports.iter().flatten() {
            let strategy = self
                .strategies
                .entry(report.strategy_id.clone())
                .or_default();
            let outcome = match report.status.as_str() {
                "filled" => "filled",
                "partial_fill" => "partial_fill",
                "rejected" => "rejected",
                "observe_only" => "observe_only",
                "skipped_stale" => "skipped_stale",
                "no_fill" => "no_fill",
                _ => "other",
            };
            strategy.order_attempts += 1;
            *strategy.outcomes.entry(outcome).or_default() += 1;
            strategy.first_attempt.get_or_insert(link);
            if matches!(
                outcome,
                "rejected" | "observe_only" | "skipped_stale" | "no_fill"
            ) {
                strategy.first_blocked_attempt.get_or_insert(link);
            }
        }
        for fill in fills {
            let strategy = self.strategies.entry(fill.strategy_id.clone()).or_default();
            strategy.fills += 1;
            strategy.recorded_fill_fees_usd += fill.fee_usd;
            strategy.last_fill = Some(link);
        }
        if let FeedEvent::Settlement(event) = event {
            let observations =
                self.settlement_feed
                    .entry(event.venue)
                    .or_insert(SettlementFeedReview {
                        observations: 0,
                        first: link,
                        last: link,
                    });
            observations.observations += 1;
            observations.last = link;
        }
    }
}

pub(crate) fn export(
    path: &Path,
    compare_run: Option<&Path>,
    scorecard_path: Option<&Path>,
    allow_interrupted: bool,
) -> ReviewResult<String> {
    Ok(serde_json::to_string_pretty(&build(
        path,
        compare_run,
        scorecard_path,
        allow_interrupted,
    )?)?)
}

fn build(
    path: &Path,
    compare_run: Option<&Path>,
    scorecard_path: Option<&Path>,
    allow_interrupted: bool,
) -> ReviewResult<Value> {
    let _lock = allow_interrupted
        .then(|| crate::shadow_bundle::stopped_recording(path))
        .transpose()?;
    let manifest = read_manifest(path)?;
    let summary = read_summary(path)?;
    let mut events = events::Events::new(&manifest.markets);
    let mut review = Review::default();
    for strategy in manifest.engine()?.strategies() {
        review.strategies.entry(strategy.id).or_default();
    }
    let audit = run_audit::audit_entries(path, allow_interrupted, |entry| {
        review.observe(entry);
        events.observe(&entry.event);
    })?;
    let accounting = &audit["reconstructed_account"];
    let positions: Vec<Position> = serde_json::from_value(accounting["positions"].clone())?;
    let by_event = events.report(&positions, |_| None);
    let mut open_positions = Vec::new();
    for position in positions {
        let strategy = review
            .strategies
            .entry(position.key.strategy_id.clone())
            .or_default();
        strategy.ledger_fees_usd += position.fees_paid_usd;
        strategy.realized_pnl_usd += position.realized_pnl_usd;
        strategy.unrealized_pnl_usd += position.unrealized_pnl();
        if position.quantity > 0.0 {
            strategy.open_contracts += position.quantity;
            strategy.open_cost_basis_usd += position.cost_basis_usd;
            open_positions.push(position);
        }
    }
    let ledger_exposure = accounting["exposure_usd"]
        .as_f64()
        .ok_or("missing replay exposure")?;
    let position_exposure: f64 = open_positions.iter().map(|p| p.cost_basis_usd).sum();
    let comparison = if let Some(prior) = compare_run {
        let summary = summary
            .as_ref()
            .ok_or("Cannot compare an unfinished capture")?;
        let prior_manifest = read_manifest(prior)?;
        if prior_manifest.run_id == manifest.run_id {
            return Err("comparison must reference a different run ID".into());
        }
        let prior_summary =
            read_summary(prior)?.ok_or("comparison run has no completed summary")?;
        run_audit::report(prior, |_| {})?;
        Some(json!({
            "basis": "descriptive_run_comparison",
            "prior_run_id": prior_manifest.run_id,
            "prior_started_at_ms": prior_manifest.started_at_ms,
            "prior_finished_at_ms": prior_summary.finished_at_ms,
            "change_in_mark_to_market_pnl_usd": summary.total_pnl_usd - prior_summary.total_pnl_usd,
            "change_in_realized_pnl_usd": summary.realized_pnl_usd - prior_summary.realized_pnl_usd,
            "change_in_fees_usd": summary.fees_usd - prior_summary.fees_usd,
            "change_in_fills": i128::from(summary.fills) - i128::from(prior_summary.fills),
        }))
    } else {
        None
    };
    let scorecard = if let Some(file) = scorecard_path {
        let evaluation: Evaluation = serde_json::from_reader(BufReader::new(File::open(file)?))?;
        if !evaluation
            .games
            .iter()
            .any(|game| game.bundle_run_id.as_deref() == Some(&manifest.run_id))
        {
            return Err("supplied scorecard does not reference this run".into());
        }
        let result = scorecard::evaluate(&evaluation)?;
        Some(json!({
            "scope": "supplied_scorecard_inputs",
            "status": result["status"],
            "held_out_games": result["held_out_games"],
            "routing": result["routing"],
            "calibration": result["calibration"],
            "economics": result["economics"],
        }))
    } else {
        None
    };

    Ok(json!({
        "schema_version": 1,
        "recording_coverage": audit["recording_coverage"],
        "run": {
            "id": manifest.run_id,
            "engine_version": manifest.engine_version,
            "git_revision": manifest.git_revision,
            "bundle_schema_version": manifest.schema_version,
            "started_at_ms": manifest.started_at_ms,
            "finished_at_ms": summary.as_ref().map(|s| s.finished_at_ms),
            "status": audit["session_status"],
            "last_recorded_at_ms": accounting["last_received_at_ms"],
            "recording_coverage": audit["recording_coverage"]["status"],
            "market_data_coverage": audit["market_data_coverage"]["status"],
            "completed_48h_with_restart": audit["completed_48h_with_restart"],
            "activity": audit["activity"],
            "restarts": audit["restart_count"],
            "post_deadline_market_events": audit["post_deadline_market_events"],
            "timeline": "timeline.jsonl",
        },
        "replay": {
            "status": if summary.is_some() { "verified" } else { "verified_prefix" },
            "through_entry": accounting["verified_through_entry"],
            "processing_error_recorded": accounting["processing_error_recorded"],
            "market_events_without_route_reports": audit["events_without_routing_reports"],
        },
        "strategies": review.strategies,
        "by_event": by_event,
        "settlement_feed": review.settlement_feed,
        "accounting": {
            "initial_cash_usd": manifest.initial_cash_usd,
            "cash_usd": accounting["cash_usd"],
            "fills": accounting["fills"],
            "fees_usd": accounting["fees_usd"],
            "total_pnl_usd": accounting["total_pnl_usd"],
            "realized_pnl_usd": accounting["realized_pnl_usd"],
            "unrealized_pnl_usd": accounting["unrealized_pnl_usd"],
            "ledger_exposure_usd": ledger_exposure,
            "position_cost_basis_usd": position_exposure,
            "unexplained_exposure_usd": ledger_exposure - position_exposure,
            "open_positions": open_positions,
        },
        "comparison": comparison,
        "scorecard": scorecard,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shadow_bundle::{apply_market, BundleWriter, Manifest, Summary, SCHEMA_VERSION};
    use strathub_core::{Outcome, SettlementEvent};
    use strathub_engine::types::ExecutionReport;

    #[test]
    fn exports_the_review_fixture_without_recorded_free_text() -> ReviewResult<()> {
        let temp = std::env::temp_dir().join(format!(
            "strathub-review-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let mut manifest: Manifest = serde_json::from_value(json!({
            "schema_version": SCHEMA_VERSION,
            "run_id": "",
            "engine_version": "fixture-build",
            "git_revision": "fixture-revision",
            "started_at_ms": 1_000,
            "duration_ms": 2_000,
            "initial_cash_usd": 1_000.0,
            "max_exposure_usd": 100.0,
            "max_drawdown_pct": 0.25,
            "delay_ms": 250,
            "max_quote_age_ms": 5_000,
            "slippage_bps": 50.0,
            "kalshi_poll_interval_ms": 1_000,
            "markets": {
                "type": "sports", "fair_value": false, "paper_fills": false,
                "in_game": true, "mean_reversion": false, "pairs": []
            }
        }))?;
        let engine = manifest.engine()?;
        let mut writer = BundleWriter::create(&temp.join("review-fixture"), &mut manifest)?;
        writer.append(
            2_000,
            Event::Gap {
                source: "private diagnostic marker".into(),
            },
        )?;
        let event = FeedEvent::Settlement(SettlementEvent {
            venue: Venue::Kalshi,
            market_id: "example".into(),
            winning_outcome: Outcome::Yes,
            timestamp_ms: 2_100,
        });
        let result = apply_market(&engine, event.clone(), 2_100);
        writer.append(
            2_100,
            Event::Market {
                source_at_ms: 2_100,
                event,
                fills: result.fills,
                execution_reports: Some(result.execution_reports),
                processing_error: result.error,
                pnl_usd: engine.total_pnl_usd(),
            },
        )?;
        engine.finish_shadow_session_at("completed", 3_000);
        let path = writer.finish(Summary::from_engine(&engine, false, 0, 0)?)?;
        let actual = build(&path, None, None, false)?;
        let mut fixture: Value =
            serde_json::from_str(include_str!("../tests/fixtures/run-review-v1.json"))?;
        fixture["run"]["id"] = json!(manifest.run_id);
        assert_eq!(actual, fixture);
        assert!(build(&path, Some(&path), None, false).is_err());
        std::fs::remove_dir_all(temp)?;
        Ok(())
    }

    #[test]
    fn counts_rejections_and_partial_fills_without_raw_reasons() -> ReviewResult<()> {
        let report: ExecutionReport = serde_json::from_value(json!({
            "feed_event_index": 3, "strategy_id": "nfl_in_game", "venue": "kalshi", "market_id": "example",
            "outcome": "yes", "side": "buy", "requested_quantity": 3.0, "filled_quantity": 0.0,
            "status": "rejected", "rejection_reason": "private diagnostic marker",
            "quote_age_ms": 0, "latency_ms": 0, "exposure_after_usd": 0.0
        }))?;
        let mut partial = report.clone();
        partial.status = "partial_fill".into();
        partial.filled_quantity = 1.0;
        let entry = Entry {
            id: 3,
            received_at_ms: 2_200,
            event: Event::Market {
                source_at_ms: 2_200,
                event: FeedEvent::Settlement(SettlementEvent {
                    venue: Venue::Kalshi,
                    market_id: "example".into(),
                    winning_outcome: Outcome::Yes,
                    timestamp_ms: 2_200,
                }),
                fills: vec![],
                execution_reports: Some(vec![report, partial]),
                pnl_usd: 0.0,
                processing_error: None,
            },
        };
        let mut review = Review::default();
        review.observe(&entry);
        let values = serde_json::to_value(review.strategies)?;
        assert_eq!(values["nfl_in_game"]["outcomes"]["rejected"], 1);
        assert_eq!(values["nfl_in_game"]["outcomes"]["partial_fill"], 1);
        assert_eq!(values["nfl_in_game"]["first_blocked_attempt"]["entry"], 3);
        assert!(!values.to_string().contains("private diagnostic marker"));
        Ok(())
    }
}
