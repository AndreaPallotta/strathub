use serde::Serialize;
use strathub_feeds::{game_state::GameState, SportsMarketPair};

#[derive(Debug, Clone, Serialize)]
pub struct TrackedGame {
    pub pair: SportsMarketPair,
    pub state: Option<GameState>,
    pub mapping: &'static str,
}

impl TrackedGame {
    pub(crate) fn new(pair: SportsMarketPair) -> Self {
        Self {
            pair,
            state: None,
            mapping: "waiting for scoreboard",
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
