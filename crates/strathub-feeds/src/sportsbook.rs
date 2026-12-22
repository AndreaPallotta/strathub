use crate::{game_state::Sport, nfl_discovery::label_team, FeedError};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const SPORTSBOOK_MAX_AGE_MS: i64 = 300_000;
pub const SPORTSBOOK_POLL_MS: u64 = 60_000;
const DRAFTKINGS: &str = "draftkings";
const NFL: &str = "americanfootball_nfl";
const NFL_ODDS_URL: &str = "https://api.the-odds-api.com/v4/sports/americanfootball_nfl/odds";

/// A complete, de-vigged DraftKings two-outcome NFL moneyline observation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SportsbookQuote {
    pub bookmaker: String,
    pub event_id: String,
    pub kickoff_ms: i64,
    pub away_team: String,
    pub home_team: String,
    pub source_at_ms: i64,
    pub received_at_ms: i64,
    pub home_probability: f64,
}

impl SportsbookQuote {
    pub fn is_usable_at(&self, decision_at_ms: i64) -> bool {
        self.bookmaker == DRAFTKINGS
            && self.source_at_ms <= self.received_at_ms
            && self.received_at_ms <= decision_at_ms
            && decision_at_ms < self.kickoff_ms
            && decision_at_ms.saturating_sub(self.source_at_ms) <= SPORTSBOOK_MAX_AGE_MS
            && self.home_probability > 0.0
            && self.home_probability < 1.0
    }
}

/// Public data client with an opt-in key supplied by the caller's environment.
#[derive(Clone)]
pub struct SportsbookClient {
    http: reqwest::Client,
    key: String,
}

impl SportsbookClient {
    pub fn new(key: String) -> Result<Self, FeedError> {
        if key.trim().is_empty() {
            return Err(FeedError::InvalidPayload(
                "missing sportsbook API key".into(),
            ));
        }
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|_| FeedError::Http("cannot initialize sportsbook client".into()))?;
        Ok(Self { http, key })
    }

    pub async fn nfl_moneylines(&self) -> Result<Vec<SportsbookQuote>, FeedError> {
        let response = self
            .http
            .get(NFL_ODDS_URL)
            .query(&[
                ("apiKey", self.key.as_str()),
                ("bookmakers", DRAFTKINGS),
                ("markets", "h2h"),
                ("oddsFormat", "decimal"),
                ("dateFormat", "iso"),
            ])
            .send()
            .await
            .map_err(|_| FeedError::Http("sportsbook request failed".into()))?;
        let status = response.status();
        if !status.is_success() {
            // Never log the request URL, headers, body, or the provider's error message.
            return Err(FeedError::Http(format!("sportsbook returned {status}")));
        }
        let events = response
            .json::<Vec<ApiEvent>>()
            .await
            .map_err(|_| FeedError::Json("invalid sportsbook response".into()))?;
        let received_at = Utc::now().timestamp_millis();
        Ok(events
            .into_iter()
            .filter_map(|event| event.normalize(received_at))
            .collect())
    }
}

#[derive(Deserialize)]
struct ApiEvent {
    id: String,
    sport_key: String,
    commence_time: DateTime<Utc>,
    home_team: String,
    away_team: String,
    bookmakers: Vec<ApiBookmaker>,
}

#[derive(Deserialize)]
struct ApiBookmaker {
    key: String,
    last_update: Option<DateTime<Utc>>,
    markets: Vec<ApiMarket>,
}

#[derive(Deserialize)]
struct ApiMarket {
    key: String,
    last_update: Option<DateTime<Utc>>,
    outcomes: Vec<ApiOutcome>,
}

#[derive(Deserialize)]
struct ApiOutcome {
    name: String,
    price: f64,
}

impl ApiEvent {
    fn normalize(self, received_at_ms: i64) -> Option<SportsbookQuote> {
        if self.sport_key != NFL || self.id.is_empty() {
            return None;
        }
        let kickoff_ms = self.commence_time.timestamp_millis();
        let home_team = label_team(&self.home_team, Sport::Nfl)?;
        let away_team = label_team(&self.away_team, Sport::Nfl)?;
        if home_team == away_team {
            return None;
        }
        let mut books = self
            .bookmakers
            .into_iter()
            .filter(|book| book.key == DRAFTKINGS);
        let book = books.next()?;
        if books.next().is_some() {
            return None;
        }
        let mut markets = book
            .markets
            .into_iter()
            .filter(|market| market.key == "h2h");
        let market = markets.next()?;
        if markets.next().is_some() || market.outcomes.len() != 2 {
            return None;
        }
        let implied_probability = |team: &str| {
            market
                .outcomes
                .iter()
                .find(|outcome| {
                    outcome.name == team && outcome.price.is_finite() && outcome.price > 1.0
                })
                .map(|outcome| outcome.price.recip())
        };
        let home = implied_probability(&self.home_team)?;
        let away = implied_probability(&self.away_team)?;
        let quote = SportsbookQuote {
            bookmaker: book.key,
            event_id: self.id,
            kickoff_ms,
            away_team: away_team.into(),
            home_team: home_team.into(),
            source_at_ms: market.last_update.or(book.last_update)?.timestamp_millis(),
            received_at_ms,
            home_probability: home / (home + away),
        };
        quote.is_usable_at(received_at_ms).then_some(quote)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_vig_only_when_the_moneyline_is_complete_and_fresh() {
        let raw = serde_json::json!({
            "id": "fixture",
            "sport_key": NFL,
            "commence_time": "2026-12-21T20:00:00Z",
            "home_team": "Buffalo Bills",
            "away_team": "New York Jets",
            "bookmakers": [{
                "key": DRAFTKINGS,
                "markets": [{
                    "key": "h2h",
                    "last_update": "2026-12-21T19:50:00Z",
                    "outcomes": [
                        {"name":"New York Jets","price":2.40},
                        {"name":"Buffalo Bills","price":1.60}
                    ]
                }]
            }]
        });
        let parsed: ApiEvent = serde_json::from_value(raw.clone()).unwrap();
        let source_at = DateTime::parse_from_rfc3339("2026-12-21T19:50:00Z")
            .unwrap()
            .timestamp_millis();
        let quote = parsed.normalize(source_at + 20).unwrap();
        assert_eq!(quote.home_team, "BUF");
        assert_eq!(quote.away_team, "NYJ");
        assert!((quote.home_probability - 0.6).abs() < 1e-12);
        assert!(!quote.is_usable_at(source_at + 19));
        assert!(!quote.is_usable_at(source_at + SPORTSBOOK_MAX_AGE_MS + 1));

        let mut partial = raw;
        partial["bookmakers"][0]["markets"][0]["outcomes"]
            .as_array_mut()
            .unwrap()
            .pop();
        let parsed: ApiEvent = serde_json::from_value(partial).unwrap();
        assert!(parsed.normalize(source_at + 20).is_none());
    }
}
