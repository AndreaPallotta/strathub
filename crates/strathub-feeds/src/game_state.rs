use crate::FeedError;
use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

/// League identity shared by scoreboard and market adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sport {
    Nfl,
    Nba,
    Nhl,
    Mls,
    NcaaFootball,
    NcaaBasketball,
    NcaaWomensBasketball,
    NcaaBaseball,
    NcaaHockey,
    NcaaSoccer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SportFamily {
    Football,
    Basketball,
    Baseball,
    Hockey,
    Soccer,
}

impl Sport {
    pub const ALL: [Self; 10] = [
        Self::Nfl,
        Self::Nba,
        Self::Nhl,
        Self::Mls,
        Self::NcaaFootball,
        Self::NcaaBasketball,
        Self::NcaaWomensBasketball,
        Self::NcaaBaseball,
        Self::NcaaHockey,
        Self::NcaaSoccer,
    ];

    pub const fn family(self) -> SportFamily {
        match self {
            Self::Nfl | Self::NcaaFootball => SportFamily::Football,
            Self::Nba | Self::NcaaBasketball | Self::NcaaWomensBasketball => {
                SportFamily::Basketball
            }
            Self::NcaaBaseball => SportFamily::Baseball,
            Self::Nhl | Self::NcaaHockey => SportFamily::Hockey,
            Self::Mls | Self::NcaaSoccer => SportFamily::Soccer,
        }
    }

    pub const fn league_key(self) -> &'static str {
        match self {
            Self::Nfl => "nfl",
            Self::Nba => "nba",
            Self::Nhl => "nhl",
            Self::Mls => "mls",
            Self::NcaaFootball => "ncaa_football",
            Self::NcaaBasketball => "ncaa_basketball",
            Self::NcaaWomensBasketball => "ncaa_womens_basketball",
            Self::NcaaBaseball => "ncaa_baseball",
            Self::NcaaHockey => "ncaa_hockey",
            Self::NcaaSoccer => "ncaa_soccer",
        }
    }

    pub const fn kalshi_game_series(self) -> &'static str {
        match self {
            Self::Nfl => "KXNFLGAME",
            Self::Nba => "KXNBAGAME",
            Self::Nhl => "KXNHLGAME",
            Self::Mls => "KXMLSGAME",
            Self::NcaaFootball => "KXNCAAFGAME",
            Self::NcaaBasketball => "KXNCAAMBGAME",
            Self::NcaaWomensBasketball => "KXNCAAWBGAME",
            Self::NcaaBaseball => "KXNCAABBGAME",
            Self::NcaaHockey => "KXNCAAHGAME",
            Self::NcaaSoccer => "KXNCAAMSOCCERGAME",
        }
    }

    pub const fn espn_path(self) -> Option<&'static str> {
        Some(match self {
            Self::Nfl => "football/nfl",
            Self::Nba => "basketball/nba",
            Self::Nhl => "hockey/nhl",
            Self::Mls => "soccer/usa.1",
            Self::NcaaFootball => "football/college-football",
            Self::NcaaBasketball => "basketball/mens-college-basketball",
            Self::NcaaWomensBasketball => "basketball/womens-college-basketball",
            Self::NcaaBaseball => "baseball/college-baseball",
            Self::NcaaHockey => "hockey/mens-college-hockey",
            Self::NcaaSoccer => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameStatus {
    Scheduled,
    InProgress,
    Final,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NflPlaySituation {
    pub play_id: Option<String>,
    pub possession_team: String,
    pub down: Option<u8>,
    pub yards_to_go: Option<u8>,
    pub yards_to_end_zone: Option<u8>,
    pub home_timeouts: Option<u8>,
    pub away_timeouts: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameState {
    #[serde(default = "default_sport")]
    pub sport: Sport,
    pub provider_id: String,
    pub scheduled_start_ms: i64,
    pub observed_at_ms: i64,
    pub away_team: String,
    pub home_team: String,
    pub status: GameStatus,
    pub period: Option<u8>,
    pub clock_seconds: Option<u32>,
    pub away_score: Option<u16>,
    pub home_score: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nfl_situation: Option<NflPlaySituation>,
}

#[async_trait]
pub trait GameStateProvider: Send + Sync {
    async fn scoreboard(&self, date: NaiveDate) -> Result<Vec<GameState>, FeedError>;
}

pub struct EspnNflScoreboard(reqwest::Client);

pub struct EspnScoreboard {
    client: reqwest::Client,
    sport: Sport,
}

fn default_sport() -> Sport {
    Sport::Nfl
}

impl EspnScoreboard {
    pub fn new(sport: Sport) -> Result<Self, FeedError> {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map(|client| Self { client, sport })
            .map_err(|error| FeedError::Http(error.to_string()))
    }

    pub fn sport(&self) -> Sport {
        self.sport
    }
}

impl EspnNflScoreboard {
    pub fn new() -> Result<Self, FeedError> {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map(Self)
            .map_err(|error| FeedError::Http(error.to_string()))
    }
}

#[async_trait]
impl GameStateProvider for EspnNflScoreboard {
    async fn scoreboard(&self, date: NaiveDate) -> Result<Vec<GameState>, FeedError> {
        EspnScoreboard {
            client: self.0.clone(),
            sport: Sport::Nfl,
        }
        .scoreboard(date)
        .await
    }
}

impl EspnScoreboard {
    async fn scoreboard_events(&self, date: NaiveDate) -> Result<Vec<Value>, FeedError> {
        let dates = date.format("%Y%m%d").to_string();
        let url = format!(
            "https://site.api.espn.com/apis/site/v2/sports/{}/scoreboard",
            self.sport
                .espn_path()
                .ok_or_else(|| FeedError::InvalidPayload(format!(
                    "No ESPN scoreboard for {}",
                    self.sport.league_key()
                )))?
        );
        let mut request = self.client.get(url).query(&[
            ("dates", dates.as_str()),
            (
                "limit",
                if crate::college::market_rules(self.sport).is_some() {
                    "300"
                } else {
                    "100"
                },
            ),
        ]);
        if let Some(group) =
            crate::college::market_rules(self.sport).and_then(|rules| rules.espn_group)
        {
            request = request.query(&[("groups", group)]);
        }
        let response = request
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| FeedError::Http(error.to_string()))?;
        let body: Value = response
            .json()
            .await
            .map_err(|error| FeedError::Json(error.to_string()))?;
        match body {
            Value::Object(mut root) => match root.remove("events") {
                Some(Value::Array(events)) => Ok(events),
                _ => Err(FeedError::SchemaDrift(
                    "ESPN scoreboard missing events".into(),
                )),
            },
            _ => Err(FeedError::SchemaDrift(
                "ESPN scoreboard missing events".into(),
            )),
        }
    }

    pub async fn college_games(
        &self,
        date: NaiveDate,
    ) -> Result<Vec<crate::college::CollegeGame>, FeedError> {
        let events = self.scoreboard_events(date).await?;
        let observed_at_ms = Utc::now().timestamp_millis();
        Ok(events
            .iter()
            .filter_map(|event| {
                crate::college::parse_college_game(event, observed_at_ms, self.sport)
            })
            .collect())
    }
}

#[async_trait]
impl GameStateProvider for EspnScoreboard {
    async fn scoreboard(&self, date: NaiveDate) -> Result<Vec<GameState>, FeedError> {
        let events = self.scoreboard_events(date).await?;
        let observed_at_ms = Utc::now().timestamp_millis();
        Ok(events
            .iter()
            .filter_map(|event| parse_game(event, observed_at_ms, self.sport))
            .collect())
    }
}

pub(crate) fn parse_game(event: &Value, observed_at_ms: i64, sport: Sport) -> Option<GameState> {
    let date = event["date"].as_str()?;
    let scheduled_start_ms = DateTime::parse_from_rfc3339(date)
        .map(|date| date.timestamp_millis())
        .or_else(|_| {
            NaiveDateTime::parse_from_str(date, "%Y-%m-%dT%H:%MZ")
                .map(|date| date.and_utc().timestamp_millis())
        })
        .ok()?;
    let competition = event["competitions"].as_array()?.first()?;
    let competitors = competition["competitors"].as_array()?;
    let side = |name| {
        competitors
            .iter()
            .find(|team| team["homeAway"].as_str() == Some(name))
    };
    let away = side("away")?;
    let home = side("home")?;
    let team = |side: &Value| {
        let code = side["team"]["abbreviation"].as_str()?;
        Some(
            crate::nfl_discovery::label_team(code, sport)
                .unwrap_or(code)
                .to_owned(),
        )
    };
    let status = &competition["status"];
    let game_status = match status["type"]["name"].as_str()? {
        "STATUS_SCHEDULED" => GameStatus::Scheduled,
        "STATUS_IN_PROGRESS" | "STATUS_HALFTIME" | "STATUS_END_PERIOD" => GameStatus::InProgress,
        "STATUS_FINAL" | "STATUS_FINAL_OVERTIME" => GameStatus::Final,
        "STATUS_FINAL_SHOOTOUT" if matches!(sport, Sport::NcaaHockey | Sport::Nhl) => {
            GameStatus::Final
        }
        _ => GameStatus::Unavailable,
    };
    let clock_seconds = status["displayClock"].as_str().and_then(|clock| {
        let (minutes, seconds) = clock.split_once(':')?;
        let minutes: u32 = minutes.parse().ok()?;
        let seconds: u32 = seconds.parse().ok()?;
        let max_minutes = if sport == Sport::NcaaWomensBasketball {
            10
        } else if matches!(sport, Sport::NcaaBasketball | Sport::NcaaHockey) {
            20
        } else {
            15
        };
        (sport != Sport::NcaaBaseball && minutes <= max_minutes && seconds < 60)
            .then_some(minutes * 60 + seconds)
    });
    let away_team = team(away)?;
    let home_team = team(home)?;
    let nfl_situation = (sport == Sport::Nfl && matches!(game_status, GameStatus::InProgress))
        .then(|| nfl_situation(competition, home, away, &home_team, &away_team))
        .flatten();
    Some(GameState {
        sport,
        provider_id: event["id"].as_str()?.into(),
        scheduled_start_ms,
        observed_at_ms,
        away_team,
        home_team,
        status: game_status,
        period: status["period"].as_u64().and_then(|n| u8::try_from(n).ok()),
        clock_seconds,
        away_score: away["score"].as_str().and_then(|score| score.parse().ok()),
        home_score: home["score"].as_str().and_then(|score| score.parse().ok()),
        nfl_situation,
    })
}

fn nfl_situation(
    competition: &Value,
    home: &Value,
    away: &Value,
    home_team: &str,
    away_team: &str,
) -> Option<NflPlaySituation> {
    let current = &competition["situation"];
    let possession = current["possession"].as_str()?;
    let possession_team = if home["id"].as_str() == Some(possession) {
        home_team
    } else if away["id"].as_str() == Some(possession) {
        away_team
    } else {
        return None;
    };
    let possession_text = current["possessionText"]
        .as_str()
        .unwrap_or_default()
        .trim();
    let yards_to_end_zone = if possession_text == "50" {
        Some(50)
    } else {
        possession_text
            .rsplit_once(' ')
            .and_then(|(field_side, yards)| {
                let side =
                    crate::nfl_discovery::label_team(field_side, Sport::Nfl).unwrap_or(field_side);
                let yards: u8 = yards.parse().ok()?;
                if yards > 50 || (side != home_team && side != away_team) {
                    return None;
                }
                Some(if side == possession_team {
                    100 - yards
                } else {
                    yards
                })
            })
    };
    let small_int = |name: &str, max: u8| {
        let value = u8::try_from(current[name].as_u64()?).ok()?;
        (value <= max).then_some(value)
    };
    Some(NflPlaySituation {
        play_id: current["lastPlay"]["id"].as_str().map(str::to_owned),
        possession_team: possession_team.into(),
        down: small_int("down", 4).filter(|&value| value > 0),
        yards_to_go: small_int("distance", 100),
        yards_to_end_zone,
        home_timeouts: small_int("homeTimeouts", 3),
        away_timeouts: small_int("awayTimeouts", 3),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfl_situation_uses_possession_relative_field_position() {
        let updated = serde_json::json!({"situation": {
            "possession": "17", "possessionText": "NE 32", "down": 2,
            "distance": 6, "homeTimeouts": 2, "awayTimeouts": 1, "lastPlay": {"id":"p1"}
        }});
        let home = serde_json::json!({"id": "12"});
        let away = serde_json::json!({"id": "17"});
        let snapshot = nfl_situation(&updated, &home, &away, "KC", "NE").unwrap();
        assert_eq!(snapshot.yards_to_end_zone, Some(68));
        assert_eq!(snapshot.possession_team, "NE");
        assert_eq!(snapshot.down, Some(2));
        assert_eq!(snapshot.home_timeouts, Some(2));
        assert_eq!(snapshot.play_id.as_deref(), Some("p1"));
        assert!(nfl_situation(&Value::Null, &home, &away, "KC", "NE").is_none());
    }

    #[test]
    fn scoreboard_paths_and_game_states_cover_all_supported_sports() {
        let expected_paths = [
            (Sport::Nfl, "football/nfl"),
            (Sport::Nba, "basketball/nba"),
            (Sport::Nhl, "hockey/nhl"),
            (Sport::Mls, "soccer/usa.1"),
            (
                Sport::NcaaWomensBasketball,
                "basketball/womens-college-basketball",
            ),
        ];
        let event = serde_json::json!({
            "id": "event-1",
            "date": "2026-12-21T12:00Z",
            "competitions": [{
                "competitors": [
                    {"homeAway": "away", "team": {"abbreviation": "AWY"}, "score": "2"},
                    {"homeAway": "home", "team": {"abbreviation": "HME"}, "score": "1"}
                ],
                "status": {"type": {"name": "STATUS_IN_PROGRESS"}, "period": 1, "displayClock": "10:00"}
            }]
        });
        for (sport, path) in expected_paths {
            assert_eq!(sport.espn_path(), Some(path));
            let state = parse_game(&event, 42, sport).expect("valid scoreboard fixture");
            assert_eq!(state.sport, sport);
            assert_eq!(state.away_team, "AWY");
            assert_eq!(state.home_team, "HME");
            assert_eq!(state.away_score, Some(2));
            assert_eq!(state.home_score, Some(1));
        }
        let mut shootout = event;
        shootout["competitions"][0]["status"]["type"]["name"] =
            serde_json::json!("STATUS_FINAL_SHOOTOUT");
        for sport in [Sport::Nhl, Sport::NcaaHockey] {
            assert!(matches!(
                parse_game(&shootout, 42, sport).unwrap().status,
                GameStatus::Final
            ));
        }
        assert!(matches!(
            parse_game(&shootout, 42, Sport::Mls).unwrap().status,
            GameStatus::Unavailable
        ));
        assert_eq!(
            crate::nfl_discovery::label_team("WSH", Sport::Nfl),
            Some("WAS")
        );
        assert_eq!(
            crate::nfl_discovery::label_team("GS", Sport::Nba),
            Some("GSW")
        );
        assert_eq!(
            crate::nfl_discovery::label_team("LA", Sport::Nhl),
            Some("LAK")
        );
    }
}
