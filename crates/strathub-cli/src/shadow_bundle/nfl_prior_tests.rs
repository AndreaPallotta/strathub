use super::*;
use crate::shadow_bundle::{apply_market, BundleWriter, Summary, SCHEMA_VERSION};
use strathub_core::{OrderBook, Outcome, Price, PriceLevel, SettlementEvent};

const START: i64 = 1_000_000;

fn manifest() -> Manifest {
    serde_json::from_value(json!({
        "schema_version": SCHEMA_VERSION, "engine_version": strathub_core::VERSION,
        "run_id": "", "started_at_ms": START - 60_000, "duration_ms": 120_000,
        "initial_cash_usd": 1000.0, "max_exposure_usd": 500.0, "max_drawdown_pct": 0.25,
        "delay_ms": 250, "max_quote_age_ms": 5_000, "slippage_bps": 0.0,
        "kalshi_poll_interval_ms": 1_000, "shared_execution_depth": true,
        "markets": {
            "type":"sports","fair_value":false,"paper_fills":false, "mean_reversion":false,
            "in_game":true, "pairs":[{
                "event_key":"game","away_team":"NYJ","home_team":"BUF",
                "kickoff_ms": START, "kalshi_yes_team":"NYJ","kalshi_market_id":"k",
                "polymarket_market_id":"p","polymarket_yes_token_id":"y","polymarket_no_token_id":"n"
            }]
        }
    })).unwrap()
}

fn score(time: i64, status: &str) -> Entry {
    let state = serde_json::from_value(json!({
        "provider_id":"game","away_team":"NYJ","home_team":"BUF","scheduled_start_ms":START,
        "observed_at_ms":time, "status":status, "period":1, "clock_seconds":900,
        "away_score":0,"home_score":if status == "final" { 7 } else { 0 }
    }))
    .unwrap();
    Entry {
        id: 1,
        received_at_ms: time,
        event: Event::GameStates {
            keys: vec!["game".into()],
            states: vec![state],
        },
    }
}

fn market(time: i64, venue: Venue) -> Entry {
    let level = |p| PriceLevel::new(Price::new(p).unwrap(), 10.0).unwrap();
    let book = OrderBook::new(
        venue,
        if venue == Venue::Kalshi { "k" } else { "p" },
        Outcome::Yes,
        time,
        vec![level(0.16)],
        vec![level(0.18)],
    )
    .unwrap();
    Entry {
        id: 2,
        received_at_ms: time,
        event: Event::Market {
            event: FeedEvent::OrderBookSnapshot(book),
            source_at_ms: time,
            pnl_usd: 0.0,
            fills: vec![],
            execution_reports: None,
            processing_error: None,
        },
    }
}

fn play(time: i64) -> Entry {
    let mut entry = score(time, "in_progress");
    if let Event::GameStates { states, .. } = &mut entry.event {
        states[0].nfl_situation = Some(
            serde_json::from_value(json!({
                "possession_team":"BUF", "yards_to_end_zone":30, "down":2, "yards_to_go":4,
                "home_timeouts":2,"away_timeouts":1
            }))
            .unwrap(),
        );
    }
    entry
}

fn model() -> ContextBenchmark {
    serde_json::from_value(json!({
        "schema_version":1, "model":"score_clock_with_fitted_play_context",
        "feature_order":NflPlayInput::FEATURES, "train_games":10, "train_rows":100,
        "training_label_timing_verified":true, "latest_training_label_bound_ms":100,
        "holdout_start_ms":101, "context_only_weights":[0.0,0.0,1.6,0.0,0.0,0.0]
    }))
    .unwrap()
}

#[test]
fn context_requires_compatible_weights_and_prior_training_labels() {
    let mut m = model();
    m.validate(START, 101).unwrap();
    assert!(m.validate(START, 100).is_err());
    assert!(m.validate(100, 101).is_err());
    m.latest_training_label_bound_ms = 101;
    assert!(m.validate(START, 101).is_err());
    m.latest_training_label_bound_ms = 99;
    m.training_label_timing_verified = false;
    assert!(m.validate(START, 101).is_err());
    m.training_label_timing_verified = true;
    m.context_only_weights[1] = 0.2;
    assert!(m.validate(START, 101).is_err());
    m.context_only_weights[1] = 0.0;
    m.feature_order.swap(2, 3);
    assert!(m.validate(START, 101).is_err());
}

#[test]
fn an_incomplete_update_clears_the_previous_play_signal() -> BundleResult<()> {
    let engine = manifest().engine()?;
    for (entry, complete) in [
        (play(START), true),
        (score(START + 2, "in_progress"), false),
    ] {
        let Event::GameStates { keys, states } = entry.event else {
            unreachable!()
        };
        let now = entry.received_at_ms;
        engine.update_game_states(&keys, &states);
        assert_eq!(engine.nfl_in_game_home_forecasts(now, &keys)[0].1, 0.5);
        let inputs = engine.replay_nfl_context(&keys, now, Some(&model().context_only_weights));
        assert_eq!(inputs.contains_key("game"), complete);
        let forecast = engine.nfl_in_game_home_forecasts(now, &keys)[0].1;
        if complete {
            assert!(forecast > 0.8);
        } else {
            assert_eq!(forecast, 0.5);
        }
        assert!(engine
            .nfl_in_game_home_forecasts_with_sportsbook_prior(now, &keys)
            .is_empty());
    }
    Ok(())
}

#[test]
fn schedule_must_be_current_unique_and_never_have_gone_live() {
    let mut tracker = PregameBooks::new(&manifest());
    let early = START - 1_000;
    let quote = market(early, Venue::Kalshi);
    assert!(tracker.observe(&quote).is_none());
    tracker.observe(&score(early, "scheduled"));
    assert!(tracker.observe(&market(early - 1, Venue::Kalshi)).is_none());
    assert!(tracker.observe(&quote).is_some());
    let mut duplicate = score(early, "scheduled");
    if let Event::GameStates { states, .. } = &mut duplicate.event {
        states.push(states[0].clone());
    }
    tracker.observe(&duplicate);
    assert!(tracker.observe(&quote).is_none());
    tracker.observe(&score(early, "in_progress"));
    tracker.observe(&score(early, "scheduled"));
    assert!(tracker.observe(&quote).is_none());
    let mut tracker = PregameBooks::new(&manifest());
    tracker.observe(&score(START - 45_000, "scheduled"));
    assert!(tracker.observe(&quote).is_none());
    let mut future = score(early + 1, "scheduled");
    future.received_at_ms = early;
    tracker.observe(&future);
    assert!(tracker.observe(&quote).is_none());
    tracker.observe(&score(early, "scheduled"));
    assert!(tracker.observe(&quote).is_some());
    tracker.observe(&Entry {
        id: 3,
        received_at_ms: early,
        event: Event::MarketsUpdated { pairs: vec![] },
    });
    assert!(tracker.get("game").is_none());
    assert!(tracker.observe(&quote).is_none());
}

#[test]
fn paired_settled_replay_uses_same_execution_delay_fees_and_home_orientation() -> BundleResult<()> {
    let mut manifest = manifest();
    manifest.started_at_ms = START - 5_000;
    manifest.duration_ms = 8_000;
    let temp = std::env::temp_dir().join(format!(
        "nfl-prior-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    let engine = manifest.engine()?;
    let mut writer = BundleWriter::create(&temp.join("settled.ndjson.gz"), &mut manifest)?;
    let mut settlement = market(START + 2_000, Venue::Kalshi);
    if let Event::Market { event, .. } = &mut settlement.event {
        *event = FeedEvent::Settlement(SettlementEvent {
            venue: Venue::Kalshi,
            market_id: "k".into(),
            winning_outcome: Outcome::No,
            timestamp_ms: START + 2_000,
        });
    }
    let mut fill_count = 0;
    for mut entry in [
        score(START - 1_000, "scheduled"),
        market(START - 500, Venue::Kalshi),
        score(START, "in_progress"),
        play(START + 1),
        market(START + 10, Venue::Kalshi),
        market(START + 20, Venue::Polymarket),
        market(START + 259, Venue::Kalshi),
        market(START + 260, Venue::Kalshi),
        score(START + 1_000, "final"),
        settlement,
    ] {
        match &mut entry.event {
            Event::GameStates { keys, states } => engine.update_game_states(keys, states),
            Event::Market {
                event,
                execution_reports,
                fills,
                pnl_usd,
                ..
            } => {
                let result = apply_market(&engine, event.clone(), entry.received_at_ms);
                assert!(result.error.is_none());
                fill_count += result.fills.len() as u64;
                *fills = result.fills;
                *execution_reports = Some(result.execution_reports);
                *pnl_usd = engine.total_pnl_usd();
            }
            _ => unreachable!(),
        }
        writer.append(entry.received_at_ms, entry.event)?;
    }
    engine.finish_shadow_session_at("completed", START + 3_000);
    let path = writer.finish(Summary::from_engine(&engine, false, 0, fill_count)?)?;
    let report: Value = serde_json::from_str(&compare(&path, None)?)?;
    assert_eq!(report["scored_games"], 1);
    assert_eq!(report["score_clock"]["fills"], 1);
    assert_eq!(
        report["score_clock"]["first_fill"]["received_at_ms"],
        START + 260
    );
    assert_eq!(report["with_midpoint"]["fills"], 0);
    assert_eq!(report["score_clock_brier"], 0.25);
    assert!((report["with_midpoint_brier"].as_f64().unwrap() - 0.17_f64.powi(2)).abs() < 1e-12);
    let fees = report["score_clock"]["fees_usd"].as_f64().unwrap();
    assert!(fees > 0.0);
    assert!((report["holdout_delta_closed_pnl_usd"].as_f64().unwrap() - 0.9 - fees).abs() < 1e-9);
    let late: Value = serde_json::from_str(&compare(&path, Some(START - 1))?)?;
    assert_eq!(late["scored_games"], 1);
    assert!(late["holdout_delta_closed_pnl_usd"].is_null());
    let export: Value = serde_json::from_str(&crate::nfl_model_benchmark::export_bundles(
        std::slice::from_ref(&path),
        START - 1,
    )?)?;
    assert_eq!(
        export["rows"][0]["pregame_home_probability"]["probability"],
        report["games"][0]["pregame_midpoint"]["home_probability"]
    );
    let benchmark = temp.join("context.json");
    std::fs::write(&benchmark, serde_json::to_string(&model())?)?;
    let context: Value = serde_json::from_str(&compare_context(&path, &benchmark, false, None)?)?;
    assert_eq!(context["games"][0]["play_coverage"]["fresh_updates"], 2);
    assert_eq!(
        context["games"][0]["play_coverage"]["complete_play_updates"],
        1
    );
    assert_eq!(context["games"][0]["forecast_at_ms"], START + 1);
    assert_eq!(context["games"][0]["first_play_input"]["down"], 2);
    assert_eq!(context["score_clock"]["fills"], 1);
    assert_eq!(context["with_play_context"]["fills"], 0);
    assert_eq!(
        context["holdout_delta_closed_pnl_usd"],
        report["holdout_delta_closed_pnl_usd"]
    );
    let shared: Value = serde_json::from_str(&compare_context(&path, &benchmark, true, None)?)?;
    assert_eq!(shared["with_midpoint"], report["with_midpoint"]);
    assert_eq!(
        shared["games"][0]["midpoint_home_probability"],
        report["games"][0]["midpoint_home_probability"]
    );
    std::fs::remove_dir_all(temp)?;
    Ok(())
}
