use crate::shadow_bundle::{
    read_manifest, read_summary, recover_run, timeline, Event, Manifest, Markets,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use strathub_core::{Position, Venue};
use strathub_feeds::{game_state::GameStatus, FeedEvent, Sport, SportsMarketPair};

type EvidenceResult<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Serialize)]
pub(crate) struct Evidence {
    pub(crate) pair: SportsMarketPair,
    pub(crate) first_subscribed_at_ms: i64,
    #[serde(skip)]
    continuous_subscription_at_ms: Option<i64>,
    pub(crate) final_score_at_ms: Option<i64>,
    pub(crate) tracked_from_kickoff_to_final: bool,
    pub(crate) home_won: Option<bool>,
    pub(crate) in_game_quotes: BTreeMap<Venue, u64>,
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
            home_won: None,
            in_game_quotes: BTreeMap::new(),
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
        }
    }
    for pair in pairs.into_iter().filter(|pair| pair.sport == Sport::Nfl) {
        let game = games
            .entry(pair.event_key.clone())
            .or_insert_with(|| Evidence::subscribe(pair.clone(), now));
        if game.pair != pair {
            // A remapping interrupts coverage of the original contract and must be reviewed.
            game.tracked_from_kickoff_to_final = false;
            game.continuous_subscription_at_ms = None;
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

pub(crate) fn collect(
    path: &Path,
    manifest: &Manifest,
    positions: &[Position],
    strategy: &str,
) -> EvidenceResult<Vec<Evidence>> {
    let pairs = match &manifest.markets {
        Markets::Sports { pairs, .. } | Markets::Nfl { pairs, .. } => pairs.clone(),
        Markets::Manual { .. } => {
            return Err("NFL holdout evidence requires a sports shadow bundle".into())
        }
    };
    let mut games = BTreeMap::new();
    update_membership(&mut games, pairs, manifest.started_at_ms);
    for entry in timeline(path)? {
        let entry = entry?;
        let now = entry.received_at_ms;
        match entry.event {
            Event::MarketsUpdated { pairs } => update_membership(&mut games, pairs, now),
            Event::Restart => {
                for game in games.values_mut() {
                    if game.continuous_subscription_at_ms.is_some() {
                        game.continuous_subscription_at_ms = Some(now);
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
                        continue;
                    };
                    if !matches!(state.status, GameStatus::Final) || state.observed_at_ms > now {
                        continue;
                    }
                    game.final_score_at_ms.get_or_insert(now);
                    game.tracked_from_kickoff_to_final |= game
                        .continuous_subscription_at_ms
                        .is_some_and(|subscribed| subscribed <= game.pair.kickoff_ms)
                        && now >= game.pair.kickoff_ms;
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
                    if book.best_bid().is_some()
                        && book.best_ask().is_some()
                        && u64::try_from(now.saturating_sub(book.timestamp_ms))
                            .ok()
                            .is_some_and(|age| {
                                age.saturating_add(manifest.delay_ms) <= manifest.max_quote_age_ms
                            })
                    {
                        for game in games.values_mut().filter(|game| {
                            now >= game.pair.kickoff_ms
                                && game.final_score_at_ms.is_none()
                                && game.contains_market(book.venue, &book.market_id)
                        }) {
                            *game.in_game_quotes.entry(book.venue).or_default() += 1;
                        }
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
            && game.in_game_quotes.len() == 2
            && game.matched_open_contracts <= 1e-9
        {
            game.paper_closed_pnl_usd = Some(realized);
        }
    }
    Ok(games.into_values().collect())
}
