use crate::game_state::Sport;
use crate::types::MarketMetadata;
use serde::{Deserialize, Serialize};
use strathub_core::Venue;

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
    ("JAC", &["jaguars", "jacksonville", "jax"]),
    ("KC", &["chiefs", "kansas city"]),
    ("LAC", &["chargers", "los angeles chargers"]),
    ("LAR", &["rams", "los angeles rams"]),
    ("LV", &["raiders", "las vegas", "lvr"]),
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
    ("WAS", &["commanders", "washington", "wsh"]),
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
    /// The affirmative proposition: a team code, or `DRAW` for an MLS regulation draw.
    pub kalshi_yes_team: String,
    /// Whether the proposition is a two-way winner or regulation-specific market outcome.
    #[serde(default = "default_outcome_semantics")]
    pub outcome_semantics: OutcomeSemantics,
    /// Venue settlement boundary represented by the matched proposition.
    #[serde(default = "default_settlement_semantics")]
    pub settlement_semantics: SettlementSemantics,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub polymarket: Option<PolymarketGameMarket>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolymarketGameMarket {
    pub polymarket_market_id: String,
    pub polymarket_yes_token_id: String,
    pub polymarket_no_token_id: String,
}

impl NflMarketPair {
    pub fn market_id(&self, venue: Venue) -> Option<&str> {
        match venue {
            Venue::Kalshi => Some(&self.kalshi_market_id),
            Venue::Polymarket => self
                .polymarket
                .as_ref()
                .map(|market| market.polymarket_market_id.as_str()),
        }
    }

    pub fn requires_polymarket(&self) -> bool {
        self.polymarket.is_some()
            || !crate::college::market_rules(self.sport)
                .is_some_and(|rules| rules.allow_kalshi_only)
    }

    pub fn venue_markets(&self) -> impl Iterator<Item = (Venue, &str)> {
        [Venue::Kalshi, Venue::Polymarket]
            .into_iter()
            .filter_map(|venue| self.market_id(venue).map(|market| (venue, market)))
    }
}

/// League-neutral name for a listed game with verified venue mappings.
pub type SportsMarketPair = NflMarketPair;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeSemantics {
    TwoWayMatchWinner,
    RegulationMatchOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettlementSemantics {
    GameWinnerIncludingOvertime,
    GameWinnerIncludingExtraInnings,
    OfficialGameWinner,
    GameWinnerIncludingOvertimeAndShootout,
    RegulationFirstNinetyMinutes,
}

fn default_nfl() -> Sport {
    Sport::Nfl
}

fn default_outcome_semantics() -> OutcomeSemantics {
    OutcomeSemantics::TwoWayMatchWinner
}

fn default_settlement_semantics() -> SettlementSemantics {
    SettlementSemantics::GameWinnerIncludingOvertime
}

// Kalshi's ticker codes can differ from the codes used by the scoreboard.
// Accept only exact, league-specific abbreviations inside ticker strings.
fn kalshi_team_code(sport: Sport, raw: &str) -> Option<&'static str> {
    let canonical = match (sport, raw) {
        (Sport::Nba, "WAS") => "WSH",
        (Sport::Nhl, "TB") => "TBL",
        (Sport::Nhl, "LA") => "LAK",
        (Sport::Nhl, "SJ") => "SJS",
        (Sport::Nhl, "NJ") => "NJD",
        _ => raw,
    };
    team_aliases(sport)
        .iter()
        .find_map(|&(code, _)| (code == canonical).then_some(code))
}

fn kalshi_event_teams(market_id: &str, sport: Sport) -> Option<(String, String, String, String)> {
    let rest = market_id.strip_prefix(&format!("{}-", sport.kalshi_game_series()))?;
    let (event, selected) = rest.rsplit_once('-')?;
    let date = event.get(..7)?;
    let team_codes = event.get(7..)?;
    let mut splits = team_codes.char_indices().skip(1).filter_map(|(index, _)| {
        let (a, h) = team_codes.split_at(index);
        Some((
            a,
            h,
            kalshi_team_code(sport, a)?,
            kalshi_team_code(sport, h)?,
        ))
    });
    let (a, h, away, home) = splits.next()?;
    if splits.next().is_some() || away == home {
        return None;
    }
    let selected = if sport == Sport::Mls && matches!(selected, "TIE" | "DRAW" | "X") {
        "DRAW"
    } else if selected == a {
        away
    } else if selected == h {
        home
    } else {
        return None;
    };
    Some((date.into(), away.into(), home.into(), selected.into()))
}

pub(crate) fn team_aliases(sport: Sport) -> &'static [(&'static str, &'static [&'static str])] {
    match sport {
        Sport::NcaaSoccer => &[],
        Sport::NcaaFootball
        | Sport::NcaaBasketball
        | Sport::NcaaWomensBasketball
        | Sport::NcaaBaseball
        | Sport::NcaaHockey => &[],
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
            ("GSW", &["warriors", "golden state", "gs"]),
            ("HOU", &["rockets", "houston"]),
            ("IND", &["pacers", "indiana"]),
            ("LAC", &["clippers", "la clippers"]),
            ("LAL", &["lakers", "la lakers"]),
            ("MEM", &["grizzlies", "memphis"]),
            ("MIA", &["heat", "miami"]),
            ("MIL", &["bucks", "milwaukee"]),
            ("MIN", &["timberwolves", "minnesota"]),
            ("NOP", &["pelicans", "new orleans", "no"]),
            ("NYK", &["knicks", "new york knicks", "ny"]),
            ("OKC", &["thunder", "oklahoma city"]),
            ("ORL", &["magic", "orlando"]),
            ("PHI", &["76ers", "philadelphia"]),
            ("PHX", &["suns", "phoenix"]),
            ("POR", &["trail blazers", "portland"]),
            ("SAC", &["kings", "sacramento"]),
            ("SAS", &["spurs", "san antonio", "sa"]),
            ("TOR", &["raptors", "toronto"]),
            ("UTA", &["jazz", "utah"]),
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
            ("LAK", &["kings", "los angeles kings", "la"]),
            ("MIN", &["wild", "minnesota"]),
            ("MTL", &["canadiens", "montreal"]),
            ("NSH", &["predators", "nashville"]),
            ("NJD", &["devils", "new jersey", "nj"]),
            ("NYI", &["islanders", "new york islanders"]),
            ("NYR", &["rangers", "new york rangers"]),
            ("OTT", &["senators", "ottawa"]),
            ("PHI", &["flyers", "philadelphia"]),
            ("PIT", &["penguins", "pittsburgh"]),
            ("SEA", &["kraken", "seattle"]),
            ("SJS", &["sharks", "san jose", "sj"]),
            ("STL", &["blues", "st louis"]),
            ("TBL", &["lightning", "tampa bay", "tb"]),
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

pub(crate) fn label_team(label: &str, sport: Sport) -> Option<&'static str> {
    let label = label.to_ascii_lowercase();
    team_aliases(sport).iter().find_map(|(code, aliases)| {
        (label == code.to_ascii_lowercase()
            || aliases.iter().any(|alias| {
                label == *alias
                    || label.starts_with(&format!("{alias} "))
                    || label.ends_with(&format!(" {alias}"))
            }))
        .then_some(*code)
    })
}

fn title_has_team(title: &str, team: &str, sport: Sport) -> bool {
    let Some((_, aliases)) = team_aliases(sport).iter().find(|(code, _)| *code == team) else {
        return false;
    };
    let words: Vec<_> = title
        .to_ascii_lowercase()
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect();
    aliases.iter().any(|alias| {
        let phrase: Vec<_> = alias.split_whitespace().collect();
        words.windows(phrase.len()).any(|candidate| {
            candidate
                .iter()
                .map(String::as_str)
                .eq(phrase.iter().copied())
        })
    })
}

fn polymarket_mls_outcome(market: &MarketMetadata, away: &str, home: &str) -> Option<String> {
    if market.outcome_labels.len() != 2
        || !market.description.as_deref().is_some_and(|description| {
            description
                .to_ascii_lowercase()
                .contains("first 90 minutes")
        })
    {
        return None;
    }
    let event = market.event_title.as_deref()?;
    if !title_has_team(event, away, Sport::Mls) || !title_has_team(event, home, Sport::Mls) {
        return None;
    }
    let proposition = market.group_item_title.as_deref()?;
    if proposition.to_ascii_lowercase().starts_with("draw") {
        return Some("DRAW".to_string());
    }
    label_team(proposition, Sport::Mls).map(str::to_string)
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

/// Pairs active game-winner contracts using league-specific proposition semantics.
/// MLS markets are accepted only as explicit regulation (first 90 minutes) propositions.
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
                let (yes_token, no_token) = if sport == Sport::Mls {
                    if polymarket_mls_outcome(pm, &away, &home)? != selected {
                        return None;
                    }
                    (pm.yes_token_id.clone()?, pm.no_token_id.clone()?)
                } else {
                    let (first_team, second_team) = polymarket_team_tokens(pm, sport)?;
                    let teams_match = (first_team == away && second_team == home)
                        || (first_team == home && second_team == away);
                    if !teams_match {
                        return None;
                    }
                    if first_team == selected {
                        (pm.yes_token_id.clone()?, pm.no_token_id.clone()?)
                    } else {
                        (pm.no_token_id.clone()?, pm.yes_token_id.clone()?)
                    }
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
            kalshi_yes_team: selected,
            outcome_semantics: if sport == Sport::Mls {
                OutcomeSemantics::RegulationMatchOutcome
            } else {
                OutcomeSemantics::TwoWayMatchWinner
            },
            settlement_semantics: match sport {
                Sport::Nfl | Sport::Nba | Sport::NcaaFootball | Sport::NcaaBasketball => {
                    SettlementSemantics::GameWinnerIncludingOvertime
                }
                Sport::NcaaBaseball => SettlementSemantics::GameWinnerIncludingExtraInnings,
                Sport::NcaaHockey | Sport::NcaaWomensBasketball => {
                    SettlementSemantics::OfficialGameWinner
                }
                Sport::Nhl => SettlementSemantics::GameWinnerIncludingOvertimeAndShootout,
                Sport::Mls | Sport::NcaaSoccer => SettlementSemantics::RegulationFirstNinetyMinutes,
            },
            polymarket: Some(PolymarketGameMarket {
                polymarket_market_id: pm.market_id.clone(),
                polymarket_yes_token_id: yes_token.clone(),
                polymarket_no_token_id: no_token.clone(),
            }),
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
            event_title: None,
            group_item_title: None,
            description: None,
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
            event_title: None,
            group_item_title: None,
            description: None,
            status: "active".into(),
            yes_token_id: Some("yes-home".into()),
            no_token_id: Some("no-home".into()),
            outcome_labels: outcomes.into_iter().map(str::to_owned).collect(),
            game_start_ms: Some(1_797_854_400_000), // 2026-12-21 12:00 UTC
            close_time_ms: None,
            settled_outcome: Some(Outcome::Yes),
        }
    }

    fn mls_proposition(id: &str, group_item_title: &str) -> MarketMetadata {
        MarketMetadata {
            venue: Venue::Polymarket,
            market_id: id.into(),
            title: group_item_title.into(),
            event_title: Some("Austin FC vs. Minnesota United FC".into()),
            group_item_title: Some(group_item_title.into()),
            description: Some("This market covers the first 90 minutes of regulation time.".into()),
            status: "active".into(),
            yes_token_id: Some(format!("{id}-yes")),
            no_token_id: Some(format!("{id}-no")),
            outcome_labels: vec!["Yes".into(), "No".into()],
            game_start_ms: Some(1_771_707_600_000), // 2026-02-21 21:00 UTC
            close_time_ms: None,
            settled_outcome: None,
        }
    }

    #[test]
    fn joins_exact_kalshi_abbreviations_to_the_correct_league_and_token() {
        for (sport, ticker, away, home, code) in [
            (
                Sport::Nba,
                "KXNBAGAME-26DEC21WASTOR-WAS",
                "Washington Wizards",
                "Toronto Raptors",
                "WSH",
            ),
            (
                Sport::Nhl,
                "KXNHLGAME-26DEC21TORLA-LA",
                "Toronto Maple Leafs",
                "Los Angeles Kings",
                "LAK",
            ),
            (
                Sport::Nhl,
                "KXNHLGAME-26DEC21MTLTB-TB",
                "Montreal Canadiens",
                "Tampa Bay Lightning",
                "TBL",
            ),
            (
                Sport::Nhl,
                "KXNHLGAME-26DEC21PHISJ-SJ",
                "Philadelphia Flyers",
                "San Jose Sharks",
                "SJS",
            ),
            (
                Sport::Nhl,
                "KXNHLGAME-26DEC21NJANA-NJ",
                "New Jersey Devils",
                "Anaheim Ducks",
                "NJD",
            ),
        ] {
            let market = polymarket("g", away, home, vec![home, away]);
            let pairs = pair_sports_markets(sport, &[kalshi(ticker)], &[market]);
            assert_eq!(pairs.len(), 1, "{ticker}");
            let game = &pairs[0];
            assert_eq!(game.kalshi_yes_team, code);
            assert_eq!(game.kalshi_market_id, ticker);
            let token = if game.home_team == code {
                "yes-home"
            } else {
                "no-home"
            };
            assert_eq!(
                game.polymarket.as_ref().unwrap().polymarket_yes_token_id,
                token
            );
        }
        assert!(kalshi_event_teams("KXNHLGAME-26DEC21TORLA-LAK", Sport::Nhl).is_none());
        assert!(kalshi_event_teams("KXNBAGAME-26DEC21TORLA-LA", Sport::Nba).is_none());
        assert!(kalshi_event_teams("KXNHLGAME-26DEC21WASTOR-WAS", Sport::Nhl).is_none());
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
            assert_eq!(
                pairs[0]
                    .polymarket
                    .as_ref()
                    .unwrap()
                    .polymarket_yes_token_id,
                "yes-home"
            );
            assert_eq!(
                pairs[0].outcome_semantics,
                OutcomeSemantics::TwoWayMatchWinner
            );
            let expected_settlement = match sport {
                Sport::Nfl | Sport::Nba | Sport::NcaaFootball | Sport::NcaaBasketball => {
                    SettlementSemantics::GameWinnerIncludingOvertime
                }
                Sport::NcaaBaseball => SettlementSemantics::GameWinnerIncludingExtraInnings,
                Sport::NcaaHockey | Sport::NcaaWomensBasketball => {
                    SettlementSemantics::OfficialGameWinner
                }
                Sport::Nhl => SettlementSemantics::GameWinnerIncludingOvertimeAndShootout,
                Sport::Mls | Sport::NcaaSoccer => unreachable!(),
            };
            assert_eq!(pairs[0].settlement_semantics, expected_settlement);
        }
    }

    #[test]
    fn rejects_legacy_three_outcome_soccer_labels_without_explicit_proposition_metadata() {
        let kalshi = vec![kalshi("KXMLSGAME-26FEB21ATXMIN-ATX")];
        let poly = vec![polymarket(
            "game-1",
            "Austin FC",
            "Minnesota United",
            vec!["Austin FC", "Atlanta United", "Draw"],
        )];
        assert!(pair_sports_markets(Sport::Mls, &kalshi, &poly).is_empty());
    }

    #[test]
    fn matches_mls_yes_no_propositions_to_team_and_draw_regulation_markets() {
        let kalshi = vec![
            kalshi("KXMLSGAME-26FEB21ATXMIN-ATX"),
            kalshi("KXMLSGAME-26FEB21ATXMIN-MIN"),
            kalshi("KXMLSGAME-26FEB21ATXMIN-TIE"),
        ];
        let poly = vec![
            mls_proposition("atx-win", "Austin FC"),
            mls_proposition("draw", "Draw (Austin FC vs. Minnesota United FC)"),
            mls_proposition("min-win", "Minnesota United FC"),
        ];
        let pairs = pair_sports_markets(Sport::Mls, &kalshi, &poly);
        assert_eq!(pairs.len(), 3);
        for pair in &pairs {
            assert_eq!(pair.sport, Sport::Mls);
            assert_eq!(pair.event_key, "26FEB21-ATX-MIN");
            assert_eq!(
                pair.outcome_semantics,
                OutcomeSemantics::RegulationMatchOutcome
            );
            assert_eq!(
                pair.settlement_semantics,
                SettlementSemantics::RegulationFirstNinetyMinutes
            );
            assert_eq!(
                pair.polymarket.as_ref().unwrap().polymarket_yes_token_id,
                format!(
                    "{}-yes",
                    pair.polymarket.as_ref().unwrap().polymarket_market_id
                )
            );
        }
        let draw = pairs
            .iter()
            .find(|pair| pair.kalshi_yes_team == "DRAW")
            .unwrap();
        assert_eq!(
            draw.polymarket.as_ref().unwrap().polymarket_market_id,
            "draw"
        );
        assert_eq!(
            draw.polymarket.as_ref().unwrap().polymarket_no_token_id,
            "draw-no"
        );
    }

    #[test]
    fn rejects_mls_propositions_without_verified_regulation_rules_or_event_match() {
        let kalshi = vec![kalshi("KXMLSGAME-26FEB21ATXMIN-ATX")];
        let mut wrong_rules = mls_proposition("atx-win", "Austin FC");
        wrong_rules.description = Some("Includes extra time and penalties".into());
        assert!(pair_sports_markets(Sport::Mls, &kalshi, &[wrong_rules]).is_empty());

        let mut wrong_game = mls_proposition("atx-win", "Austin FC");
        wrong_game.event_title = Some("Austin FC vs. Atlanta United".into());
        assert!(pair_sports_markets(Sport::Mls, &kalshi, &[wrong_game]).is_empty());
    }
}
