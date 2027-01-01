use super::*;
use crate::run_activity::RunActivity;
use serde_json::{json, Value};
use strathub_core::{OrderBook, Outcome, Price, PriceLevel, SettlementEvent, Venue};

#[test]
fn audits_48_recorded_hours_across_restart_rotation_and_settlement() -> BundleResult<()> {
    let hour = 3_600_000;
    let start = chrono::Utc::now().timestamp_millis() - 30 * hour;
    let midnight = start + 24 * hour;
    let end = start + 48 * hour;
    let mut manifest = Manifest {
        schema_version: SCHEMA_VERSION,
        run_id: String::new(),
        engine_version: strathub_core::VERSION.to_string(),
        git_revision: None,
        started_at_ms: start,
        duration_ms: (end - start) as u64,
        initial_cash_usd: 100.0,
        max_exposure_usd: 50.0,
        max_drawdown_pct: 0.25,
        risk_limits: Some(RiskLimits::default()),
        delay_ms: 250,
        shared_execution_depth: true,
        max_quote_age_ms: 5_000,
        slippage_bps: 50.0,
        kalshi_poll_interval_ms: 1_000,
        polymarket_depth_sample_ms: None,
        sportsbook_prior: true,
        markets: serde_json::from_value(json!({
            "type": "sports", "pairs": [], "fair_value": true, "paper_fills": true,
            "rolling": {"sports": ["nfl"], "max_games": 2}
        }))?,
    };
    let temp = std::env::temp_dir().join(format!(
        "strathub-48h-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    let mut writer = BundleWriter::create(&temp.join("shadow.ndjson.gz"), &mut manifest)?;
    let engine = manifest.engine()?;
    let bundle_path = writer.path.clone();
    let append_market = |writer: &mut BundleWriter,
                         engine: &EngineHandle,
                         event: FeedEvent,
                         now,
                         activity: &mut RunActivity| {
        let result = apply_market(engine, event.clone(), now);
        activity.observe_market(&event, &result.execution_reports);
        let fills = result.fills.len() as u64;
        writer.append(
            now,
            Event::Market {
                source_at_ms: now,
                event,
                fills: result.fills,
                execution_reports: Some(result.execution_reports),
                pnl_usd: engine.total_pnl_usd(),
                processing_error: result.error,
            },
        )?;
        Ok::<_, Box<dyn std::error::Error>>(fills)
    };
    let pair = |id: &str, kickoff_ms| {
        serde_json::from_value::<SportsMarketPair>(json!({
            "sport": "nfl", "event_key": id, "kickoff_ms": kickoff_ms,
            "away_team": "NE", "home_team": "KC", "kalshi_yes_team": "KC",
            "kalshi_market_id": id, "polymarket_market_id": id,
            "polymarket_yes_token_id": "1", "polymarket_no_token_id": "2"
        }))
    };
    let first = pair("first", start + 30_000)?;
    let active = vec![first.clone()];
    let mut activity = RunActivity::default();
    activity.observe_discovery(&Default::default(), start);
    writer.append(start, Event::FeedHealth)?;
    engine.check_shadow_feed_health_at(start);
    let sample = activity.sample(&engine.snapshot(), &[], false, start);
    writer.append(start, Event::Activity { sample })?;
    writer.append(
        start,
        Event::MarketsUpdated {
            pairs: active.clone(),
        },
    )?;
    engine.replace_shadow_games(active.clone());
    let keys = vec![first.event_key.clone()];
    let states = vec![serde_json::from_value(json!({
        "sport": "nfl", "provider_id": "first", "scheduled_start_ms": first.kickoff_ms,
        "observed_at_ms": start, "away_team": "NE", "home_team": "KC", "status": "scheduled"
    }))?];
    engine.update_game_states(&keys, &states);
    writer.append(start, Event::GameStates { keys, states })?;

    let mut fills = 0;
    for (venue, bid, ask, offset) in [
        (Venue::Polymarket, 0.53, 0.55, 1),
        (Venue::Kalshi, 0.30, 0.31, 2),
        (Venue::Kalshi, 0.30, 0.31, 300),
    ] {
        let now = start + offset;
        let event = FeedEvent::OrderBookSnapshot(OrderBook::new(
            venue,
            "first",
            Outcome::Yes,
            now,
            vec![PriceLevel::new(Price::new(bid)?, 20.0)?],
            vec![PriceLevel::new(Price::new(ask)?, 20.0)?],
        )?);
        fills += append_market(&mut writer, &engine, event, now, &mut activity)?;
    }
    assert_eq!(fills, 1);
    let sample = activity.sample(&engine.snapshot(), &active, false, start + 301);
    writer.append(start + 301, Event::Activity { sample })?;

    writer.append(start + 302, Event::SportsbookQuotaExhausted)?;
    engine.stop_sportsbook_for_quota();
    let fresh_book = |market: &str, now| -> BundleResult<_> {
        Ok(FeedEvent::OrderBookSnapshot(OrderBook::new(
            Venue::Kalshi,
            market,
            Outcome::Yes,
            now,
            vec![PriceLevel::new(Price::new(0.48)?, 20.0)?],
            vec![PriceLevel::new(Price::new(0.52)?, 20.0)?],
        )?))
    };
    for now in (start + 10_000..midnight).step_by(10_000) {
        writer.append(now, Event::FeedHealth)?;
        engine.check_shadow_feed_health_at(now);
        if (now - start) % 60_000 == 0 {
            append_market(
                &mut writer,
                &engine,
                fresh_book("first", now)?,
                now,
                &mut activity,
            )?;
        }
    }
    assert!(crate::run_audit::audit_stopped(&bundle_path).is_err());
    assert!(crate::run_review::export(&bundle_path, None, None, true).is_err());
    drop(writer);
    assert!(crate::run_review::export(&bundle_path, None, None, false).is_err());
    let partial: Value =
        serde_json::from_str(&crate::run_review::export(&bundle_path, None, None, true)?)?;
    assert_eq!(partial["replay"]["status"], "verified_prefix");
    assert!(partial["run"]["finished_at_ms"].is_null());
    assert_eq!(partial["by_event"][0]["game"]["event_key"], "first");
    assert_eq!(partial["by_event"][0]["fills"], 1);
    assert!(partial["by_event"][0]["net_pnl_if_held_to_settlement_usd"].is_null());
    assert!(crate::run_audit::audit(&bundle_path).is_err());
    let interrupted: Value = serde_json::from_str(&crate::run_audit::audit_stopped(&bundle_path)?)?;
    assert_eq!(interrupted["session_status"], "interrupted");
    assert_eq!(interrupted["completed_48h_with_restart"], false);
    assert_eq!(interrupted["recording_coverage"]["status"], "not_finalized");
    assert!(!bundle_path.join("summary.json").exists());
    let (mut writer, _, engine, fill_count) = BundleWriter::resume(&bundle_path)?;
    assert!(engine.sportsbook_quota_exhausted());
    assert_eq!(fill_count, 1);
    assert!(engine.snapshot().total_exposure_usd > 0.0);
    assert_eq!(engine.active_shadow_games(), active);
    writer.record_restart(midnight)?;
    engine.prepare_shadow_restart(midnight);
    let event = FeedEvent::Settlement(SettlementEvent {
        venue: Venue::Kalshi,
        market_id: "first".into(),
        winning_outcome: Outcome::Yes,
        timestamp_ms: midnight + 1,
    });
    append_market(&mut writer, &engine, event, midnight + 1, &mut activity)?;
    let next = vec![pair("second", midnight + 30_000)?];
    writer.append(
        midnight + 2,
        Event::MarketsUpdated {
            pairs: next.clone(),
        },
    )?;
    engine.replace_shadow_games(next);
    for now in (midnight + 10_000..end).step_by(10_000) {
        writer.append(now, Event::FeedHealth)?;
        engine.check_shadow_feed_health_at(now);
        if (now - midnight) % 60_000 == 0 {
            append_market(
                &mut writer,
                &engine,
                fresh_book("second", now)?,
                now,
                &mut activity,
            )?;
        }
    }
    engine.finish_shadow_session_at("completed", end);
    let captured_coverage = serde_json::to_value(writer.coverage(end))?;
    let bundle = writer.finish(Summary::from_engine(&engine, false, 0, fill_count)?)?;
    let audit: Value = serde_json::from_str(&crate::run_audit::audit(&bundle)?)?;
    assert_eq!(audit["completed_48h_with_restart"], true);
    assert_eq!(audit["recording_coverage"]["status"], "covered");
    assert_eq!(audit["recording_coverage"], captured_coverage);
    assert_eq!(
        audit["reconstructed_account"]["recording_coverage"],
        captured_coverage
    );
    assert_eq!(captured_coverage["time_in_long_gaps_ms"], 0);
    assert_eq!(audit["market_data_coverage"]["status"], "covered");
    assert_eq!(audit["recording_coverage"]["trailing_gap_ms"], 10_000);
    assert_eq!(audit["post_deadline_market_events"], 0);
    assert_eq!(audit["restart_count"], 1);
    assert_eq!(audit["sportsbook_quota_exhausted"], true);
    assert_eq!(audit["subscription_changes"], 2);
    assert_eq!(audit["settlement_events"], 1);
    assert_eq!(audit["activity_windows"]["no_eligible_games"], 1);
    assert_eq!(
        audit["activity_windows_by_strategy"]["nfl_fair_value"]["routing"],
        1
    );
    assert_eq!(audit["reconstructed_account"]["exposure_usd"], 0.0);
    assert!(audit["reconstructed_account"]["cash_usd"].as_f64().unwrap() > 100.0);
    assert!(audit["reconstructed_account"]["fees_usd"].as_f64().unwrap() > 0.0);
    fs::remove_dir_all(temp)?;
    Ok(())
}
