//! College winner discovery uses the scoreboard as the common team and fixture identity.
use crate::nfl_discovery::PolymarketGameMarket;
use crate::{
    game_state::parse_game, GameState, MarketMetadata, OutcomeSemantics, SettlementSemantics,
    Sport, SportsMarketPair,
};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;
use std::collections::BTreeSet;

pub struct CollegeMarketRules {
    pub polymarket_slug: Option<&'static str>,
    pub allow_kalshi_only: bool,
    pub(crate) espn_group: Option<&'static str>,
    game_label: &'static str,
    rules_phrase: &'static str,
    settlement: SettlementSemantics,
}

pub const fn market_rules(league: Sport) -> Option<CollegeMarketRules> {
    match league {
        Sport::NcaaFootball => Some(CollegeMarketRules {
            polymarket_slug: Some("cfb"),
            espn_group: Some("80"),
            allow_kalshi_only: false,
            game_label: "college football",
            rules_phrase: "overtime is included",
            settlement: SettlementSemantics::GameWinnerIncludingOvertime,
        }),
        Sport::NcaaBasketball => Some(CollegeMarketRules {
            polymarket_slug: Some("cbb"),
            espn_group: Some("50"),
            allow_kalshi_only: true,
            game_label: "men's college basketball",
            rules_phrase: "overtime is included",
            settlement: SettlementSemantics::GameWinnerIncludingOvertime,
        }),
        Sport::NcaaWomensBasketball => Some(CollegeMarketRules {
            // Kalshi and the observed Polymarket series have different postponement and void rules.
            polymarket_slug: None,
            espn_group: Some("50"),
            allow_kalshi_only: true,
            game_label: "women's college basketball",
            rules_phrase: "",
            settlement: SettlementSemantics::OfficialGameWinner,
        }),
        Sport::NcaaBaseball => Some(CollegeMarketRules {
            polymarket_slug: Some("ncaabaseball"),
            espn_group: None,
            allow_kalshi_only: true,
            game_label: "college baseball",
            rules_phrase: "extra innings are included",
            settlement: SettlementSemantics::GameWinnerIncludingExtraInnings,
        }),
        Sport::NcaaHockey => Some(CollegeMarketRules {
            polymarket_slug: Some("ncaahockey"),
            espn_group: None,
            allow_kalshi_only: true,
            game_label: "men's college hockey",
            rules_phrase: "overtime and shootouts are included",
            settlement: SettlementSemantics::OfficialGameWinner,
        }),
        Sport::NcaaSoccer => Some(CollegeMarketRules {
            polymarket_slug: None,
            espn_group: None,
            allow_kalshi_only: true,
            game_label: "professional ncaa mens soccer soccer",
            rules_phrase:
                "after 90 minutes plus stoppage time (does not include extra time or penalties)",
            settlement: SettlementSemantics::RegulationFirstNinetyMinutes,
        }),
        _ => None,
    }
}

pub struct CollegeGame {
    pub(crate) state: GameState,
    pub(crate) away_names: BTreeSet<String>,
    pub(crate) home_names: BTreeSet<String>,
}

pub(crate) fn normalize(name: &str) -> String {
    name.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn parse_college_game(
    event: &Value,
    observed_at_ms: i64,
    league: Sport,
) -> Option<CollegeGame> {
    let state = parse_game(event, observed_at_ms, league)?;
    let sides = event["competitions"].as_array()?.first()?["competitors"].as_array()?;
    let names = |side: &str| {
        let team = &sides
            .iter()
            .find(|entry| entry["homeAway"].as_str() == Some(side))?["team"];
        let mut names: BTreeSet<_> = [
            "abbreviation",
            "location",
            "shortDisplayName",
            "displayName",
        ]
        .into_iter()
        .filter_map(|key| team[key].as_str())
        .map(normalize)
        .filter(|name| !name.is_empty())
        .collect();
        // These markets use names absent from the ESPN scoreboard.
        // Require the school's identity as well as its label. In particular,
        // "Miami (FL)" must never match Miami University in Ohio.
        let alias = match (league, team["id"].as_str(), team["abbreviation"].as_str()) {
            (Sport::NcaaFootball | Sport::NcaaWomensBasketball, Some("213"), Some("PSU"))
                if names.contains("penn state") =>
            {
                Some("Penn St.")
            }
            (Sport::NcaaFootball, Some("2390"), Some("MIA"))
                if names.contains("miami hurricanes") =>
            {
                Some("Miami (FL)")
            }
            (Sport::NcaaBasketball, Some("2908"), Some("UPST"))
                if names.contains("south carolina upstate") =>
            {
                Some("USC Upstate")
            }
            (Sport::NcaaBasketball, Some("328"), Some("USU")) if names.contains("utah state") => {
                Some("Utah St.")
            }
            (Sport::NcaaHockey, Some("2349"), Some("UML")) if names.contains("umass lowell") => {
                Some("Massachusetts Lowell")
            }
            (Sport::NcaaHockey, Some("193"), Some("M-OH")) if names.contains("miami oh") => {
                Some("Miami")
            }
            _ => None,
        };
        if let Some(alias) = alias {
            names.insert(normalize(alias));
        }
        (!names.is_empty()).then_some(names)
    };
    Some(CollegeGame {
        state,
        away_names: names("away")?,
        home_names: names("home")?,
    })
}

impl CollegeGame {
    /// Expose the scoreboard identity without exposing the private matching aliases.
    pub fn state(&self) -> &GameState {
        &self.state
    }

    /// Returns true for the home school and false for the away school.
    fn side(&self, name: &str) -> Option<bool> {
        let name = normalize(name);
        match (
            self.away_names.contains(&name),
            self.home_names.contains(&name),
        ) {
            (true, false) => Some(false),
            (false, true) => Some(true),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
struct Claim<'a> {
    date: &'a str,
    local_minute: Option<u32>,
    winner: &'a str,
    first: &'a str,
    second: &'a str,
}

fn kalshi_claim<'a>(
    id: &'a str,
    description: &'a str,
    league: Sport,
    rules: &CollegeMarketRules,
) -> Option<Claim<'a>> {
    let (series, matchup) = id.split_once('-')?;
    if series != league.kalshi_game_series() {
        return None;
    }
    let date = matchup.get(..7)?;
    let local_minute = if league == Sport::NcaaBaseball {
        matchup.get(7..11).and_then(|time| {
            let hours: u32 = time.get(..2)?.parse().ok()?;
            let minutes: u32 = time.get(2..)?.parse().ok()?;
            (hours < 24 && minutes < 60).then_some(hours * 60 + minutes)
        })
    } else {
        None
    };
    let description_lower = description.to_ascii_lowercase();
    let (winner, rest) = if league == Sport::NcaaSoccer {
        if !description_lower.contains(rules.rules_phrase) {
            return None;
        }
        match description.strip_prefix("If Tie is the result of the ") {
            Some(matchup) => ("DRAW", matchup),
            None => description.strip_prefix("If ")?.split_once(" wins the ")?,
        }
    } else {
        description.strip_prefix("If ")?.split_once(" wins the ")?
    };
    let (first, rest) = rest.split_once(" vs ")?;
    if league == Sport::NcaaSoccer
        && (winner == "DRAW")
            != matchup
                .rsplit_once('-')
                .is_some_and(|(_, outcome)| matches!(outcome, "TIE" | "DRAW"))
    {
        return None;
    }
    let game_boundary = format!(" {} game originally scheduled for ", rules.game_label);
    let boundary = rest.to_ascii_lowercase().find(&game_boundary)?;
    let second = &rest[..boundary];
    if !description_lower.ends_with("then the market resolves to yes.") {
        return None;
    }
    Some(Claim {
        date,
        local_minute,
        winner,
        first,
        second,
    })
}

pub fn pair_college_markets(
    league: Sport,
    kalshi: &[MarketMetadata],
    polymarket: &[MarketMetadata],
    games: &[CollegeGame],
) -> Vec<SportsMarketPair> {
    let Some(rules) = market_rules(league) else {
        return Vec::new();
    };
    let candidates: Vec<_> = polymarket
        .iter()
        .filter_map(|market| {
            if rules.polymarket_slug.is_none()
                || market.status != "active"
                || !market
                    .description
                    .as_deref()?
                    .to_ascii_lowercase()
                    .contains(rules.rules_phrase)
            {
                return None;
            }
            let kickoff = DateTime::from_timestamp_millis(market.game_start_ms?)?;
            let [first, second] = market.outcome_labels.as_slice() else {
                return None;
            };
            let (yes, no) = (
                market.yes_token_id.as_deref()?,
                market.no_token_id.as_deref()?,
            );
            if yes == no {
                return None;
            }
            let mut state = games.iter().filter_map(|game| {
                if game.state.sport != league
                    || game
                        .state
                        .scheduled_start_ms
                        .abs_diff(kickoff.timestamp_millis())
                        > 15 * 60_000
                {
                    return None;
                }
                let first = game.side(first)?;
                (first != game.side(second)?).then_some((game, first))
            });
            let (game, first_home) = state.next()?;
            if state.next().is_some() {
                return None;
            }
            Some((market, game, first_home, yes, no))
        })
        .collect();
    kalshi
        .iter()
        .filter(|market| matches!(market.status.as_str(), "active" | "open"))
        .filter_map(|market| {
            let claim = kalshi_claim(
                &market.market_id,
                market.description.as_deref()?,
                league,
                &rules,
            )?;
            let mut games = games.iter().filter(|game| {
                game.state.sport == league
                    && game
                        .side(claim.first)
                        .zip(game.side(claim.second))
                        .is_some_and(|(a, b)| a != b)
                    && DateTime::from_timestamp_millis(game.state.scheduled_start_ms)
                        .is_some_and(|start| matches_local_time(start, &claim))
            });
            let game = games.next()?;
            let winner = if claim.winner == "DRAW" {
                None
            } else {
                Some(game.side(claim.winner)?)
            };
            if games.next().is_some()
                || !matches!(
                    game.state.status,
                    crate::GameStatus::Scheduled | crate::GameStatus::InProgress
                )
            {
                return None;
            }
            let mut matches = candidates
                .iter()
                .filter(|candidate| candidate.1.state.provider_id == game.state.provider_id);
            let polymarket = match (matches.next(), matches.next()) {
                (Some((pm, _, first_home, yes, no)), None) => {
                    let (yes, no) = if winner? == *first_home {
                        (yes, no)
                    } else {
                        (no, yes)
                    };
                    Some(PolymarketGameMarket {
                        polymarket_market_id: pm.market_id.clone(),
                        polymarket_yes_token_id: (*yes).into(),
                        polymarket_no_token_id: (*no).into(),
                    })
                }
                (None, None) if rules.allow_kalshi_only => None,
                _ => return None,
            };
            let state = &game.state;
            Some(SportsMarketPair {
                sport: league,
                event_key: format!("espn-{}", state.provider_id),
                away_team: state.away_team.clone(),
                home_team: state.home_team.clone(),
                kickoff_ms: state.scheduled_start_ms,
                kalshi_market_id: market.market_id.clone(),
                kalshi_yes_team: match winner {
                    Some(true) => state.home_team.clone(),
                    Some(false) => state.away_team.clone(),
                    None => "DRAW".into(),
                },
                outcome_semantics: if league == Sport::NcaaSoccer {
                    OutcomeSemantics::RegulationMatchOutcome
                } else {
                    OutcomeSemantics::TwoWayMatchWinner
                },
                settlement_semantics: rules.settlement,
                polymarket,
            })
        })
        .collect()
}

fn matches_local_time(time: DateTime<Utc>, claim: &Claim<'_>) -> bool {
    use chrono::Timelike;
    [4, 5].into_iter().any(|offset| {
        let local = time - TimeDelta::hours(offset);
        local
            .format("%y%b%d")
            .to_string()
            .eq_ignore_ascii_case(claim.date)
            && claim
                .local_minute
                .is_none_or(|minutes| (local.hour() * 60 + local.minute()).abs_diff(minutes) <= 15)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse_gamma_markets, parse_markets_response};
    use serde_json::json;

    fn verify_winner_fixture(
        league: Sport,
        ticker: &str,
        claim: &str,
        kickoff: &str,
        teams: [(&str, &str); 2],
        clock: Option<u32>,
        rules: &str,
    ) {
        let [away, home] = teams;
        let event = json!({"id":"fixture","date":kickoff,"competitions":[{
            "status":{"type":{"name":"STATUS_IN_PROGRESS"},"displayClock":"19:30"},
            "competitors":[
                {"homeAway":"away","team":{"abbreviation":away.0,"location":away.1}},
                {"homeAway":"home","team":{"abbreviation":home.0,"location":home.1}}
            ]
        }]});
        let game = parse_college_game(&event, 1, league).unwrap();
        assert_eq!(game.state.clock_seconds, clock);
        let kalshi = parse_markets_response(
            &json!({"markets":[{
                "ticker":ticker,"status":"active","rules_primary":claim
            }]})
            .to_string(),
        )
        .unwrap();
        let poly = parse_gamma_markets(
            &json!([{
                "id":"100","question":"fixture winner","active":true,"gameStartTime":kickoff,
                "outcomes":serde_json::to_string(&[away.1,home.1]).unwrap(),
                "clobTokenIds":"[\"1001\",\"1002\"]",
                "description":rules
            }])
            .to_string(),
        )
        .unwrap();
        let paired = pair_college_markets(league, &kalshi, &poly, &[game]);
        assert_eq!(paired.len(), 1);
        assert_eq!(paired[0].kalshi_yes_team, home.0);
        assert_eq!(
            paired[0]
                .polymarket
                .as_ref()
                .unwrap()
                .polymarket_yes_token_id,
            "1002"
        );
    }

    #[test]
    fn basketball_recognizes_a_mens_game_and_twenty_minute_half() {
        verify_winner_fixture(
            Sport::NcaaBasketball,
            "KXNCAAMBGAME-26DEC21NEOMHOW-HOW",
            "If Howard wins the Omaha vs Howard men's college basketball game originally scheduled for Dec 21, 2026, then the market resolves to Yes.",
            "2026-12-21T20:00:00Z", [("NEOM","Omaha"), ("HOW","Howard")], Some(1170),
            "Overtime is included if played.",
        );
    }

    #[test]
    fn mens_basketball_keeps_kalshi_when_cross_venue_void_rules_differ() {
        let kickoff = "2026-12-29T23:30:00Z";
        let game = parse_college_game(
            &json!({"id":"401916302","date":kickoff,"competitions":[{
                "status":{"type":{"name":"STATUS_SCHEDULED"}},
                "competitors":[
                    {"homeAway":"away","team":{"abbreviation":"RAD","location":"Radford","displayName":"Radford Highlanders"}},
                    {"homeAway":"home","team":{"abbreviation":"MD","location":"Maryland","displayName":"Maryland Terrapins"}}
                ]
            }]}),
            1,
            Sport::NcaaBasketball,
        ).unwrap();
        let kalshi = parse_markets_response(&json!({"markets":[{
            "ticker":"KXNCAAMBGAME-26DEC29RADMD-MD","status":"active","rules_primary":
                "If Maryland wins the Radford vs Maryland men's college basketball game originally scheduled for Dec 29, 2026, then the market resolves to Yes."
        }]}).to_string()).unwrap();
        let poly = parse_gamma_markets(&json!([{
            "id":"9","active":true,"gameStartTime":kickoff,
            "outcomes":"[\"Radford Highlanders\",\"Maryland Terrapins\"]",
            "clobTokenIds":"[\"1001\",\"1002\"]",
            "description":"A cancellation or no official result resolves 50-50. The result will be determined based on the final score including any overtime periods."
        }]).to_string()).unwrap();

        let pairs = pair_college_markets(Sport::NcaaBasketball, &kalshi, &poly, &[game]);
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].kalshi_market_id, "KXNCAAMBGAME-26DEC29RADMD-MD");
        assert_eq!(pairs[0].kalshi_yes_team, "MD");
        assert!(pairs[0].polymarket.is_none());
        assert!(!pairs[0].requires_polymarket());
    }

    #[test]
    fn womens_basketball_matches_the_verified_kalshi_proposition_only() {
        let league = Sport::NcaaWomensBasketball;
        let kickoff = "2026-12-28T19:00:00Z";
        let game = parse_college_game(
            &json!({"id":"401916023","date":kickoff,"competitions":[{
                "status":{"type":{"name":"STATUS_IN_PROGRESS"},"period":1,"displayClock":"9:47"},
                "competitors":[
                    {"homeAway":"away","team":{"abbreviation":"COFC","location":"Charleston"}},
                    {"homeAway":"home","team":{"abbreviation":"VT","location":"Virginia Tech"}}
                ]
            }]}),
            1,
            league,
        )
        .unwrap();
        let kalshi = parse_markets_response(&json!({"markets":[
            {"ticker":"KXNCAAWBGAME-26DEC28COFCVT-VT","status":"active","rules_primary":
                "If Virginia Tech wins the Charleston vs Virginia Tech women's college basketball game originally scheduled for Dec 28, 2026, then the market resolves to Yes."},
            {"ticker":"KXNCAAWBGAME-26DEC28COFCVT-COFC","status":"active","rules_primary":
                "If Charleston wins the Charleston vs Virginia Tech men's college basketball game originally scheduled for Dec 28, 2026, then the market resolves to Yes."}
        ]}).to_string()).unwrap();
        let poly = parse_gamma_markets(&json!([{
            "id":"9","active":true,"gameStartTime":kickoff,"outcomes":"[\"Virginia Tech\",\"Charleston\"]",
            "clobTokenIds":"[\"1001\",\"1002\"]","description":"Official final result, including overtime."
        }]).to_string()).unwrap();
        assert_eq!(game.state.clock_seconds, Some(587));
        let pairs = pair_college_markets(league, &kalshi, &poly, &[game]);
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].kalshi_yes_team, "VT");
        assert_eq!(pairs[0].event_key, "espn-401916023");
        assert_eq!(
            pairs[0].settlement_semantics,
            SettlementSemantics::OfficialGameWinner
        );
        assert!(pairs[0].polymarket.is_none());
    }

    #[test]
    fn hockey_pairs_a_final_winner_and_rejects_a_regulation_only_book() {
        let ticker = "KXNCAAHGAME-26DEC19UAFAUG-UAF";
        let rule = "If Alaska wins the Alaska vs Augustana men's college hockey game originally scheduled for Dec 19, 2026, then the market resolves to Yes.";
        let kickoff = "2026-12-19T20:00:00Z";
        verify_winner_fixture(
            Sport::NcaaHockey,
            ticker,
            rule,
            kickoff,
            [("AUSD", "Augustana"), ("AKFB", "Alaska")],
            Some(1170),
            "Overtime and shootouts are included.",
        );
        let away = json!({"homeAway":"away","team":{"abbreviation":"AKFB","location":"Alaska"}});
        let home = json!({"homeAway":"home","team":{"abbreviation":"AUSD","location":"Augustana"}});
        let game = parse_college_game(
            &json!({"id":"hockey","date":kickoff,"competitions":[{
                "status":{"type":{"name":"STATUS_SCHEDULED"}}, "competitors":[away,home]
            }]}),
            1,
            Sport::NcaaHockey,
        )
        .unwrap();
        let kalshi = parse_markets_response(
            &json!({"markets":[{"ticker":ticker,"status":"active","rules_primary":rule}]})
                .to_string(),
        )
        .unwrap();
        let poly = parse_gamma_markets(&json!([{
            "id":"9","active":true,"gameStartTime":kickoff,"outcomes":"[\"Alaska\",\"Augustana\"]",
            "clobTokenIds":"[\"1001\",\"1002\"]","description":"End of regulation only."
        }]).to_string()).unwrap();
        let pairs = pair_college_markets(Sport::NcaaHockey, &kalshi, &poly, &[game]);
        assert_eq!(pairs.len(), 1);
        assert_eq!(
            pairs[0].settlement_semantics,
            SettlementSemantics::OfficialGameWinner
        );
        assert!(pairs[0].polymarket.is_none());
    }

    #[test]
    fn baseball_matches_the_right_game_of_a_doubleheader_without_a_poly_book() {
        let event = |id, start| {
            json!({
                "id":id, "date":start, "competitions":[{
                    "status":{"type":{"name":"STATUS_SCHEDULED"}},
                    "competitors":[
                        {"homeAway":"away","team":{"abbreviation":"UNC","location":"North Carolina"}},
                        {"homeAway":"home","team":{"abbreviation":"OU","location":"Oklahoma"}}
                    ]
                }]
            })
        };
        let games: Vec<_> = [
            event("early", "2026-06-21T15:30:00Z"),
            event("late", "2026-06-21T18:30:00Z"),
        ]
        .iter()
        .filter_map(|event| parse_college_game(event, 1, Sport::NcaaBaseball))
        .collect();
        let markets = parse_markets_response(&json!({"markets":[{
            "ticker":"KXNCAABBGAME-26JUN211430NCTOKL-OKL", "status":"active",
            "rules_primary":"If Oklahoma wins the North Carolina vs Oklahoma College Baseball game originally scheduled for Jun 21, 2026 at 2:30 PM EDT, then the market resolves to Yes."
        }]}).to_string()).unwrap();
        let result = pair_college_markets(Sport::NcaaBaseball, &markets, &[], &games);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].event_key, "espn-late");
        assert_eq!(result[0].kalshi_yes_team, "OU");
        assert_eq!(
            result[0].settlement_semantics,
            SettlementSemantics::GameWinnerIncludingExtraInnings
        );
        assert!(result[0].polymarket.is_none());
        let encoded = serde_json::to_value(&result[0]).unwrap();
        assert!(encoded.get("polymarket_market_id").is_none());
        assert_eq!(
            serde_json::from_value::<SportsMarketPair>(encoded).unwrap(),
            result[0]
        );
    }

    #[test]
    fn college_aliases_require_the_correct_school_and_sport() {
        let fixture = |id: &str, code: &str, name: &str, league| {
            parse_college_game(&json!({
                "id":"test","date":"2026-12-30T20:00Z",
                "competitions":[{"status":{"type":{"name":"STATUS_IN_PROGRESS"}},
                    "competitors":[
                        {"homeAway":"home","team":{"abbreviation":"UK","location":"Kentucky"}},
                        {"homeAway":"away","team":{"id":id,"abbreviation":code,"displayName":name}}
                    ]}]
            }), 1, league).unwrap()
        };
        let football = Sport::NcaaFootball;
        let penn = fixture("213", "PSU", "Penn State", football);
        assert_eq!(penn.side("Penn St."), Some(false));
        assert_eq!(penn.side("Penn"), None);
        for (sport, id, code, name, alias) in [
            (
                Sport::NcaaWomensBasketball,
                "213",
                "PSU",
                "Penn State",
                "Penn St.",
            ),
            (
                Sport::NcaaBasketball,
                "2908",
                "UPST",
                "South Carolina Upstate",
                "USC Upstate",
            ),
            (
                Sport::NcaaBasketball,
                "328",
                "USU",
                "Utah State",
                "Utah St.",
            ),
            (
                Sport::NcaaHockey,
                "2349",
                "UML",
                "UMass Lowell",
                "Massachusetts Lowell",
            ),
            (Sport::NcaaHockey, "193", "M-OH", "Miami (OH)", "Miami"),
        ] {
            assert_eq!(fixture(id, code, name, sport).side(alias), Some(false));
            for mismatch in [
                fixture("other", code, name, sport),
                fixture(id, "X", name, sport),
                fixture(id, code, "other", sport),
                fixture(id, code, name, Sport::NcaaSoccer),
            ] {
                assert_eq!(mismatch.side(alias), None);
            }
        }
        let miami = fixture("2390", "MIA", "Miami Hurricanes", football);
        assert_eq!(miami.side("Miami (FL)"), Some(false));
        assert_eq!(miami.side("Miami (OH)"), None);
        for other in [
            fixture("other", "MIA", "Miami Hurricanes", football),
            fixture("2390", "MIA", "Miami RedHawks", football),
            fixture("2390", "MIA", "Miami Hurricanes", Sport::NcaaBasketball),
        ] {
            assert_eq!(other.side("Miami (FL)"), None);
        }
    }

    #[test]
    fn football_pairs_only_unambiguous_same_day_winner_rules() {
        let kickoff = "2026-12-30T20:00:00Z";
        let event = |id, date| {
            json!({
                "id":id, "date":date, "competitions":[{
                    "status":{"type":{"name":"STATUS_SCHEDULED"}},
                    "competitors":[
                        {"homeAway":"away","team":{"abbreviation":"MIA","location":"Miami (FL)","displayName":"Miami Hurricanes"}},
                        {"homeAway":"home","team":{"abbreviation":"UTAH","location":"Utah","displayName":"Utah Utes"}}
                    ]
                }]
            })
        };
        let game = parse_college_game(&event("game-1", kickoff), 1, Sport::NcaaFootball).unwrap();
        let another = parse_college_game(
            &event("game-2", "2026-12-30T23:00:00Z"),
            1,
            Sport::NcaaFootball,
        )
        .unwrap();
        let kalshi = parse_markets_response(&json!({"markets":[{
            "ticker":"KXNCAAFGAME-26DEC30MIAUTAH-MIA", "status":"active",
            "rules_primary":"If Miami (FL) wins the Miami (FL) vs Utah college football game originally scheduled for Dec 30, 2026, then the market resolves to Yes."
        }]}).to_string()).unwrap();
        let token_market = |rules| {
            parse_gamma_markets(
                &json!([{
                    "id":"100", "question":"Miami vs Utah", "active":true,
                    "gameStartTime":kickoff, "outcomes":"[\"Utah\",\"Miami Hurricanes\"]",
                    "clobTokenIds":"[\"1001\",\"1002\"]", "description":rules,
                }])
                .to_string(),
            )
            .unwrap()
        };
        let poly = token_market("Overtime is included if played.");
        let paired = pair_college_markets(
            Sport::NcaaFootball,
            &kalshi,
            &poly,
            std::slice::from_ref(&game),
        );
        assert_eq!(paired.len(), 1);
        let legacy = serde_json::to_value(&paired[0]).unwrap();
        assert_eq!(legacy["polymarket_market_id"], "100");
        assert_eq!(
            serde_json::from_value::<SportsMarketPair>(legacy).unwrap(),
            paired[0]
        );
        assert_eq!(paired[0].event_key, "espn-game-1");
        assert_eq!(paired[0].kalshi_yes_team, "MIA");
        assert_eq!(
            paired[0]
                .polymarket
                .as_ref()
                .unwrap()
                .polymarket_yes_token_id,
            "1002"
        );
        assert!(
            pair_college_markets(Sport::NcaaFootball, &kalshi, &poly, &[game, another]).is_empty()
        );
        let game = parse_college_game(&event("game-1", kickoff), 1, Sport::NcaaFootball).unwrap();
        let regulation = token_market("Regulation only.");
        assert!(
            pair_college_markets(Sport::NcaaFootball, &kalshi, &regulation, &[game]).is_empty()
        );
    }
}
