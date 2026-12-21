use crate::sports::TrackedGame;
use serde::Serialize;
use std::collections::BTreeMap;
use strathub_core::{
    ExecutionSimulator, LiquidityRole, OrderBook, OrderIntent, OrderSide, Outcome, Venue,
};
use strathub_feeds::game_state::{GameStatus, Sport};

pub(crate) const STRATEGY_ID: &str = "nfl_fair_value";
const CONTRACTS: f64 = 5.0;
const MIN_EDGE: f64 = 0.02;
const MAX_SCORE_AGE_MS: i64 = 30_000;
type Instrument = (Venue, String, Outcome);

#[derive(Serialize)]
pub(crate) struct Candidate {
    pub game: String,
    pub venue: Venue,
    pub market_id: String,
    pub outcome: Outcome,
    pub proposition: String,
    pub ask: Option<f64>,
    pub fair: Option<f64>,
    pub fair_source: Option<&'static str>,
    pub fair_source_at_ms: Option<i64>,
    pub edge: Option<f64>,
    pub quote_age_ms: Option<i64>,
    pub scoreboard_age_ms: Option<i64>,
    pub reason: &'static str,
}

pub(crate) struct NflFair {
    pub paper_fills: bool,
    pub enabled: bool,
    pending: BTreeMap<Instrument, (i64, f64)>,
}

impl NflFair {
    pub fn new(paper_fills: bool) -> Self {
        Self {
            paper_fills,
            enabled: true,
            pending: BTreeMap::new(),
        }
    }

    pub(crate) fn summary(&self) -> crate::StrategySummary {
        crate::StrategySummary {
            id: STRATEGY_ID.to_string(),
            name: "NFL Fair Value".to_string(),
            enabled: self.enabled,
            shadow_only: true,
            routing_hold: None,
            params: Default::default(),
            param_schema: Vec::new(),
        }
    }

    pub(crate) fn clear_pending(&mut self) {
        self.pending.clear();
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.pending.clear();
        }
    }

    pub fn rank(input: &Inputs<'_>) -> Vec<Candidate> {
        let mut rows = Vec::new();
        for game in input
            .games
            .iter()
            .filter(|game| game.pair.sport == Sport::Nfl)
        {
            for (venue, market) in [
                (Venue::Kalshi, &game.pair.kalshi_market_id),
                (Venue::Polymarket, &game.pair.polymarket_market_id),
            ] {
                for outcome in [Outcome::Yes, Outcome::No] {
                    rows.push(evaluate(input, game, venue, market, outcome));
                }
            }
        }
        rows.sort_by(|a, b| {
            (b.reason == "eligible")
                .cmp(&(a.reason == "eligible"))
                .then_with(|| {
                    b.edge
                        .unwrap_or(f64::NEG_INFINITY)
                        .total_cmp(&a.edge.unwrap_or(f64::NEG_INFINITY))
                })
        });
        rows
    }

    pub fn order(&mut self, input: &Inputs<'_>, tick: &OrderBook) -> Vec<OrderIntent> {
        let now = input.now_ms;
        self.pending
            .retain(|_, (due, _)| now.saturating_sub(*due).max(0) as u64 <= input.max_age_ms);
        let mut orders = Vec::new();
        for row in Self::rank(input).into_iter().filter(|row| {
            row.venue == tick.venue
                && row.market_id == tick.market_id
                && (row.venue == Venue::Kalshi || row.outcome == tick.outcome)
        }) {
            let key = (row.venue, row.market_id.clone(), row.outcome);
            if row.reason != "eligible" {
                self.pending.remove(&key);
                continue;
            }
            let Some(ask) = row.ask else { continue };
            if let Some(&(due, limit)) = self.pending.get(&key) {
                if now < due {
                    continue;
                }
                self.pending.remove(&key);
                if ask <= limit {
                    if let Ok(intent) = OrderIntent::new(
                        STRATEGY_ID,
                        row.venue,
                        &row.market_id,
                        row.outcome,
                        OrderSide::Buy,
                        CONTRACTS,
                        strathub_core::Price::new(ask).ok(),
                        if row.fair_source == Some("draftkings") {
                            "NFL fair value (DraftKings pregame prior)"
                        } else {
                            "NFL fair value"
                        },
                    ) {
                        orders.push(intent);
                    }
                    break;
                }
            } else if let Some(due) = i64::try_from(input.delay_ms)
                .ok()
                .and_then(|delay| now.checked_add(delay))
            {
                self.pending.insert(key, (due, ask));
            }
        }
        orders
    }
}

pub(crate) struct Inputs<'a> {
    pub games: &'a [TrackedGame],
    pub books: &'a BTreeMap<Instrument, OrderBook>,
    pub simulator: &'a ExecutionSimulator,
    pub now_ms: i64,
    pub delay_ms: u64,
    pub max_age_ms: u64,
    pub slippage_bps: f64,
}

fn evaluate(
    input: &Inputs<'_>,
    game: &TrackedGame,
    venue: Venue,
    market: &str,
    outcome: Outcome,
) -> Candidate {
    let direct = input.books.get(&(venue, market.to_string(), outcome));
    let complement = (venue == Venue::Kalshi && outcome == Outcome::No)
        .then(|| {
            input
                .books
                .get(&(venue, market.to_string(), Outcome::Yes))
                .map(OrderBook::complement_book)
        })
        .flatten();
    let book = direct.or(complement.as_ref());
    let ask = book.and_then(OrderBook::best_ask);
    let age = book.map(|b| input.now_ms.saturating_sub(b.timestamp_ms));
    let score_age = game
        .state
        .as_ref()
        .map(|state| input.now_ms.saturating_sub(state.observed_at_ms));
    let fair_input = fair_value(game, outcome, input.now_ms);
    let fair = fair_input.map(|(probability, _, _)| probability);
    let fee = ask.map(|level| {
        input.simulator.fee_schedule(venue).calculate_fee(
            LiquidityRole::Taker,
            level.price,
            CONTRACTS,
        ) / CONTRACTS
    });
    let edge = fair.zip(ask).zip(fee).map(|((fair, ask), fee)| {
        fair - ask.price.value() * (1.0 + input.slippage_bps / 10_000.0) - fee
    });
    let reason = if game.state.is_none() {
        game.mapping
    } else if !score_age.is_some_and(|age| (0..=MAX_SCORE_AGE_MS).contains(&age)) {
        "scoreboard data overdue"
    } else if fair.is_none() {
        "outside supported game state"
    } else if !age.is_some_and(|age| {
        age >= 0 && (age as u64).saturating_add(input.delay_ms) <= input.max_age_ms
    }) {
        "quote missing or stale after delay"
    } else if !ask.is_some_and(|level| level.size >= CONTRACTS) {
        "insufficient depth"
    } else if !edge.is_some_and(|edge| edge >= MIN_EDGE) {
        "edge below 2¢ per contract"
    } else if input
        .simulator
        .ledger()
        .positions_for_strategy(STRATEGY_ID)
        .iter()
        .any(|p| {
            p.quantity > 0.0
                && (p.key.market_id == game.pair.kalshi_market_id
                    || p.key.market_id == game.pair.polymarket_market_id)
        })
    {
        "paper position already open for this game"
    } else {
        "eligible"
    };
    let team = &game.pair.kalshi_yes_team;
    Candidate {
        game: game.pair.event_key.clone(),
        market_id: market.to_string(),
        venue,
        outcome,
        proposition: if outcome == Outcome::Yes {
            format!("{team} wins")
        } else {
            format!("Against {team} win")
        },
        ask: ask.map(|level| level.price.value()),
        fair,
        fair_source: fair_input.map(|(_, source, _)| source),
        fair_source_at_ms: fair_input.map(|(_, _, timestamp)| timestamp),
        edge,
        quote_age_ms: age,
        scoreboard_age_ms: score_age,
        reason,
    }
}

fn fair_value(
    game: &TrackedGame,
    outcome: Outcome,
    now_ms: i64,
) -> Option<(f64, &'static str, i64)> {
    let state = game.state.as_ref()?;
    let (home_fair, source, source_at_ms) = match state.status {
        GameStatus::Scheduled if now_ms < state.scheduled_start_ms => match game
            .sportsbook_quote
            .as_ref()
            .filter(|quote| quote.is_usable_at(now_ms))
        {
            Some(quote) => (quote.home_probability, "draftkings", quote.source_at_ms),
            None => (0.5, "equal_teams", state.observed_at_ms),
        },
        GameStatus::InProgress => {
            let period = state.period?;
            let clock = state.clock_seconds?;
            if !(1..=4).contains(&period) || (period == 4 && clock == 0) {
                return None;
            }
            let remaining = f64::from(u32::from(4 - period) * 900 + clock);
            let score_diff = f64::from(state.home_score?) - f64::from(state.away_score?);
            let scale = 3.0 + 6.0 * (remaining / 3600.0).sqrt();
            let probability = (1.0 / (1.0 + (-score_diff / scale).exp())).clamp(0.01, 0.99);
            (probability, "scoreboard", state.observed_at_ms)
        }
        _ => return None,
    };
    let is_home = game.pair.kalshi_yes_team == game.pair.home_team;
    let probability = if is_home == (outcome == Outcome::Yes) {
        home_fair
    } else {
        1.0 - home_fair
    };
    Some((probability, source, source_at_ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use strathub_core::{Price, PriceLevel};

    #[test]
    fn delayed_order_uses_recorded_receipt_clock_without_waiting() {
        let pair = serde_json::from_value(json!({
            "event_key": "test",
            "away_team": "BUF",
            "home_team": "NYJ",
            "kickoff_ms": 60_000,
            "kalshi_market_id": "kalshi",
            "kalshi_yes_team": "NYJ",
            "polymarket_market_id": "poly",
            "polymarket_yes_token_id": "yes",
            "polymarket_no_token_id": "no"
        }))
        .unwrap();
        let state = serde_json::from_value(json!({
            "provider_id": "fixture",
            "scheduled_start_ms": 60_000,
            "observed_at_ms": 1_000,
            "away_team": "BUF",
            "home_team": "NYJ",
            "status": "scheduled"
        }))
        .unwrap();
        let mut game = TrackedGame::new(pair);
        game.update(&[state]);
        let book = OrderBook::new(
            Venue::Kalshi,
            "kalshi",
            Outcome::Yes,
            1_000,
            vec![PriceLevel::new(Price::new(0.24).unwrap(), 20.0).unwrap()],
            vec![PriceLevel::new(Price::new(0.25).unwrap(), 20.0).unwrap()],
        )
        .unwrap();
        let books =
            BTreeMap::from([((Venue::Kalshi, "kalshi".into(), Outcome::Yes), book.clone())]);
        let simulator = ExecutionSimulator::new(100.0, 50.0).unwrap();
        let mut input = Inputs {
            games: &[game],
            books: &books,
            simulator: &simulator,
            now_ms: 1_000,
            delay_ms: 250,
            max_age_ms: 1_000,
            slippage_bps: 0.0,
        };
        let mut strategy = NflFair::new(true);
        assert!(strategy.order(&input, &book).is_empty());
        input.now_ms += 249;
        assert!(strategy.order(&input, &book).is_empty());
        input.now_ms += 1;
        assert_eq!(strategy.order(&input, &book).len(), 1);
    }
}
