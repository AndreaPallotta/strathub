//! Men's Division I soccer from the official NCAA scoreboard.
use crate::{
    college::{normalize, CollegeGame},
    FeedError, GameState, GameStateProvider, GameStatus, Sport,
};
use async_trait::async_trait;
use chrono::{NaiveDate, Utc};
use serde_json::Value;
use std::{collections::BTreeSet, time::Duration};

pub struct NcaaSoccerScoreboard(reqwest::Client);

impl NcaaSoccerScoreboard {
    pub fn new() -> Result<Self, FeedError> {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .map(Self)
            .map_err(|error| FeedError::Http(error.to_string()))
    }

    pub async fn games(&self, date: NaiveDate) -> Result<Vec<CollegeGame>, FeedError> {
        let url = format!(
            "https://www.ncaa.com/scoreboard/soccer-men/d1/{}",
            date.format("%Y/%m/%d")
        );
        let page = self
            .0
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| FeedError::Http(error.to_string()))?
            .text()
            .await
            .map_err(|error| FeedError::Http(error.to_string()))?;
        parse_scoreboard(&page, date, Utc::now().timestamp_millis())
    }
}

#[async_trait]
impl GameStateProvider for NcaaSoccerScoreboard {
    async fn scoreboard(&self, date: NaiveDate) -> Result<Vec<GameState>, FeedError> {
        self.games(date)
            .await
            .map(|games| games.into_iter().map(|game| game.state).collect())
    }
}

fn parse_scoreboard(
    page: &str,
    date: NaiveDate,
    observed_at_ms: i64,
) -> Result<Vec<CollegeGame>, FeedError> {
    const MARKER: &str =
        r#"<script type="application/json" data-drupal-selector="drupal-settings-json">"#;
    let data = page
        .split_once(MARKER)
        .and_then(|(_, data)| data.split_once("</script>"))
        .ok_or_else(|| {
            FeedError::SchemaDrift("NCAA soccer page missing scoreboard settings".into())
        })?;
    let page: Value =
        serde_json::from_str(data.0).map_err(|error| FeedError::Json(error.to_string()))?;
    let scoreboard = &page["scoreboard"];
    let expected = date.format("%Y/%m/%d").to_string();
    let shown = &scoreboard["currentDate"];
    let supplied = ["year", "month", "day"]
        .map(|key| shown[key].as_str().unwrap_or(""))
        .join("/");
    if supplied != expected || scoreboard["sportCode"].as_str() != Some("MSO") {
        return Err(FeedError::SchemaDrift(
            "NCAA soccer scoreboard date or sport mismatch".into(),
        ));
    }
    let games = scoreboard["initialGames"]
        .as_array()
        .ok_or_else(|| FeedError::SchemaDrift("NCAA soccer scoreboard missing games".into()))?;
    let start_date = date.format("%m/%d/%Y").to_string();
    Ok(games
        .iter()
        .filter_map(|game| {
            if game["startDate"].as_str() != Some(&start_date)
                || game["sportUrl"].as_str() != Some("soccer-men")
                || game["hasStartTime"].as_bool() != Some(true)
                || game["tba"].as_bool() == Some(true)
            {
                return None;
            }
            let kickoff = game["startTimeEpoch"].as_i64()?.checked_mul(1_000)?;
            let game_id = game["contestId"].as_u64()?.to_string();
            let teams = game["teams"].as_array()?;
            let away = teams
                .iter()
                .find(|t| t["isHome"].as_bool() == Some(false))?;
            let home = teams.iter().find(|t| t["isHome"].as_bool() == Some(true))?;
            let away_slug = away["seoname"].as_str()?;
            let home_slug = home["seoname"].as_str()?;
            if away_slug.is_empty() || home_slug.is_empty() || away_slug == home_slug {
                return None;
            }
            let status = match game["statusCodeDisplay"].as_str() {
                Some("final") => GameStatus::Final,
                Some("live" | "in-progress") => GameStatus::InProgress,
                Some("pre" | "scheduled") => GameStatus::Scheduled,
                _ => match game["gameState"].as_str() {
                    Some("P") => GameStatus::Scheduled,
                    Some("I") => GameStatus::InProgress,
                    Some("F") => GameStatus::Final,
                    _ => GameStatus::Unavailable,
                },
            };
            let score = |team: &Value| {
                team["score"]
                    .as_u64()
                    .and_then(|value| u16::try_from(value).ok())
            };
            Some(CollegeGame {
                state: GameState {
                    sport: Sport::NcaaSoccer,
                    provider_id: game_id,
                    scheduled_start_ms: kickoff,
                    observed_at_ms,
                    away_team: away_slug.into(),
                    home_team: home_slug.into(),
                    status,
                    period: None,
                    clock_seconds: None,
                    away_score: score(away),
                    home_score: score(home),
                    nfl_situation: None,
                },
                away_names: school_names(away_slug, away),
                home_names: school_names(home_slug, home),
            })
        })
        .collect())
}

fn school_names(slug: &str, team: &Value) -> BTreeSet<String> {
    // The NCAA carries school identity and Kalshi sometimes uses the mascot.
    // These exact aliases come from matched NCAA slugs and Kalshi game rules.
    let alias = match slug {
        "sacred-heart" => "Sacred Heart Pioneers",
        "long-island" => "LIU Sharks",
        "george-mason" => "George Mason Patriots",
        "marshall" => "Marshall Herd",
        "ucf" => "UCF Knights",
        "clemson" => "Clemson Tigers",
        "penn" => "Penn Quakers",
        "monmouth" => "Monmouth Hawks",
        "lafayette" => "Lafayette Leopards",
        "la-salle" => "La Salle Explorers",
        "st-johns-ny" => "St. John's",
        "hofstra" => "Hofstra Pride",
        "south-fla" => "South Florida Bulls",
        "north-florida" => "North Florida Osprey",
        "davidson" => "Davidson Wildcats",
        "unc-greensboro" => "UNC Greensboro Spartans",
        "njit" => "Njit Highlanders",
        "loyola-maryland" => "Loyola Maryland Greyhounds",
        "wofford" => "Wofford Terriers",
        "winthrop" => "Winthrop Eagles",
        "east-tenn-st" => "East Tennessee State Buccaneers",
        "usc-upstate" => "USC Upstate Spartans",
        _ => "",
    };
    [
        Some(slug),
        Some(alias),
        team["nameShort"].as_str(),
        team["name6Char"].as_str(),
    ]
    .into_iter()
    .flatten()
    .map(normalize)
    .filter(|name| !name.is_empty())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        college::pair_college_markets, parse_markets_response, OutcomeSemantics,
        SettlementSemantics,
    };
    use serde_json::json;

    #[test]
    fn official_soccer_fixture_matches_win_and_draw_in_regulation_only() {
        let date = NaiveDate::from_ymd_opt(2026, 9, 1).unwrap();
        let page = json!({"scoreboard": {
            "sportCode":"MSO","currentDate":{"year":"2026","month":"09","day":"01"},
            "initialGames":[{
                "contestId":6617222,"sportUrl":"soccer-men","startDate":"09/01/2026",
                "hasStartTime":true,"startTimeEpoch":1788305400,"tba":false,"gameState":"P",
                "teams":[
                    {"isHome":true,"seoname":"sacred-heart","nameShort":"Sacred Heart","name6Char":"SACHRT"},
                    {"isHome":false,"seoname":"long-island","nameShort":"LIU","name6Char":"LIU"}
                ]
            }]
        }});
        let html = format!(
            r#"<script type="application/json" data-drupal-selector="drupal-settings-json">{page}</script>"#
        );
        let games = parse_scoreboard(&html, date, 1).unwrap();
        assert_eq!(games.len(), 1);
        assert!(parse_scoreboard(&html, date.succ_opt().unwrap(), 1).is_err());
        let matchup = "Sacred Heart Pioneers vs LIU Sharks professional NCAA Mens Soccer soccer game originally scheduled for Sep 1, 2026";
        let limit = "after 90 minutes plus stoppage time (does not include extra time or penalties), then the market resolves to Yes.";
        let rows = parse_markets_response(&json!({"markets":[
            {"ticker":"KXNCAAMSOCCERGAME-26SEP01SACLIU-SAC","status":"active","rules_primary":format!("If Sacred Heart Pioneers wins the {matchup} {limit}")},
            {"ticker":"KXNCAAMSOCCERGAME-26SEP01SACLIU-TIE","status":"active","rules_primary":format!("If Tie is the result of the {matchup} {limit}")},
            {"ticker":"KXNCAAMSOCCERGAME-26SEP01SACLIU-LIU","status":"active","rules_primary":format!("If LIU Sharks wins the {matchup} after penalties, then the market resolves to Yes.")}
        ]}).to_string()).unwrap();
        let pairs = pair_college_markets(Sport::NcaaSoccer, &rows, &[], &games);
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].kalshi_yes_team, "sacred-heart");
        assert_eq!(pairs[1].kalshi_yes_team, "DRAW");
        assert!(pairs.iter().all(|pair| pair.outcome_semantics
            == OutcomeSemantics::RegulationMatchOutcome
            && pair.settlement_semantics == SettlementSemantics::RegulationFirstNinetyMinutes
            && pair.polymarket.is_none()));
    }
}
