use crate::shadow_bundle::{read_manifest, replay, timeline, Event, Markets};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};
use strathub_core::{OrderBook, Outcome, Venue};
use strathub_feeds::{
    game_state::GameStatus, sportsbook::SportsbookQuote, FeedEvent, SettlementSemantics, Sport,
    SportsMarketPair,
};

type ResearchResult<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
struct Snapshot {
    schema_version: u32,
    provider: String,
    league: Sport,
    recorded_at_ms: i64,
    quotes: Vec<SportsbookQuote>,
}

#[derive(Serialize)]
struct PairedForecast {
    league: Sport,
    event_id: String,
    market_id: String,
    source_at_ms: i64,
    decision_at_ms: i64,
    market_at_ms: i64,
    sportsbook_home_probability: f64,
    market_home_probability: f64,
    home_won: Option<bool>,
    run_id: String,
}

fn compatible(game: &SportsMarketPair) -> bool {
    matches!(
        (game.sport, game.settlement_semantics),
        (
            Sport::Nfl | Sport::Nba,
            SettlementSemantics::GameWinnerIncludingOvertime
        ) | (
            Sport::Nhl,
            SettlementSemantics::GameWinnerIncludingOvertimeAndShootout
        )
    )
}

fn market_home_probability(book: &OrderBook, game: &SportsMarketPair) -> Option<f64> {
    let (bid, ask) = (book.best_bid()?, book.best_ask()?);
    let spread = ask.price.value() - bid.price.value();
    if spread <= 0.0 || spread > 0.10 + 1e-9 || bid.size < 1.0 || ask.size < 1.0 {
        return None;
    }
    let mid = book.mid_price()?.value();
    if game.kalshi_yes_team == game.home_team {
        Some(mid)
    } else if game.kalshi_yes_team == game.away_team {
        Some(1.0 - mid)
    } else {
        None
    }
}

pub(crate) fn compare(
    snapshots: &[PathBuf],
    bundles: &[PathBuf],
    holdout_start_ms: i64,
) -> ResearchResult<String> {
    let mut quotes_by_game = BTreeMap::<_, Vec<SportsbookQuote>>::new();
    for path in snapshots {
        let snapshot: Snapshot = serde_json::from_reader(std::fs::File::open(path)?)?;
        if snapshot.schema_version != 1
            || snapshot.provider != "the_odds_api"
            || !matches!(snapshot.league, Sport::Nfl | Sport::Nba | Sport::Nhl)
        {
            return Err("Unsupported sportsbook snapshot schema or league".into());
        }
        for quote in snapshot.quotes {
            if quote.received_at_ms > snapshot.recorded_at_ms
                || !quote.is_usable_at(quote.received_at_ms)
            {
                return Err("Sportsbook snapshot contains an invalid or future observation".into());
            }
            quotes_by_game
                .entry((
                    snapshot.league,
                    quote.away_team.clone(),
                    quote.home_team.clone(),
                ))
                .or_default()
                .push(quote);
        }
    }

    let mut rows = BTreeMap::<_, PairedForecast>::new();
    let mut verified_runs = 0;
    for path in bundles {
        let manifest = read_manifest(path)?;
        let completed = super::shadow_bundle::read_summary(path)?
            .filter(|summary| summary.status == "completed")
            .ok_or("Sportsbook research requires finalized, completed paper runs")?;
        replay(path)?;
        let mut games = match &manifest.markets {
            Markets::Sports { pairs, .. } | Markets::Nfl { pairs, .. } => pairs.clone(),
            Markets::Manual { .. } => {
                return Err("Sportsbook research requires sports discovery".into())
            }
        };
        verified_runs += 1;
        let mut observations = BTreeMap::new();
        let mut live = std::collections::BTreeSet::new();
        let mut finals = BTreeMap::new();
        let mut settlements = BTreeMap::new();
        for entry in timeline(path)? {
            let entry = entry?;
            let now = entry.received_at_ms;
            match entry.event {
                Event::MarketsUpdated { pairs } => games = pairs,
                Event::GameStates { states, .. } => {
                    for state in states.iter().filter(|state| {
                        matches!(state.status, GameStatus::InProgress | GameStatus::Final)
                            && state.observed_at_ms <= now
                    }) {
                        let key = (
                            state.sport,
                            state.away_team.clone(),
                            state.home_team.clone(),
                            state.scheduled_start_ms,
                        );
                        if matches!(state.status, GameStatus::Final) {
                            if let Some((home, away)) = state.home_score.zip(state.away_score) {
                                finals.insert(key.clone(), (home != away).then_some(home > away));
                            }
                        }
                        live.insert(key);
                    }
                }
                Event::Market {
                    event: FeedEvent::OrderBookSnapshot(book),
                    processing_error: None,
                    ..
                } if book.venue == Venue::Kalshi
                    && book.outcome == Outcome::Yes
                    && book.timestamp_ms <= now =>
                {
                    let mut matches = games.iter().filter(|game| {
                        game.kalshi_market_id == book.market_id
                            && compatible(game)
                            && game.kickoff_ms >= holdout_start_ms
                            && now < game.kickoff_ms
                    });
                    let (Some(game), None) = (matches.next(), matches.next()) else {
                        continue;
                    };
                    if live.iter().any(|(sport, away, home, kickoff)| {
                        *sport == game.sport
                            && *away == game.away_team
                            && *home == game.home_team
                            && kickoff.abs_diff(game.kickoff_ms) <= 15 * 60_000
                    }) {
                        continue;
                    }
                    let probability = market_home_probability(&book, game);
                    let Some(quotes) = quotes_by_game.get(&(
                        game.sport,
                        game.away_team.clone(),
                        game.home_team.clone(),
                    )) else {
                        continue;
                    };
                    let matching_quotes: Vec<_> = quotes
                        .iter()
                        .filter(|quote| {
                            quote.kickoff_ms.abs_diff(game.kickoff_ms) <= 15 * 60_000
                                && now <= quote.received_at_ms
                                && quote.received_at_ms < game.kickoff_ms
                                && quote.received_at_ms <= completed.finished_at_ms
                                && quote.received_at_ms.abs_diff(now) <= manifest.max_quote_age_ms
                        })
                        .collect();
                    let Some(first) = matching_quotes.first() else {
                        continue;
                    };
                    if matching_quotes
                        .iter()
                        .any(|quote| quote.event_id != first.event_id)
                    {
                        continue;
                    }
                    for quote in matching_quotes {
                        let key = (book.market_id.clone(), quote.received_at_ms);
                        let forecast = probability
                            .filter(|_| {
                                quote.received_at_ms.abs_diff(book.timestamp_ms)
                                    <= manifest.max_quote_age_ms
                            })
                            .map(|probability| {
                                (
                                    PairedForecast {
                                        league: game.sport,
                                        event_id: quote.event_id.clone(),
                                        market_id: game.kalshi_market_id.clone(),
                                        source_at_ms: quote.source_at_ms,
                                        decision_at_ms: quote.received_at_ms,
                                        market_at_ms: book.timestamp_ms,
                                        sportsbook_home_probability: quote.home_probability,
                                        market_home_probability: probability,
                                        home_won: None,
                                        run_id: manifest.run_id.clone(),
                                    },
                                    game.clone(),
                                )
                            });
                        // A later crossed or empty book supersedes an earlier valid book.
                        observations.insert(key, forecast);
                    }
                }
                Event::Market {
                    event: FeedEvent::Settlement(event),
                    processing_error: None,
                    ..
                } if event.venue == Venue::Kalshi && event.timestamp_ms <= now => {
                    settlements
                        .insert(event.market_id, (event.winning_outcome, event.timestamp_ms));
                }
                _ => {}
            }
        }
        let mut paired = BTreeMap::new();
        for (row, game) in observations.into_values().flatten() {
            paired.insert(row.market_id.clone(), (row, game));
        }
        for (_, (mut row, game)) in paired {
            let mut matching_finals = finals.iter().filter(|((sport, away, home, kickoff), _)| {
                *sport == game.sport
                    && *away == game.away_team
                    && *home == game.home_team
                    && kickoff.abs_diff(game.kickoff_ms) <= 15 * 60_000
            });
            if let (Some((_, Some(home_won))), None, Some((winning_side, at))) = (
                matching_finals.next(),
                matching_finals.next(),
                settlements.get(&row.market_id),
            ) {
                let yes_is_home = game.kalshi_yes_team == game.home_team;
                if *at >= game.kickoff_ms
                    && (*winning_side == Outcome::Yes) == (*home_won == yes_is_home)
                {
                    row.home_won = Some(*home_won);
                }
            }
            let key = (row.league, row.event_id.clone());
            if rows.contains_key(&key) {
                return Err("A sportsbook research game occurs in multiple replay inputs".into());
            }
            rows.insert(key, row);
        }
    }
    let mut stats = BTreeMap::new();
    for league in [Sport::Nfl, Sport::Nba, Sport::Nhl] {
        let mut matched = 0;
        let (mut sportsbook, mut market, mut scored) = (0.0, 0.0, 0);
        for row in rows.values().filter(|row| row.league == league) {
            matched += 1;
            if let Some(won) = row.home_won {
                let target = f64::from(won);
                sportsbook += (row.sportsbook_home_probability - target).powi(2);
                market += (row.market_home_probability - target).powi(2);
                scored += 1;
            }
        }
        stats.insert(
            league,
            serde_json::json!({
                "time_aligned_games": matched,
                "scored_games": scored,
                "sportsbook_brier": (scored > 0).then_some(sportsbook / f64::from(scored)),
                "kalshi_midpoint_brier": (scored > 0).then_some(market / f64::from(scored)),
            }),
        );
    }
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "schema_version": 1, "holdout_start_ms": holdout_start_ms,
        "verified_runs": verified_runs, "leagues": stats,
        "rows": rows.into_values().collect::<Vec<_>>(),
    }))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shadow_bundle::{apply_market, BundleWriter, Manifest, Summary, SCHEMA_VERSION};
    use serde_json::json;
    use strathub_core::{Price, PriceLevel, SettlementEvent};

    #[test]
    fn compares_only_available_pregame_books_and_corroborated_settlements() -> ResearchResult<()> {
        let fixture = std::env::temp_dir().join(format!(
            "strathub-sportsbook-research-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        std::fs::create_dir(&fixture)?;
        let mut manifest: Manifest = serde_json::from_value(json!({
            "schema_version": SCHEMA_VERSION, "run_id": "", "engine_version": "fixture",
            "started_at_ms": 4000, "duration_ms": 4000, "initial_cash_usd": 100.0,
            "max_exposure_usd": 10.0, "max_drawdown_pct": 0.25, "delay_ms":250,
            "max_quote_age_ms": 5000, "slippage_bps": 50.0, "kalshi_poll_interval_ms": 1000,
            "markets":{"type":"sports","fair_value":false,"paper_fills":false,"mean_reversion":false,
                "pairs":[{"sport":"nba","event_key":"game","kickoff_ms":6000,
                    "away_team":"NYK","home_team":"BOS","kalshi_market_id":"test-market",
                    "kalshi_yes_team":"NYK"}]},
        }))?;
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
                "source_at_ms":at,"received_at_ms":at,"home_probability":0.60,
            })
        };
        std::fs::write(
            &snapshot,
            json!({
                "schema_version":1,"provider":"the_odds_api","league":"nba","recorded_at_ms":5500,
                "quotes":[quote(5100),quote(5400)],
            })
            .to_string(),
        )?;
        let report: serde_json::Value =
            serde_json::from_str(&compare(&[snapshot], &[bundle], 6000)?)?;
        assert_eq!(report["leagues"]["nba"]["scored_games"], 1);
        assert_eq!(report["rows"][0]["decision_at_ms"], 5100);
        assert_eq!(report["rows"][0]["home_won"], true);
        assert!(
            (report["rows"][0]["market_home_probability"]
                .as_f64()
                .unwrap()
                - 0.54)
                .abs()
                < 1e-9
        );
        std::fs::remove_dir_all(fixture)?;
        Ok(())
    }
}
