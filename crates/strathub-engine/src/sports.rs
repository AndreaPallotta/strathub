use serde::Serialize;
use strathub_core::{OrderBook, Outcome, Venue};
use strathub_feeds::{
    game_state::{GameState, GameStatus, Sport},
    sportsbook::{SportsbookQuote, SPORTSBOOK_MAX_AGE_MS},
    SportsMarketPair,
};

/// An observed pregame price for offline NFL comparisons. Never represents
/// a sportsbook quote and cannot enable the pregame fair-value strategy.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct PregameMidpoint {
    pub source_at_ms: i64,
    pub received_at_ms: i64,
    pub yes_bid: f64,
    pub yes_ask: f64,
    pub bid_size: f64,
    pub ask_size: f64,
    pub home_probability: f64,
}

impl PregameMidpoint {
    pub fn from_book(
        book: &OrderBook,
        pair: &SportsMarketPair,
        received_at_ms: i64,
        delay_ms: u64,
        max_quote_age_ms: u64,
    ) -> Option<Self> {
        let until_kickoff = pair.kickoff_ms.saturating_sub(book.timestamp_ms);
        let age = u64::try_from(received_at_ms.saturating_sub(book.timestamp_ms)).ok()?;
        if pair.sport != Sport::Nfl
            || book.venue != Venue::Kalshi
            || book.outcome != Outcome::Yes
            || book.market_id != pair.kalshi_market_id
            || received_at_ms >= pair.kickoff_ms
            || !(1..=SPORTSBOOK_MAX_AGE_MS).contains(&until_kickoff)
            || age.saturating_add(delay_ms) > max_quote_age_ms
        {
            return None;
        }
        let (bid, ask) = (book.best_bid()?, book.best_ask()?);
        let spread = ask.price.value() - bid.price.value();
        if spread <= 0.0 || spread > 0.10 + 1e-12 || bid.size < 1.0 || ask.size < 1.0 {
            return None;
        }
        let midpoint = (bid.price.value() + ask.price.value()) / 2.0;
        let home_probability = if pair.kalshi_yes_team == pair.home_team {
            midpoint
        } else if pair.kalshi_yes_team == pair.away_team {
            1.0 - midpoint
        } else {
            return None;
        };
        Some(Self {
            source_at_ms: book.timestamp_ms,
            received_at_ms,
            yes_bid: bid.price.value(),
            yes_ask: ask.price.value(),
            bid_size: bid.size,
            ask_size: ask.size,
            home_probability,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TrackedGame {
    pub pair: SportsMarketPair,
    pub state: Option<GameState>,
    pub(crate) sportsbook_quote: Option<SportsbookQuote>,
    #[serde(skip)]
    pub(crate) nfl_kickoff_prior: Option<SportsbookQuote>,
    #[serde(skip)]
    pub(crate) replay_midpoint: Option<PregameMidpoint>,
    pub mapping: &'static str,
}

impl TrackedGame {
    pub(crate) fn new(pair: SportsMarketPair) -> Self {
        Self {
            pair,
            state: None,
            sportsbook_quote: None,
            nfl_kickoff_prior: None,
            replay_midpoint: None,
            mapping: "waiting for scoreboard",
        }
    }

    pub(crate) fn update_sportsbook(&mut self, quotes: &[SportsbookQuote]) {
        let mut matches = quotes.iter().filter(|quote| {
            self.pair.sport == Sport::Nfl
                && quote.away_team == self.pair.away_team
                && quote.home_team == self.pair.home_team
                && quote.kickoff_ms.abs_diff(self.pair.kickoff_ms) <= 15 * 60_000
        });
        self.sportsbook_quote = match (matches.next(), matches.next()) {
            (Some(quote), None) => Some(quote.clone()),
            _ => None,
        };
        if let Some(quote) = self.sportsbook_quote.as_ref().filter(|quote| {
            !self.state.as_ref().is_some_and(|state| {
                matches!(state.status, GameStatus::InProgress | GameStatus::Final)
            }) && quote.is_usable_at(self.pair.kickoff_ms.min(quote.kickoff_ms).saturating_sub(1))
                && self
                    .nfl_kickoff_prior
                    .as_ref()
                    .is_none_or(|previous| quote.source_at_ms >= previous.source_at_ms)
        }) {
            self.nfl_kickoff_prior = Some(quote.clone());
        }
    }

    pub(crate) fn update(&mut self, states: &[GameState]) {
        let mut matches = states.iter().filter(|state| {
            state.sport == self.pair.sport
                && state.away_team == self.pair.away_team
                && state.home_team == self.pair.home_team
                && state.scheduled_start_ms.abs_diff(self.pair.kickoff_ms) <= 15 * 60_000
        });
        let first = matches.next();
        (self.state, self.mapping) = match (first, matches.next()) {
            (Some(state), None) => (Some(state.clone()), "matched"),
            (None, _) => (None, "scoreboard game not found"),
            _ => (None, "ambiguous scoreboard match"),
        };
    }
}
