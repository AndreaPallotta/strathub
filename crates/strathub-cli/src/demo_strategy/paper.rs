//! Evaluate the demo candidate on recorded public quotes, independently per game.
//! An immediate post-ack cancel has no observable queue or fill in this data.
use super::{
    candidate, demo_smoke, league_for, Evaluation, MAX_QUOTE_AGE_MS, PASSIVE_JOURNAL_VERSION,
    REVISION,
};
use crate::{
    run_audit,
    shadow_bundle::{self, Event, Markets},
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};
use strathub_core::{FeeSchedule, LiquidityRole, OrderBook, Outcome, Price, Venue};
use strathub_feeds::{FeedEvent, KalshiClient, Sport, SportsMarketPair};

#[derive(Serialize)]
struct Forecast {
    decision_at_ms: i64,
    prior_ema: f64,
    midpoint: f64,
}

#[derive(Serialize)]
struct Signal {
    entry: u64,
    quote_at_ms: i64,
    decision_at_ms: i64,
    bid_cents: u8,
    recheck_entry: Option<u64>,
    recheck_received_at_ms: Option<i64>,
}

#[derive(Serialize)]
struct Trial {
    league: Sport,
    event_key: String,
    kickoff_ms: i64,
    ticker: String,
    yes_team: String,
    away_team: String,
    home_team: String,
    subscribed_at_ms: i64,
    samples: u16,
    last_sample_at_ms: Option<i64>,
    decisions: BTreeMap<String, u16>,
    first_forecast: Option<Forecast>,
    signal: Option<Signal>,
    result: Option<Outcome>,
    result_source: Option<&'static str>,
    result_at_ms: Option<i64>,
    // Sensitivity only. Actual fills and their P&L cannot be inferred from top of book.
    if_fully_filled_net_cents: Option<i64>,
    #[serde(skip)]
    evaluation: Evaluation,
    #[serde(skip)]
    stop: Option<&'static str>,
}

impl Trial {
    fn new(pair: &SportsMarketPair, now: i64, cap: Option<u8>) -> Result<Self, String> {
        if league_for(&pair.kalshi_market_id)? != pair.sport || pair.event_key.is_empty() {
            return Err("Mismatched Kalshi ticker and paper fixture".into());
        }
        Ok(Self {
            league: pair.sport,
            event_key: pair.event_key.clone(),
            kickoff_ms: pair.kickoff_ms,
            ticker: pair.kalshi_market_id.clone(),
            yes_team: pair.kalshi_yes_team.clone(),
            away_team: pair.away_team.clone(),
            home_team: pair.home_team.clone(),
            subscribed_at_ms: now,
            samples: 0,
            last_sample_at_ms: None,
            decisions: BTreeMap::new(),
            first_forecast: None,
            signal: None,
            result: None,
            result_source: None,
            result_at_ms: None,
            if_fully_filled_net_cents: None,
            evaluation: Evaluation::new(PASSIVE_JOURNAL_VERSION, cap)?,
            stop: None,
        })
    }

    fn status(&self) -> &'static str {
        self.stop.unwrap_or(if self.signal.is_some() {
            "missing_recheck"
        } else {
            "insufficient_samples"
        })
    }

    fn observe(&mut self, book: &OrderBook, now: i64, entry: u64, limit: u16) {
        if self.stop.is_some()
            || book.market_id != self.ticker
            || book.venue != Venue::Kalshi
            || book.outcome != Outcome::Yes
            || book.timestamp_ms < self.subscribed_at_ms
        {
            return;
        }
        if let Some(signal) = &mut self.signal {
            // Only the first independent snapshot after the decision can validate the bid.
            if book.timestamp_ms <= signal.decision_at_ms {
                return;
            }
            signal.recheck_entry = Some(entry);
            signal.recheck_received_at_ms = Some(now);
            let fresh_signal = DateTime::from_timestamp_millis(signal.quote_at_ms)
                .zip(DateTime::from_timestamp_millis(now))
                .is_some_and(|(observed, received)| {
                    demo_smoke::fresh_signal(observed, received).is_ok()
                });
            self.stop = Some(if !fresh_signal {
                "signal_expired"
            } else if !(0..=MAX_QUOTE_AGE_MS).contains(&now.saturating_sub(book.timestamp_ms)) {
                "invalid_recheck_time"
            } else if demo_smoke::passive_entry(book, &self.ticker, signal.bid_cents).is_err() {
                "book_no_longer_supports_bid"
            } else {
                "quote_recheck_passed"
            });
            return;
        }
        // The demo evaluator waits a full second after receiving each sample.
        if self
            .last_sample_at_ms
            .is_some_and(|last| book.timestamp_ms.saturating_sub(last) < 1_000)
        {
            return;
        }
        self.samples += 1;
        self.last_sample_at_ms = Some(now);
        if self.first_forecast.is_none() && Evaluation::check_book(book, &self.ticker, now).is_ok()
        {
            if let Some(prior) =
                self.evaluation
                    .strategy
                    .ema_for(Venue::Kalshi, &self.ticker, Outcome::Yes)
            {
                self.first_forecast = Some(Forecast {
                    decision_at_ms: now,
                    prior_ema: prior.clamp(0.01, 0.99),
                    midpoint: book.mid_price().expect("two-sided quote").value(),
                });
            }
        }
        let decision = self
            .evaluation
            .evaluate(book, &self.ticker, now, format!("paper-{entry}"));
        *self.decisions.entry(decision.reason).or_default() += 1;
        if let Some(bid_cents) = decision.bid_cents {
            self.signal = Some(Signal {
                entry,
                quote_at_ms: book.timestamp_ms,
                decision_at_ms: now,
                bid_cents,
                recheck_entry: None,
                recheck_received_at_ms: None,
            });
        } else if self.samples == limit {
            self.stop = Some("no_eligible_bid");
        }
    }

    fn resolve(&mut self, result: Outcome, source: &'static str, now: i64) -> Result<(), String> {
        if self.result.is_some_and(|outcome| outcome != result)
            || self.last_sample_at_ms.is_some_and(|last| last >= now)
        {
            return Err("Inconsistent passive replay result or timestamp".into());
        }
        if self.result.is_some() {
            return Ok(());
        }
        if self.stop == Some("quote_recheck_passed") {
            let signal = self.signal.as_ref().expect("rechecked bid");
            if signal.recheck_received_at_ms.is_none_or(|time| time >= now) {
                return Err("Outcome did not follow the independent quote recheck".into());
            }
            let bid = Price::from_cents(signal.bid_cents).map_err(|e| e.to_string())?;
            let fee = FeeSchedule::kalshi_default().calculate_fee(LiquidityRole::Maker, bid, 1.0);
            self.if_fully_filled_net_cents = Some(
                i64::from(result == Outcome::Yes) * 100
                    - i64::from(signal.bid_cents)
                    - (fee * 100.0).round() as i64,
            );
        }
        // A retrospective label must never change how a capture ended.
        if source == "recorded_settlement" {
            self.stop.get_or_insert("settled_before_completion");
        }
        self.result = Some(result);
        self.result_source = Some(source);
        self.result_at_ms = Some(now);
        Ok(())
    }
}

#[derive(Default)]
struct Slate {
    games: BTreeMap<String, Trial>,
    seen: BTreeSet<(Sport, String)>,
}

impl Slate {
    fn subscriptions(
        &mut self,
        pairs: &[SportsMarketPair],
        now: i64,
        cap: Option<u8>,
    ) -> Result<(), String> {
        let active: BTreeSet<_> = pairs.iter().map(|p| p.kalshi_market_id.as_str()).collect();
        let fixtures: BTreeSet<_> = pairs.iter().map(|p| (p.sport, &p.event_key)).collect();
        if active.len() != pairs.len() || fixtures.len() != pairs.len() {
            return Err("Ambiguous Kalshi subscriptions".into());
        }
        for (ticker, trial) in &mut self.games {
            if !active.contains(ticker.as_str()) {
                trial.stop.get_or_insert("subscription_ended");
            }
        }
        for pair in pairs {
            if let Some(trial) = self.games.get(&pair.kalshi_market_id) {
                if trial.league != pair.sport
                    || trial.event_key != pair.event_key
                    || trial.yes_team != pair.kalshi_yes_team
                    || trial.away_team != pair.away_team
                    || trial.home_team != pair.home_team
                    || trial.kickoff_ms != pair.kickoff_ms
                {
                    return Err("Kalshi fixture identity changed during the recording".into());
                }
            }
            // A later switch to the opposite proposition cannot restart the same experiment.
            if self.seen.insert((pair.sport, pair.event_key.clone())) {
                self.games
                    .insert(pair.kalshi_market_id.clone(), Trial::new(pair, now, cap)?);
            }
        }
        Ok(())
    }

    fn interrupt(&mut self, why: &'static str) {
        for trial in self.games.values_mut() {
            trial.stop.get_or_insert(why);
        }
    }

    async fn check_results(&mut self) -> Result<(), String> {
        let client = KalshiClient::new().map_err(|e| e.to_string())?;
        for trial in self.games.values_mut().filter(|t| t.result.is_none()) {
            match client.fetch_final_outcome(&trial.ticker).await {
                Ok(Some(outcome)) => trial.resolve(
                    outcome,
                    "public_after_capture",
                    Utc::now().timestamp_millis(),
                )?,
                Ok(None) => trial.result_source = Some("not_final"),
                Err(_) => trial.result_source = Some("lookup_failed"),
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Ok(())
    }

    fn report(&self) -> Value {
        let mut forecast_games = 0;
        let (mut model, mut baseline) = (0.0, 0.0);
        let mut statuses = BTreeMap::new();
        let mut records = Vec::new();
        for trial in self.games.values() {
            *statuses.entry(trial.status()).or_insert(0usize) += 1;
            if let (Some(forecast), Some(outcome)) = (&trial.first_forecast, trial.result) {
                let y = f64::from(outcome == Outcome::Yes);
                model += (forecast.prior_ema - y).powi(2);
                baseline += (forecast.midpoint - y).powi(2);
                forecast_games += 1;
            }
            let mut record = json!(trial);
            record["status"] = trial.status().into();
            records.push(record);
        }
        let mean = |sum: f64| (forecast_games > 0).then(|| sum / f64::from(forecast_games));
        json!({
            "fixtures": self.games.len(), "statuses":statuses,
            "signals": self.games.values().filter(|game| game.signal.is_some()).count(),
            "resolved": self.games.values().filter(|game| game.result.is_some()).count(),
            "calibration": {
                "games":forecast_games,"prior_ema_brier":mean(model),"midpoint_brier":mean(baseline)
            },
            "games":records
        })
    }
}

pub(crate) async fn compare(
    path: &Path,
    samples: u16,
    cap: Option<u8>,
    check_results: bool,
) -> Result<String, Box<dyn std::error::Error>> {
    let manifest = shadow_bundle::read_manifest(path)?;
    let pairs = match &manifest.markets {
        Markets::Sports { pairs, .. } | Markets::Nfl { pairs, .. } => pairs,
        Markets::Manual { .. } => {
            return Err("Passive comparison needs identified sports fixtures".into())
        }
    };
    shadow_bundle::replay(path)?;
    let summary = shadow_bundle::read_summary(path)?.ok_or("missing summary")?;
    let deadline = manifest
        .started_at_ms
        .saturating_add(i64::try_from(manifest.duration_ms)?);
    let mut coverage = run_audit::RecordingCoverage::new(&manifest);
    let mut slate = Slate::default();
    let mut previous = manifest.started_at_ms;
    slate.subscriptions(pairs, previous, cap)?;
    for entry in shadow_bundle::timeline(path)? {
        let entry = entry?;
        let now = entry.received_at_ms;
        if now > deadline {
            continue;
        }
        coverage.observe(now);
        if run_audit::recording_gap(previous, now) {
            slate.interrupt("recording_gap");
        }
        previous = previous.max(now);
        match entry.event {
            Event::MarketsUpdated { pairs } => slate.subscriptions(&pairs, now, cap)?,
            Event::Restart => slate.interrupt("restart"),
            Event::Gap { source } if source.starts_with("kalshi") => slate.interrupt("feed_gap"),
            Event::Market {
                event: FeedEvent::OrderBookSnapshot(book),
                ..
            } => {
                if let Some(trial) = slate.games.get_mut(&book.market_id) {
                    trial.observe(&book, now, entry.id, samples);
                }
            }
            Event::Market {
                event: FeedEvent::Settlement(event),
                ..
            } if event.venue == Venue::Kalshi => {
                if let Some(trial) = slate.games.get_mut(&event.market_id) {
                    trial.resolve(event.winning_outcome, "recorded_settlement", now)?;
                }
            }
            _ => {}
        }
    }
    if check_results {
        slate.check_results().await?;
    }
    let report = json!({
        "schema_version":1, "report":"passive_entry_comparison",
        "run_id":manifest.run_id, "capture_revision":manifest.git_revision, "session_status":summary.status,
        "candidate":candidate(REVISION), "replay_verified":true,
        "recording_coverage":coverage.report(Some(summary.finished_at_ms)),
        "samples_per_fixture": samples, "max_bid_cents":cap, "checked_public_results":check_results,
        "selection":"first_subscribed_kalshi_yes_per_game", "release_evidence":false,
        "order_submitted":false, "fills":null, "net_pnl_usd":null,
        "limitations":"Independent flat-account signals only. Public quotes cannot establish fills before cancellation. Full-fill sensitivity assumes one contract and modeled maker fees.",
        "comparison":slate.report(),
    });
    Ok(serde_json::to_string_pretty(&report)?)
}

#[cfg(test)]
mod tests;
