use crate::sports::TrackedGame;
use serde::Serialize;
use std::collections::BTreeMap;
use strathub_core::{
    ExecutionSimulator, LiquidityRole, OrderBook, OrderIntent, OrderSide, Outcome, Price, Venue,
};
use strathub_feeds::game_state::{GameStatus, Sport};

pub(crate) const STRATEGY_ID: &str = "nfl_fair_value";
pub(crate) const IN_GAME_ID: &str = "nfl_in_game";
const CONTRACTS: f64 = 5.0;
const MIN_EDGE: f64 = 0.02;
pub(crate) const MAX_SCORE_AGE_MS: i64 = 30_000;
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
    pub id: &'static str,
    pub paper_fills: bool,
    pub enabled: bool,
    pending: BTreeMap<Instrument, (i64, Price, OrderSide)>,
}

impl NflFair {
    pub fn new(id: &'static str, paper_fills: bool) -> Self {
        Self {
            id,
            paper_fills,
            enabled: true,
            pending: BTreeMap::new(),
        }
    }

    pub(crate) fn summary(&self) -> crate::StrategySummary {
        crate::StrategySummary {
            id: self.id.to_string(),
            name: if self.id == IN_GAME_ID {
                "NFL In-Game"
            } else {
                "NFL Fair Value"
            }
            .to_string(),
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

    pub(crate) fn clear_venue(&mut self, venue: Venue) {
        self.pending.retain(|(v, _, _), _| *v != venue);
    }

    pub(crate) fn clear_pending_entries(&mut self) {
        self.pending
            .retain(|_, (_, _, side)| *side != OrderSide::Buy);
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
            for (venue, market) in game.pair.venue_markets() {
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
            .retain(|_, (due, _, _)| now.saturating_sub(*due).max(0) as u64 <= input.max_age_ms);
        if self.id == IN_GAME_ID {
            return self.in_game_order(input, tick).into_iter().collect();
        }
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
            let Some(ask) = row.ask.and_then(|ask| Price::new(ask).ok()) else {
                continue;
            };
            if let Some(&(due, limit, _)) = self.pending.get(&key) {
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
                        Some(ask),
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
                self.pending.insert(key, (due, ask, OrderSide::Buy));
            }
        }
        orders
    }

    fn in_game_order(&mut self, input: &Inputs<'_>, tick: &OrderBook) -> Option<OrderIntent> {
        let game = input.games.iter().find(|game| {
            game.pair.sport == Sport::Nfl && matches_game_market(game, tick.venue, &tick.market_id)
        })?;
        let held = input
            .simulator
            .ledger()
            .positions_for_strategy(IN_GAME_ID)
            .into_iter()
            .find(|position| {
                position.quantity > 0.0
                    && matches_game_market(game, position.key.venue, &position.key.market_id)
            });

        let outcomes: &[Outcome] = if tick.venue == Venue::Kalshi && tick.outcome == Outcome::Yes {
            &[Outcome::Yes, Outcome::No]
        } else {
            std::slice::from_ref(&tick.outcome)
        };
        let mut ready = Vec::new();
        for &outcome in outcomes {
            let key = (tick.venue, tick.market_id.clone(), outcome);
            let proposal = if let Some(position) = held {
                (position.key.venue == tick.venue && position.key.outcome == outcome)
                    .then_some((OrderSide::Sell, position.quantity))
            } else {
                Some((OrderSide::Buy, CONTRACTS))
            };
            let Some((side, quantity, price, advantage, has_prior)) =
                proposal.and_then(|(side, quantity)| {
                    in_game_signal(input, game, &key, side, quantity).map(
                        |(price, advantage, has_prior)| {
                            (side, quantity, price, advantage, has_prior)
                        },
                    )
                })
            else {
                self.pending.remove(&key);
                continue;
            };
            let now = input.now_ms;
            let Some(&(due, limit, _)) = self.pending.get(&key).filter(|pending| pending.2 == side)
            else {
                let delay = i64::try_from(input.delay_ms).ok()?;
                self.pending
                    .insert(key, (now.checked_add(delay)?, price, side));
                continue;
            };
            if now >= due {
                self.pending.remove(&key);
                if (side == OrderSide::Buy && price <= limit)
                    || (side == OrderSide::Sell && price >= limit)
                {
                    let reason = match (side, has_prior) {
                        (OrderSide::Buy, true) => "NFL in-game entry: scoreboard + pregame prior",
                        (OrderSide::Buy, false) => "NFL in-game entry: scoreboard only",
                        (OrderSide::Sell, true) => {
                            "NFL in-game exit: net bid above fair (scoreboard + pregame prior)"
                        }
                        (OrderSide::Sell, false) => {
                            "NFL in-game exit: net bid above fair (scoreboard only)"
                        }
                    };
                    ready.push((
                        advantage,
                        OrderIntent::new(
                            IN_GAME_ID,
                            key.0,
                            &key.1,
                            key.2,
                            side,
                            quantity,
                            Some(price),
                            reason,
                        )
                        .ok()?,
                    ));
                }
            }
        }
        let order = ready
            .into_iter()
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, order)| order);
        if order.is_some() {
            // A later decision for this game needs its own execution-delay window.
            self.pending
                .retain(|(venue, market, _), _| !matches_game_market(game, *venue, market));
        }
        order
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
    pub sportsbook_quota_exhausted: bool,
    pub require_pregame_prior: bool,
}

fn matches_game_market(game: &TrackedGame, venue: Venue, market: &str) -> bool {
    game.pair.market_id(venue) == Some(market)
}

pub(crate) fn in_game_home_probability(
    game: &TrackedGame,
    now_ms: i64,
) -> Option<(f64, i64, bool)> {
    let state = game.state.as_ref()?;
    let score_age = now_ms.saturating_sub(state.observed_at_ms);
    if !matches!(state.status, GameStatus::InProgress)
        || !(0..=MAX_SCORE_AGE_MS).contains(&score_age)
    {
        return None;
    }
    let (score_logit, remaining_fraction) = regulation_score(state)?;
    let prior = game
        .nfl_kickoff_prior
        .as_ref()
        .map(|quote| (quote.received_at_ms, quote.home_probability))
        .or_else(|| {
            game.replay_midpoint
                .map(|quote| (quote.received_at_ms, quote.home_probability))
        })
        .filter(|(received, _)| *received <= now_ms);
    let prior_logit = prior.map_or(0.0, |(_, probability)| {
        let p = probability.clamp(0.01, 0.99);
        (p / (1.0 - p)).ln()
    });
    let home = probability_from_logit(
        score_logit + prior_logit * remaining_fraction + game.replay_play_logit.unwrap_or_default(),
    );
    let input_at_ms = prior.map_or(state.observed_at_ms, |(received, _)| {
        state.observed_at_ms.max(received)
    });
    Some((home, input_at_ms, prior.is_some()))
}

fn in_game_signal(
    input: &Inputs<'_>,
    game: &TrackedGame,
    key: &Instrument,
    side: OrderSide,
    quantity: f64,
) -> Option<(Price, f64, bool)> {
    let (home, _, has_prior) = in_game_home_probability(game, input.now_ms)?;
    let fair = outcome_fair(game, key.2, home);
    let complementary;
    let book = if let Some(book) = input.books.get(key) {
        book
    } else if key.0 == Venue::Kalshi && key.2 == Outcome::No {
        complementary = input
            .books
            .get(&(key.0, key.1.clone(), Outcome::Yes))?
            .complement_book();
        &complementary
    } else {
        return None;
    };
    let age = input.now_ms.saturating_sub(book.timestamp_ms);
    if age < 0 || (age as u64).saturating_add(input.delay_ms) > input.max_age_ms {
        return None;
    }
    let level = match side {
        OrderSide::Buy => book.best_ask(),
        OrderSide::Sell => book.best_bid(),
    }?;
    if level.size < quantity {
        return None;
    }
    let fee = input.simulator.fee_schedule(key.0).calculate_fee(
        LiquidityRole::Taker,
        level.price,
        quantity,
    ) / quantity;
    let slippage = level.price.value() * input.slippage_bps / 10_000.0;
    let advantage = match side {
        OrderSide::Buy => fair - level.price.value(),
        OrderSide::Sell => level.price.value() - fair,
    } - fee
        - slippage;
    (advantage >= MIN_EDGE).then_some((level.price, advantage, has_prior))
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
    let pregame_quota_hold = input.sportsbook_quota_exhausted
        && game
            .state
            .as_ref()
            .is_some_and(|state| matches!(state.status, GameStatus::Scheduled));
    let fair_input = if pregame_quota_hold {
        None
    } else {
        fair_value(game, outcome, input.now_ms)
    };
    let missing_pregame_prior = input.require_pregame_prior
        && fair_input.is_some_and(|(_, source, _)| source == "equal_teams");
    let fair_input = fair_input.filter(|_| !missing_pregame_prior);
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
    } else if pregame_quota_hold {
        "sportsbook credits exhausted; pregame entries paused"
    } else if missing_pregame_prior {
        "waiting for a usable pregame team-strength prior"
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
            p.quantity > 0.0 && game.pair.market_id(p.key.venue) == Some(p.key.market_id.as_str())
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
            let (logit, _) = regulation_score(state)?;
            (
                probability_from_logit(logit),
                "scoreboard",
                state.observed_at_ms,
            )
        }
        _ => return None,
    };
    Some((outcome_fair(game, outcome, home_fair), source, source_at_ms))
}

fn regulation_score(state: &strathub_feeds::game_state::GameState) -> Option<(f64, f64)> {
    let period = state.period?;
    let clock = state.clock_seconds?;
    if !(1..=4).contains(&period) || (period == 4 && clock == 0) {
        return None;
    }
    let remaining = f64::from(u32::from(4 - period) * 900 + clock);
    let score_diff = f64::from(state.home_score?) - f64::from(state.away_score?);
    let remaining_fraction = (remaining / 3600.0).sqrt();
    let scale = 3.0 + 6.0 * remaining_fraction;
    Some((score_diff / scale, remaining_fraction))
}

fn probability_from_logit(logit: f64) -> f64 {
    (1.0 / (1.0 + (-logit).exp())).clamp(0.01, 0.99)
}

fn outcome_fair(game: &TrackedGame, outcome: Outcome, home_fair: f64) -> f64 {
    let is_home = game.pair.kalshi_yes_team == game.pair.home_team;
    if is_home == (outcome == Outcome::Yes) {
        home_fair
    } else {
        1.0 - home_fair
    }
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
            sportsbook_quota_exhausted: false,
            require_pregame_prior: false,
        };
        let mut strategy = NflFair::new(STRATEGY_ID, true);
        assert!(strategy.order(&input, &book).is_empty());
        input.now_ms += 249;
        assert!(strategy.order(&input, &book).is_empty());
        input.now_ms += 1;
        assert_eq!(strategy.order(&input, &book).len(), 1);
        input.require_pregame_prior = true;
        assert!(NflFair::rank(&input).iter().all(|candidate| {
            candidate.fair.is_none()
                && candidate.reason == "waiting for a usable pregame team-strength prior"
        }));
        assert!(strategy.order(&input, &book).is_empty());
        input.sportsbook_quota_exhausted = true;
        input.now_ms += input.delay_ms as i64;
        let candidates = NflFair::rank(&input);
        assert!(candidates.iter().all(|candidate| {
            candidate.fair.is_none()
                && candidate.reason == "sportsbook credits exhausted; pregame entries paused"
        }));
        assert!(strategy.order(&input, &book).is_empty());
    }
}
