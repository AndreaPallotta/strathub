use crate::game_state::Sport;
use crate::types::MarketMetadata;
use serde::{Deserialize, Serialize};

const NFL_TEAMS: &[(&str, &[&str])] = &[
    ("ARI", &["cardinals", "arizona"]),
    ("ATL", &["falcons", "atlanta"]),
    ("BAL", &["ravens", "baltimore"]),
    ("BUF", &["bills", "buffalo"]),
    ("CAR", &["panthers", "carolina"]),
    ("CHI", &["bears", "chicago"]),
    ("CIN", &["bengals", "cincinnati"]),
    ("CLE", &["browns", "cleveland"]),
    ("DAL", &["cowboys", "dallas"]),
    ("DEN", &["broncos", "denver"]),
    ("DET", &["lions", "detroit"]),
    ("GB", &["packers", "green bay"]),
    ("HOU", &["texans", "houston"]),
    ("IND", &["colts", "indianapolis"]),
    ("JAC", &["jaguars", "jacksonville"]),
    ("KC", &["chiefs", "kansas city"]),
    ("LAC", &["chargers", "los angeles chargers"]),
    ("LAR", &["rams", "los angeles rams"]),
    ("LV", &["raiders", "las vegas"]),
    ("MIA", &["dolphins", "miami"]),
    ("MIN", &["vikings", "minnesota"]),
    ("NE", &["patriots", "new england"]),
    ("NO", &["saints", "new orleans"]),
    ("NYG", &["giants", "new york g"]),
    ("NYJ", &["jets", "new york j"]),
    ("PHI", &["eagles", "philadelphia"]),
    ("PIT", &["steelers", "pittsburgh"]),
    ("SEA", &["seahawks", "seattle"]),
    ("SF", &["49ers", "san francisco"]),
    ("TB", &["buccaneers", "tampa bay"]),
    ("TEN", &["titans", "tennessee"]),
    ("WAS", &["commanders", "washington"]),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NflMarketPair {
    #[serde(default = "default_nfl")]
    pub sport: Sport,
    pub event_key: String,
    pub away_team: String,
    pub home_team: String,
    pub kickoff_ms: i64,
    pub kalshi_market_id: String,
    pub polymarket_market_id: String,
    pub kalshi_yes_team: String,
    /// The YES outcome is the selected team's match winner proposition.
    #[serde(default = "default_outcome_semantics")]
    pub outcome_semantics: OutcomeSemantics,
    /// Token IDs are normalized to the Kalshi YES proposition and its complement.
    pub polymarket_yes_token_id: String,
    pub polymarket_no_token_id: String,
}

/// League-neutral name for the normalized two-venue game market mapping.
pub type SportsMarketPair = NflMarketPair;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeSemantics {
    TwoWayMatchWinner,
}

fn default_nfl() -> Sport {
    Sport::Nfl
}

fn default_outcome_semantics() -> OutcomeSemantics {
    OutcomeSemantics::TwoWayMatchWinner
}

fn kalshi_event_teams(market_id: &str, sport: Sport) -> Option<(String, String, String, String)> {
    let rest = market_id.strip_prefix(&format!("{}-", sport.kalshi_game_series()))?;
    let (event, selected) = rest.rsplit_once('-')?;
    let date = event.get(..7)?;
    let team_codes = event.get(7..)?;
    let aliases = team_aliases(sport);
    let (away, home) = aliases.iter().find_map(|(away, _)| {
        let home = team_codes.strip_prefix(away)?;
        aliases
            .iter()
            .any(|(code, _)| *code == home)
            .then_some((*away, home))
    })?;
    if away == home || ![away, home].contains(&selected) {
        return None;
    }
    Some((date.into(), away.into(), home.into(), selected.into()))
}

fn team_aliases(sport: Sport) -> &'static [(&'static str, &'static [&'static str])] {
    match sport {
        Sport::Nfl => NFL_TEAMS,
        Sport::Nba => &[
            ("ATL", &["hawks", "atlanta"]),
            ("BOS", &["celtics", "boston"]),
            ("BKN", &["nets", "brooklyn"]),
            ("CHA", &["hornets", "charlotte"]),
            ("CHI", &["bulls", "chicago"]),
            ("CLE", &["cavaliers", "cleveland"]),
            ("DAL", &["mavericks", "dallas"]),
            ("DEN", &["nuggets", "denver"]),
            ("DET", &["pistons", "detroit"]),
            ("GS", &["warriors", "golden state"]),
            ("HOU", &["rockets", "houston"]),
            ("IND", &["pacers", "indiana"]),
            ("LAC", &["clippers", "la clippers"]),
            ("LAL", &["lakers", "la lakers"]),
            ("MEM", &["grizzlies", "memphis"]),
            ("MIA", &["heat", "miami"]),
            ("MIL", &["bucks", "milwaukee"]),
            ("MIN", &["timberwolves", "minnesota"]),
            ("NO", &["pelicans", "new orleans"]),
            ("NY", &["knicks", "new york knicks"]),
            ("OKC", &["thunder", "oklahoma city"]),
            ("ORL", &["magic", "orlando"]),
            ("PHI", &["76ers", "philadelphia"]),
            ("PHX", &["suns", "phoenix"]),
            ("POR", &["trail blazers", "portland"]),
            ("SAC", &["kings", "sacramento"]),
            ("SA", &["spurs", "san antonio"]),
            ("TOR", &["raptors", "toronto"]),
            ("UTAH", &["jazz", "utah"]),
            ("WSH", &["wizards", "washington"]),
        ],
        Sport::Nhl => &[
            ("ANA", &["ducks", "anaheim"]),
            ("BOS", &["bruins", "boston"]),
            ("BUF", &["sabres", "buffalo"]),
            ("CAR", &["hurricanes", "carolina"]),
            ("CGY", &["flames", "calgary"]),
            ("CHI", &["blackhawks", "chicago"]),
            ("COL", &["avalanche", "colorado"]),
            ("CBJ", &["blue jackets", "columbus"]),
            ("DAL", &["stars", "dallas"]),
            ("DET", &["red wings", "detroit"]),
            ("EDM", &["oilers", "edmonton"]),
            ("FLA", &["panthers", "florida"]),
            ("LA", &["kings", "los angeles kings"]),
            ("MIN", &["wild", "minnesota"]),
            ("MTL", &["canadiens", "montreal"]),
            ("NSH", &["predators", "nashville"]),
            ("NJ", &["devils", "new jersey"]),
            ("NYI", &["islanders", "new york islanders"]),
            ("NYR", &["rangers", "new york rangers"]),
            ("OTT", &["senators", "ottawa"]),
            ("PHI", &["flyers", "philadelphia"]),
            ("PIT", &["penguins", "pittsburgh"]),
            ("SEA", &["kraken", "seattle"]),
            ("SJ", &["sharks", "san jose"]),
            ("STL", &["blues", "st louis"]),
            ("TB", &["lightning", "tampa bay"]),
            ("TOR", &["maple leafs", "toronto"]),
            ("UTA", &["mammoth", "utah"]),
            ("VAN", &["canucks", "vancouver"]),
            ("VGK", &["golden knights", "vegas"]),
            ("WSH", &["capitals", "washington"]),
            ("WPG", &["jets", "winnipeg"]),
        ],
        Sport::Mls => &[
            ("ATL", &["atlanta united", "atlanta"]),
            ("ATX", &["austin fc", "austin"]),
            ("CHI", &["chicago fire", "chicago"]),
            ("CLT", &["charlotte fc", "charlotte"]),
            ("CLB", &["columbus crew", "columbus"]),
            ("COL", &["colorado rapids", "colorado"]),
            ("DC", &["dc united", "washington"]),
            ("DAL", &["fc dallas", "dallas"]),
            ("CIN", &["fc cincinnati", "cincinnati"]),
            ("HOU", &["houston dynamo", "houston"]),
            ("MIA", &["inter miami", "miami"]),
            ("LA", &["la galaxy", "galaxy"]),
            ("LAFC", &["los angeles fc"]),
            ("MIN", &["minnesota united", "minnesota"]),
            ("MTL", &["cf montreal", "montreal"]),
            ("NSH", &["nashville sc", "nashville"]),
            ("NE", &["new england revolution"]),
            ("NYC", &["new york city fc"]),
            ("NY", &["new york red bulls"]),
            ("ORL", &["orlando city", "orlando"]),
            ("PHI", &["philadelphia union", "philadelphia"]),
            ("POR", &["portland timbers", "portland"]),
            ("RSL", &["real salt lake"]),
            ("SJ", &["san jose earthquakes", "san jose"]),
            ("SEA", &["seattle sounders", "seattle"]),
            ("SKC", &["sporting kansas city"]),
            ("STL", &["st louis city", "st. louis city"]),
            ("TOR", &["toronto fc", "toronto"]),
            ("VAN", &["vancouver whitecaps", "vancouver"]),
        ],
    }
}

fn label_team(label: &str, sport: Sport) -> Option<&'static str> {
    let label = label.to_ascii_lowercase();
    team_aliases(sport).iter().find_map(|(code, aliases)| {
        (label == code.to_ascii_lowercase()
            || aliases
                .iter()
                .any(|alias| label == *alias || label.ends_with(&format!(" {alias}"))))
        .then_some(*code)
    })
}

fn polymarket_team_tokens(market: &MarketMetadata, sport: Sport) -> Option<(String, String)> {
    let labels = &market.outcome_labels;
    if labels.len() != 2 {
        return None;
    }
    let first_team = label_team(&labels[0], sport)?;
    let second_team = label_team(&labels[1], sport)?;
    if first_team == second_team {
        return None;
    }
    Some((first_team.to_string(), second_team.to_string()))
}

/// Pairs active Kalshi NFL winner contracts with an exact two-outcome Polymarket game.
/// Ambiguous and non-game markets are omitted rather than guessed.
pub fn pair_nfl_markets(
    kalshi: &[MarketMetadata],
    polymarket: &[MarketMetadata],
) -> Vec<NflMarketPair> {
    pair_sports_markets(Sport::Nfl, kalshi, polymarket)
}

/// Pairs active two-way game-winner contracts for the requested league.
/// Three-way markets (including soccer markets with a draw outcome) are rejected.
pub fn pair_sports_markets(
    sport: Sport,
    kalshi: &[MarketMetadata],
    polymarket: &[MarketMetadata],
) -> Vec<NflMarketPair> {
    let mut out = Vec::new();
    for km in kalshi
        .iter()
        .filter(|m| m.status == "active" || m.status == "open")
    {
        let Some((date, away, home, selected)) = kalshi_event_teams(&km.market_id, sport) else {
            continue;
        };
        let matches: Vec<_> = polymarket
            .iter()
            .filter(|pm| pm.status == "active")
            .filter_map(|pm| {
                let kickoff_ms = pm.game_start_ms?;
                let kickoff = chrono::DateTime::from_timestamp_millis(kickoff_ms)?;
                // Kalshi encodes the game date in Eastern time. NFL kickoff times
                // are outside the midnight hour where the two offsets disagree.
                if [4, 5].into_iter().any(|hours| {
                    (kickoff - chrono::TimeDelta::hours(hours))
                        .format("%y%b%d")
                        .to_string()
                        .to_ascii_uppercase()
                        != date
                }) {
                    return None;
                }
                let (first_team, second_team) = polymarket_team_tokens(pm, sport)?;
                let teams_match = (first_team == away && second_team == home)
                    || (first_team == home && second_team == away);
                if !teams_match {
                    return None;
                }
                let yes_token = if first_team == selected {
                    pm.yes_token_id.clone()?
                } else {
                    pm.no_token_id.clone()?
                };
                let no_token = if first_team == selected {
                    pm.no_token_id.clone()?
                } else {
                    pm.yes_token_id.clone()?
                };
                (yes_token != no_token).then_some((pm, kickoff_ms, yes_token, no_token))
            })
            .collect();
        if matches.len() != 1 {
            continue;
        }
        let (pm, kickoff_ms, yes_token, no_token) = &matches[0];
        out.push(NflMarketPair {
            sport,
            event_key: format!("{date}-{away}-{home}"),
            kickoff_ms: *kickoff_ms,
            away_team: away,
            home_team: home,
            kalshi_market_id: km.market_id.clone(),
            polymarket_market_id: pm.market_id.clone(),
            kalshi_yes_team: selected,
            outcome_semantics: OutcomeSemantics::TwoWayMatchWinner,
            polymarket_yes_token_id: yes_token.clone(),
            polymarket_no_token_id: no_token.clone(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use strathub_core::{Outcome, Venue};

    fn kalshi(id: &str) -> MarketMetadata {
        MarketMetadata {
            venue: Venue::Kalshi,
            market_id: id.into(),
            title: id.into(),
            status: "open".into(),
            yes_token_id: None,
            no_token_id: None,
            outcome_labels: Vec::new(),
            game_start_ms: None,
            close_time_ms: None,
            settled_outcome: None,
        }
    }

    fn polymarket(id: &str, away: &str, home: &str, outcomes: Vec<&str>) -> MarketMetadata {
        MarketMetadata {
            venue: Venue::Polymarket,
            market_id: id.into(),
            title: format!("{away} vs {home}"),
            status: "active".into(),
            yes_token_id: Some("yes-home".into()),
            no_token_id: Some("no-home".into()),
            outcome_labels: outcomes.into_iter().map(str::to_owned).collect(),
            game_start_ms: Some(1_797_854_400_000), // 2026-12-21 12:00 UTC
            close_time_ms: None,
            settled_outcome: Some(Outcome::Yes),
        }
    }

    #[test]
    fn pairs_two_way_winner_fixtures_for_each_supported_sport() {
        let cases = [
            (
                Sport::Nfl,
                "KXNFLGAME-26DEC21KCNE-KC",
                "Kansas City Chiefs",
                "New England Patriots",
                "KC",
                "NE",
            ),
            (
                Sport::Nba,
                "KXNBAGAME-26DEC21LALPHX-LAL",
                "Los Angeles Lakers",
                "Phoenix Suns",
                "LAL",
                "PHX",
            ),
            (
                Sport::Nhl,
                "KXNHLGAME-26DEC21BOSSEA-BOS",
                "Boston Bruins",
                "Seattle Kraken",
                "BOS",
                "SEA",
            ),
            (
                Sport::Mls,
                "KXMLSGAME-26DEC21ATXATL-ATX",
                "Austin FC",
                "Atlanta United",
                "ATX",
                "ATL",
            ),
        ];
        for (sport, ticker, away_name, home_name, away_code, home_code) in cases {
            let kalshi = vec![kalshi(ticker)];
            let poly = vec![polymarket(
                "game-1",
                away_name,
                home_name,
                vec![away_name, home_name],
            )];
            let pairs = pair_sports_markets(sport, &kalshi, &poly);
            assert_eq!(pairs.len(), 1, "{sport:?}");
            assert_eq!(pairs[0].sport, sport);
            assert_eq!(pairs[0].away_team, away_code);
            assert_eq!(pairs[0].home_team, home_code);
            assert_eq!(pairs[0].kalshi_yes_team, away_code);
            assert_eq!(pairs[0].polymarket_yes_token_id, "yes-home");
            assert_eq!(
                pairs[0].outcome_semantics,
                OutcomeSemantics::TwoWayMatchWinner
            );
        }
    }

    #[test]
    fn rejects_three_way_soccer_markets_with_draw_outcome() {
        let kalshi = vec![kalshi("KXMLSGAME-26DEC21ATXATL-ATL")];
        let poly = vec![polymarket(
            "game-1",
            "Austin FC",
            "Atlanta United",
            vec!["Austin FC", "Atlanta United", "Draw"],
        )];
        assert!(pair_sports_markets(Sport::Mls, &kalshi, &poly).is_empty());
    }
}
