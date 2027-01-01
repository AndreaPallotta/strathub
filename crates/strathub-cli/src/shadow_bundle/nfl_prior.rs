//! Offline, paired replays of NFL In-Game. Discovery and venue outcomes stay
//! fixed to the journal. Neither variant can request a missing settlement.
use super::{
    completed_summary, read_manifest, replay_observed, BundleResult, Entry, Event, Manifest,
    MarketResult, Markets, ReplayMode,
};
use crate::nfl_holdout;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use strathub_core::{Position, Venue};
use strathub_engine::sports::PregameMidpoint;
use strathub_feeds::{FeedEvent, GameStatus, Sport, SportsMarketPair};

/// Forward-only selector shared by the calibration export and the routing experiment.
/// A later scoreboard, discovery update or book must never change an earlier decision.
pub(crate) struct PregameBooks {
    active: Vec<SportsMarketPair>,
    scheduled: BTreeMap<String, (i64, i64)>,
    live: BTreeSet<String>,
    selected: BTreeMap<String, PregameMidpoint>,
    high_water: i64,
    delay_ms: u64,
    max_age_ms: u64,
}

impl PregameBooks {
    pub(crate) fn new(manifest: &Manifest) -> Self {
        let pairs = match &manifest.markets {
            Markets::Sports { pairs, .. } | Markets::Nfl { pairs, .. } => pairs.as_slice(),
            _ => &[],
        };
        Self {
            active: pairs
                .iter()
                .filter(|p| p.sport == Sport::Nfl)
                .cloned()
                .collect(),
            scheduled: BTreeMap::new(),
            live: BTreeSet::new(),
            selected: BTreeMap::new(),
            high_water: manifest.started_at_ms,
            delay_ms: manifest.delay_ms,
            max_age_ms: manifest.max_quote_age_ms,
        }
    }

    pub(crate) fn get(&self, key: &str) -> Option<PregameMidpoint> {
        self.selected.get(key).copied()
    }

    pub(crate) fn observe(
        &mut self,
        entry: &Entry,
    ) -> Option<(&SportsMarketPair, PregameMidpoint)> {
        let now = entry.received_at_ms;
        self.high_water = self.high_water.max(now);
        match &entry.event {
            Event::MarketsUpdated { pairs } => {
                for pair in &self.active {
                    if !pairs.contains(pair) {
                        self.scheduled.remove(&pair.event_key);
                        self.selected.remove(&pair.event_key);
                    }
                }
                self.active = pairs
                    .iter()
                    .filter(|p| p.sport == Sport::Nfl)
                    .cloned()
                    .collect();
            }
            Event::Restart => self.scheduled.clear(),
            Event::Gap { source } if source.starts_with("espn_nfl:") || source == "paired_live" => {
                self.scheduled.clear()
            }
            Event::GameStates { keys, states } => {
                for pair in self.active.iter().filter(|p| keys.contains(&p.event_key)) {
                    let key = &pair.event_key;
                    self.scheduled.remove(key);
                    let mut matching = states.iter().filter(|s| {
                        s.sport == Sport::Nfl
                            && s.away_team == pair.away_team
                            && s.home_team == pair.home_team
                            && s.scheduled_start_ms.abs_diff(pair.kickoff_ms) <= 15 * 60_000
                    });
                    if matching
                        .clone()
                        .any(|s| matches!(s.status, GameStatus::InProgress | GameStatus::Final))
                    {
                        self.live.insert(key.clone());
                    }
                    if let (Some(state), None) = (matching.next(), matching.next()) {
                        if !self.live.contains(key)
                            && now == self.high_water
                            && state.observed_at_ms <= now
                            && matches!(state.status, GameStatus::Scheduled)
                        {
                            self.scheduled.insert(
                                key.clone(),
                                (state.observed_at_ms, state.scheduled_start_ms),
                            );
                        }
                    }
                }
            }
            Event::Market {
                event: FeedEvent::OrderBookSnapshot(book),
                processing_error: None,
                ..
            } if book.venue == Venue::Kalshi && now == self.high_water => {
                let mut pairs = self
                    .active
                    .iter()
                    .filter(|p| p.kalshi_market_id == book.market_id);
                let (Some(pair), None) = (pairs.next(), pairs.next()) else {
                    return None;
                };
                let (observed, kickoff) = *self.scheduled.get(&pair.event_key)?;
                if now >= kickoff
                    || now.saturating_sub(observed) > nfl_holdout::MAX_IN_GAME_SCORE_AGE_MS
                {
                    return None;
                }
                let input =
                    PregameMidpoint::from_book(book, pair, now, self.delay_ms, self.max_age_ms)?;
                if self
                    .get(&pair.event_key)
                    .is_some_and(|old| old.source_at_ms > input.source_at_ms)
                {
                    return None;
                }
                self.selected.insert(pair.event_key.clone(), input);
                return Some((pair, input));
            }
            _ => {}
        }
        None
    }
}

#[derive(Default)]
pub(super) struct Trace {
    instruments: BTreeMap<(Venue, String), Counts>,
}

#[derive(Default)]
struct Counts {
    attempts: usize,
    fills: usize,
    first_fill: Option<(u64, Value)>,
}

impl Trace {
    pub(super) fn record(&mut self, id: u64, now: i64, result: &MarketResult) {
        for attempt in &result.execution_reports {
            self.instruments
                .entry((attempt.venue, attempt.market_id.clone()))
                .or_default()
                .attempts += 1;
        }
        for fill in &result.fills {
            let counts = self
                .instruments
                .entry((fill.venue, fill.market_id.clone()))
                .or_default();
            counts.fills += 1;
            counts.first_fill.get_or_insert_with(|| (id, json!({
                "timeline_entry": id, "received_at_ms": now, "venue": fill.venue,
                "market_id": fill.market_id, "side": fill.side, "outcome": fill.outcome,
                "quantity": fill.filled_quantity, "price": fill.vwap_price, "fee_usd": fill.fee_usd,
            })));
        }
    }
}

struct Forecast {
    entry: u64,
    at: i64,
    probability: f64,
    prior: Option<PregameMidpoint>,
}

struct Trial {
    positions: Vec<Position>,
    trace: Trace,
    forecasts: BTreeMap<String, Forecast>,
}

#[derive(Serialize)]
struct Metrics<'a> {
    attempts: usize,
    fills: usize,
    first_fill: Option<&'a Value>,
    net_marked_pnl_usd: f64,
    fees_usd: f64,
    open_contracts: f64,
}

impl Trial {
    fn replay(path: &Path, manifest: &Manifest, mode: ReplayMode) -> BundleResult<Self> {
        let mut forecasts = BTreeMap::new();
        let run = replay_observed(path, manifest, mode, |engine, entry, now, keys| {
            let priors = engine.replay_midpoints();
            for (game, probability, input) in engine.nfl_in_game_home_forecasts(now, keys) {
                if input <= now {
                    let prior = priors.get(&game).copied();
                    forecasts.entry(game).or_insert(Forecast {
                        entry,
                        at: now,
                        probability,
                        prior,
                    });
                }
            }
        })?;
        Ok(Self {
            positions: run.engine.snapshot().positions,
            trace: run.nfl_experiment,
            forecasts,
        })
    }

    fn unambiguous(&self, games: &[nfl_holdout::Evidence]) -> bool {
        self.trace.instruments.keys().all(|(venue, market)| {
            games
                .iter()
                .filter(|game| game.contains_market(*venue, market))
                .count()
                == 1
        })
    }

    fn metrics(&self, pair: Option<&SportsMarketPair>) -> Metrics<'_> {
        let matches =
            |venue, market: &str| pair.is_none_or(|pair| pair.market_id(venue) == Some(market));
        let mut marked = 0.0;
        let mut fees = 0.0;
        let mut open = 0.0;
        for p in &self.positions {
            if matches(p.key.venue, &p.key.market_id) {
                marked += p.realized_pnl_usd + p.unrealized_pnl();
                fees += p.fees_paid_usd;
                open += p.quantity;
            }
        }
        let mut first = None;
        let mut fills = 0;
        let mut attempts = 0;
        for ((venue, market), counts) in &self.trace.instruments {
            if !matches(*venue, market) {
                continue;
            }
            attempts += counts.attempts;
            fills += counts.fills;
            if let Some((id, fill)) = &counts.first_fill {
                if first.is_none_or(|(earlier, _)| id < earlier) {
                    first = Some((id, fill));
                }
            }
        }
        Metrics {
            attempts,
            fills,
            first_fill: first.map(|(_, fill)| fill),
            net_marked_pnl_usd: marked,
            fees_usd: fees,
            open_contracts: open,
        }
    }
}

pub(crate) fn compare(path: &Path, cutoff: Option<i64>) -> BundleResult<String> {
    let mut manifest = read_manifest(path)?;
    let expected = completed_summary(path)?;
    let recorded = replay_observed(path, &manifest, ReplayMode::Verify, |_, _, _, _| {})?;
    if recorded.had_processing_error || recorded.final_summary(&expected)? != expected {
        return Err("NFL comparison requires a clean, verified paper replay".into());
    }
    let games = nfl_holdout::collect(
        path,
        &manifest,
        &recorded.engine.snapshot().positions,
        "nfl_in_game",
    )?;
    let Markets::Sports {
        in_game: true,
        mean_reversion,
        fair_value,
        paper_fills,
        ..
    } = &mut manifest.markets
    else {
        return Err("The recording must include nfl_in_game".into());
    };
    // Neither replay spends cash or depth on the other recorded strategies.
    *mean_reversion = Some(false);
    *fair_value = false;
    *paper_fills = false;
    let base = Trial::replay(path, &manifest, ReplayMode::NflScoreClock)?;
    let variant = Trial::replay(path, &manifest, ReplayMode::NflPregameMidpoint)?;
    if !base.unambiguous(&games) || !variant.unambiguous(&games) {
        return Err("Cannot uniquely attribute each replayed order to a recorded NFL game".into());
    }
    let cutoff = cutoff.unwrap_or(manifest.started_at_ms);
    let mut rows = Vec::new();
    let (mut scored, mut matched) = (0, 0);
    let (mut base_error, mut variant_error) = (0.0, 0.0);
    let mut all_closed = true;
    for game in &games {
        let key = &game.pair.event_key;
        let a = base.forecasts.get(key);
        let b = variant.forecasts.get(key);
        let prior = b.and_then(|f| f.prior);
        let same_time = a.zip(b).filter(|(a, b)| a.entry == b.entry && a.at == b.at);
        let eligible = game.pair.kickoff_ms >= cutoff;
        let paired = eligible && !game.remapped && prior.is_some() && same_time.is_some();
        matched += usize::from(paired);
        let mut blockers = game.routing_blockers();
        if !eligible {
            blockers.push("before_holdout");
        }
        if prior.is_none() {
            blockers.push("no_eligible_pregame_midpoint");
        }
        if same_time.is_none() {
            blockers.push("no_paired_forecast");
        }
        let outcome = game.home_won.filter(|_| {
            game.tracked_from_kickoff_to_final
                && same_time.is_some_and(|(a, _)| game.final_score_at_ms.is_some_and(|t| t > a.at))
        });
        if outcome.is_none() {
            blockers.push("no_verified_final");
        }
        if let (true, Some((a, b)), Some(won)) = (paired, same_time, outcome) {
            scored += 1;
            base_error += (a.probability - f64::from(won)).powi(2);
            variant_error += (b.probability - f64::from(won)).powi(2);
        }
        let baseline = base.metrics(Some(&game.pair));
        let candidate = variant.metrics(Some(&game.pair));
        if baseline.open_contracts > 1e-9 || candidate.open_contracts > 1e-9 {
            blockers.push("residual_exposure");
        }
        all_closed &= blockers.is_empty();
        rows.push(json!({
            "game_id": key, "kickoff_ms": game.pair.kickoff_ms, "home_team":game.pair.home_team,
            "away_team":game.pair.away_team, "kalshi_yes_team":game.pair.kalshi_yes_team,
            "market_id":game.pair.kalshi_market_id, "pregame_midpoint":prior,
            "paired":paired, "final_score_at_ms":game.final_score_at_ms,
            "synchronized_quote_samples":game.synchronized_quote_samples,
            "forecast_entry":same_time.map(|(a,_)| a.entry), "forecast_at_ms":same_time.map(|(a,_)| a.at),
            "score_clock_home_probability":a.map(|f| f.probability),
            "midpoint_home_probability":b.filter(|_| paired).map(|f| f.probability),
            "home_won":outcome, "score_clock":baseline, "with_midpoint":candidate,
            "closed_comparison_blockers":blockers,
        }));
    }
    let baseline = base.metrics(None);
    let candidate = variant.metrics(None);
    let delta = candidate.net_marked_pnl_usd - baseline.net_marked_pnl_usd;
    let mut blockers = Vec::new();
    if !all_closed {
        blockers.push("incomplete_game_comparison");
    }
    if scored == 0 {
        blockers.push("no_scored_games");
    }
    if expected.status != "completed" {
        blockers.push("incomplete_session");
    }
    if cutoff > manifest.started_at_ms {
        blockers.push("session_started_before_holdout");
    }
    let brier = |sum: f64| {
        if scored == 0 {
            None
        } else {
            Some(sum / scored as f64)
        }
    };
    Ok(serde_json::to_string_pretty(&json!({
        "schema_version":1, "mode":"paper_research", "experiment":"nfl_pregame_midpoint",
        "run_id":manifest.run_id, "replay_verified":true, "session_status":expected.status,
        "scope":"isolated_nfl_in_game_on_recorded_subscriptions_and_outcomes",
        "holdout_start_ms":cutoff, "matched_games":matched, "scored_games":scored,
        "score_clock_brier":brier(base_error),
        "with_midpoint_brier":brier(variant_error),
        "score_clock":baseline, "with_midpoint":candidate,
        "session_delta_marked_pnl_usd":(matched > 0).then_some(delta),
        "holdout_delta_closed_pnl_usd":blockers.is_empty().then_some(delta),
        "closed_comparison_blockers":blockers,"games":rows,
    }))?)
}

#[cfg(test)]
#[path = "nfl_prior_tests.rs"]
mod tests;
