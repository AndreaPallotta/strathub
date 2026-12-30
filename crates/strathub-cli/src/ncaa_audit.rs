use crate::rolling_games::CollegeScan;
use crate::{
    run_audit,
    shadow_bundle::{read_manifest, Entry, Event, Markets, SettlementReview},
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
use strathub_core::{Fill, OrderSide, Outcome, Position, SettlementEvent, Venue};
use strathub_feeds::{FeedEvent, Sport, SportsMarketPair};

const NCAA: [Sport; 6] = [
    Sport::NcaaFootball,
    Sport::NcaaBasketball,
    Sport::NcaaWomensBasketball,
    Sport::NcaaBaseball,
    Sport::NcaaHockey,
    Sport::NcaaSoccer,
];

#[derive(Default, Serialize)]
struct MarketCoverage {
    quotes: u64,
    fresh_two_sided_quotes: u64,
    last_quote_received_at_ms: Option<i64>,
    route_attempts: u64,
    nonfilled_attempts: u64,
    fills: u64,
    fees_usd: f64,
    settlement_events: u64,
    last_settlement_received_at_ms: Option<i64>,
    last_winning_outcome: Option<Outcome>,
    paper_position_settlement_events: u64,
    settled_paper_contracts: f64,
    #[serde(skip)]
    open_contracts: BTreeMap<(String, Outcome), f64>,
}

impl MarketCoverage {
    fn record_fill(&mut self, fill: &Fill) {
        self.fills += 1;
        self.fees_usd += fill.fee_usd;
        let quantity = self
            .open_contracts
            .entry((fill.strategy_id.clone(), fill.outcome))
            .or_default();
        *quantity += match fill.side {
            OrderSide::Buy => fill.filled_quantity,
            OrderSide::Sell => -fill.filled_quantity,
        };
    }

    fn record_settlement(&mut self, event: &SettlementEvent, now: i64) {
        self.settlement_events += 1;
        self.last_settlement_received_at_ms = Some(now);
        self.last_winning_outcome = Some(event.winning_outcome);
        let quantity: f64 = std::mem::take(&mut self.open_contracts)
            .into_values()
            .filter(|qty| *qty > 1e-9)
            .sum();
        if quantity > 0.0 {
            self.paper_position_settlement_events += 1;
            self.settled_paper_contracts += quantity;
        }
    }
}

#[derive(Serialize)]
struct Fixture {
    pair: SportsMarketPair,
    first_seen_at_ms: i64,
}

#[derive(Default, Serialize)]
struct LeagueCoverage {
    fixtures: BTreeMap<String, Fixture>,
    markets: BTreeMap<Venue, BTreeMap<String, MarketCoverage>>,
    discovery: DiscoveryCoverage,
}

#[derive(Default, Serialize)]
struct DiscoveryCoverage {
    polls: u64,
    unavailable_polls: u64,
    no_matching_market_polls: u64,
    quote_rejected_observations: u64,
    eligible_unsubscribed_observations: u64,
    last_scan: Option<ObservedCollegeScan>,
}

#[derive(Serialize)]
struct ObservedCollegeScan {
    observed_at_ms: i64,
    #[serde(flatten)]
    scan: CollegeScan,
}

impl DiscoveryCoverage {
    fn observe(&mut self, now: i64, scan: &CollegeScan) {
        self.polls += 1;
        match &scan.candidates {
            None => self.unavailable_polls += 1,
            Some(candidates) => {
                self.no_matching_market_polls += u64::from(candidates.is_empty());
                for candidate in candidates.iter().filter(|candidate| !candidate.subscribed) {
                    if candidate.quote_eligible {
                        self.eligible_unsubscribed_observations += 1;
                    } else {
                        self.quote_rejected_observations += 1;
                    }
                }
            }
        }
        self.last_scan = Some(ObservedCollegeScan {
            observed_at_ms: now,
            scan: scan.clone(),
        });
    }

    fn no_subscription_reason(&self) -> &'static str {
        match &self.last_scan {
            None => "no_subscribed_fixture",
            Some(latest) => match &latest.scan.candidates {
                None => "discovery_unavailable",
                Some(candidates) if candidates.is_empty() => "no_matching_markets_in_window",
                Some(candidates) if candidates.iter().any(|candidate| candidate.quote_eligible) => {
                    "eligible_markets_not_subscribed"
                }
                Some(_) => "matched_markets_failed_quote_checks",
            },
        }
    }
}

struct Coverage {
    leagues: BTreeMap<Sport, LeagueCoverage>,
    identities: BTreeMap<(Venue, String), BTreeSet<(Sport, String)>>,
    delay_ms: u64,
    max_quote_age_ms: u64,
}

impl Coverage {
    fn register(&mut self, pairs: &[SportsMarketPair], now: i64) {
        for pair in pairs {
            for (venue, market) in pair.venue_markets() {
                self.identities
                    .entry((venue, market.into()))
                    .or_default()
                    .insert((pair.sport, pair.event_key.clone()));
            }
            if let Some(league) = self.leagues.get_mut(&pair.sport) {
                league
                    .fixtures
                    .entry(pair.event_key.clone())
                    .or_insert_with(|| Fixture {
                        pair: pair.clone(),
                        first_seen_at_ms: now,
                    });
                for (venue, market) in pair.venue_markets() {
                    league
                        .markets
                        .entry(venue)
                        .or_default()
                        .entry(market.into())
                        .or_default();
                }
            }
        }
    }

    fn market(&mut self, venue: Venue, market: &str) -> Option<&mut MarketCoverage> {
        let identity = self.identities.get(&(venue, market.into()))?;
        if identity.len() != 1 {
            return None;
        }
        let (sport, _) = identity.first()?;
        self.leagues
            .get_mut(sport)?
            .markets
            .get_mut(&venue)?
            .get_mut(market)
    }

    fn league_status(&self, sport: Sport, league: &LeagueCoverage) -> &'static str {
        if league.fixtures.is_empty() {
            return league.discovery.no_subscription_reason();
        }
        let markets = league.markets.iter().flat_map(|(venue, markets)| {
            markets.iter().filter_map(|(ticker, market)| {
                self.identities
                    .get(&(*venue, ticker.clone()))
                    .filter(|identity| {
                        identity.len() == 1 && identity.first().is_some_and(|(s, _)| *s == sport)
                    })
                    .map(|_| market)
            })
        });
        if !markets
            .clone()
            .any(|market| market.fresh_two_sided_quotes > 0)
        {
            "no_fresh_two_sided_quotes"
        } else if !markets.clone().any(|market| market.fills > 0) {
            "no_paper_fills"
        } else if !markets.clone().any(|market| market.settlement_events > 0) {
            "no_settlement_observations"
        } else if !markets.clone().any(|market| {
            market.fresh_two_sided_quotes > 0
                && market.fills > 0
                && market.paper_position_settlement_events > 0
        }) {
            "settlements_without_matching_open_paper_position"
        } else {
            "fill_and_settlement_observations"
        }
    }

    fn observe(&mut self, entry: &Entry) {
        let now = entry.received_at_ms;
        match &entry.event {
            Event::MarketsUpdated { pairs } => self.register(pairs, now),
            Event::CollegeDiscovery { scan } => {
                if let Some(league) = self.leagues.get_mut(&scan.sport) {
                    league.discovery.observe(now, scan);
                }
            }
            Event::Market {
                event,
                fills,
                execution_reports,
                processing_error,
                ..
            } => {
                match event {
                    FeedEvent::OrderBookSnapshot(book) => {
                        let fresh = processing_error.is_none()
                            && u64::try_from(now.saturating_sub(book.timestamp_ms)).is_ok_and(
                                |age| age.saturating_add(self.delay_ms) <= self.max_quote_age_ms,
                            )
                            && book
                                .best_bid()
                                .zip(book.best_ask())
                                .is_some_and(|(bid, ask)| bid.price.value() < ask.price.value());
                        if let Some(market) = self.market(book.venue, &book.market_id) {
                            market.quotes += 1;
                            market.fresh_two_sided_quotes += u64::from(fresh);
                            market.last_quote_received_at_ms = Some(now);
                        }
                    }
                    FeedEvent::Settlement(event) if processing_error.is_none() => {
                        if let Some(market) = self.market(event.venue, &event.market_id) {
                            market.record_settlement(event, now);
                        }
                    }
                    FeedEvent::TradeTick(_) | FeedEvent::Settlement(_) => {}
                }
                for report in execution_reports.iter().flatten() {
                    if let Some(market) = self.market(report.venue, &report.market_id) {
                        market.route_attempts += 1;
                        market.nonfilled_attempts += u64::from(report.filled_quantity == 0.0);
                    }
                }
                for fill in fills {
                    if let Some(market) = self.market(fill.venue, &fill.market_id) {
                        market.record_fill(fill);
                    }
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn report(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    Ok(serde_json::to_string_pretty(
        &audit_value(path, false)?.report,
    )?)
}

struct Audit {
    report: Value,
    follow_up: Option<FollowUp>,
}

struct FollowUp {
    review: SettlementReview,
    positions: Vec<Position>,
    excluded: BTreeMap<Sport, usize>,
}

fn audit_value(path: &Path, check_results: bool) -> Result<Audit, Box<dyn std::error::Error>> {
    let manifest = read_manifest(path)?;
    let (pairs, rolling) = match &manifest.markets {
        Markets::Sports { pairs, rolling, .. } => (pairs.as_slice(), rolling.as_ref()),
        _ => return Err("NCAA coverage requires a sports shadow bundle".into()),
    };
    let mut coverage = Coverage {
        leagues: NCAA
            .into_iter()
            .filter(|sport| {
                rolling.is_some_and(|config| config.sports.contains(sport))
                    || pairs.iter().any(|pair| pair.sport == *sport)
            })
            .map(|sport| (sport, LeagueCoverage::default()))
            .collect(),
        identities: BTreeMap::new(),
        delay_ms: manifest.delay_ms,
        max_quote_age_ms: manifest.max_quote_age_ms,
    };
    if coverage.leagues.is_empty() {
        return Err("Bundle did not select an NCAA league".into());
    }
    coverage.register(pairs, manifest.started_at_ms);
    let mut review = check_results.then(|| SettlementReview::new(&manifest.markets));
    let audit = run_audit::report(path, |entry| {
        coverage.observe(entry);
        if let Some(review) = &mut review {
            review.observe(&entry.event);
        }
    })?;
    let accounting = &audit["reconstructed_account"];
    let follow_up = if let Some(review) = review {
        if accounting["processing_error_recorded"] != false {
            return Err("Processing errors prevent reliable settlement review".into());
        }
        let mut positions: Vec<Position> = serde_json::from_value(accounting["positions"].clone())?;
        let mut excluded: BTreeMap<_, _> = coverage.leagues.keys().map(|&s| (s, 0)).collect();
        positions.retain(|position| {
            if let Some(sport) = review.events.sport(position) {
                return coverage.leagues.contains_key(&sport);
            }
            let market = (position.key.venue, position.key.market_id.clone());
            for (sport, count) in &mut excluded {
                if coverage
                    .identities
                    .get(&market)
                    .is_none_or(|ids| ids.iter().any(|(s, _)| s == sport))
                {
                    *count += 1;
                }
            }
            false
        });
        Some(FollowUp {
            review,
            positions,
            excluded,
        })
    } else {
        None
    };
    let ambiguous: Vec<_> = coverage.identities.iter().filter(|(_, fixtures)| fixtures.len() > 1)
        .map(|((venue, market), fixtures)| json!({"venue": venue, "market_id": market, "fixtures": fixtures}))
        .collect();
    let scores: BTreeMap<_, _> = coverage
        .leagues
        .iter()
        .map(|(&sport, league)| (sport, coverage.league_status(sport, league)))
        .collect();
    let report = json!({
        "schema_version": 1,
        "run_id": manifest.run_id,
        "started_at_ms": manifest.started_at_ms,
        "status": audit["session_status"],
        "recording_coverage": audit["recording_coverage"]["status"],
        "market_data_coverage": audit["market_data_coverage"]["status"],
        "replay_verified": true,
        "processing_error_recorded": accounting["processing_error_recorded"],
        "activity": audit["activity"],
        "quotes_exclude_markets_never_subscribed": true,
        "ambiguous_market_identities": ambiguous,
        "league_summary": scores,
        "coverage": coverage.leagues,
    });
    Ok(Audit { report, follow_up })
}

fn later_results(rows: &[Value], league: &str, checked_at_ms: i64, excluded: usize) -> Value {
    let games: Vec<_> = rows
        .iter()
        .filter(|row| row["game"]["sport"] == league)
        .collect();
    let count = |key: &str| {
        games
            .iter()
            .filter_map(|row| row[key].as_u64())
            .sum::<u64>()
    };
    let net = games
        .iter()
        .map(|row| row["net_pnl_if_held_to_settlement_usd"].as_f64())
        .sum::<Option<f64>>();
    json!({
        "source": "public_venue_results_after_capture",
        "checked_at_ms": checked_at_ms,
        "open_positions_at_stop": count("open_positions"),
        "unresolved_positions": count("unresolved_positions"),
        "excluded_ambiguous_positions": excluded,
        "traded_games": games.len(),
        "net_pnl_if_held_to_settlement_usd": net.filter(|_| !games.is_empty() && excluded == 0),
        "by_event": games,
    })
}

pub(crate) async fn cohort(
    paths: &[PathBuf],
    check_results: bool,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut seen = BTreeSet::new();
    let mut audits = Vec::new();
    for path in paths {
        let audit = audit_value(path, check_results)?;
        let run_id = audit.report["run_id"]
            .as_str()
            .ok_or("missing audited NCAA run ID")?;
        let started_at = audit.report["started_at_ms"]
            .as_i64()
            .ok_or("missing NCAA session start")?;
        if !seen.insert((run_id.to_owned(), started_at)) {
            return Err("Duplicate NCAA capture in the cohort".into());
        }
        audits.push(audit);
    }
    // Validate every bundle and detect duplicates before any public requests.
    let mut reports = Vec::new();
    for audit in audits {
        let mut report = audit.report;
        if let Some(follow_up) = audit.follow_up {
            let rows = follow_up.review.check_games(&follow_up.positions).await?;
            let checked_at_ms = chrono::Utc::now().timestamp_millis();
            for (sport, excluded) in follow_up.excluded {
                let key = sport.league_key();
                report["after_capture"][key] = later_results(&rows, key, checked_at_ms, excluded);
            }
        }
        reports.push(report);
    }
    Ok(serde_json::to_string_pretty(&summarize(&reports)?)?)
}

fn summarize(reports: &[Value]) -> Result<Value, Box<dyn std::error::Error>> {
    let mut per_league = BTreeMap::new();
    let mut missing = Vec::new();
    for sport in NCAA {
        let key = serde_json::to_value(sport)?;
        let key = key.as_str().ok_or("invalid NCAA league key")?;
        let observations: Vec<_> = reports
            .iter()
            .filter_map(|audit| {
                let result = audit["league_summary"][key].as_str()?;
                Some(json!({
                    "run_id": audit["run_id"],
                    "started_at_ms": audit["started_at_ms"],
                    "session_status": audit["status"],
                    "recording_coverage": audit["recording_coverage"],
                    "market_data_coverage": audit["market_data_coverage"],
                    "processing_error_recorded": audit["processing_error_recorded"],
                    "after_capture": audit["after_capture"][key],
                    "result": result,
                }))
            })
            .collect();
        let position_settlement_observed = observations.iter().any(|row| {
            row["session_status"] == "completed"
                && row["recording_coverage"] == "covered"
                && row["market_data_coverage"] == "covered"
                && row["processing_error_recorded"] == false
                && row["result"] == "fill_and_settlement_observations"
        });
        if !position_settlement_observed {
            missing.push(key.to_owned());
        }
        per_league.insert(
            key.to_owned(),
            json!({
                "position_settlement_in_complete_recording": position_settlement_observed,
                "runs": observations,
            }),
        );
    }
    Ok(json!({
        "schema_version": 1,
        "replay_verified_runs": reports.len(),
        "leagues_missing_complete_position_settlement_recording": missing,
        "leagues": per_league,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use strathub_core::{OrderBook, Price, PriceLevel};

    #[test]
    fn post_capture_research_never_substitutes_for_a_recorded_settlement() {
        let mut run = json!({
            "status":"completed", "recording_coverage":"covered", "market_data_coverage":"covered",
            "processing_error_recorded":false,
            "league_summary":{"ncaa_football":"no_settlement_observations"},
            "after_capture":{"ncaa_football":{"open_positions_at_stop":1,
                "unresolved_positions":0, "net_pnl_if_held_to_settlement_usd":0.5}}
        });
        let score = |run: &Value| {
            summarize(std::slice::from_ref(run)).unwrap()["leagues"]["ncaa_football"]
                ["position_settlement_in_complete_recording"]
                .clone()
        };
        assert_eq!(score(&run), false);
        run["league_summary"]["ncaa_football"] = json!("fill_and_settlement_observations");
        assert_eq!(score(&run), true);
        run["processing_error_recorded"] = json!(true);
        assert_eq!(score(&run), false);
        run["processing_error_recorded"] = json!(false);
        run["market_data_coverage"] = json!("outage");
        assert_eq!(score(&run), false);
    }

    #[test]
    fn league_totals_exclude_other_sports_and_require_all_results() {
        let rows = vec![
            json!({"game":{"sport":"ncaa_hockey"}, "open_positions":1,
                "unresolved_positions":0, "net_pnl_if_held_to_settlement_usd":0.25}),
            json!({"game":{"sport":"ncaa_football"}, "open_positions":1,
                "unresolved_positions":1, "net_pnl_if_held_to_settlement_usd":null}),
            json!({"game":{"sport":"ncaa_football"}, "open_positions":0,
                "unresolved_positions":0, "net_pnl_if_held_to_settlement_usd":0.75}),
        ];
        let football = later_results(&rows, "ncaa_football", 50, 0);
        assert_eq!(football["open_positions_at_stop"], 1);
        assert_eq!(football["unresolved_positions"], 1);
        assert_eq!(football["traded_games"], 2);
        let key = "net_pnl_if_held_to_settlement_usd";
        assert!(football[key].is_null());
        assert_eq!(later_results(&rows, "ncaa_hockey", 50, 0)[key], 0.25);
        assert!(later_results(&rows, "ncaa_hockey", 50, 1)[key].is_null());
        assert!(later_results(&rows, "ncaa_soccer", 50, 0)[key].is_null());
    }

    #[test]
    fn distinguishes_discovery_outages_and_unsubscribed_candidates() {
        use crate::rolling_games::{CollegeCandidate, CollegeScan};
        let mut audit = DiscoveryCoverage::default();
        let mut scan = CollegeScan {
            sport: Sport::NcaaBasketball,
            candidates: None,
        };
        assert_eq!(audit.no_subscription_reason(), "no_subscribed_fixture");
        audit.observe(1, &scan);
        assert_eq!(audit.no_subscription_reason(), "discovery_unavailable");
        scan.candidates = Some(Vec::new());
        audit.observe(2, &scan);
        assert_eq!(
            audit.no_subscription_reason(),
            "no_matching_markets_in_window"
        );
        let mut candidate = CollegeCandidate {
            event_key: "fixture".into(),
            kickoff_ms: 10,
            kalshi_market_id: "ticker".into(),
            quote_eligible: false,
            subscribed: false,
        };
        scan.candidates = Some(vec![candidate.clone()]);
        audit.observe(3, &scan);
        assert_eq!(
            audit.no_subscription_reason(),
            "matched_markets_failed_quote_checks"
        );
        candidate.quote_eligible = true;
        scan.candidates = Some(vec![candidate]);
        audit.observe(4, &scan);
        assert_eq!(
            audit.no_subscription_reason(),
            "eligible_markets_not_subscribed"
        );
        assert_eq!(audit.polls, 4);
        assert_eq!(audit.unavailable_polls, 1);
        assert_eq!(audit.no_matching_market_polls, 1);
        assert_eq!(audit.quote_rejected_observations, 1);
        assert_eq!(audit.eligible_unsubscribed_observations, 1);
    }

    #[test]
    fn settlement_evidence_requires_an_open_position_on_the_exact_market() {
        let sport = Sport::NcaaBasketball;
        let mut coverage = Coverage {
            leagues: [(sport, LeagueCoverage::default())].into(),
            identities: BTreeMap::new(),
            delay_ms: 0,
            max_quote_age_ms: 5_000,
        };
        let pair = serde_json::from_value(json!({
            "sport":"ncaa_basketball", "event_key":"game", "away_team":"AWAY", "home_team":"HOME",
            "kickoff_ms":1000, "kalshi_market_id":"winner", "kalshi_yes_team":"HOME",
            "polymarket_market_id":"same-game", "polymarket_yes_token_id":"yes",
            "polymarket_no_token_id":"no"
        }))
        .unwrap();
        coverage.register(std::slice::from_ref(&pair), 0);
        let market = |id, event, fills| Entry {
            id,
            received_at_ms: 1_000 + id as i64,
            event: Event::Market {
                source_at_ms: 1_000 + id as i64,
                event,
                fills,
                execution_reports: Some(Vec::new()),
                pnl_usd: 0.0,
                processing_error: None,
            },
        };
        let price = Price::new(0.45).unwrap();
        let book = OrderBook::new(
            Venue::Kalshi,
            "winner",
            Outcome::Yes,
            1_001,
            vec![PriceLevel::new(price, 5.0).unwrap()],
            vec![PriceLevel::new(Price::new(0.5).unwrap(), 5.0).unwrap()],
        )
        .unwrap();
        let fill = |strategy: &str, side, outcome, quantity| Fill {
            strategy_id: strategy.into(),
            venue: Venue::Kalshi,
            market_id: "winner".into(),
            outcome,
            side,
            requested_quantity: quantity,
            filled_quantity: quantity,
            vwap_price: price,
            fee_usd: 0.0,
            slices: Vec::new(),
            timestamp_ms: 1_001,
        };
        let settle = |venue, market_id: &str| {
            FeedEvent::Settlement(SettlementEvent {
                venue,
                market_id: market_id.into(),
                winning_outcome: Outcome::Yes,
                timestamp_ms: 1_002,
            })
        };
        coverage.observe(&market(
            1,
            FeedEvent::OrderBookSnapshot(book.clone()),
            vec![fill("closed", OrderSide::Buy, Outcome::Yes, 1.0)],
        ));
        coverage.observe(&market(2, settle(Venue::Polymarket, "same-game"), vec![]));
        assert_eq!(
            coverage.league_status(sport, &coverage.leagues[&sport]),
            "settlements_without_matching_open_paper_position"
        );

        coverage.observe(&market(
            3,
            FeedEvent::OrderBookSnapshot(book),
            vec![
                fill("closed", OrderSide::Sell, Outcome::Yes, 1.0),
                fill("held", OrderSide::Buy, Outcome::No, 0.75),
            ],
        ));
        coverage.observe(&market(4, settle(Venue::Kalshi, "winner"), vec![]));
        coverage.observe(&market(5, settle(Venue::Kalshi, "winner"), vec![]));
        let league = &coverage.leagues[&sport];
        assert_eq!(
            coverage.league_status(sport, league),
            "fill_and_settlement_observations"
        );
        let kalshi = &league.markets[&Venue::Kalshi]["winner"];
        assert_eq!(kalshi.settlement_events, 2);
        assert_eq!(kalshi.paper_position_settlement_events, 1);
        assert_eq!(kalshi.settled_paper_contracts, 0.75);

        coverage.register(
            &[SportsMarketPair {
                event_key: "conflict".into(),
                ..pair
            }],
            1_006,
        );
        assert_ne!(
            coverage.league_status(sport, &coverage.leagues[&sport]),
            "fill_and_settlement_observations"
        );
    }

    #[test]
    fn separates_stale_and_ambiguous_quotes_from_usable_ncaa_coverage() {
        let mut coverage = Coverage {
            leagues: [(Sport::NcaaBasketball, LeagueCoverage::default())].into(),
            identities: BTreeMap::new(),
            delay_ms: 250,
            max_quote_age_ms: 5_000,
        };
        let pair: SportsMarketPair = serde_json::from_value(json!({
            "sport":"ncaa_basketball", "event_key":"game", "away_team":"AWAY", "home_team":"HOME",
            "kickoff_ms":1000, "kalshi_market_id":"winner", "kalshi_yes_team":"HOME"
        }))
        .unwrap();
        coverage.register(std::slice::from_ref(&pair), 0);
        let book = OrderBook::new(
            Venue::Kalshi,
            "winner",
            Outcome::Yes,
            1_000,
            vec![PriceLevel::new(Price::new(0.45).unwrap(), 5.0).unwrap()],
            vec![PriceLevel::new(Price::new(0.50).unwrap(), 5.0).unwrap()],
        )
        .unwrap();
        let quote = |id, received_at_ms| Entry {
            id,
            received_at_ms,
            event: Event::Market {
                source_at_ms: 1_000,
                event: FeedEvent::OrderBookSnapshot(book.clone()),
                fills: Vec::new(),
                execution_reports: Some(Vec::new()),
                pnl_usd: 0.0,
                processing_error: None,
            },
        };
        coverage.observe(&quote(1, 1_100));
        coverage.observe(&quote(2, 6_000));
        let conflicting = SportsMarketPair {
            event_key: "different".into(),
            ..pair
        };
        coverage.register(&[conflicting], 6_001);
        coverage.observe(&quote(3, 6_002));
        let counts = &coverage.leagues[&Sport::NcaaBasketball].markets[&Venue::Kalshi]["winner"];
        assert_eq!(counts.quotes, 2);
        assert_eq!(counts.fresh_two_sided_quotes, 1);
        assert_eq!(counts.last_quote_received_at_ms, Some(6_000));
    }
}
