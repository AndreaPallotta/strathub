use crate::rolling_games::CollegeScan;
use crate::{
    run_audit,
    shadow_bundle::{read_manifest, Entry, Event, Markets},
};
use serde::Serialize;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use strathub_core::Venue;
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
                ..
            } => {
                match event {
                    FeedEvent::OrderBookSnapshot(book) => {
                        let fresh =
                            u64::try_from(now.saturating_sub(book.timestamp_ms)).is_ok_and(|age| {
                                age.saturating_add(self.delay_ms) <= self.max_quote_age_ms
                            }) && book
                                .best_bid()
                                .zip(book.best_ask())
                                .is_some_and(|(bid, ask)| bid.price.value() < ask.price.value());
                        if let Some(market) = self.market(book.venue, &book.market_id) {
                            market.quotes += 1;
                            market.fresh_two_sided_quotes += u64::from(fresh);
                            market.last_quote_received_at_ms = Some(now);
                        }
                    }
                    FeedEvent::Settlement(event) => {
                        if let Some(market) = self.market(event.venue, &event.market_id) {
                            market.settlement_events += 1;
                            market.last_settlement_received_at_ms = Some(now);
                        }
                    }
                    FeedEvent::TradeTick(_) => {}
                }
                for report in execution_reports.iter().flatten() {
                    if let Some(market) = self.market(report.venue, &report.market_id) {
                        market.route_attempts += 1;
                        market.nonfilled_attempts += u64::from(report.filled_quantity == 0.0);
                    }
                }
                for fill in fills {
                    if let Some(market) = self.market(fill.venue, &fill.market_id) {
                        market.fills += 1;
                        market.fees_usd += fill.fee_usd;
                    }
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn report(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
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
    let audit = run_audit::report(path, |entry| coverage.observe(entry))?;
    let ambiguous: Vec<_> = coverage.identities.iter().filter(|(_, fixtures)| fixtures.len() > 1)
        .map(|((venue, market), fixtures)| json!({"venue": venue, "market_id": market, "fixtures": fixtures}))
        .collect();
    let scores: BTreeMap<_, _> = coverage
        .leagues
        .iter()
        .map(|(league, coverage)| {
            let markets = coverage.markets.values().flat_map(|venue| venue.values());
            let status = if coverage.fixtures.is_empty() {
                coverage.discovery.no_subscription_reason()
            } else if !markets
                .clone()
                .any(|market| market.fresh_two_sided_quotes > 0)
            {
                "no_fresh_two_sided_quotes"
            } else if !markets.clone().any(|market| market.fills > 0) {
                "no_paper_fills"
            } else if !markets.clone().any(|market| market.settlement_events > 0) {
                "no_settlement_observations"
            } else {
                "fill_and_settlement_observations"
            };
            (league, status)
        })
        .collect();
    Ok(serde_json::to_string_pretty(&json!({
        "schema_version": 1,
        "run_id": manifest.run_id,
        "status": audit["session_status"],
        "replay_verified": true,
        "activity": audit["activity"],
        "quotes_exclude_markets_never_subscribed": true,
        "ambiguous_market_identities": ambiguous,
        "league_summary": scores,
        "coverage": coverage.leagues,
    }))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use strathub_core::{OrderBook, Outcome, Price, PriceLevel};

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
