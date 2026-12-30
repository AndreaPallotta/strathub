//! Optional one-shot research samples are kept out of the strategy input stream.
use super::{compatible, market_home_probability, same_fixture, LEAGUES};
use crate::shadow_bundle::Manifest;
use serde_json::json;
use std::{collections::BTreeSet, path::Path};
use strathub_core::{OrderBook, Outcome, Venue};
use strathub_feeds::{
    sportsbook::{SportsbookClient, SportsbookQuota},
    FeedError, GameState, GameStatus, Sport, SportsMarketPair,
};
use tokio::task::JoinSet;

pub(crate) struct Sampler {
    client: SportsbookClient,
    waiting: BTreeSet<Sport>,
    states: Vec<GameState>,
    request: JoinSet<bool>,
}

fn allow_next(quota: SportsbookQuota) -> bool {
    quota.remaining.is_some_and(|left| left > 0) && quota.cost.is_some_and(|cost| cost <= 1)
}

fn eligible<'a>(
    book: &OrderBook,
    games: &'a [SportsMarketPair],
    states: &[GameState],
    now: i64,
    max_age_ms: u64,
) -> Option<&'a SportsMarketPair> {
    if book.venue != Venue::Kalshi
        || book.outcome != Outcome::Yes
        || book.timestamp_ms > now
        || now.abs_diff(book.timestamp_ms) > max_age_ms
    {
        return None;
    }
    let mut candidates = games
        .iter()
        .filter(|game| game.kalshi_market_id == book.market_id);
    let game = candidates.next()?;
    if candidates.next().is_some()
        || !compatible(game)
        || game.kickoff_ms.saturating_sub(now) < 10_000
        || market_home_probability(book, game).is_none()
    {
        return None;
    }
    let mut matches = states.iter().filter(|state| same_fixture(state, game));
    let state = matches.next()?;
    (matches.next().is_none()
        && matches!(state.status, GameStatus::Scheduled)
        && state.scheduled_start_ms.saturating_sub(now) >= 10_000
        && (0..=30_000).contains(&now.saturating_sub(state.observed_at_ms)))
    .then_some(game)
}

impl Sampler {
    pub(crate) fn new(leagues: &[Sport], sports: &[Sport]) -> Result<Option<Self>, String> {
        if leagues.is_empty() {
            return Ok(None);
        }
        if leagues
            .iter()
            .any(|league| !LEAGUES.contains(league) || !sports.contains(league))
        {
            return Err("--sample-sportsbook needs a selected NFL, NBA or NHL league".into());
        }
        let key = std::env::var("ODDS_API_KEY")
            .map_err(|_| "Set ODDS_API_KEY for one-shot sportsbook research")?;
        Ok(Some(Self {
            client: SportsbookClient::new(key).map_err(|err| err.to_string())?,
            waiting: leagues.iter().copied().collect(),
            states: Vec::new(),
            request: JoinSet::new(),
        }))
    }

    pub(crate) fn observe_states(&mut self, states: &[GameState]) {
        for &league in &self.waiting {
            if states.iter().any(|state| state.sport == league) {
                self.states.retain(|state| state.sport != league);
                self.states
                    .extend(states.iter().filter(|state| state.sport == league).cloned());
            }
        }
    }

    pub(crate) fn observe_book(
        &mut self,
        book: &OrderBook,
        games: &[SportsMarketPair],
        manifest: &Manifest,
        deadline: i64,
        path: &Path,
    ) {
        if let Some(result) = self.request.try_join_next() {
            if !matches!(result, Ok(true)) {
                self.waiting.clear();
            }
        }
        let now = chrono::Utc::now().timestamp_millis();
        if self.waiting.is_empty()
            || !self.request.is_empty()
            || self.client.quota_exhausted()
            || deadline.saturating_sub(now) < 10_000
        {
            return;
        }
        let Some(game) = eligible(book, games, &self.states, now, manifest.max_quote_age_ms) else {
            return;
        };
        let league = game.sport;
        if !self.waiting.remove(&league) {
            return;
        }
        let client = self.client.clone();
        let path = path.join(format!("sportsbook-{}.json", league.league_key()));
        let run_id = manifest.run_id.clone();
        // Only one request in flight. An error or unknown remaining balance
        // cancels all further requests. The paper engine never waits on HTTP.
        self.request.spawn(async move {
            let refresh = match client.research_refresh(league).await {
                Ok(refresh) => refresh,
                Err(FeedError::SportsbookQuotaExhausted) => {
                    eprintln!(
                        "Sportsbook credits exhausted. Sampling stopped, paper trading continues."
                    );
                    return false;
                }
                Err(_) => {
                    eprintln!(
                        "Sportsbook request failed. Sampling stopped, paper trading continues."
                    );
                    return false;
                }
            };
            let result = json!({
                "schema_version":1, "provider":"the_odds_api","league":league,
                "recorded_at_ms":chrono::Utc::now().timestamp_millis(), "run_id":run_id,
                "quotes":refresh.quotes, "quota":refresh.quota,
            });
            if crate::demo_checkpoint::write_new_json(&path, &result).is_err() {
                eprintln!("Could not save sportsbook sample. No more requests this session.");
                return false;
            }
            eprintln!("Saved sportsbook research sample {}", path.display());
            if allow_next(refresh.quota) {
                true
            } else {
                eprintln!(
                    "Sportsbook usage unavailable or outside expected limits. Sampling stopped."
                );
                false
            }
        });
    }

    pub(crate) async fn finish(mut self) {
        if let Some(Err(_)) = self.request.join_next().await {
            eprintln!("Sportsbook sample did not complete.");
        }
        for sport in self.waiting {
            eprintln!("No sportsbook request sent for {}.", sport.league_key());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use strathub_core::{Price, PriceLevel};
    #[test]
    fn usage_must_be_known_and_bounded_before_trying_another_league() {
        for (remaining, cost, allowed) in [
            (Some(99), Some(1), true),
            (Some(0), Some(1), false),
            (None, Some(1), false),
            (Some(10), None, false),
            (Some(30), Some(2), false),
        ] {
            assert_eq!(allow_next(SportsbookQuota { remaining, cost }), allowed);
        }
    }
    #[test]
    fn sample_requires_fresh_scheduled_match_and_executable_quote() {
        let now = 1_000_000;
        let pair: SportsMarketPair = serde_json::from_value(json!({
            "sport":"nba","event_key":"g","kickoff_ms":now+60_000,
            "away_team":"A","home_team":"H","kalshi_market_id":"K","kalshi_yes_team":"A"
        }))
        .unwrap();
        let state:GameState=serde_json::from_value(json!({
            "sport":"nba","provider_id":"id","scheduled_start_ms":pair.kickoff_ms,"observed_at_ms":now,
            "away_team":"A","home_team":"H","status":"scheduled"
        })).unwrap();
        let leg = |cents| PriceLevel::new(Price::from_cents(cents).unwrap(), 1.0).unwrap();
        let book = OrderBook::new(
            Venue::Kalshi,
            "K",
            Outcome::Yes,
            now,
            vec![leg(40)],
            vec![leg(41)],
        )
        .unwrap();
        let pairs = [pair];
        let states = [state];
        assert!(eligible(&book, &pairs, &states, now, 5000).is_some());
        assert!(eligible(&book, &pairs, &[], now, 5000).is_none());
        assert!(eligible(&book, &pairs, &states, now + 5001, 5000).is_none());
        assert!(eligible(&book, &pairs, &states, now - 1, 5000).is_none());
        let mut invalid = states.clone();
        invalid[0].status = GameStatus::InProgress;
        assert!(eligible(&book, &pairs, &invalid, now, 5000).is_none());
        let mut invalid = states.clone();
        invalid[0].observed_at_ms -= 30_001;
        assert!(eligible(&book, &pairs, &invalid, now, 5000).is_none());
        let mut thin = book;
        thin.bids[0].size = 0.5;
        assert!(eligible(&thin, &pairs, &states, now, 5000).is_none());
    }
}
