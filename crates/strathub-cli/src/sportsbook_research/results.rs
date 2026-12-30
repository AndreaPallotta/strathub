//! Resolve labels only after forecasts and hypothetical entries are fixed.
use super::{same_fixture, PairedForecast, ResearchResult};
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde::Serialize;
use std::collections::BTreeMap;
use strathub_core::Outcome;
use strathub_feeds::{
    EspnScoreboard, GameState, GameStateProvider, GameStatus, KalshiClient, Sport,
};

#[derive(Default, Serialize)]
pub(super) struct Evidence {
    scoreboard_id: Option<String>,
    final_score_at_ms: Option<i64>,
    scoreboard_home_won: Option<bool>,
    settlement_at_ms: Option<i64>,
    winning_outcome: Option<Outcome>,
    conflict: bool,
    checked_at_ms: Option<i64>,
    public_scoreboard_failed: bool,
    public_venue_failed: bool,
}

impl Evidence {
    pub(super) fn observe_score(&mut self, state: &GameState, kickoff: i64, now: i64) {
        if !matches!(state.status, GameStatus::Final)
            || !(kickoff..=now).contains(&state.observed_at_ms)
            || state.provider_id.is_empty()
        {
            return;
        }
        let Some((home, away)) = state.home_score.zip(state.away_score) else {
            return;
        };
        let home_won = home > away;
        if home == away
            || self
                .scoreboard_id
                .as_ref()
                .is_some_and(|id| id != &state.provider_id)
            || self.scoreboard_home_won.is_some_and(|won| won != home_won)
        {
            self.conflict = true;
            return;
        }
        self.scoreboard_id
            .get_or_insert_with(|| state.provider_id.clone());
        self.final_score_at_ms.get_or_insert(state.observed_at_ms);
        self.scoreboard_home_won = Some(home_won);
    }

    pub(super) fn observe_winner(&mut self, winner: Outcome, timestamp_ms: i64) {
        if self.winning_outcome.is_some_and(|known| known != winner) {
            self.conflict = true;
            return;
        }
        self.settlement_at_ms.get_or_insert(timestamp_ms);
        self.winning_outcome = Some(winner);
    }
}

impl PairedForecast {
    pub(super) fn score(&mut self) {
        let evidence = &self.evidence;
        if evidence.conflict {
            self.label_status = "conflicting_results";
            return;
        }
        let Some(home_won) = evidence.scoreboard_home_won else {
            self.label_status = "awaiting_final_score";
            return;
        };
        let Some(winner) = evidence.winning_outcome else {
            self.label_status = "awaiting_venue_settlement";
            return;
        };
        let yes_is_home = self.game.kalshi_yes_team == self.game.home_team;
        if (winner == Outcome::Yes) != (home_won == yes_is_home) {
            self.label_status = "conflicting_results";
            return;
        }
        self.label_status = "corroborated";
        self.home_won = Some(home_won);
        self.sportsbook_execution.score(winner);
        self.market_execution.score(winner);
    }
}

pub(super) async fn check(rows: &mut [PairedForecast]) -> ResearchResult<()> {
    let mut scores = BTreeMap::<(Sport, NaiveDate), Option<Vec<GameState>>>::new();
    let client = KalshiClient::new()?;
    for row in rows {
        let game = &row.game;
        if game.kickoff_ms > Utc::now().timestamp_millis() || row.evidence.conflict {
            continue;
        }
        let evidence = &mut row.evidence;
        if evidence.final_score_at_ms.is_none() {
            let kickoff =
                DateTime::from_timestamp_millis(game.kickoff_ms).ok_or("Invalid kickoff")?;
            // The venue's game date is Eastern. Check both possible offsets
            // around midnight and require identical team and kickoff matches.
            let mut previous = None;
            for offset in [4, 5] {
                let date = kickoff
                    .checked_sub_signed(TimeDelta::hours(offset))
                    .ok_or("Invalid game date")?
                    .date_naive();
                if previous == Some(date) {
                    continue;
                }
                previous = Some(date);
                let states = match scores.entry((game.sport, date)) {
                    std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::btree_map::Entry::Vacant(e) => {
                        let scoreboard = EspnScoreboard::new(game.sport)?;
                        e.insert(scoreboard.scoreboard(date).await.ok())
                    }
                };
                if let Some(states) = states {
                    let now = Utc::now().timestamp_millis();
                    for state in states.iter().filter(|state| same_fixture(state, game)) {
                        evidence.observe_score(state, game.kickoff_ms, now);
                    }
                } else {
                    evidence.public_scoreboard_failed = true;
                }
            }
            evidence.checked_at_ms = Some(Utc::now().timestamp_millis());
        }
        if evidence.winning_outcome.is_none() && !evidence.conflict {
            let result = client.fetch_final_outcome(&game.kalshi_market_id).await;
            let now = Utc::now().timestamp_millis();
            evidence.checked_at_ms = Some(now);
            match result {
                Ok(Some(winner)) => evidence.observe_winner(winner, now),
                Ok(None) => {}
                Err(_) => evidence.public_venue_failed = true,
            }
        }
    }
    Ok(())
}
