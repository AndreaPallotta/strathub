//! College winner discovery uses the scoreboard as the common team and fixture identity.
use crate::{
    game_state::parse_game, GameState, MarketMetadata, OutcomeSemantics, SettlementSemantics,
    Sport, SportsMarketPair,
};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;
use std::collections::BTreeSet;

pub struct CollegeMarketRules {
    pub polymarket_slug: &'static str,
    pub(crate) espn_group: Option<&'static str>,
    game_label: &'static str,
    rules_phrase: &'static str,
    settlement: SettlementSemantics,
}

pub const fn market_rules(league: Sport) -> Option<CollegeMarketRules> {
    match league {
        Sport::NcaaFootball => Some(CollegeMarketRules {
            polymarket_slug: "cfb",
            espn_group: Some("80"),
            game_label: "college football",
            rules_phrase: "overtime is included",
            settlement: SettlementSemantics::GameWinnerIncludingOvertime,
        }),
        Sport::NcaaBasketball => Some(CollegeMarketRules {
            polymarket_slug: "cbb",
            espn_group: Some("50"),
            game_label: "men's college basketball",
            rules_phrase: "overtime is included",
            settlement: SettlementSemantics::GameWinnerIncludingOvertime,
        }),
        _ => None,
    }
}

pub struct CollegeGame {
    state: GameState,
    away_names: BTreeSet<String>,
    home_names: BTreeSet<String>,
}

fn normalize(name: &str) -> String {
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
        let names: BTreeSet<_> = [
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
        (!names.is_empty()).then_some(names)
    };
    Some(CollegeGame {
        state,
        away_names: names("away")?,
        home_names: names("home")?,
    })
}

impl CollegeGame {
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
    let (winner, rest) = description.strip_prefix("If ")?.split_once(" wins the ")?;
    let (first, rest) = rest.split_once(" vs ")?;
    let game_boundary = format!(" {} game originally scheduled for ", rules.game_label);
    let boundary = rest.to_ascii_lowercase().find(&game_boundary)?;
    let second = &rest[..boundary];
    if !rest
        .to_ascii_lowercase()
        .ends_with("then the market resolves to yes.")
    {
        return None;
    }
    Some(Claim {
        date,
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
            if market.status != "active"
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
            Some((market, kickoff, game, first_home, yes, no))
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
            let mut matches =
                candidates
                    .iter()
                    .filter_map(|&(pm, kickoff, game, first_home, yes, no)| {
                        let match_day = eastern_day(kickoff);
                        if match_day.0 != claim.date && match_day.1 != claim.date {
                            return None;
                        }
                        let winner = game.side(claim.winner)?;
                        if game.side(claim.first)? == game.side(claim.second)? {
                            return None;
                        }
                        if games
                            .iter()
                            .filter(|other| {
                                let Some(start) =
                                    DateTime::from_timestamp_millis(other.state.scheduled_start_ms)
                                else {
                                    return false;
                                };
                                let other_day = eastern_day(start);
                                (other_day.0 == claim.date || other_day.1 == claim.date)
                                    && other
                                        .side(claim.first)
                                        .zip(other.side(claim.second))
                                        .is_some_and(|(a, b)| a != b)
                            })
                            .count()
                            != 1
                        {
                            return None;
                        }
                        let state = &game.state;
                        let (yes, no) = if winner == first_home {
                            (yes, no)
                        } else {
                            (no, yes)
                        };
                        Some(SportsMarketPair {
                            sport: league,
                            event_key: format!("espn-{}", state.provider_id),
                            away_team: state.away_team.clone(),
                            home_team: state.home_team.clone(),
                            kickoff_ms: state.scheduled_start_ms,
                            kalshi_market_id: market.market_id.clone(),
                            polymarket_market_id: pm.market_id.clone(),
                            kalshi_yes_team: if winner {
                                state.home_team.clone()
                            } else {
                                state.away_team.clone()
                            },
                            outcome_semantics: OutcomeSemantics::TwoWayMatchWinner,
                            settlement_semantics: rules.settlement,
                            polymarket_yes_token_id: yes.into(),
                            polymarket_no_token_id: no.into(),
                        })
                    });
            let first = matches.next()?;
            matches.next().is_none().then_some(first)
        })
        .collect()
}

fn eastern_day(time: DateTime<Utc>) -> (String, String) {
    let label = |offset| {
        (time - TimeDelta::hours(offset))
            .format("%y%b%d")
            .to_string()
            .to_ascii_uppercase()
    };
    (label(4), label(5))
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
        assert_eq!(paired[0].polymarket_yes_token_id, "1002");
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
        assert_eq!(paired[0].event_key, "espn-game-1");
        assert_eq!(paired[0].kalshi_yes_team, "MIA");
        assert_eq!(paired[0].polymarket_yes_token_id, "1002");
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
