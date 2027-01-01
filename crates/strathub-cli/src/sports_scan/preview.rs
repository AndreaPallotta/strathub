use super::{
    check_quotes, discover, quote_problem, stagger, Discovery, ScanRow, LISTING_PAGE, MIN_DEPTH,
    SCAN_TIMEOUT,
};
use crate::{parse_league, rolling_games, CliSport, ShadowMode, ShadowSelection};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use strathub_feeds::{GameState, KalshiClient, PolymarketClient, Sport, SportsMarketPair};

#[derive(Debug, clap::Args)]
pub(crate) struct Options {
    /// Select sports as in shadow --mode all-paper. Defaults to all supported sports.
    #[arg(long, value_enum, value_delimiter = ',')]
    sports: Vec<CliSport>,
    /// Only include these leagues.
    #[arg(long, value_parser = parse_league, value_delimiter = ',')]
    leagues: Vec<Sport>,
    /// Cap subscriptions across leagues as in a fresh shadow run.
    #[arg(long, default_value_t = 6, value_parser = clap::value_parser!(u8).range(1..=16))]
    max_games: u8,
    /// Also show verified upcoming fixtures without fetching their order books.
    #[arg(long, default_value_t = 12, value_parser = clap::value_parser!(u8).range(1..=24))]
    lookahead_hours: u8,
    #[arg(long)]
    json: bool,
}

#[derive(Serialize)]
struct Snapshot {
    as_of: DateTime<Utc>,
    lookahead_hours: u8,
    max_games: u8,
    complete: bool,
    selected: Vec<SportsMarketPair>,
    leagues: BTreeMap<&'static str, League>,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum League {
    Unavailable {
        error: String,
    },
    Scanned {
        kalshi_listings: usize,
        polymarket_listings: Option<usize>,
        checked: Vec<Checked>,
        upcoming: Vec<Upcoming>,
        unmatched_college_games: Vec<GameState>,
    },
}

#[derive(Serialize)]
struct Checked {
    #[serde(flatten)]
    row: ScanRow,
    problems: BTreeMap<&'static str, &'static str>,
}

#[derive(Serialize)]
struct Upcoming {
    #[serde(flatten)]
    pair: SportsMarketPair,
    window_opens_at: DateTime<Utc>,
}

const LEGS: [&str; 3] = ["kalshi_yes", "polymarket_yes", "polymarket_no"];

impl From<ScanRow> for Checked {
    fn from(row: ScanRow) -> Self {
        let count = if row.pair.polymarket.is_some() { 3 } else { 1 };
        let problems = LEGS
            .iter()
            .take(count)
            .enumerate()
            .filter_map(|(i, &leg)| {
                if row.failed_requests[i] {
                    Some((leg, "request_failed"))
                } else {
                    quote_problem(row.quotes[i].as_ref(), MIN_DEPTH).map(|problem| (leg, problem))
                }
            })
            .collect();
        Self { row, problems }
    }
}

fn split_games(discovery: &mut Discovery, now: i64) -> Vec<Upcoming> {
    let matched: BTreeSet<_> = discovery
        .pairs
        .iter()
        .map(|p| p.event_key.as_str())
        .collect();
    discovery
        .schedule
        .retain(|game| !matched.contains(format!("espn-{}", game.provider_id).as_str()));
    // Shared discovery sorted the markets by kickoff and already bounded the oldest game.
    let window = rolling_games::subscription_window(now);
    let index = discovery
        .pairs
        .partition_point(|pair| pair.kickoff_ms <= *window.end());
    discovery
        .pairs
        .split_off(index)
        .into_iter()
        .map(|pair| Upcoming {
            window_opens_at: DateTime::from_timestamp_millis(
                pair.kickoff_ms - rolling_games::SUBSCRIBE_EARLY_MS,
            )
            .expect("upcoming fixture falls inside a bounded window"),
            pair,
        })
        .collect()
}

async fn scan(league: Sport, now: i64, hours: u8) -> Result<League, String> {
    let kalshi = KalshiClient::new().map_err(|error| error.to_string())?;
    let poly = PolymarketClient::new().map_err(|error| error.to_string())?;
    let window =
        *rolling_games::subscription_window(now).start()..=now + i64::from(hours) * 3_600_000;
    let mut discovery = discover(&kalshi, &poly, league, LISTING_PAGE, Some(&window), true).await?;
    let upcoming = split_games(&mut discovery, now);
    let checked = check_quotes(&kalshi, &poly, discovery.pairs, MIN_DEPTH)
        .await
        .into_iter()
        .map(Checked::from)
        .collect();
    let kalshi_only =
        strathub_feeds::college::market_rules(league).is_some_and(|r| r.polymarket_slug.is_none());
    Ok(League::Scanned {
        kalshi_listings: discovery.kalshi_listings,
        polymarket_listings: (!kalshi_only).then_some(discovery.polymarket_listings),
        checked,
        upcoming,
        unmatched_college_games: discovery.schedule,
    })
}

impl Snapshot {
    fn new(
        as_of: DateTime<Utc>,
        lookahead_hours: u8,
        max_games: u8,
        leagues: BTreeMap<&'static str, League>,
    ) -> Self {
        let mut complete = true;
        let mut eligible = Vec::new();
        for report in leagues.values() {
            let League::Scanned { checked, .. } = report else {
                complete = false;
                continue;
            };
            for candidate in checked {
                complete &= !candidate.row.failed_requests.contains(&true);
                if candidate.row.usable {
                    eligible.push(candidate.row.pair.clone());
                }
            }
        }
        let update = rolling_games::DiscoveryUpdate {
            eligible,
            unavailable: BTreeSet::new(),
            college_scans: Vec::new(),
        };
        let selected = rolling_games::select(
            update,
            &[],
            &[],
            &BTreeSet::new(),
            as_of.timestamp_millis(),
            max_games.into(),
            false,
        );
        Self {
            as_of,
            lookahead_hours,
            max_games,
            complete,
            selected,
            leagues,
        }
    }

    fn display(&self) -> String {
        let mut lines = vec![format!(
            "{} of {} paper slots selected at {} UTC ({}h lookahead){}",
            self.selected.len(),
            self.max_games,
            self.as_of.format("%F %R"),
            self.lookahead_hours,
            if self.complete {
                ""
            } else {
                " · incomplete scan"
            },
        )];
        for (league, report) in &self.leagues {
            match report {
                League::Unavailable { error } => {
                    lines.push(format!("{league} · unavailable · {error}"))
                }
                League::Scanned {
                    kalshi_listings,
                    polymarket_listings,
                    checked,
                    upcoming,
                    unmatched_college_games,
                } => {
                    let poly =
                        polymarket_listings.map_or_else(|| "n/a".to_owned(), |n| n.to_string());
                    lines.push(format!("{league} · {kalshi_listings} Kalshi / {poly} Polymarket listings · {} checked · {} upcoming · {} unmatched NCAA games",
                        checked.len(), upcoming.len(), unmatched_college_games.len()));
                    for candidate in checked {
                        let pair = &candidate.row.pair;
                        let reason = if self.selected.contains(pair) {
                            "selected".into()
                        } else if candidate.row.usable {
                            "game cap or another contract selected for this game".into()
                        } else {
                            candidate
                                .problems
                                .iter()
                                .map(|(leg, why)| format!("{leg} {why}"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        };
                        lines.push(format!("  {} · {reason}", pair.kalshi_market_id));
                    }
                    for game in upcoming {
                        lines.push(format!(
                            "  {} · check from {} UTC",
                            game.pair.kalshi_market_id,
                            game.window_opens_at.format("%F %R")
                        ));
                    }
                    for game in unmatched_college_games {
                        lines.push(format!(
                            "  {} at {} · no verified contract",
                            game.away_team, game.home_team
                        ));
                    }
                }
            }
        }
        lines.join("\n")
    }
}

impl Options {
    pub(crate) async fn run(self) -> Result<String, String> {
        let sports = ShadowSelection::resolve(
            Some(ShadowMode::AllPaper),
            false,
            self.sports,
            &self.leagues,
            &[],
            false,
            false,
        )?
        .sports;
        let as_of = Utc::now();
        let mut jobs = tokio::task::JoinSet::new();
        for (index, league) in sports.into_iter().enumerate() {
            jobs.spawn(async move {
                stagger(index).await;
                let result = tokio::time::timeout(
                    SCAN_TIMEOUT,
                    scan(league, as_of.timestamp_millis(), self.lookahead_hours),
                )
                .await
                .unwrap_or_else(|_| Err("scan timed out".into()));
                (
                    league.league_key(),
                    result.unwrap_or_else(|error| League::Unavailable { error }),
                )
            });
        }
        let mut leagues = BTreeMap::new();
        while let Some(result) = jobs.join_next().await {
            let (league, report) = result.map_err(|error| error.to_string())?;
            leagues.insert(league, report);
        }
        let snapshot = Snapshot::new(as_of, self.lookahead_hours, self.max_games, leagues);
        if self.json {
            serde_json::to_string_pretty(&snapshot).map_err(|error| error.to_string())
        } else {
            Ok(snapshot.display())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{listing_error, Quote};
    use super::*;
    use serde_json::json;
    use strathub_feeds::{FeedError, GameStatus};

    fn pair(id: &str, kickoff_ms: i64) -> SportsMarketPair {
        serde_json::from_value(json!({
            "sport":"ncaa_basketball", "event_key":format!("espn-{id}"), "kickoff_ms":kickoff_ms,
            "away_team":"ABC", "home_team":"XYZ", "kalshi_yes_team":"XYZ",
            "kalshi_market_id":id
        }))
        .unwrap()
    }

    fn quote() -> Quote {
        Quote {
            bid: 0.49,
            ask: 0.51,
            ask_depth: 1.0,
            age_ms: 30_000,
        }
    }

    fn checked(pair: SportsMarketPair) -> Checked {
        ScanRow::new(pair, [Some(quote()), None, None], [false; 3], MIN_DEPTH).into()
    }

    #[test]
    fn separates_future_candidates_from_eligible_and_unmatched_fixtures() {
        let game = |id: &str| GameState {
            sport: Sport::NcaaBasketball,
            provider_id: id.into(),
            scheduled_start_ms: rolling_games::SUBSCRIBE_EARLY_MS + 1,
            observed_at_ms: 0,
            away_team: "ABC".into(),
            home_team: "XYZ".into(),
            status: GameStatus::Scheduled,
            period: None,
            clock_seconds: None,
            away_score: None,
            home_score: None,
            nfl_situation: None,
        };
        let mut discovery = Discovery {
            kalshi_listings: 2,
            polymarket_listings: 0,
            schedule: vec![game("later"), game("missing")],
            pairs: vec![
                pair("now", rolling_games::SUBSCRIBE_EARLY_MS),
                pair("later", rolling_games::SUBSCRIBE_EARLY_MS + 1),
            ],
        };
        let upcoming = split_games(&mut discovery, 0);
        assert_eq!(upcoming.len(), 1);
        assert_eq!(upcoming[0].window_opens_at.timestamp_millis(), 1);
        assert_eq!(discovery.pairs.len(), 1);
        assert_eq!(discovery.pairs[0].kalshi_market_id, "now");
        assert_eq!(discovery.schedule.len(), 1);
        assert_eq!(discovery.schedule[0].provider_id, "missing");
    }

    #[test]
    fn only_requires_applicable_books_and_explains_quote_rejections() {
        let mut game = pair("k", 0);
        assert!(checked(game.clone()).row.usable);
        game.polymarket = Some(strathub_feeds::nfl_discovery::PolymarketGameMarket {
            polymarket_market_id: "p".into(),
            polymarket_yes_token_id: "1".into(),
            polymarket_no_token_id: "2".into(),
        });
        let item: Checked = ScanRow::new(
            game.clone(),
            [
                Some(Quote {
                    age_ms: 30_001,
                    ..quote()
                }),
                None,
                None,
            ],
            [false, false, true],
            MIN_DEPTH,
        )
        .into();
        assert!(!item.row.usable);
        assert_eq!(item.problems["kalshi_yes"], "stale_quote");
        assert_eq!(item.problems["polymarket_yes"], "missing_two_sided_quote");
        assert_eq!(item.problems["polymarket_no"], "request_failed");
        let item: Checked = ScanRow::new(
            game,
            [
                Some(Quote {
                    ask_depth: 0.9,
                    ..quote()
                }),
                Some(Quote {
                    age_ms: -1,
                    ..quote()
                }),
                Some(Quote {
                    ask: 0.9,
                    ..quote()
                }),
            ],
            [false; 3],
            MIN_DEPTH,
        )
        .into();
        assert_eq!(item.problems["kalshi_yes"], "thin_ask");
        assert_eq!(item.problems["polymarket_yes"], "future_quote");
        assert_eq!(item.problems["polymarket_no"], "wide_spread");
    }

    #[test]
    fn partial_results_apply_the_game_cap_and_keep_one_contract_per_fixture() {
        let mut other = pair("a", 0);
        other.kalshi_market_id = "other".into();
        let good = League::Scanned {
            kalshi_listings: 4,
            polymarket_listings: None,
            checked: vec![
                checked(pair("a", 0)),
                checked(other),
                checked(pair("b", 1)),
                checked(pair("c", 2)),
            ],
            upcoming: vec![],
            unmatched_college_games: vec![],
        };
        let error = listing_error(
            "Kalshi",
            FeedError::HttpStatus {
                venue: strathub_core::Venue::Kalshi,
                status: 503,
                body: "private error page".into(),
            },
        );
        let snapshot = Snapshot::new(
            DateTime::UNIX_EPOCH,
            12,
            2,
            BTreeMap::from([
                ("ncaa_basketball", good),
                ("ncaa_hockey", League::Unavailable { error }),
            ]),
        );
        assert!(!snapshot.complete);
        assert_eq!(snapshot.selected, [pair("a", 0), pair("b", 1)]);
        let report = serde_json::to_string(&snapshot).unwrap();
        assert!(!report.contains("private error page"));
        assert!(snapshot.display().contains("HTTP 503"));
        assert!(snapshot.display().contains("incomplete scan"));
    }

    #[test]
    fn rejects_invalid_leagues_and_unbounded_scans() {
        use clap::Parser;
        for args in [
            ["--leagues", "ncaax"],
            ["--max-games", "0"],
            ["--lookahead-hours", "25"],
        ] {
            assert!(
                crate::Cli::try_parse_from(["strathub", "sports-scan", args[0], args[1]]).is_err()
            );
        }
        assert!(crate::Cli::try_parse_from([
            "strathub",
            "sports-scan",
            "--sports",
            "basketball",
            "--leagues",
            "ncaa-womens-basketball",
            "--json"
        ])
        .is_ok());
    }
}
