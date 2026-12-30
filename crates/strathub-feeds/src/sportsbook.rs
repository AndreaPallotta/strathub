use crate::{game_state::Sport, nfl_discovery::label_team, FeedError};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

pub const SPORTSBOOK_MAX_AGE_MS: i64 = 300_000;
pub const SPORTSBOOK_POLL_MS: u64 = 60_000;
const DRAFTKINGS: &str = "draftkings";
const NFL: &str = "americanfootball_nfl";
const SPORTS_URL: &str = "https://api.the-odds-api.com/v4/sports";

fn league_key(sport: Sport) -> Option<&'static str> {
    match sport {
        Sport::Nfl => Some(NFL),
        Sport::Nba => Some("basketball_nba"),
        Sport::Nhl => Some("icehockey_nhl"),
        _ => None,
    }
}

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

/// Usage counts reported by the provider for one successful refresh.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SportsbookQuota {
    pub remaining: Option<u64>,
    pub cost: Option<u64>,
}

#[derive(Debug, PartialEq)]
pub struct SportsbookRefresh {
    pub quotes: Vec<SportsbookQuote>,
    pub quota: SportsbookQuota,
}

/// Public data client with an opt-in key supplied by the caller's environment.
#[derive(Clone)]
pub struct SportsbookClient {
    http: reqwest::Client,
    key: String,
    quota_exhausted: Arc<AtomicBool>,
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
        Ok(Self {
            http,
            key,
            quota_exhausted: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn quota_exhausted(&self) -> bool {
        self.quota_exhausted.load(Ordering::Relaxed)
    }

    pub async fn nfl_moneylines(&self) -> Result<Vec<SportsbookQuote>, FeedError> {
        self.nfl_refresh().await.map(|refresh| refresh.quotes)
    }

    pub async fn nfl_refresh(&self) -> Result<SportsbookRefresh, FeedError> {
        self.research_refresh(Sport::Nfl).await
    }

    /// Capture two-outcome moneylines for one explicitly selected research league.
    pub async fn research_refresh(&self, sport: Sport) -> Result<SportsbookRefresh, FeedError> {
        let key = league_key(sport).ok_or_else(|| {
            FeedError::InvalidPayload(
                "sportsbook research supports NFL, NBA and NHL two-outcome moneylines".into(),
            )
        })?;
        self.refresh_at(&format!("{SPORTS_URL}/{key}/odds"), sport)
            .await
    }

    async fn refresh_at(&self, url: &str, sport: Sport) -> Result<SportsbookRefresh, FeedError> {
        if self.quota_exhausted() {
            return Err(FeedError::SportsbookQuotaExhausted);
        }
        let response = self
            .http
            .get(url)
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
        let usage = |header| {
            response
                .headers()
                .get(header)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok())
        };
        let quota = SportsbookQuota {
            remaining: usage("x-requests-remaining"),
            cost: usage("x-requests-last"),
        };
        if quota.remaining == Some(0) {
            self.quota_exhausted.store(true, Ordering::Relaxed);
            return Err(FeedError::SportsbookQuotaExhausted);
        }
        if !status.is_success() {
            if status.is_client_error()
                && response
                    .json::<ApiError>()
                    .await
                    .is_ok_and(|error| error.error_code == "OUT_OF_USAGE_CREDITS")
            {
                self.quota_exhausted.store(true, Ordering::Relaxed);
                return Err(FeedError::SportsbookQuotaExhausted);
            }
            // Never log the request URL, headers, body, or the provider's error message.
            return Err(FeedError::Http(format!("sportsbook returned {status}")));
        }
        let events = response
            .json::<Vec<ApiEvent>>()
            .await
            .map_err(|_| FeedError::Json("invalid sportsbook response".into()))?;
        let received_at = Utc::now().timestamp_millis();
        Ok(SportsbookRefresh {
            quotes: events
                .into_iter()
                .filter_map(|event| event.normalize_for(received_at, sport))
                .collect(),
            quota,
        })
    }
}

#[derive(Deserialize)]
struct ApiError {
    error_code: String,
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
    fn normalize_for(self, received_at_ms: i64, sport: Sport) -> Option<SportsbookQuote> {
        if Some(self.sport_key.as_str()) != league_key(sport) || self.id.is_empty() {
            return None;
        }
        let kickoff_ms = self.commence_time.timestamp_millis();
        let home_team = label_team(&self.home_team, sport)?;
        let away_team = label_team(&self.away_team, sport)?;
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
    #[tokio::test]
    async fn credit_exhaustion_stops_all_clones_and_429_still_retries() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        async fn respond(status: &str, quota_header: &str, body: &str) -> String {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{quota_header}Connection: close\r\n\r\n{body}",
                body.len()
            );
            tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 2048];
                let _ = stream.read(&mut request).await.unwrap();
                stream.write_all(response.as_bytes()).await.unwrap();
            });
            format!("http://{addr}/odds")
        }

        for (status, header, body) in [
            (
                "401 Unauthorized",
                "",
                r#"{"error_code":"OUT_OF_USAGE_CREDITS"}"#,
            ),
            ("200 OK", "x-requests-remaining: 0\r\n", "[]"),
        ] {
            let client = SportsbookClient::new("fixture".into()).unwrap();
            let replacement = client.clone();
            let url = respond(status, header, body).await;
            assert_eq!(
                client.refresh_at(&url, Sport::Nfl).await,
                Err(FeedError::SportsbookQuotaExhausted)
            );
            assert!(replacement.quota_exhausted());
            assert_eq!(
                replacement.refresh_at("unused", Sport::Nfl).await,
                Err(FeedError::SportsbookQuotaExhausted)
            );
        }

        let client = SportsbookClient::new("fixture".into()).unwrap();
        let url = respond(
            "429 Too Many Requests",
            "",
            r#"{"error_code":"EXCEEDED_FREQ_LIMIT"}"#,
        )
        .await;
        assert!(matches!(
            client.refresh_at(&url, Sport::Nfl).await,
            Err(FeedError::Http(_))
        ));
        assert!(!client.quota_exhausted());
        let url = respond(
            "200 OK",
            "x-requests-remaining: 8\r\nx-requests-last: 1\r\n",
            "[]",
        )
        .await;
        let refresh = client.refresh_at(&url, Sport::Nfl).await.unwrap();
        assert!(refresh.quotes.is_empty());
        assert_eq!(
            refresh.quota,
            SportsbookQuota {
                remaining: Some(8),
                cost: Some(1)
            }
        );
    }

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
        let quote = parsed.normalize_for(source_at + 20, Sport::Nfl).unwrap();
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
        assert!(parsed.normalize_for(source_at + 20, Sport::Nfl).is_none());
    }
}
