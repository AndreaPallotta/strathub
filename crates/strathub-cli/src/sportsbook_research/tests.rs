use super::*;
use crate::shadow_bundle::{apply_market, BundleWriter, Manifest, Summary, SCHEMA_VERSION};
use serde_json::json;
use strathub_core::{Price, PriceLevel, SettlementEvent};

fn config() -> Manifest {
    serde_json::from_value(json!({
        "schema_version": SCHEMA_VERSION, "run_id": "", "engine_version": "fixture",
        "started_at_ms": 4000, "duration_ms": 4000, "initial_cash_usd": 100.0,
        "max_exposure_usd": 10.0, "max_drawdown_pct": 0.25, "delay_ms":250,
        "max_quote_age_ms": 5000, "slippage_bps": 50.0, "kalshi_poll_interval_ms": 1000,
        "markets":{"type":"sports","fair_value":false,"paper_fills":false,"mean_reversion":false,
            "pairs":[{"sport":"nba","event_key":"game","kickoff_ms":6000,
                "away_team":"NYK","home_team":"BOS","kalshi_market_id":"test-market",
                "kalshi_yes_team":"NYK"}]},
    }))
    .unwrap()
}

#[tokio::test]
async fn compares_only_available_pregame_books_and_corroborated_settlements() -> ResearchResult<()>
{
    let fixture = std::env::temp_dir().join(format!(
        "strathub-sportsbook-research-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    std::fs::create_dir(&fixture)?;
    let mut manifest = config();
    let engine = manifest.engine()?;
    let mut writer = BundleWriter::create(&fixture.join("research"), &mut manifest)?;
    let level = |cents| PriceLevel::new(Price::from_cents(cents).unwrap(), 2.0).unwrap();
    let market = |writer: &mut BundleWriter, clock, event: FeedEvent| -> ResearchResult<()> {
        let applied = apply_market(&engine, event.clone(), clock);
        writer.append(
            clock,
            Event::Market {
                source_at_ms: clock,
                event,
                fills: applied.fills,
                execution_reports: Some(applied.execution_reports),
                pnl_usd: engine.total_pnl_usd(),
                processing_error: applied.error,
            },
        )?;
        Ok(())
    };
    for (clock, bids, asks) in [
        (5000, vec![level(44)], vec![level(48)]),
        (5300, Vec::new(), Vec::new()),
        (5500, vec![level(44)], vec![level(48)]),
    ] {
        market(
            &mut writer,
            clock,
            FeedEvent::OrderBookSnapshot(OrderBook::new(
                Venue::Kalshi,
                "test-market",
                Outcome::Yes,
                clock,
                bids,
                asks,
            )?),
        )?;
    }
    let states: Vec<strathub_feeds::GameState> = serde_json::from_value(json!([{
        "sport":"nba","provider_id":"fixture","scheduled_start_ms":6000,
        "observed_at_ms":7000,"away_team":"NYK","home_team":"BOS","status":"final",
        "home_score":110,"away_score":100
    }]))?;
    let keys = vec!["game".into()];
    engine.update_game_states(&keys, &states);
    writer.append(7000, Event::GameStates { keys, states })?;
    market(
        &mut writer,
        7100,
        FeedEvent::Settlement(SettlementEvent {
            venue: Venue::Kalshi,
            market_id: "test-market".into(),
            winning_outcome: Outcome::No,
            timestamp_ms: 7100,
        }),
    )?;
    engine.finish_shadow_session_at("completed", 8000);
    let bundle = writer.finish(Summary::from_engine(&engine, false, 0, 0)?)?;
    let snapshot = fixture.join("snapshot.json");
    let quote = |at| {
        json!({
            "bookmaker":"draftkings","event_id":"game","kickoff_ms":6000,
            "home_team":"BOS","away_team":"NYK",
            "source_at_ms":at,"received_at_ms":at,"home_probability":0.65,
        })
    };
    std::fs::write(
        &snapshot,
        json!({
            "schema_version":1,"provider":"the_odds_api","league":"nba","recorded_at_ms":5500,
            "quota":{"cost":1,"remaining":24}, "quotes":[quote(5100),quote(5400)],
        })
        .to_string(),
    )?;
    let report: serde_json::Value = serde_json::from_str(
        &compare(
            std::slice::from_ref(&snapshot),
            std::slice::from_ref(&bundle),
            6000,
            false,
        )
        .await?,
    )?;
    assert_eq!(report["leagues"]["nba"]["scored_games"], 1);
    assert_eq!(report["rows"][0]["decision_at_ms"], 5100);
    assert_eq!(report["rows"][0]["home_won"], true);
    assert_eq!(report["snapshots"][0]["quota"]["cost"], 1);
    let execution = &report["rows"][0]["sportsbook_execution"];
    assert_eq!(execution["status"], "filled");
    assert_eq!(execution["confirm_at_ms"], 5500);
    assert_eq!(execution["outcome"], "no");
    assert_eq!(execution["fee_usd"], 0.02);
    assert!((execution["slippage_usd"].as_f64().unwrap() - 0.0028).abs() < 1e-9);
    assert_eq!(report["rows"][0]["market_execution"]["status"], "no_edge");
    assert_eq!(report["leagues"]["nba"]["paired_economic_games"], 1);
    assert!(
        (report["leagues"]["nba"]["paired_delta_net_pnl_usd"]
            .as_f64()
            .unwrap()
            - 0.4172)
            .abs()
            < 1e-9
    );
    assert!(
        (report["rows"][0]["market_home_probability"]
            .as_f64()
            .unwrap()
            - 0.54)
            .abs()
            < 1e-9
    );
    let bundled = bundle.join("sportsbook-nba.json");
    let mut sample: Value = serde_json::from_reader(std::fs::File::open(&snapshot)?)?;
    sample["run_id"] = json!("another-run");
    std::fs::write(&bundled, sample.to_string())?;
    let bundles = std::slice::from_ref(&bundle);
    assert!(compare(&[], bundles, 6000, false).await.is_err());
    sample["run_id"] = json!(manifest.run_id);
    std::fs::write(&bundled, sample.to_string())?;
    let paired: Value = serde_json::from_str(&compare(&[], bundles, 6000, false).await?)?;
    assert_eq!(paired["rows"], report["rows"]);
    let after: Value = serde_json::from_str(&compare(&[], bundles, 6001, false).await?)?;
    assert_eq!(after["rows"], json!([]));
    assert!(compare(&[], &[bundle.clone(), bundle.clone()], 6000, false)
        .await
        .is_err());
    sample["quota"]["remaining"] = json!(0);
    std::fs::write(&bundled, sample.to_string())?;
    assert!(compare(&[], bundles, 6000, false).await.is_err());
    std::fs::remove_dir_all(fixture)?;
    Ok(())
}

fn market_event(at: i64, bid: u8, ask: u8) -> Event {
    let level = |p| PriceLevel::new(Price::from_cents(p).unwrap(), 1.0).unwrap();
    Event::Market {
        source_at_ms: at,
        processing_error: None,
        execution_reports: None,
        fills: vec![],
        pnl_usd: 0.0,
        event: FeedEvent::OrderBookSnapshot(
            OrderBook::new(
                Venue::Kalshi,
                "test-market",
                Outcome::Yes,
                at,
                vec![level(bid)],
                vec![level(ask)],
            )
            .unwrap(),
        ),
    }
}

fn start() -> (Manifest, Capture, SportsbookQuote) {
    let manifest = config();
    let mut capture = Capture::default();
    let Markets::Sports { pairs, .. } = &manifest.markets else {
        unreachable!()
    };
    capture.register(pairs.clone(), 4000, 6000);
    capture
        .observe(market_event(5000, 44, 48), 5000, &manifest, 6000)
        .unwrap();
    let quote = SportsbookQuote {
        bookmaker: "draftkings".into(),
        event_id: "game-id".into(),
        kickoff_ms: 6000,
        home_team: "BOS".into(),
        away_team: "NYK".into(),
        source_at_ms: 5090,
        received_at_ms: 5100,
        home_probability: 0.70,
    };
    (manifest, capture, quote)
}

fn final_game() -> GameState {
    serde_json::from_value(
        json!({"sport":"nba","provider_id":"fixture","scheduled_start_ms":6000,
        "observed_at_ms":7000,"away_team":"NYK","home_team":"BOS","status":"final",
        "home_score":110,"away_score":100}),
    )
    .unwrap()
}

#[test]
fn price_move_cancels_first_signal_and_later_snapshots_do_not_replace_it() {
    let (manifest, mut capture, mut quote) = start();
    capture.decide(&manifest, Sport::Nba, &[quote.clone()]);
    capture
        .observe(market_event(5250, 50, 54), 5250, &manifest, 6000)
        .unwrap();
    capture
        .observe(market_event(5350, 42, 46), 5350, &manifest, 6000)
        .unwrap();
    capture
        .observe(market_event(5400, 50, 54), 5400, &manifest, 6000)
        .unwrap();
    quote.home_probability = 0.85;
    quote.received_at_ms = 5500;
    capture.decide(&manifest, Sport::Nba, &[quote]);
    let mut row = capture.rows.into_values().next().unwrap();
    row.evidence.observe_score(&final_game(), 6000, 7000);
    row.evidence.observe_winner(Outcome::No, 7200);
    row.score();
    assert_eq!(row.sportsbook_home_probability, 0.70);
    let execution = json!(row.sportsbook_execution);
    assert_eq!(execution["status"], "price_worsened");
    assert_eq!(execution["confirm_at_ms"], 5350);
    assert_eq!(execution["net_pnl_usd"], 0.0);
}

#[test]
fn prior_without_confirming_sample_can_be_calibrated_but_not_priced() {
    for interrupted in [false, true] {
        let (manifest, mut capture, quote) = start();
        capture.decide(&manifest, Sport::Nba, &[quote]);
        if interrupted {
            capture
                .observe(Event::Restart, 5250, &manifest, 6000)
                .unwrap();
            capture
                .observe(market_event(5400, 44, 48), 5400, &manifest, 6000)
                .unwrap();
        }
        let mut row = capture.rows.into_values().next().unwrap();
        row.evidence.observe_score(&final_game(), 6000, 7000);
        row.evidence.observe_winner(Outcome::No, 7200);
        row.score();
        let summary = league_summary(&[row], Sport::Nba);
        assert_eq!(summary["scored_games"], 1);
        assert_eq!(summary["paired_economic_games"], 0);
        assert!(summary["paired_delta_net_pnl_usd"].is_null());
    }
}

#[test]
fn stale_ambiguous_live_and_future_books_do_not_become_pregame_samples() {
    for kind in [
        "stale",
        "future",
        "ambiguous",
        "early",
        "interval",
        "mapping",
        "locked",
        "gap",
        "kickoff",
    ] {
        let (mut manifest, mut capture, mut quote) = start();
        let mut duplicates = vec![];
        match kind {
            "stale" => manifest.max_quote_age_ms = 99,
            "future" => capture
                .observe(market_event(5100, 44, 48), 5095, &manifest, 6000)
                .unwrap(),
            "ambiguous" => duplicates.push(quote.clone()),
            "early" => {
                let mut state = final_game();
                state.status = GameStatus::InProgress;
                state.observed_at_ms = 5050;
                capture
                    .observe(
                        Event::GameStates {
                            keys: vec!["game".into()],
                            states: vec![state],
                        },
                        5050,
                        &manifest,
                        6000,
                    )
                    .unwrap();
            }
            "interval" => quote.kickoff_ms += 900001,
            "mapping" => {
                let mut changed = capture.games.clone();
                changed[0].kalshi_yes_team = "BOS".into();
                capture.register(changed, 5050, 6000);
            }
            "locked" => capture
                .observe(market_event(5050, 48, 48), 5050, &manifest, 6000)
                .unwrap(),
            "gap" => capture
                .observe(
                    Event::Gap {
                        source: "kalshi_polling".into(),
                    },
                    5050,
                    &manifest,
                    6000,
                )
                .unwrap(),
            "kickoff" => quote.received_at_ms = 6000,
            _ => unreachable!(),
        }
        duplicates.push(quote);
        capture.decide(&manifest, Sport::Nba, &duplicates);
        assert!(capture.rows.is_empty(), "{kind}");
    }
}

#[test]
fn score_needs_matching_independent_final_results_and_ignores_future_finals() {
    for kind in [
        "missing",
        "mismatch",
        "tie",
        "revised",
        "duplicate",
        "future",
        "winner_changed",
    ] {
        let (manifest, mut capture, quote) = start();
        capture.decide(&manifest, Sport::Nba, &[quote]);
        capture
            .observe(market_event(5600, 44, 48), 5600, &manifest, 6000)
            .unwrap();
        let mut row = capture.rows.into_values().next().unwrap();
        let mut state = final_game();
        if kind == "tie" {
            state.away_score = state.home_score;
        }
        row.evidence
            .observe_score(&state, 6000, if kind == "future" { 6999 } else { 7000 });
        match kind {
            "missing" => {}
            "mismatch" => row.evidence.observe_winner(Outcome::Yes, 7100),
            _ => {
                row.evidence.observe_winner(Outcome::No, 7100);
                if kind == "duplicate" {
                    state.provider_id = "different-id".into();
                }
                if kind == "revised" {
                    state.home_score = Some(80);
                }
                if kind == "winner_changed" {
                    row.evidence.observe_winner(Outcome::Yes, 7200);
                }
                if kind != "future" {
                    row.evidence.observe_score(&state, 6000, 7200);
                }
            }
        }
        row.score();
        assert_eq!(row.home_won, None, "{kind}");
        assert_eq!(row.sportsbook_execution.net_pnl_usd, None, "{kind}");
    }
}
