use crate::{
    run_audit::recording_gap,
    shadow_bundle::{
        read_manifest, read_summary, recover_run, timeline, Entry, Event, Manifest, Markets,
    },
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use strathub_core::{OrderBook, Outcome, Position, Venue};
use strathub_feeds::{game_state::GameStatus, FeedEvent, Sport, SportsMarketPair};

type EvidenceResult<T> = Result<T, Box<dyn std::error::Error>>;
pub(crate) const MAX_IN_GAME_SCORE_AGE_MS: i64 = 30_000;
mod progress;
pub(crate) use progress::progress;

struct BookTime {
    source_at_ms: i64,
    received_at_ms: i64,
}

impl BookTime {
    fn fresh_at(&self, now: i64, delay_ms: u64, max_age_ms: u64) -> bool {
        self.source_at_ms <= self.received_at_ms
            && self.received_at_ms <= now
            && u64::try_from(now.saturating_sub(self.source_at_ms))
                .is_ok_and(|age| age.saturating_add(delay_ms) <= max_age_ms)
    }
}

#[derive(Serialize)]
pub(crate) struct Evidence {
    pub(crate) pair: SportsMarketPair,
    pub(crate) first_subscribed_at_ms: i64,
    #[serde(skip)]
    continuous_subscription_at_ms: Option<i64>,
    pub(crate) final_score_at_ms: Option<i64>,
    pub(crate) tracked_from_kickoff_to_final: bool,
    #[serde(skip)]
    pub(crate) remapped: bool,
    recording_gaps_before_final: u64,
    pub(crate) home_won: Option<bool>,
    pub(crate) in_game_quotes: BTreeMap<Venue, u64>,
    pub(crate) synchronized_quote_samples: u64,
    first_synchronized_quote_at_ms: Option<i64>,
    #[serde(skip)]
    latest_yes_books: BTreeMap<Venue, BookTime>,
    #[serde(skip)]
    in_game_score_at_ms: Option<i64>,
    #[serde(skip)]
    last_score: Option<(GameStatus, i64)>,
    #[serde(skip)]
    live_score_updates: u64,
    #[serde(skip)]
    play_updates: u64,
    pub(crate) strategy_order_attempts: u64,
    pub(crate) strategy_fills: u64,
    pub(crate) matched_open_contracts: f64,
    pub(crate) paper_marked_pnl_usd: f64,
    pub(crate) paper_closed_pnl_usd: Option<f64>,
    pub(crate) fees_usd: f64,
    pub(crate) routing_reports_complete: bool,
    pub(crate) last_accounting_at_ms: Option<i64>,
}

impl Evidence {
    fn subscribe(pair: SportsMarketPair, now: i64) -> Self {
        Self {
            pair,
            first_subscribed_at_ms: now,
            continuous_subscription_at_ms: Some(now),
            final_score_at_ms: None,
            tracked_from_kickoff_to_final: false,
            remapped: false,
            recording_gaps_before_final: 0,
            home_won: None,
            in_game_quotes: BTreeMap::new(),
            synchronized_quote_samples: 0,
            first_synchronized_quote_at_ms: None,
            latest_yes_books: BTreeMap::new(),
            in_game_score_at_ms: None,
            last_score: None,
            live_score_updates: 0,
            play_updates: 0,
            strategy_order_attempts: 0,
            strategy_fills: 0,
            matched_open_contracts: 0.0,
            paper_marked_pnl_usd: 0.0,
            paper_closed_pnl_usd: None,
            fees_usd: 0.0,
            routing_reports_complete: true,
            last_accounting_at_ms: None,
        }
    }

    pub(crate) fn contains_market(&self, venue: Venue, id: &str) -> bool {
        self.pair.market_id(venue) == Some(id)
    }

    pub(crate) fn routing_blockers(&self) -> Vec<&'static str> {
        [
            (
                !self.tracked_from_kickoff_to_final,
                "incomplete_game_capture",
            ),
            (self.remapped, "changed_market_mapping"),
            (
                self.recording_gaps_before_final > 0,
                "recording_gap_before_final",
            ),
            (
                self.synchronized_quote_samples == 0,
                "no_synchronized_live_books",
            ),
            (!self.routing_reports_complete, "missing_routing_reports"),
        ]
        .into_iter()
        .filter_map(|(blocked, reason)| blocked.then_some(reason))
        .collect()
    }

    fn clear_quote_inputs(&mut self) {
        self.latest_yes_books.clear();
        self.in_game_score_at_ms = None;
        self.last_score = None;
    }

    fn note_recording_gap(&mut self, resumed_at_ms: i64) {
        if self.continuous_subscription_at_ms.is_some()
            && resumed_at_ms > self.pair.kickoff_ms
            && self.final_score_at_ms.is_none()
        {
            self.recording_gaps_before_final += 1;
            self.clear_quote_inputs();
        }
    }

    fn observe_book(&mut self, book: &OrderBook, now: i64, delay_ms: u64, max_age_ms: u64) {
        if self.continuous_subscription_at_ms.is_none()
            || self.final_score_at_ms.is_some()
            || !self.contains_market(book.venue, &book.market_id)
        {
            return;
        }
        let quote_time = BookTime {
            source_at_ms: book.timestamp_ms,
            received_at_ms: now,
        };
        let top = book.best_bid().zip(book.best_ask());
        let fresh = quote_time.fresh_at(now, delay_ms, max_age_ms);
        let live = now >= self.pair.kickoff_ms;
        if live && fresh && top.is_some() {
            *self.in_game_quotes.entry(book.venue).or_default() += 1;
        }
        if book.outcome != Outcome::Yes {
            return;
        }
        self.latest_yes_books.remove(&book.venue);
        if !fresh || !top.is_some_and(|(bid, ask)| bid.price.value() < ask.price.value()) {
            return;
        }
        self.latest_yes_books.insert(book.venue, quote_time);
        if live
            && self.in_game_score_at_ms.is_some_and(|score_time| {
                (0..=MAX_IN_GAME_SCORE_AGE_MS).contains(&now.saturating_sub(score_time))
            })
            && [Venue::Kalshi, Venue::Polymarket].into_iter().all(|venue| {
                self.latest_yes_books.get(&venue).is_some_and(|quote| {
                    quote.received_at_ms >= self.pair.kickoff_ms
                        && quote.fresh_at(now, delay_ms, max_age_ms)
                })
            })
        {
            self.synchronized_quote_samples += 1;
            self.first_synchronized_quote_at_ms.get_or_insert(now);
        }
    }
}

fn update_membership(
    games: &mut BTreeMap<String, Evidence>,
    pairs: Vec<SportsMarketPair>,
    now: i64,
) {
    let keys: BTreeSet<_> = pairs
        .iter()
        .filter(|pair| pair.sport == Sport::Nfl)
        .map(|pair| pair.event_key.as_str())
        .collect();
    for (key, game) in games.iter_mut() {
        if !keys.contains(key.as_str()) {
            game.continuous_subscription_at_ms = None;
            game.clear_quote_inputs();
        }
    }
    for pair in pairs.into_iter().filter(|pair| pair.sport == Sport::Nfl) {
        let game = games
            .entry(pair.event_key.clone())
            .or_insert_with(|| Evidence::subscribe(pair.clone(), now));
        if game.pair != pair {
            // A remapping interrupts coverage of the original contract and must be reviewed.
            game.tracked_from_kickoff_to_final = false;
            game.remapped = true;
            game.continuous_subscription_at_ms = None;
            game.clear_quote_inputs();
            continue;
        }
        game.continuous_subscription_at_ms.get_or_insert(now);
    }
}

pub(crate) fn report(path: &Path, strategy: &str) -> EvidenceResult<String> {
    let manifest = read_manifest(path)?;
    let summary = read_summary(path)?.ok_or("NFL holdout evidence requires a completed bundle")?;
    if !manifest
        .engine()?
        .strategies()
        .iter()
        .any(|item| item.id == strategy)
    {
        return Err(format!("strategy {strategy} is absent from this bundle").into());
    }
    let account: serde_json::Value = serde_json::from_str(&recover_run(path)?)?;
    let positions: Vec<Position> = serde_json::from_value(account["positions"].clone())?;
    let games = collect(path, &manifest, &positions, strategy)?;
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "schema_version": 1,
        "bundle_run_id": manifest.run_id,
        "strategy_id": strategy,
        "bundle_accounting_verified": true,
        "session_status": summary.status,
        "games": games,
    }))?)
}

struct ObservationScan {
    games: BTreeMap<String, Evidence>,
    last_entry: u64,
    last_received_at_ms: i64,
}

fn scan(
    entries: impl Iterator<Item = EvidenceResult<Entry>>,
    manifest: &Manifest,
    strategy: &str,
) -> EvidenceResult<ObservationScan> {
    let pairs = match &manifest.markets {
        Markets::Sports { pairs, .. } | Markets::Nfl { pairs, .. } => pairs.clone(),
        Markets::Manual { .. } => {
            return Err("NFL holdout evidence requires a sports shadow bundle".into())
        }
    };
    let mut games = BTreeMap::new();
    update_membership(&mut games, pairs, manifest.started_at_ms);
    let mut last_received_at_ms = manifest.started_at_ms;
    let mut last_entry = 0;
    for entry in entries {
        let entry = entry?;
        last_entry = entry.id;
        let now = entry.received_at_ms;
        if recording_gap(last_received_at_ms, now) {
            for game in games.values_mut() {
                game.note_recording_gap(now);
            }
        }
        last_received_at_ms = last_received_at_ms.max(now);
        match entry.event {
            Event::MarketsUpdated { pairs } => update_membership(&mut games, pairs, now),
            Event::Restart => {
                for game in games.values_mut() {
                    if game.continuous_subscription_at_ms.is_some() {
                        game.continuous_subscription_at_ms = Some(now);
                    }
                    game.clear_quote_inputs();
                }
            }
            Event::Gap { source } => {
                for game in games.values_mut() {
                    if source.starts_with("espn_nfl:") || source == "paired_live" {
                        game.clear_quote_inputs();
                    } else if source.starts_with("kalshi_") {
                        game.latest_yes_books.remove(&Venue::Kalshi);
                    } else if source.starts_with("polymarket_") {
                        game.latest_yes_books.remove(&Venue::Polymarket);
                    }
                }
            }
            Event::GameStates { keys, states } => {
                for game in games
                    .values_mut()
                    .filter(|game| keys.contains(&game.pair.event_key))
                {
                    let mut matching = states.iter().filter(|state| {
                        state.sport == Sport::Nfl
                            && state.away_team == game.pair.away_team
                            && state.home_team == game.pair.home_team
                            && state.scheduled_start_ms.abs_diff(game.pair.kickoff_ms)
                                <= 15 * 60_000
                    });
                    let (Some(state), None) = (matching.next(), matching.next()) else {
                        game.clear_quote_inputs();
                        continue;
                    };
                    game.last_score = (state.observed_at_ms <= now)
                        .then_some((state.status, state.observed_at_ms));
                    game.in_game_score_at_ms = (matches!(state.status, GameStatus::InProgress)
                        && state.observed_at_ms <= now
                        && state.observed_at_ms >= game.pair.kickoff_ms)
                        .then_some(state.observed_at_ms);
                    if game
                        .in_game_score_at_ms
                        .is_some_and(|time| now.saturating_sub(time) <= MAX_IN_GAME_SCORE_AGE_MS)
                    {
                        game.live_score_updates += 1;
                        game.play_updates += u64::from(state.nfl_situation.is_some());
                    }
                    if !matches!(state.status, GameStatus::Final) || state.observed_at_ms > now {
                        continue;
                    }
                    game.final_score_at_ms.get_or_insert(now);
                    game.tracked_from_kickoff_to_final |= !game.remapped
                        && game
                            .continuous_subscription_at_ms
                            .is_some_and(|subscribed| subscribed <= game.pair.kickoff_ms)
                        && now >= game.pair.kickoff_ms
                        && game.recording_gaps_before_final == 0;
                    game.home_won = state
                        .home_score
                        .zip(state.away_score)
                        .filter(|(home, away)| home != away)
                        .map(|(home, away)| home > away);
                }
            }
            Event::Market {
                event,
                fills,
                execution_reports,
                ..
            } => {
                if execution_reports.is_none() {
                    let (venue, market_id) = match &event {
                        FeedEvent::OrderBookSnapshot(book) => (book.venue, book.market_id.as_str()),
                        FeedEvent::TradeTick(tick) => (tick.venue, tick.market_id.as_str()),
                        FeedEvent::Settlement(settlement) => {
                            (settlement.venue, settlement.market_id.as_str())
                        }
                    };
                    for game in games
                        .values_mut()
                        .filter(|g| g.contains_market(venue, market_id))
                    {
                        game.routing_reports_complete = false;
                    }
                }
                if let FeedEvent::Settlement(settlement) = &event {
                    for game in games
                        .values_mut()
                        .filter(|g| g.contains_market(settlement.venue, &settlement.market_id))
                    {
                        game.last_accounting_at_ms = Some(now);
                    }
                }
                if let FeedEvent::OrderBookSnapshot(book) = event {
                    for game in games.values_mut() {
                        game.observe_book(&book, now, manifest.delay_ms, manifest.max_quote_age_ms);
                    }
                }
                for fill in fills.iter().filter(|fill| fill.strategy_id == strategy) {
                    for game in games
                        .values_mut()
                        .filter(|g| g.contains_market(fill.venue, &fill.market_id))
                    {
                        game.strategy_fills += 1;
                        game.last_accounting_at_ms = Some(now);
                    }
                }
                for report in execution_reports
                    .unwrap_or_default()
                    .iter()
                    .filter(|report| report.strategy_id == strategy)
                {
                    for game in games
                        .values_mut()
                        .filter(|g| g.contains_market(report.venue, &report.market_id))
                    {
                        game.strategy_order_attempts += 1;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(ObservationScan {
        games,
        last_entry,
        last_received_at_ms,
    })
}

pub(crate) fn collect(
    path: &Path,
    manifest: &Manifest,
    positions: &[Position],
    strategy: &str,
) -> EvidenceResult<Vec<Evidence>> {
    let mut games = scan(timeline(path)?, manifest, strategy)?.games;
    for game in games.values_mut() {
        let mut realized = 0.0;
        let mut marked = 0.0;
        let mut open = 0.0;
        let mut fees = 0.0;
        for position in positions.iter().filter(|position| {
            position.key.strategy_id == strategy
                && game.contains_market(position.key.venue, &position.key.market_id)
        }) {
            realized += position.realized_pnl_usd;
            fees += position.fees_paid_usd;
            marked += position.realized_pnl_usd + position.unrealized_pnl();
            open += position.quantity;
        }
        game.fees_usd = fees;
        game.paper_marked_pnl_usd = marked;
        game.matched_open_contracts = open;
        if game.tracked_from_kickoff_to_final
            && game.home_won.is_some()
            && game.synchronized_quote_samples > 0
            && game.matched_open_contracts <= 1e-9
        {
            game.paper_closed_pnl_usd = Some(realized);
        }
    }
    Ok(games.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use strathub_core::{Price, PriceLevel};

    #[test]
    fn requires_overlapping_two_sided_books_and_a_fresh_live_score() {
        let pair = serde_json::from_value(serde_json::json!({
            "event_key": "fixture", "kickoff_ms": 1000, "away_team": "NYJ", "home_team": "BUF",
            "kalshi_market_id": "kalshi", "kalshi_yes_team": "BUF",
            "polymarket_market_id": "poly", "polymarket_yes_token_id": "yes",
            "polymarket_no_token_id": "no"
        }))
        .unwrap();
        let mut game = Evidence::subscribe(pair, 0);
        game.note_recording_gap(999);
        assert_eq!(game.recording_gaps_before_final, 0);
        game.note_recording_gap(1_001);
        assert_eq!(game.recording_gaps_before_final, 1);
        game.final_score_at_ms = Some(3_000);
        game.note_recording_gap(4_000);
        assert_eq!(game.recording_gaps_before_final, 1);
        game.final_score_at_ms = None;
        game.in_game_score_at_ms = Some(1_000);
        let book = |venue, ticker, timestamp, two_sided| {
            let level = |price| PriceLevel::new(Price::new(price).unwrap(), 1.0).unwrap();
            OrderBook::new(
                venue,
                ticker,
                Outcome::Yes,
                timestamp,
                vec![level(0.45)],
                if two_sided {
                    vec![level(0.55)]
                } else {
                    Vec::new()
                },
            )
            .unwrap()
        };

        game.observe_book(&book(Venue::Polymarket, "poly", 999, true), 999, 250, 5_000);
        assert!(game.latest_yes_books.contains_key(&Venue::Polymarket));
        assert!(game.in_game_quotes.is_empty());
        game.observe_book(
            &book(Venue::Kalshi, "kalshi", 1_000, true),
            1_000,
            250,
            5_000,
        );
        assert_eq!(game.synchronized_quote_samples, 0);
        game.observe_book(
            &book(Venue::Polymarket, "poly", 5_751, true),
            5_751,
            250,
            5_000,
        );
        assert_eq!(game.in_game_quotes.len(), 2);
        assert_eq!(game.synchronized_quote_samples, 0);

        game.observe_book(
            &book(Venue::Kalshi, "kalshi", 5_752, true),
            5_752,
            250,
            5_000,
        );
        assert_eq!(game.first_synchronized_quote_at_ms, Some(5_752));
        game.observe_book(
            &book(Venue::Polymarket, "poly", 5_753, false),
            5_753,
            250,
            5_000,
        );
        game.observe_book(
            &book(Venue::Kalshi, "kalshi", 5_754, true),
            5_754,
            250,
            5_000,
        );
        assert_eq!(game.synchronized_quote_samples, 1);

        game.observe_book(
            &book(Venue::Polymarket, "poly", 31_001, true),
            31_001,
            250,
            5_000,
        );
        game.observe_book(
            &book(Venue::Kalshi, "kalshi", 31_002, true),
            31_002,
            250,
            5_000,
        );
        assert_eq!(game.synchronized_quote_samples, 1);
    }
}
