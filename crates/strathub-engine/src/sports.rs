use serde::Serialize;
use strathub_feeds::{
    game_state::{GameState, GameStatus, Sport},
    sportsbook::SportsbookQuote,
    SportsMarketPair,
};

#[derive(Debug, Clone, Serialize)]
pub struct TrackedGame {
    pub pair: SportsMarketPair,
    pub state: Option<GameState>,
    pub(crate) sportsbook_quote: Option<SportsbookQuote>,
    #[serde(skip)]
    pub(crate) nfl_kickoff_prior: Option<SportsbookQuote>,
    pub mapping: &'static str,
}

impl TrackedGame {
    pub(crate) fn new(pair: SportsMarketPair) -> Self {
        Self {
            pair,
            state: None,
            sportsbook_quote: None,
            nfl_kickoff_prior: None,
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
