use serde::{Deserialize, Serialize};
use strathub_core::{OrderBook, Outcome, Venue};
use strathub_feeds::{
    game_state::{GameState, GameStatus, Sport},
    sportsbook::{SportsbookQuote, SPORTSBOOK_MAX_AGE_MS},
    SportsMarketPair,
};

/// Pre-play features shared by the historical benchmark and offline replay.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct NflPlayInput {
    pub home_has_possession: bool,
    pub yards_to_end_zone: u8,
    pub down: u8,
    pub yards_to_go: u8,
    pub home_timeouts: u8,
    pub away_timeouts: u8,
}

impl NflPlayInput {
    pub const FEATURES: [&'static str; 6] = [
        "intercept",
        "decayed_pregame_log_odds",
        "possession",
        "field_position",
        "down_and_distance",
        "timeouts",
    ];

    pub fn from_state(state: &GameState) -> Option<Self> {
        let play = state.nfl_situation.as_ref()?;
        if state.sport != Sport::Nfl
            || state.home_team == state.away_team
            || (play.possession_team != state.home_team && play.possession_team != state.away_team)
        {
            return None;
        }
        let input = Self {
            home_has_possession: play.possession_team == state.home_team,
            yards_to_end_zone: play.yards_to_end_zone?,
            down: play.down?,
            yards_to_go: play.yards_to_go?,
            home_timeouts: play.home_timeouts?,
            away_timeouts: play.away_timeouts?,
        };
        input.valid().then_some(input)
    }

    pub fn valid(&self) -> bool {
        (1..=4).contains(&self.down)
            && self.yards_to_end_zone <= 100
            && self.yards_to_go <= 100
            && self.home_timeouts <= 3
            && self.away_timeouts <= 3
    }

    pub fn features(&self, decayed_prior: f64) -> [f64; 6] {
        let side = if self.home_has_possession { 1.0 } else { -1.0 };
        [
            1.0,
            decayed_prior,
            side,
            side * (0.5 - f64::from(self.yards_to_end_zone) / 100.0),
            side * ((4.0 - f64::from(self.down)) / 3.0
                - f64::from(self.yards_to_go.min(30)) / 30.0),
            (f64::from(self.home_timeouts) - f64::from(self.away_timeouts)) / 3.0,
        ]
    }
}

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
    #[serde(skip)]
    pub(crate) replay_play_logit: Option<f64>,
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
            replay_play_logit: None,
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
        // A missing or ambiguous update must not carry the preceding play forward.
        self.replay_play_logit = None;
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
